use std::{
    fmt,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use percent_encoding::percent_decode_str;
use tempfile::NamedTempFile;
use tokio::sync::watch;

use crate::{
    download::DownloadProgress,
    error::{CancelledReason, InvalidRequestReason, NetworkReason, ResponsError},
    network::{HeaderField, ServiceRequest, encode_path},
    service_proxy::ServiceProxy,
};

#[derive(Debug, PartialEq, Eq)]
pub enum DocumentFormat {
    Org,
    Gpg { filename: String },
}

pub struct DownloadedDocument {
    pub path: PathBuf,
    pub format: DocumentFormat,
}

#[derive(Debug)]
pub enum DocDownloadError {
    Request(ResponsError),
    File(io::Error),
}

impl From<ResponsError> for DocDownloadError {
    fn from(error: ResponsError) -> Self {
        Self::Request(error)
    }
}

impl From<io::Error> for DocDownloadError {
    fn from(error: io::Error) -> Self {
        Self::File(error)
    }
}

impl fmt::Display for DocDownloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(error) => error.fmt(formatter),
            Self::File(_) => formatter.write_str("无法保存下载的文档"),
        }
    }
}

impl std::error::Error for DocDownloadError {}

#[derive(Clone)]
pub struct Doc {
    proxy: Arc<ServiceProxy>,
}

impl Doc {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    /// 按 Org ID 下载原始文件，由调用方按格式选择目标路径。
    pub async fn download(
        &self,
        endpoint: &str,
        id: &str,
        destination: impl FnOnce(&DocumentFormat) -> PathBuf + Send,
        mut on_progress: impl FnMut(DownloadProgress) + Send,
    ) -> Result<DownloadedDocument, DocDownloadError> {
        let progress = |received_bytes, total_bytes| {
            on_progress(DownloadProgress {
                received_bytes,
                total_bytes,
            })
        };
        let (generation, format, bytes) = self.receive(endpoint, id, progress).await?;
        let path = destination(&format);
        let target = path.clone();
        let temporary = tokio::task::spawn_blocking(move || stage_file(&target, &bytes))
            .await
            .map_err(io::Error::other)??;
        if self.proxy.bound_generation(endpoint)? != generation {
            return Err(ResponsError::from(CancelledReason::ServiceChanged).into());
        }
        temporary.persist(&path).map_err(|error| error.error)?;
        Ok(DownloadedDocument { path, format })
    }

    async fn receive(
        &self,
        endpoint: &str,
        id: &str,
        mut progress: impl FnMut(u64, Option<u64>) + Send,
    ) -> Result<(u64, DocumentFormat, Vec<u8>), ResponsError> {
        if id.trim().is_empty() || id.chars().any(char::is_control) {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        let generation = self.proxy.bound_generation(endpoint)?;
        let path = format!("/doc/{}/download", encode_path(id));
        const CHUNK_SIZE: u64 = 3 * 1024 * 1024;
        let mut offset = 0_u64;
        let mut bytes = Vec::new();
        let mut download_metadata = None;
        loop {
            let end = offset.saturating_add(CHUNK_SIZE - 1);
            let mut request = ServiceRequest::get(path.clone());
            request.headers.push(HeaderField {
                name: "range".into(),
                value: format!("bytes={offset}-{end}"),
            });
            let (updates, mut received) = watch::channel((offset, None));
            let transfer =
                self.proxy
                    .request_raw_with_progress(generation, request, move |bytes, total| {
                        updates.send_replace((offset.saturating_add(bytes), total));
                    });
            tokio::pin!(transfer);
            let response = loop {
                tokio::select! {
                    result = &mut transfer => break result?,
                    changed = received.changed() => {
                        if changed.is_err() {
                            break transfer.await?;
                        }
                        let (bytes, total) = *received.borrow_and_update();
                        progress(bytes, total);
                    }
                }
            };
            if response.status.is_success() && response.status != http::StatusCode::PARTIAL_CONTENT
            {
                if offset != 0 {
                    return Err(NetworkReason::InvalidResponse.into());
                }
                let length = header_value(&response.headers, "content-length")
                    .and_then(|value| value.parse::<u64>().ok());
                progress(response.data.len() as u64, length);
                let format =
                    document_format(encrypted_filename(&response.headers)?, &response.data)?;
                return Ok((generation, format, response.data));
            }
            if response.status != http::StatusCode::PARTIAL_CONTENT {
                return Err(api_error(response.status, &response.data));
            }
            let (start, end, range_total) = parse_content_range(
                header_value(&response.headers, "content-range")
                    .ok_or_else(|| NetworkReason::InvalidResponse)?,
            )?;
            if start != offset
                || end < start
                || end >= range_total
                || end - start + 1 != response.data.len() as u64
            {
                return Err(NetworkReason::InvalidResponse.into());
            }
            let filename = encrypted_filename(&response.headers)?;
            let metadata = (range_total, filename);
            if download_metadata
                .as_ref()
                .is_some_and(|previous| previous != &metadata)
            {
                return Err(NetworkReason::InvalidResponse.into());
            }
            download_metadata = Some(metadata);
            bytes.extend_from_slice(&response.data);
            offset = end + 1;
            progress(offset, Some(range_total));
            if offset == range_total {
                let format =
                    document_format(download_metadata.and_then(|(_, filename)| filename), &bytes)?;
                return Ok((generation, format, bytes));
            }
        }
    }
}

fn encrypted_filename(headers: &[HeaderField]) -> Result<Option<String>, ResponsError> {
    let Some(disposition) = header_value(headers, "content-disposition") else {
        return require_encrypted_filename(headers, None);
    };
    let filename = disposition
        .split(';')
        .skip(1)
        .map(str::trim)
        .find_map(|parameter| parameter.strip_prefix("filename*=UTF-8''"))
        .map(|value| percent_decode_str(value).decode_utf8())
        .transpose()
        .map_err(|_| NetworkReason::InvalidResponse)?;
    let filename = filename
        .filter(|name| name.ends_with(".org.gpg"))
        .map(|name| name.into_owned());
    require_encrypted_filename(headers, filename)
}

fn require_encrypted_filename(
    headers: &[HeaderField],
    filename: Option<String>,
) -> Result<Option<String>, ResponsError> {
    match filename {
        Some(name) if !name.contains(['/', '\\']) && !name.chars().any(char::is_control) => {
            Ok(Some(name))
        }
        None if header_value(headers, "content-type") != Some("application/octet-stream") => {
            Ok(None)
        }
        _ => Err(NetworkReason::InvalidResponse.into()),
    }
}

fn document_format(filename: Option<String>, bytes: &[u8]) -> Result<DocumentFormat, ResponsError> {
    if let Some(filename) = filename {
        return Ok(DocumentFormat::Gpg { filename });
    }
    std::str::from_utf8(bytes).map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
    Ok(DocumentFormat::Org)
}

/// 临时文件与目标位于同一目录，传输完成后可原子替换。
fn stage_file(path: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    if path.file_name().is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(directory)?;
    let mut temporary = NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    Ok(temporary)
}

fn header_value<'a>(headers: &'a [HeaderField], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
}

fn parse_content_range(value: &str) -> Result<(u64, u64, u64), ResponsError> {
    let value = value
        .strip_prefix("bytes ")
        .ok_or_else(|| NetworkReason::InvalidResponse)?;
    let (range, total) = value
        .split_once('/')
        .ok_or_else(|| NetworkReason::InvalidResponse)?;
    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| NetworkReason::InvalidResponse)?;
    let start = start
        .parse::<u64>()
        .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
    let end = end
        .parse::<u64>()
        .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
    let total = total
        .parse::<u64>()
        .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
    Ok((start, end, total))
}

fn api_error(status: http::StatusCode, body: &[u8]) -> ResponsError {
    serde_json::from_slice(body)
        .ok()
        .and_then(|value| ResponsError::api(&value, status.as_u16()).ok())
        .unwrap_or_else(|| NetworkReason::InvalidResponse.into())
}
