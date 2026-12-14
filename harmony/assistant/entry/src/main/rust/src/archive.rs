mod cache;

use crate::actor::Actor;
use crate::network::{BindingState, Network, ResponsError};
pub use cache::ArchiveSnapshot;
use cache::{Catalog, PreviewKey, PreviewRequest, PreviewTransfer};
use chrono::{Local, TimeZone};
use http::Method;
use loki_service_proxy::error::{CancelledReason, NetworkReason, NotConfiguredReason};
use loki_service_proxy::{
    archive::{ArchiveClient, ArchiveItem},
    network::{HeaderField, QueryParameter, ServiceRequest},
    service_proxy::ServiceProxy,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::{FromRawFd, RawFd},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, watch},
};

const CHUNK_SIZE: u64 = 4 * 1024 * 1024;
static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub struct Archive {
    directory: PathBuf,
    network: Arc<Network>,
    wake: Arc<Notify>,
    active: watch::Sender<Option<PathBuf>>,
    client: ArchiveClient,
    catalog: Arc<Actor<Catalog>>,
    snapshots: watch::Receiver<ArchiveSnapshot>,
    refresh_requests: watch::Sender<u64>,
    preview_wake: Arc<Notify>,
    executor: Handle,
}

pub struct ArchiveWatch(tokio::task::JoinHandle<()>);

impl ArchiveWatch {
    pub fn cancel(&self) {
        self.0.abort();
    }
}

impl Drop for ArchiveWatch {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArchiveLocalItem {
    id: String,
    name: String,
    phase: UploadPhase,
    progress: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UploadPhase {
    Queued,
    Uploading,
    Conflict,
}

#[derive(Deserialize, Serialize)]
struct Entry {
    name: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Receipt {
    received: u64,
    complete: bool,
}

enum UploadOutcome {
    Complete,
    Conflict,
    OtherComputer,
}

impl Archive {
    pub fn start(
        directory: PathBuf,
        network: Arc<Network>,
        proxy: Arc<ServiceProxy>,
        executor: &Handle,
    ) -> io::Result<Self> {
        let (snapshots_out, snapshots) = watch::channel(ArchiveSnapshot::default());
        let (refresh_requests, refreshes) = watch::channel(network.generation());
        let catalog = Actor::start(
            "loki-archive-catalog",
            Catalog::new(directory.join("archive-cache"), snapshots_out),
        )?;
        let archive = Self {
            directory: directory.join("archive-pending"),
            network,
            wake: Arc::new(Notify::new()),
            active: watch::Sender::new(None),
            client: ArchiveClient::new(proxy.clone()),
            catalog: Arc::new(catalog),
            snapshots,
            refresh_requests,
            preview_wake: Arc::new(Notify::new()),
            executor: executor.clone(),
        };
        let worker = archive.clone();
        executor.spawn(async move { worker.run(proxy).await });
        let worker = archive.clone();
        executor.spawn(async move { worker.sync_on_request(refreshes).await });
        let worker = archive.clone();
        executor.spawn(async move { worker.prefetch().await });
        archive.publish_local();
        Ok(archive)
    }

    pub fn resume(&self) {
        self.publish_local();
        self.wake.notify_one();
    }

    pub fn refresh(&self) {
        self.request_refresh(self.network.generation());
    }

    fn request_refresh(&self, generation: u64) {
        self.refresh_requests.send_if_modified(|requested| {
            if generation < *requested {
                return false;
            }
            *requested = generation;
            true
        });
    }

    pub fn watch(
        &self,
        mut changed: impl FnMut(ArchiveSnapshot) -> bool + Send + 'static,
    ) -> ArchiveWatch {
        self.publish_local();
        let mut snapshots = self.snapshots.clone();
        ArchiveWatch(self.executor.spawn(async move {
            loop {
                let snapshot = snapshots.borrow_and_update().clone();
                if !changed(snapshot) || snapshots.changed().await.is_err() {
                    break;
                }
            }
        }))
    }

    pub fn enqueue_text(&self, name: String, text: String, received_at: i64) -> io::Result<()> {
        self.enqueue(name, text.as_bytes(), received_at)
    }

    pub fn enqueue_file(&self, name: String, fd: RawFd, received_at: i64) -> io::Result<()> {
        // 分享 URI 的文件描述符由 Ability 持有，复制完成后再归还。
        let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if duplicate < 0 {
            return Err(io::Error::last_os_error());
        }
        let source = unsafe { File::from_raw_fd(duplicate) };
        if !source.metadata()?.is_file() {
            return Err(io::Error::other("分享的内容须为常规文件"));
        }
        self.enqueue(name, source, received_at)
    }

    fn enqueue(&self, name: String, mut source: impl Read, received_at: i64) -> io::Result<()> {
        let received_at = Local
            .timestamp_opt(received_at, 0)
            .single()
            .ok_or_else(|| io::Error::other("分享时间无效"))?;
        let name = format!(
            "{}_{}",
            received_at.format("%Y%m%d-%H%M%S"),
            archive_name(name)
        );
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&self.directory)?;
        let (staging, destination) = loop {
            let id = temporary_name();
            let destination = self.directory.join(&id);
            let staging = self.directory.join(format!(".{id}"));
            if destination.exists() {
                continue;
            }
            match fs::DirBuilder::new().mode(0o700).create(&staging) {
                Ok(()) => break (staging, destination),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let stored = (|| {
            let mut data = create_file(staging.join("data"))?;
            io::copy(&mut source, &mut data)?;
            data.sync_all()?;
            let mut digest = Sha256::new();
            let mut saved = File::open(staging.join("data"))?;
            let mut buffer = [0; 64 * 1024];
            loop {
                let length = saved.read(&mut buffer)?;
                if length == 0 {
                    break;
                }
                digest.update(&buffer[..length]);
            }
            let entry = Entry {
                name,
                sha256: digest
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            };
            let mut metadata = create_file(staging.join("entry.json"))?;
            serde_json::to_writer(&mut metadata, &entry)?;
            metadata.sync_all()?;
            if let Some(service) = self.network.service() {
                create_target(&staging, &service.endpoint_id)?;
            }
            File::open(&staging)?.sync_all()?;
            fs::rename(&staging, destination)?;
            Ok(())
        })();
        if stored.is_err() {
            let _ = fs::remove_dir_all(&staging);
        } else {
            self.resume();
        }
        stored
    }

    pub fn pending(&self) -> io::Result<u32> {
        Ok(self.entries("item-")?.len().try_into().unwrap_or(u32::MAX))
    }

    fn local_items(&self) -> io::Result<Vec<ArchiveLocalItem>> {
        let active = self.active.borrow().clone();
        let mut items = Vec::new();
        for (prefix, conflict) in [("item-", false), ("conflict-", true)] {
            for path in self.entries(prefix)? {
                match read_local_item(&path, active.as_deref(), conflict) {
                    Ok(item) => items.push(item),
                    // 另一个进程可能刚完成上传或将文件移入冲突队列。
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
        items.sort_by(|left, right| right.name.cmp(&left.name).then(left.id.cmp(&right.id)));
        items.dedup_by(|left, right| left.id == right.id);
        Ok(items)
    }

    pub async fn preview(
        &self,
        endpoint: &str,
        name: &str,
        mut progress: impl FnMut(u64, Option<u64>) + Send,
    ) -> Result<Vec<u8>, ResponsError> {
        let selected = self
            .network
            .service()
            .filter(|service| {
                service.endpoint_id == endpoint
                    && matches!(service.binding, BindingState::Bound { .. })
            })
            .ok_or(NotConfiguredReason::ServiceNotSet)?;
        let lookup_endpoint = endpoint.to_owned();
        let lookup_name = name.to_owned();
        let generation = selected.generation;
        let archive = self.clone();
        let request = self
            .catalog
            .request_async(move |catalog| {
                match catalog.preview(generation, lookup_endpoint, lookup_name) {
                    PreviewRequest::Cached(bytes) => Ok(bytes),
                    PreviewRequest::Transfer { receiver, download } => {
                        if let Some((key, item, sender)) = download {
                            let executor = archive.executor.clone();
                            executor.spawn(async move {
                                archive.download_preview(key, item, sender).await;
                            });
                        }
                        Err(receiver)
                    }
                }
            })
            .await
            .ok_or(CancelledReason::NetworkClosed)?;
        let mut receiver = match request {
            Ok(bytes) => {
                if generation != self.network.generation() {
                    return Err(CancelledReason::ServiceChanged.into());
                }
                progress(bytes.len() as u64, Some(bytes.len() as u64));
                return Ok(bytes);
            }
            Err(receiver) => receiver,
        };
        loop {
            if generation != self.network.generation() {
                return Err(CancelledReason::ServiceChanged.into());
            }
            let state = receiver.borrow_and_update().clone();
            match state {
                PreviewTransfer::Reading(received, total) => progress(received, total),
                PreviewTransfer::Finished(result) => {
                    if let Ok(bytes) = &result {
                        progress(bytes.len() as u64, Some(bytes.len() as u64));
                    }
                    return result;
                }
            }
            receiver
                .changed()
                .await
                .map_err(|_| CancelledReason::NetworkClosed)?;
        }
    }

    async fn download_preview(
        &self,
        key: PreviewKey,
        item: Option<ArchiveItem>,
        sender: watch::Sender<PreviewTransfer>,
    ) {
        let (generation, endpoint, name, _) = &key;
        let result = if *generation == self.network.generation() {
            let progress = sender.clone();
            self.client
                .preview(endpoint, name, move |received, total| {
                    progress.send_replace(PreviewTransfer::Reading(received, total));
                })
                .await
        } else {
            Err(CancelledReason::ServiceChanged.into())
        };
        let network = self.network.clone();
        self.catalog.post(move |catalog| {
            if let (Some(item), Ok(bytes)) = (item, &result)
                && key.0 == network.generation()
            {
                catalog.save_preview(&key.1, &item, bytes);
            }
            sender.send_replace(PreviewTransfer::Finished(result));
            catalog.finish_preview(&key);
        });
    }

    async fn prefetch(self) {
        loop {
            self.preview_wake.notified().await;
            let Some((endpoint, names)) = self
                .catalog
                .request_async(|catalog| catalog.missing_previews())
                .await
                .flatten()
            else {
                continue;
            };
            let generation = self.network.generation();
            for name in names {
                if generation != self.network.generation() {
                    break;
                }
                let _ = self.preview(&endpoint, &name, |_, _| {}).await;
            }
        }
    }

    pub async fn delete(&self, endpoint: &str, name: &str) -> Result<(), ResponsError> {
        self.client.delete(endpoint, name).await?;
        let endpoint = endpoint.to_owned();
        let name = name.to_owned();
        self.catalog
            .request_async(move |catalog| catalog.remove(&endpoint, &name))
            .await;
        Ok(())
    }

    async fn sync_on_request(self, mut refreshes: watch::Receiver<u64>) {
        while refreshes.changed().await.is_ok() {
            let generation = *refreshes.borrow_and_update();
            self.sync_catalog(generation).await;
        }
    }

    async fn sync_catalog(&self, generation: u64) {
        let network = self.network.clone();
        let Some((endpoint, revision)) = self
            .catalog
            .request_async(move |catalog| {
                let service = network
                    .service()
                    .filter(|service| matches!(service.binding, BindingState::Bound { .. }));
                catalog.select(service.as_ref().map(|service| service.endpoint_id.clone()));
                service
                    .filter(|service| service.generation == generation)
                    .map(|service| {
                        let revision = catalog.begin(&service.endpoint_id);
                        (service.endpoint_id, revision)
                    })
            })
            .await
            .flatten()
        else {
            return;
        };
        let result = self.fetch_catalog(&endpoint).await;
        let preview_wake = self.preview_wake.clone();
        let network = self.network.clone();
        self.catalog.post(move |catalog| {
            if generation != network.generation() {
                catalog.failed(&endpoint, revision, None);
                return;
            }
            match result {
                Ok(items) => {
                    catalog.replace(&endpoint, revision, items);
                    preview_wake.notify_one();
                }
                Err(ResponsError::Cancelled(_)) => catalog.failed(&endpoint, revision, None),
                Err(error) => catalog.failed(&endpoint, revision, Some(error.to_string())),
            }
        });
    }

    fn publish_local(&self) {
        let archive = self.clone();
        self.catalog.post(move |catalog| {
            let endpoint = archive.network.service().and_then(|service| {
                matches!(service.binding, BindingState::Bound { .. }).then_some(service.endpoint_id)
            });
            catalog.select(endpoint);
            if let Ok(items) = archive.local_items() {
                catalog.set_local(items);
            }
        });
    }

    async fn fetch_catalog(&self, endpoint: &str) -> Result<Vec<ArchiveItem>, ResponsError> {
        let mut items = Vec::new();
        let mut before: Option<String> = None;
        loop {
            let mut page = self.client.list(endpoint, before.clone()).await?;
            items.append(&mut page.items);
            if !page.has_more {
                return Ok(items);
            }
            let last = items.last().ok_or(NetworkReason::InvalidResponse)?;
            if before
                .as_ref()
                .is_some_and(|previous| &last.name >= previous)
            {
                return Err(NetworkReason::InvalidResponse.into());
            }
            before = Some(last.name.clone());
        }
    }

    fn entries(&self, prefix: &str) -> io::Result<Vec<PathBuf>> {
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut result = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(prefix.as_bytes())
            {
                result.push(entry.path());
            }
        }
        result.sort_unstable();
        Ok(result)
    }

    async fn run(self, proxy: Arc<ServiceProxy>) {
        loop {
            let entries = self.entries("item-").unwrap_or_default();
            if entries.is_empty() {
                self.wake.notified().await;
                continue;
            }
            let generation = self.network.generation();
            if let Some(service) = self.network.service()
                && matches!(service.binding, BindingState::Bound { .. })
                && generation == self.network.generation()
            {
                let endpoint = service.endpoint_id;
                for path in entries {
                    if generation != self.network.generation() {
                        break;
                    }
                    let outcome = self.upload(&proxy, generation, &endpoint, &path).await;
                    self.active.send_replace(None);
                    match outcome {
                        Ok(UploadOutcome::Complete) => {
                            // 原子地从待上传队列移除，再清理内容。
                            let sent = path.with_file_name(format!(".sent-{}", temporary_name()));
                            if fs::rename(&path, &sent).is_ok() {
                                self.request_refresh(generation);
                                let _ = fs::remove_dir_all(sent);
                            }
                        }
                        Ok(UploadOutcome::Conflict) => {
                            if let Some(id) = path.file_name().and_then(|value| value.to_str()) {
                                let _ = fs::rename(
                                    &path,
                                    path.with_file_name(format!("conflict-{id}")),
                                );
                            }
                        }
                        Ok(UploadOutcome::OtherComputer) | Err(()) => {}
                    }
                    self.publish_local();
                }
            }
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(20)) => {}
            }
        }
    }

    async fn upload(
        &self,
        proxy: &ServiceProxy,
        generation: u64,
        endpoint: &str,
        path: &Path,
    ) -> Result<UploadOutcome, ()> {
        let entry: Entry =
            serde_json::from_reader(File::open(path.join("entry.json")).map_err(|_| ())?)
                .map_err(|_| ())?;
        let mut data = File::open(path.join("data")).map_err(|_| ())?;
        let size = data.metadata().map_err(|_| ())?.len();
        if !claim_target(path, endpoint).map_err(|_| ())? {
            return Ok(UploadOutcome::OtherComputer);
        }
        // 待上传的条目在后台等待连接，联网恢复后由服务代理唤醒。
        proxy
            .wait_for_connection(generation)
            .await
            .map_err(|_| ())?;
        self.active.send_replace(Some(path.to_owned()));
        self.publish_local();
        let resource = format!("/archive/items/{}", encode_name(&entry.name));
        let mut offset = 0;
        loop {
            let length = (size - offset).min(CHUNK_SIZE);
            let mut chunk = vec![0; length as usize];
            data.seek(SeekFrom::Start(offset)).map_err(|_| ())?;
            data.read_exact(&mut chunk).map_err(|_| ())?;
            let response = match proxy
                .request::<Receipt>(
                    generation,
                    ServiceRequest {
                        method: Method::PUT,
                        path: format!("{resource}/chunks/{offset}"),
                        query: vec![
                            QueryParameter {
                                name: "size".into(),
                                value: size.to_string(),
                            },
                            QueryParameter {
                                name: "sha256".into(),
                                value: entry.sha256.clone(),
                            },
                        ],
                        headers: vec![HeaderField {
                            name: "content-type".into(),
                            value: "application/octet-stream".into(),
                        }],
                        body: Some(chunk),
                    },
                )
                .await
            {
                Ok(response) => response,
                Err(ResponsError::Services(error))
                    if error.status == 409 && error.code == "archive-name-conflict" =>
                {
                    return Ok(UploadOutcome::Conflict);
                }
                Err(_) => return Err(()),
            };
            let receipt = response.data;
            if !response.status.is_success()
                || receipt.received < offset + length
                || receipt.received > size
            {
                return Err(());
            }
            if receipt.complete {
                return if receipt.received == size {
                    Ok(UploadOutcome::Complete)
                } else {
                    Err(())
                };
            }
            if receipt.received <= offset || receipt.received == size {
                return Err(());
            }
            let _ = record_progress(path, receipt.received);
            self.publish_local();
            offset = receipt.received;
        }
    }
}

fn read_local_item(
    path: &Path,
    active: Option<&Path>,
    conflict: bool,
) -> io::Result<ArchiveLocalItem> {
    let entry: Entry = serde_json::from_reader(File::open(path.join("entry.json"))?)?;
    let size = fs::metadata(path.join("data"))?.len();
    let received = fs::read_to_string(path.join("progress"))
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let progress = u128::from(received)
        .saturating_mul(100)
        .checked_div(u128::from(size))
        .unwrap_or(0)
        .min(99) as u8;
    let name = path
        .file_name()
        .and_then(|id| id.to_str())
        .ok_or_else(|| io::Error::other("本地归档标识无效"))?;
    let id = name.strip_prefix("conflict-").unwrap_or(name).to_owned();
    let phase = if conflict {
        UploadPhase::Conflict
    } else if active == Some(path) {
        UploadPhase::Uploading
    } else {
        UploadPhase::Queued
    };
    Ok(ArchiveLocalItem {
        id,
        name: entry.name,
        phase,
        progress,
    })
}

fn record_progress(path: &Path, received: u64) -> io::Result<()> {
    let staging = path.join(format!(".progress-{}", temporary_name()));
    let stored = (|| {
        let mut progress = create_file(staging.clone())?;
        write!(progress, "{received}")?;
        fs::rename(&staging, path.join("progress"))
    })();
    if stored.is_err() {
        let _ = fs::remove_file(staging);
    }
    stored
}

fn temporary_name() -> String {
    format!(
        "item-{}-{}",
        std::process::id(),
        NEXT_FILE.fetch_add(1, Ordering::Relaxed)
    )
}

fn create_file(path: PathBuf) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn create_target(directory: &Path, endpoint: &str) -> io::Result<()> {
    let mut target = create_file(directory.join("target"))?;
    target.write_all(endpoint.as_bytes())?;
    target.sync_all()
}

fn claim_target(directory: &Path, endpoint: &str) -> io::Result<bool> {
    let target = directory.join("target");
    match fs::read_to_string(&target) {
        Ok(saved) => return Ok(saved == endpoint),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    // 后台扩展和前台进程可同时启动，只有先提交的目标生效。
    let temporary = directory.join(format!(".target-{}", temporary_name()));
    let assigned = (|| {
        let mut file = create_file(temporary.clone())?;
        file.write_all(endpoint.as_bytes())?;
        file.sync_all()?;
        match fs::hard_link(&temporary, &target) {
            Ok(()) => File::open(directory)?.sync_all(),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
    })();
    let _ = fs::remove_file(temporary);
    assigned?;
    Ok(fs::read_to_string(target)? == endpoint)
}

fn archive_name(name: String) -> String {
    let mut safe: String = name
        .chars()
        .map(|character| {
            if character.is_control() || matches!(character, '/' | '\\') {
                '_'
            } else {
                character
            }
        })
        .collect();
    if matches!(safe.as_str(), "" | "." | "..") {
        return "分享文件".into();
    }
    const MAX_ORIGINAL_BYTES: usize = 255 - 16;
    if safe.len() > MAX_ORIGINAL_BYTES {
        let extension = safe
            .rsplit_once('.')
            .map_or(String::new(), |(_, extension)| {
                if extension.len() <= 24 {
                    format!(".{extension}")
                } else {
                    String::new()
                }
            });
        let end = safe.floor_char_boundary(MAX_ORIGINAL_BYTES - extension.len());
        safe.truncate(end);
        safe.push_str(&extension);
    }
    safe
}

fn encode_name(name: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}
