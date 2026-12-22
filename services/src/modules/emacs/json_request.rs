//! 通过临时文件向 Emacs 业务模块传递 JSON 请求。

use std::{
    fs::Permissions,
    io::{BufReader, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Serialize, de::DeserializeOwned};
use tempfile::{Builder, NamedTempFile, TempDir};

use super::service::{EmacsError, EmacsService};

#[derive(Clone, Copy)]
pub(crate) enum Endpoint {
    Doc,
    Elfeed,
    Health,
    Xbloom,
}

pub(crate) enum RequestError {
    Gateway(EmacsError),
    Unavailable,
    Transport,
}

pub(crate) async fn call<T, R>(
    emacs: Arc<EmacsService>,
    endpoint: Endpoint,
    request: R,
) -> Result<T, RequestError>
where
    T: DeserializeOwned + Send + 'static,
    R: Serialize + Send + 'static,
{
    call_inner(emacs, endpoint, request, false).await
}

pub(crate) async fn call_with_reply_file<T, R>(
    emacs: Arc<EmacsService>,
    endpoint: Endpoint,
    request: R,
) -> Result<T, RequestError>
where
    T: DeserializeOwned + Send + 'static,
    R: Serialize + Send + 'static,
{
    call_inner(emacs, endpoint, request, true).await
}

async fn call_inner<T, R>(
    emacs: Arc<EmacsService>,
    endpoint: Endpoint,
    request: R,
    use_reply_file: bool,
) -> Result<T, RequestError>
where
    T: DeserializeOwned + Send + 'static,
    R: Serialize + Send + 'static,
{
    // 请求断开后，已入队的 Emacs 调用仍持有传输文件。
    tokio::spawn(async move {
        let (file, reply_file) = tokio::task::spawn_blocking(move || {
            if use_reply_file {
                let reply = ReplyFile::create()?;
                let request = PayloadFile::write(RequestWithReplyFile {
                    request,
                    reply_file: reply.file.path(),
                })?;
                Ok((request, Some(reply)))
            } else {
                Ok((PayloadFile::write(request)?, None))
            }
        })
        .await
        .map_err(|_| RequestError::Transport)??;
        let path = file.0.to_str().ok_or(RequestError::Transport)?;
        let argument = STANDARD.encode(path);
        let feature = match endpoint {
            Endpoint::Doc => "loki-assistant-doc",
            Endpoint::Elfeed => "loki-assistant-elfeed",
            Endpoint::Health => "loki-assistant-health",
            Endpoint::Xbloom => "loki-assistant-xbloom-service",
        };
        let script = format!(
            "(when (require '{feature} nil t) \
               ({feature}-request \
                 (decode-coding-string (base64-decode-string \"{argument}\") 'utf-8)))"
        );
        let reply = emacs
            .eval_running(&script)
            .await
            .map_err(RequestError::Gateway)?
            .ok_or_else(|| {
                RequestError::Gateway(EmacsError::ConnectionFailed(
                    "请启动已配置的 Emacs server".into(),
                ))
            })?;
        if reply == "nil" {
            return Err(RequestError::Unavailable);
        }
        if reply == "t" {
            let file = reply_file.ok_or_else(invalid_reply)?;
            return tokio::task::spawn_blocking(move || file.read())
                .await
                .map_err(|_| RequestError::Transport)?;
        }
        let reply: String = serde_json::from_str(&reply).map_err(|_| invalid_reply())?;
        let bytes = STANDARD.decode(reply).map_err(|_| invalid_reply())?;
        serde_json::from_slice(&bytes).map_err(|_| invalid_reply())
    })
    .await
    .map_err(|_| RequestError::Transport)?
}

fn invalid_reply() -> RequestError {
    RequestError::Gateway(EmacsError::InvalidResponse(
        "Emacs JSON 响应格式无效".into(),
    ))
}

#[derive(Serialize)]
struct RequestWithReplyFile<'a, R> {
    #[serde(flatten)]
    request: R,
    reply_file: &'a Path,
}

struct ReplyFile {
    file: NamedTempFile,
    _directory: TempDir,
}

impl ReplyFile {
    fn create() -> Result<Self, RequestError> {
        // 请求超时后目录随即清理，迟到的 Emacs 写入无法重新创建响应文件。
        let directory = Builder::new()
            .prefix("loki-emacs-reply-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .map_err(|_| RequestError::Transport)?;
        let file = Builder::new()
            .suffix(".json")
            .permissions(Permissions::from_mode(0o600))
            .tempfile_in(directory.path())
            .map_err(|_| RequestError::Transport)?;
        Ok(Self {
            file,
            _directory: directory,
        })
    }

    fn read<T: DeserializeOwned>(self) -> Result<T, RequestError> {
        serde_json::from_reader(BufReader::new(self.file.as_file())).map_err(|_| invalid_reply())
    }
}

struct PayloadFile(PathBuf);

impl PayloadFile {
    fn write(request: impl Serialize) -> Result<Self, RequestError> {
        let path = std::env::temp_dir().join(format!("loki-emacs-{}.json", uuid::Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| RequestError::Transport)?;
        let payload = Self(path);
        serde_json::to_writer(&mut file, &request).map_err(|_| RequestError::Transport)?;
        file.flush().map_err(|_| RequestError::Transport)?;
        Ok(payload)
    }
}

impl Drop for PayloadFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
