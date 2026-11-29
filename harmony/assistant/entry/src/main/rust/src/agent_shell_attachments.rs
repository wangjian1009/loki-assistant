use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use base64::{Engine as _, engine::general_purpose};
use napi_derive_ohos::napi;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::{agent_shell::AgentShell, service_proxy::StatusSubscription};

const MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;
const CACHE_DIRECTORY: &str = "agent-shell-v2";

#[derive(Serialize, Deserialize)]
struct AttachmentMapping {
    source: String,
    file: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    mime: String,
}

#[napi(object)]
pub struct CachedAttachment {
    pub path: String,
    pub name: String,
    pub mime: String,
}

#[derive(Default)]
pub(crate) struct AttachmentCache {
    state: Mutex<CacheState>,
}

#[derive(Default)]
struct CacheState {
    sessions: HashMap<PathBuf, watch::Sender<()>>,
    observer: Option<StatusSubscription>,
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

fn cached_attachment(
    directory: &Path,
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
    if mapping.mime.is_empty() {
        if stem != key {
            return None;
        }
        mapping.mime = mime_from_legacy_extension(extension)?.into();
        mapping.name = format!("图片.{extension}");
    } else if stem.strip_suffix("-file") != Some(key) {
        return None;
    }
    let path = directory.join(&mapping.file);
    path.is_file().then(|| CachedAttachment {
        path: path.to_string_lossy().into_owned(),
        name: mapping.name,
        mime: mapping.mime,
    })
}

impl AttachmentCache {
    fn state(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn reconcile(&self, directory: &Path, endpoint: &str, ids: &[String]) {
        let device = directory.join(key(endpoint));
        let active = ids.iter().map(|id| key(id)).collect::<Vec<_>>();
        let mut state = self.state();
        state.sessions.retain(|path, _| {
            path.parent() != Some(device.as_path())
                || path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|id| active.iter().any(|key| key == id))
        });
        if let Ok(entries) = fs::read_dir(&device) {
            for entry in entries.flatten() {
                if !active.iter().any(|id| entry.file_name() == id.as_str()) {
                    remove_directory(&entry.path());
                }
            }
        }
    }

    pub(crate) fn close(&self, cache: &Path, endpoint: &str, session: &str) {
        let path = cache
            .join(CACHE_DIRECTORY)
            .join(key(endpoint))
            .join(key(session));
        let mut state = self.state();
        state.sessions.remove(&path);
        remove_directory(&path);
    }

    pub(crate) async fn read(
        self: Arc<Self>,
        shell: &AgentShell,
        cache: PathBuf,
        session: String,
        source: String,
    ) -> Result<CachedAttachment, String> {
        let (endpoint, generation) = shell.attachment_target();
        let endpoint = endpoint.ok_or("没有当前设备")?;
        let root = cache.join(CACHE_DIRECTORY);
        let directory = root.join(key(&endpoint)).join(key(&session));
        let source_key = key(&source);
        let mapping_path = directory.join(format!("{source_key}.json"));
        let mut closed = {
            let mut state = self.state();
            if state.observer.is_none() {
                let cache = Arc::downgrade(&self);
                state.observer = Some(shell.watch_attachment_sessions(move |update| {
                    let Some(cache) = cache.upgrade() else {
                        return false;
                    };
                    if let Some((endpoint, ids)) = update {
                        cache.reconcile(&root, &endpoint, &ids);
                    }
                    true
                }));
            }
            if !shell.has_session(generation, &session) {
                return Err("会话已关闭".into());
            }
            if let Some(attachment) =
                cached_attachment(&directory, &mapping_path, &source_key, &source)
            {
                return Ok(attachment);
            }
            let scope = state
                .sessions
                .entry(directory.clone())
                .or_insert_with(|| watch::channel(()).0);
            // Receiver 不持有 Sender，移除会话会终止网络请求。
            scope.subscribe()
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
            || name.len() > 255
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            return Err("附件名称无效".into());
        }
        let extension = image_extension(&attachment.mime)
            .or_else(|| {
                name.rsplit_once('.')
                    .map(|(_, extension)| extension)
                    .filter(|ext| valid_extension(ext))
            })
            .unwrap_or("bin");
        // 数据文件与映射以不同名字保存，包含 .json 扩展名的附件也可正常下载。
        let file = format!("{source_key}-file.{extension}");
        let data = general_purpose::STANDARD
            .decode(attachment.data)
            .map_err(|_| "附件数据无效")?;
        if data.len() > MAX_ATTACHMENT_BYTES {
            return Err("附件大小无效".into());
        }
        let _state = self.state();
        if closed.has_changed().is_err() || !shell.has_session(generation, &session) {
            return Err("会话已关闭".into());
        }
        if let Some(attachment) = cached_attachment(&directory, &mapping_path, &source_key, &source)
        {
            return Ok(attachment);
        }
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let mapping = serde_json::to_vec(&AttachmentMapping {
            source,
            file: file.clone(),
            name: name.clone(),
            mime: attachment.mime.clone(),
        })
        .map_err(|e| e.to_string())?;
        let path = directory.join(file);
        atomic_write(&path, &data).map_err(|e| e.to_string())?;
        if let Err(error) = atomic_write(&mapping_path, &mapping) {
            let _ = fs::remove_file(path);
            return Err(error.to_string());
        }
        Ok(CachedAttachment {
            path: path.to_string_lossy().into_owned(),
            name,
            mime: attachment.mime,
        })
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension(uuid::Uuid::new_v4().to_string());
    let result = fs::write(&temporary, data).and_then(|_| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
