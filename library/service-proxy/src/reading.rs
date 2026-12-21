use std::sync::Arc;

use percent_encoding::percent_decode_str;
use serde::Deserialize;
use tokio::sync::watch;

use crate::{
    error::{InvalidRequestReason, NetworkReason, ResponsError},
    network::{HeaderField, ServiceRequest, encode_path},
    service_proxy::ServiceProxy,
};

#[derive(Deserialize)]
struct Catalog {
    books: Vec<ReadingDocument>,
}

#[derive(Deserialize)]
pub struct ReadingDocument {
    pub id: String,
    pub title: String,
}

pub enum ReadingDownload {
    Org(String),
    Encrypted { filename: String, bytes: Vec<u8> },
}

#[derive(Clone)]
pub struct ReadingClient {
    proxy: Arc<ServiceProxy>,
}

impl ReadingClient {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    pub async fn list(&self, endpoint: &str) -> Result<Vec<ReadingDocument>, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let response = self
            .proxy
            .request::<Catalog>(generation, ServiceRequest::get("/reading/books"))
            .await?;
        Ok(response.data.books)
    }

    pub async fn download(&self, endpoint: &str, id: &str) -> Result<String, ResponsError> {
        self.download_with_progress(endpoint, id, |_, _| {}).await
    }

    pub async fn download_with_progress(
        &self,
        endpoint: &str,
        id: &str,
        progress: impl FnMut(u64, Option<u64>) + Send + 'static,
    ) -> Result<String, ResponsError> {
        match self
            .download_file_with_progress(endpoint, id, progress)
            .await?
        {
            ReadingDownload::Org(source) => Ok(source),
            ReadingDownload::Encrypted { .. } => Err(NetworkReason::InvalidResponse.into()),
        }
    }

    pub async fn download_file_with_progress(
        &self,
        endpoint: &str,
        id: &str,
        mut progress: impl FnMut(u64, Option<u64>) + Send + 'static,
    ) -> Result<ReadingDownload, ResponsError> {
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
                return finish_download(encrypted_filename(&response.headers)?, response.data);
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
                return finish_download(
                    download_metadata.and_then(|(_, filename)| filename),
                    bytes,
                );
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

fn finish_download(
    filename: Option<String>,
    bytes: Vec<u8>,
) -> Result<ReadingDownload, ResponsError> {
    match filename {
        Some(filename) => Ok(ReadingDownload::Encrypted { filename, bytes }),
        None => String::from_utf8(bytes)
            .map(ReadingDownload::Org)
            .map_err(|_| NetworkReason::InvalidResponse.into()),
    }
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
