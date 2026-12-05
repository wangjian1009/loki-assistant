use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::{
    sync::{oneshot, watch},
    time::{Instant as TokioInstant, sleep_until},
};
use uuid::Uuid;

use crate::{
    error::{
        CancelledReason, InvalidRequestReason, NetworkReason, NotConfiguredReason, ResponsError,
    },
    network::{HeaderField, ServiceRequest},
    service_proxy::ServiceProxy,
};

const MAX_BLOCK: usize = 512 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(350);
const RETRY_LIMIT: Duration = Duration::from_secs(90);
const DOWNLOAD_BYTES_PER_SECOND: u64 = 2 * 1024 * 1024;
const PLAYBACK_DOWNLOAD_BYTES_PER_SECOND: u64 = 256 * 1024;

#[derive(Clone)]
pub struct Download {
    proxy: Arc<ServiceProxy>,
}

#[derive(Serialize)]
pub struct DownloadProgress {
    pub received_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
}

#[derive(Serialize)]
pub struct DownloadedFile {
    pub path: PathBuf,
    pub bytes_written: u64,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileError {
    DestinationExists,
    OpenFailed,
    WriteFailed,
    PublishFailed,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum DownloadError {
    Request(ResponsError),
    File(FileFailure),
}

#[derive(Debug, Serialize)]
pub struct FileFailure {
    kind: &'static str,
    reason: FileError,
}

impl From<ResponsError> for DownloadError {
    fn from(error: ResponsError) -> Self {
        Self::Request(error)
    }
}

impl From<FileError> for DownloadError {
    fn from(reason: FileError) -> Self {
        Self::File(FileFailure {
            kind: "file",
            reason,
        })
    }
}

pub struct DownloadHandle {
    cancel: Option<oneshot::Sender<()>>,
}

impl DownloadHandle {
    pub fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

#[derive(Deserialize)]
struct Metadata {
    download_id: Uuid,
    block_size: usize,
    total_bytes: Option<u64>,
}

/// GET blocks/{index} 的三种结局：数据块、终态；
/// 未就绪（202）与瞬时网络故障在 fetch_block 内部轮询消化，不外露。
enum BlockReply {
    Data(Vec<u8>),
    Completed { total_bytes: u64 },
}

/// 解析终态 416 响应的 `Content-Range: bytes */{total}` 头，取得文件总字节数。
fn content_range_total(headers: &[HeaderField]) -> Option<u64> {
    let value = headers
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case("content-range"))?
        .value
        .trim();
    let total = value.strip_prefix("bytes */")?;
    total.trim().parse().ok()
}

fn invalid_response() -> DownloadError {
    ResponsError::from(NetworkReason::InvalidResponse).into()
}

fn is_retryable(error: &ResponsError) -> bool {
    matches!(error, ResponsError::Network(error) if matches!(error.reason,
        NetworkReason::ConnectFailed | NetworkReason::ConnectTimeout | NetworkReason::SendFailed
        | NetworkReason::ReceiveFailed | NetworkReason::RequestTimeout))
}

async fn wait_for_download_slot(
    active_playbacks: &mut watch::Receiver<usize>,
    previous_block: TokioInstant,
    previous_bytes: usize,
) {
    loop {
        let limit = if *active_playbacks.borrow_and_update() > 0 {
            PLAYBACK_DOWNLOAD_BYTES_PER_SECOND
        } else {
            DOWNLOAD_BYTES_PER_SECOND
        };
        let interval = Duration::from_secs_f64(previous_bytes as f64 / limit as f64);
        tokio::select! {
            biased;
            Ok(()) = active_playbacks.changed() => {},
            _ = sleep_until(previous_block + interval) => return,
        }
    }
}

impl Download {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    pub fn download_to_file(
        &self,
        download_id: String,
        destination: PathBuf,
        on_progress: impl FnMut(DownloadProgress) + Send + 'static,
        on_success: impl FnOnce(DownloadedFile) + Send + 'static,
        on_error: impl FnOnce(DownloadError) + Send + 'static,
    ) -> DownloadHandle {
        self.download_with_result(
            download_id,
            destination,
            on_progress,
            move |result| match result {
                Ok(file) => on_success(file),
                Err(error) => on_error(error),
            },
        )
    }

    pub(crate) fn download_with_result(
        &self,
        download_id: String,
        destination: PathBuf,
        on_progress: impl FnMut(DownloadProgress) + Send + 'static,
        finished: impl FnOnce(Result<DownloadedFile, DownloadError>) + Send + 'static,
    ) -> DownloadHandle {
        let (cancel, mut cancelled) = oneshot::channel();
        let download = self.clone();
        let endpoint = self.proxy.snapshot().endpoint_id;
        let generation = endpoint
            .as_deref()
            .ok_or(ResponsError::from(NotConfiguredReason::ServiceNotSet))
            .and_then(|endpoint| self.proxy.bound_generation(endpoint));
        self.proxy.spawn(async move {
            let file = download.write_file(download_id, destination, endpoint, generation, on_progress);
            let result = tokio::select! {
                biased;
                Ok(()) = &mut cancelled => Err(ResponsError::from(CancelledReason::UserRequested).into()),
                result = file => result,
            };
            finished(result);
        });
        DownloadHandle {
            cancel: Some(cancel),
        }
    }

    async fn write_file(
        &self,
        download_id: String,
        destination: PathBuf,
        endpoint: Option<String>,
        generation: Result<u64, ResponsError>,
        mut progress: impl FnMut(DownloadProgress),
    ) -> Result<DownloadedFile, DownloadError> {
        let generation = generation?;
        let endpoint = endpoint.ok_or(ResponsError::from(NotConfiguredReason::ServiceNotSet))?;
        let id = Uuid::parse_str(&download_id)
            .map_err(|_| ResponsError::from(InvalidRequestReason::InvalidPath))?;
        let directory = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if destination.file_name().is_none() || !destination.is_absolute() {
            return Err(FileError::OpenFailed.into());
        }
        match destination.symlink_metadata() {
            Ok(_) => return Err(FileError::DestinationExists.into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(FileError::OpenFailed.into()),
        }

        let path = format!("/downloads/{id}");
        let metadata = self
            .proxy
            .request::<Metadata>(generation, ServiceRequest::get(&path))
            .await?
            .data;
        if metadata.download_id != id || !(1..=MAX_BLOCK).contains(&metadata.block_size) {
            return Err(invalid_response());
        }
        let mut file = NamedTempFile::new_in(directory).map_err(|_| FileError::OpenFailed)?;
        let mut received = 0_u64;
        let mut index = 0_u64;
        let mut last_size = metadata.block_size;
        let mut active_playbacks = self.proxy.playback_updates();
        let mut previous_block = TokioInstant::now();
        loop {
            wait_for_download_slot(&mut active_playbacks, previous_block, last_size).await;
            // 读写拆分：先累计确认上一块已完整写入（幂等），释放服务端缓冲，再取下一块。
            if index > 0 {
                self.ack_through(generation, &path, index - 1).await?;
            }
            match self.fetch_block(generation, &path, index).await? {
                BlockReply::Data(data) => {
                    let byte_count = data.len();
                    if last_size < metadata.block_size
                        || !(1..=metadata.block_size).contains(&byte_count)
                    {
                        return Err(invalid_response());
                    }
                    file.write_all(&data).map_err(|_| FileError::WriteFailed)?;
                    received = received
                        .checked_add(byte_count as u64)
                        .ok_or_else(invalid_response)?;
                    if metadata.total_bytes.is_some_and(|total| received > total) {
                        return Err(invalid_response());
                    }
                    last_size = byte_count;
                    previous_block = TokioInstant::now();
                    index = index.checked_add(1).ok_or_else(invalid_response)?;
                    progress(DownloadProgress {
                        received_bytes: received,
                        total_bytes: metadata.total_bytes,
                    });
                }
                BlockReply::Completed { total_bytes } => {
                    if total_bytes != received
                        || metadata
                            .total_bytes
                            .is_some_and(|total| total != total_bytes)
                    {
                        return Err(invalid_response());
                    }
                    if self.proxy.bound_generation(&endpoint)? != generation {
                        return Err(ResponsError::from(CancelledReason::ServiceChanged).into());
                    }
                    file.as_file()
                        .sync_all()
                        .map_err(|_| FileError::WriteFailed)?;
                    file.persist_noclobber(&destination).map_err(|error| {
                        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                            FileError::DestinationExists
                        } else {
                            FileError::PublishFailed
                        }
                    })?;
                    progress(DownloadProgress {
                        received_bytes: received,
                        total_bytes: Some(total_bytes),
                    });
                    return Ok(DownloadedFile {
                        path: destination,
                        bytes_written: received,
                    });
                }
            }
        }
    }

    /// 取单个数据块：200 为原始块字节，202 未就绪轮询重试，
    /// 416 表示 index 已越过文件末尾，从 Content-Range 头取得总字节数作为终态。
    async fn fetch_block(
        &self,
        generation: u64,
        path: &str,
        index: u64,
    ) -> Result<BlockReply, DownloadError> {
        let mut last_activity = Instant::now();
        loop {
            let request = ServiceRequest::get(format!("{path}/blocks/{index}"));
            match self.proxy.request_raw(generation, request).await {
                Ok(response) => match response.status {
                    StatusCode::OK => {
                        if response.data.is_empty() || response.data.len() > MAX_BLOCK {
                            return Err(invalid_response());
                        }
                        return Ok(BlockReply::Data(response.data));
                    }
                    StatusCode::ACCEPTED => last_activity = Instant::now(),
                    StatusCode::RANGE_NOT_SATISFIABLE => {
                        let total_bytes =
                            content_range_total(&response.headers).ok_or_else(invalid_response)?;
                        return Ok(BlockReply::Completed { total_bytes });
                    }
                    _ => return Err(invalid_response()),
                },
                Err(error) if is_retryable(&error) && last_activity.elapsed() < RETRY_LIMIT => {}
                Err(error) => return Err(error.into()),
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// 累计确认已完整接收 ≤index 的块；幂等，服务端据此释放缓冲并唤醒生产者。
    async fn ack_through(
        &self,
        generation: u64,
        path: &str,
        index: u64,
    ) -> Result<(), DownloadError> {
        let last_activity = Instant::now();
        loop {
            let request = ServiceRequest::<Value> {
                method: Method::PUT,
                path: format!("{path}/ack-through/{index}"),
                query: vec![],
                headers: vec![],
                body: None,
            };
            match self.proxy.request_raw(generation, request).await {
                Ok(response) if response.status == StatusCode::NO_CONTENT => return Ok(()),
                Ok(_) => return Err(invalid_response()),
                Err(error) if is_retryable(&error) && last_activity.elapsed() < RETRY_LIMIT => {}
                Err(error) => return Err(error.into()),
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_active_playback_reduces_the_rate_until_it_closes() {
        let (playbacks, mut active_playbacks) = watch::channel(0);
        let previous_block = TokioInstant::now();
        let slot = wait_for_download_slot(&mut active_playbacks, previous_block, MAX_BLOCK);
        tokio::pin!(slot);

        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut slot)
                .await
                .is_err()
        );
        playbacks.send_replace(1);
        assert!(
            tokio::time::timeout(Duration::from_millis(350), &mut slot)
                .await
                .is_err()
        );
        playbacks.send_replace(0);
        tokio::time::timeout(Duration::from_millis(500), &mut slot)
            .await
            .unwrap();
    }

    #[test]
    fn parses_total_bytes_from_unsatisfiable_range_header() {
        let headers = |name: &str, value: &str| {
            vec![HeaderField {
                name: name.into(),
                value: value.into(),
            }]
        };
        assert_eq!(
            content_range_total(&headers("Content-Range", "bytes */1048576")),
            Some(1048576)
        );
        assert_eq!(
            content_range_total(&headers("content-range", "bytes */0")),
            Some(0)
        );
        // 区间形式（206 用）与缺失、畸形头都不作为终态
        assert_eq!(
            content_range_total(&headers("Content-Range", "bytes 0-9/100")),
            None
        );
        assert_eq!(
            content_range_total(&headers("Content-Range", "bytes */abc")),
            None
        );
        assert_eq!(content_range_total(&[]), None);
    }
}
