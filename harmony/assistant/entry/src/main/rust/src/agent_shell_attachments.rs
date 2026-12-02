use std::{
    collections::HashMap,
    fmt::Write as _,
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use base64::{Engine as _, engine::general_purpose};
use napi_derive_ohos::napi;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::{
    actor::Actor,
    agent_shell::{AgentShell, AgentShellUpload, AgentShellUploadRequest},
    error::Outcome,
    service_proxy::StatusSubscription,
};

const MAX_ATTACHMENT_BYTES: usize = 2 * 1024 * 1024;
const CACHE_DIRECTORY: &str = "agent-shell-v2";
const BLOB_DIRECTORY: &str = "attachment-blobs";

#[derive(Serialize, Deserialize)]
struct AttachmentMapping {
    source: String,
    file: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

#[napi(object)]
pub struct DraftUploadFile {
    pub name: String,
    pub path: String,
}

#[napi(object)]
pub struct CachedAttachment {
    pub path: String,
    pub name: String,
    pub mime: String,
}

pub(crate) struct AttachmentCache {
    state: Actor<CacheState>,
}

#[derive(Default)]
struct CacheState {
    sessions: HashMap<PathBuf, watch::Sender<()>>,
    observer: Option<StatusSubscription>,
}

enum CacheLookup {
    Cached(CachedAttachment),
    Pending(watch::Receiver<()>),
}

fn key(text: &str) -> String {
    general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()))
}

fn remove_directory(path: &Path) {
    if let Err(error) = fs::remove_dir_all(path)
        && error.kind() != ErrorKind::NotFound
    {
        eprintln!("无法清理已关闭会话的附件缓存：{error}");
    }
}

fn image_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

fn mime_from_legacy_extension(extension: &str) -> Option<&'static str> {
    match extension {
        "png" => Some("image/png"),
        "jpg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn valid_extension(extension: &str) -> bool {
    !extension.is_empty()
        && extension.len() <= 32
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn attachment_extension(name: &str, mime: &str) -> String {
    image_extension(mime)
        .or_else(|| {
            name.rsplit_once('.')
                .map(|(_, extension)| extension)
                .filter(|ext| valid_extension(ext))
        })
        .unwrap_or("bin")
        .to_owned()
}

fn digest(data: &[u8]) -> String {
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(data) {
        let _ = write!(digest, "{byte:02x}");
    }
    digest
}

fn upload_digest(source: &str) -> Option<&str> {
    let rest = source
        .strip_prefix("file:./.loki-attachments/")
        .or_else(|| source.strip_prefix("./.loki-attachments/"))?;
    let (scope, rest) = rest.split_once('/')?;
    let (sha256, _) = rest.split_once('/')?;
    (scope.len() == 64
        && sha256.len() == 64
        && [scope, sha256].iter().all(|value| {
            value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }))
    .then_some(sha256)
}

fn draft_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|_| "无法读取草稿附件")?;
    if !file.metadata().map_err(|_| "无法读取草稿附件")?.is_file() {
        return Err("草稿附件须为常规文件".into());
    }
    let mut data = Vec::new();
    file.take((MAX_ATTACHMENT_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| "无法读取草稿附件")?;
    if data.len() > MAX_ATTACHMENT_BYTES {
        return Err("附件超过 2 MiB，请压缩后重新添加".into());
    }
    Ok(data)
}

fn upload_mime(data: &[u8]) -> &'static str {
    if data.len() >= 12 {
        if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            return "image/png";
        }
        if data.starts_with(b"\xff\xd8\xff") {
            return "image/jpeg";
        }
        if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
            return "image/gif";
        }
        if data.starts_with(b"RIFF") && &data[8..12] == b"WEBP" {
            return "image/webp";
        }
    }
    "application/octet-stream"
}

fn cached_attachment(
    directory: &Path,
    blobs: &Path,
    mapping_path: &Path,
    key: &str,
    source: &str,
) -> Option<CachedAttachment> {
    let mut mapping: AttachmentMapping =
        serde_json::from_slice(&fs::read(mapping_path).ok()?).ok()?;
    let (stem, extension) = mapping.file.split_once('.')?;
    if mapping.source != source || !valid_extension(extension) {
        return None;
    }
    let path = if let Some(sha256) = &mapping.sha256 {
        if stem != sha256 || upload_digest(source) != Some(sha256.as_str()) {
            return None;
        }
        blobs.join(&mapping.file)
    } else if mapping.mime.is_empty() {
        if stem != key {
            return None;
        }
        mapping.mime = mime_from_legacy_extension(extension)?.into();
        mapping.name = format!("图片.{extension}");
        directory.join(&mapping.file)
    } else if stem.strip_suffix("-file") != Some(key) {
        return None;
    } else {
        directory.join(&mapping.file)
    };
    path.is_file().then(|| CachedAttachment {
        path: path.to_string_lossy().into_owned(),
        name: mapping.name,
        mime: mapping.mime,
    })
}

impl AttachmentCache {
    pub(crate) fn new() -> Result<Self, String> {
        Actor::start("loki-agent-attachments", CacheState::default())
            .map(|state| Self { state })
            .map_err(|_| "无法启动附件缓存任务".into())
    }

    fn observe_sessions(
        state: &mut CacheState,
        owner: Weak<Self>,
        shell: &AgentShell,
        cache: PathBuf,
    ) {
        if state.observer.is_none() {
            state.observer = Some(shell.watch_attachment_sessions(move |update| {
                let Some(owner) = owner.upgrade() else {
                    return false;
                };
                if let Some((endpoint, ids)) = update {
                    let cache = cache.clone();
                    return owner
                        .state
                        .post(move |state| Self::reconcile(state, &cache, &endpoint, &ids));
                }
                true
            }));
        }
    }

    fn reconcile(state: &mut CacheState, cache: &Path, endpoint: &str, ids: &[String]) {
        let endpoint = key(endpoint);
        let device = cache.join(CACHE_DIRECTORY).join(&endpoint);
        let active = ids.iter().map(|id| key(id)).collect::<Vec<_>>();
        state.sessions.retain(|path, _| {
            path.parent() != Some(device.as_path())
                || path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|id| active.iter().any(|key| key == id))
        });
        for directory in [device, cache.join(BLOB_DIRECTORY).join(endpoint)] {
            if let Ok(entries) = fs::read_dir(directory) {
                for entry in entries.flatten() {
                    if !active.iter().any(|id| entry.file_name() == id.as_str()) {
                        remove_directory(&entry.path());
                    }
                }
            }
        }
    }

    pub(crate) fn close(&self, cache: &Path, endpoint: &str, session: &str) {
        let path = cache
            .join(CACHE_DIRECTORY)
            .join(key(endpoint))
            .join(key(session));
        let blobs = cache
            .join(BLOB_DIRECTORY)
            .join(key(endpoint))
            .join(key(session));
        self.state.call(move |state| {
            state.sessions.remove(&path);
            remove_directory(&path);
            remove_directory(&blobs);
        });
    }

    pub(crate) async fn send_draft(
        self: &Arc<Self>,
        shell: &Arc<AgentShell>,
        cache: PathBuf,
        endpoint: String,
        session: String,
        text: String,
        files: Vec<DraftUploadFile>,
    ) -> Result<(), String> {
        let (target, generation) = shell.attachment_target();
        if target.as_deref() != Some(&endpoint) {
            return Err("电脑已切换，请重新打开草稿".into());
        }
        let was_visible = shell.has_session(generation, &session);
        let mut uploads = Vec::<(AgentShellUpload, PathBuf)>::new();
        for file in files {
            let path = PathBuf::from(file.path);
            let data = draft_bytes(&path)?;
            let sha256 = digest(&data);
            if uploads.iter().any(|(upload, _)| upload.sha256 == sha256) {
                continue;
            }
            let upload = match shell
                .find_upload(generation, &session, sha256.clone())
                .await
                .map_err(|error| error.to_string())?
            {
                Some(upload) => upload,
                None => shell
                    .upload_attachment(
                        generation,
                        &session,
                        AgentShellUploadRequest {
                            name: file.name,
                            mime: upload_mime(&data).into(),
                            data: general_purpose::STANDARD.encode(&data),
                            sha256: sha256.clone(),
                        },
                    )
                    .await
                    .map_err(|error| error.to_string())?,
            };
            if upload.sha256 != sha256
                || upload.bytes != data.len()
                || upload_digest(&upload.source) != Some(sha256.as_str())
            {
                return Err("电脑返回的附件摘要无效".into());
            }
            uploads.push((upload, path));
        }
        let ids = uploads
            .iter()
            .map(|(upload, _)| upload.id.clone())
            .collect();
        shell
            .send_message_with_uploads(generation, &session, text, ids)
            .await
            .map_err(|error| {
                if error.outcome() == Outcome::Unknown {
                    "发送结果未知，请先查看会话再重试".into()
                } else {
                    error.to_string()
                }
            })?;
        if uploads.is_empty() {
            return Ok(());
        }
        let owner = Arc::downgrade(self);
        let shell = shell.clone();
        let _ = self
            .state
            .request_async(move |state| {
                if shell.attachment_target().1 == generation
                    && (!was_visible || shell.has_session(generation, &session))
                {
                    Self::observe_sessions(state, owner, &shell, cache.clone());
                    let directory = cache
                        .join(CACHE_DIRECTORY)
                        .join(key(&endpoint))
                        .join(key(&session));
                    let blobs = cache
                        .join(BLOB_DIRECTORY)
                        .join(key(&endpoint))
                        .join(key(&session));
                    for (upload, path) in uploads {
                        if let Ok(data) = draft_bytes(&path)
                            && digest(&data) == upload.sha256
                        {
                            let _ = store_attachment(
                                &directory,
                                &blobs,
                                upload.source,
                                upload.name,
                                upload.mime,
                                Some(upload.sha256),
                                &data,
                            );
                        }
                    }
                }
            })
            .await;
        Ok(())
    }

    pub(crate) async fn read(
        self: Arc<Self>,
        shell: &Arc<AgentShell>,
        cache: PathBuf,
        session: String,
        source: String,
    ) -> Result<CachedAttachment, String> {
        let (endpoint, generation) = shell.attachment_target();
        let endpoint = endpoint.ok_or("没有当前设备")?;
        let directory = cache
            .join(CACHE_DIRECTORY)
            .join(key(&endpoint))
            .join(key(&session));
        let blobs = cache
            .join(BLOB_DIRECTORY)
            .join(key(&endpoint))
            .join(key(&session));
        let source_key = key(&source);
        let mapping_path = directory.join(format!("{source_key}.json"));
        let owner = Arc::downgrade(&self);
        let current = shell.clone();
        let session_id = session.clone();
        let lookup = (
            directory.clone(),
            blobs.clone(),
            mapping_path.clone(),
            source_key.clone(),
            source.clone(),
        );
        let lookup = self
            .state
            .request_async(move |state| {
                let (directory, blobs, mapping_path, source_key, source) = lookup;
                Self::observe_sessions(state, owner, &current, cache);
                if !current.has_session(generation, &session_id) {
                    return Err("会话已关闭".to_owned());
                }
                if let Some(attachment) =
                    cached_attachment(&directory, &blobs, &mapping_path, &source_key, &source)
                {
                    return Ok(CacheLookup::Cached(attachment));
                }
                let scope = state
                    .sessions
                    .entry(directory)
                    .or_insert_with(|| watch::channel(()).0);
                // Receiver 不持有 Sender，移除会话会终止网络请求。
                Ok(CacheLookup::Pending(scope.subscribe()))
            })
            .await
            .ok_or_else(|| "附件缓存任务已停止".to_owned())??;
        let mut closed = match lookup {
            CacheLookup::Cached(attachment) => return Ok(attachment),
            CacheLookup::Pending(closed) => closed,
        };
        let attachment = tokio::select! {
            biased;
            _ = closed.changed() => return Err("会话已关闭".into()),
            result = shell.read_attachment(generation, &session, source.clone()) =>
                result.map_err(|error| error.to_string())?,
        };
        let name = attachment.name;
        if name.trim().is_empty()
            || name == "."
            || name == ".."
            || name.len()
                > if upload_digest(&source).is_some() {
                    4096
                } else {
                    255
                }
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            return Err("附件名称无效".into());
        }
        let data = general_purpose::STANDARD
            .decode(attachment.data)
            .map_err(|_| "附件数据无效")?;
        if data.len() > MAX_ATTACHMENT_BYTES {
            return Err("附件大小无效".into());
        }
        let sha256 = upload_digest(&source).map(str::to_owned);
        if sha256
            .as_ref()
            .is_some_and(|expected| *expected != digest(&data))
        {
            return Err("下载附件的摘要与会话引用不一致".into());
        }
        let shell = shell.clone();
        self.state
            .request_async(move |_| {
                if closed.has_changed().is_err() || !shell.has_session(generation, &session) {
                    return Err("会话已关闭".into());
                }
                if let Some(attachment) =
                    cached_attachment(&directory, &blobs, &mapping_path, &source_key, &source)
                {
                    return Ok(attachment);
                }
                store_attachment(
                    &directory,
                    &blobs,
                    source,
                    name,
                    attachment.mime,
                    sha256,
                    &data,
                )
                .map_err(|error| error.to_string())
            })
            .await
            .ok_or_else(|| "附件缓存任务已停止".to_owned())?
    }
}

fn store_attachment(
    directory: &Path,
    blobs: &Path,
    source: String,
    name: String,
    mime: String,
    sha256: Option<String>,
    data: &[u8],
) -> std::io::Result<CachedAttachment> {
    let source_key = key(&source);
    let extension = attachment_extension(&name, &mime);
    let (target, file) = match &sha256 {
        Some(digest) => (blobs, format!("{digest}.{extension}")),
        None => (directory, format!("{source_key}-file.{extension}")),
    };
    fs::create_dir_all(directory)?;
    fs::create_dir_all(target)?;
    let path = target.join(&file);
    let mapping = serde_json::to_vec(&AttachmentMapping {
        source,
        file,
        name: name.clone(),
        mime: mime.clone(),
        sha256,
    })?;
    atomic_write(&path, data)?;
    atomic_write(&directory.join(format!("{source_key}.json")), &mapping)?;
    Ok(CachedAttachment {
        path: path.to_string_lossy().into_owned(),
        name,
        mime,
    })
}

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension(uuid::Uuid::new_v4().to_string());
    let result = fs::write(&temporary, data).and_then(|_| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
