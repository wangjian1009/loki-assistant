use std::{
    fs::Metadata, io::SeekFrom, os::unix::fs::MetadataExt, path::Path, sync::Arc, time::Duration,
};

use axum::{
    Json,
    extract::{Query, State, rejection::JsonRejection, rejection::QueryRejection},
    http::{StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use loki_services_macros::loki_api;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    fs::OpenOptions,
    io::{AsyncReadExt, AsyncSeekExt},
    time::timeout,
};

use super::{MailService, decode_emacs_payload, encoded_emacs_payload};
use crate::http::error::{API_VERSION, ErrorSource, response};

const REQUEST_DEADLINE: Duration = Duration::from_secs(9);
const CHUNK_SIZE: u64 = 512 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageQuery {
    message_id: String,
    #[serde(default)]
    offset: u64,
    revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageActionRequest {
    message_id: String,
    action: MessageAction,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum MessageAction {
    Read,
    Archive,
    Trash,
}

impl MessageAction {
    fn dispatch_name(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Archive => "archive",
            Self::Trash => "trash",
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
enum EmacsReply {
    Ok { path: Option<String> },
    NotFound,
    Unavailable,
    Timeout,
    Failed { error: Option<String> },
}

#[loki_api(
    module = "mail",
    mount = "Arc<MailService>",
    id = "message",
    method = "GET",
    path = "/mail/message",
    access = "paired",
    summary = "查看邮件",
    description = "按指定 Message-ID 分段读取完整邮件原文。"
)]
async fn message(
    State(service): State<Arc<MailService>>,
    query: Result<Query<MessageQuery>, QueryRejection>,
) -> Response {
    let result = match query {
        Ok(Query(query)) if valid_message_id(&query.message_id) => {
            if (query.offset > 0 && query.revision.is_none())
                || query.revision.as_deref().is_some_and(|revision| {
                    revision.len() != 64 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
            {
                Err(invalid("需要提供有效的 offset 和 revision。"))
            } else {
                service.message_detail(query).await
            }
        }
        _ => Err(invalid("需要提供有效的 message_id。")),
    };
    uncached(result)
}

#[loki_api(
    module = "mail",
    mount = "Arc<MailService>",
    id = "message-action",
    method = "POST",
    path = "/mail/message/action",
    access = "paired",
    summary = "处理邮件",
    description = "在 mu4e 中将指定邮件标为已读、归档或移入废件箱。"
)]
async fn message_action(
    State(service): State<Arc<MailService>>,
    request: Result<Json<MessageActionRequest>, JsonRejection>,
) -> Response {
    let result = match request {
        Ok(Json(request)) if valid_message_id(&request.message_id) => service
            .dispatch_message(request.action.dispatch_name(), &request.message_id)
            .await
            .map(|_| json!({"api_version": API_VERSION, "applied": true})),
        _ => Err(invalid("需要提供有效的 message_id 和 action。")),
    };
    uncached(result)
}

impl MailService {
    async fn message_detail(&self, query: MessageQuery) -> Result<Value, Response> {
        let path = self
            .dispatch_message("detail", &query.message_id)
            .await?
            .ok_or_else(invalid_reply)?;
        if !Path::new(&path).is_absolute() {
            return Err(invalid_reply());
        }
        read_message_chunk(Path::new(&path), query).await
    }

    async fn dispatch_message(
        &self,
        action: &'static str,
        message_id: &str,
    ) -> Result<Option<String>, Response> {
        let argument = STANDARD.encode(json!(message_id).to_string());
        // 让 Lisp 打印协议只传输 ASCII，保留路径中原始 UTF-8。
        let script = encoded_emacs_payload(&format!(
            r#"(when (require 'loki-assistant-mail nil t)
                 (loki-assistant-mail-dispatch "{action}" "{argument}"))"#
        ));
        let reply = timeout(REQUEST_DEADLINE, self.emacs.eval_running(&script))
            .await
            .map_err(|_| timed_out())?
            .map_err(|error| {
                log::warn!("读取邮件操作回执失败：{error}");
                unavailable()
            })?;
        let reply = match reply.as_deref() {
            None | Some("nil") => return Err(unavailable()),
            Some(reply) => decode_emacs_payload(reply).ok_or_else(invalid_reply)?,
        };
        match reply {
            EmacsReply::Ok { path } => Ok(path),
            EmacsReply::NotFound => Err(not_found()),
            EmacsReply::Unavailable => Err(unavailable()),
            EmacsReply::Timeout => Err(timed_out()),
            EmacsReply::Failed { error } => Err(response(
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorSource::Emacs,
                "mail-action-failed",
                error.unwrap_or_else(|| "mu4e 无法完成邮件操作。".into()),
            )),
        }
    }
}

async fn read_message_chunk(path: &Path, query: MessageQuery) -> Result<Value, Response> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await
        .map_err(file_error)?;
    let metadata = file.metadata().await.map_err(file_error)?;
    if !metadata.is_file() {
        return Err(not_found());
    }
    let revision = message_revision(&metadata);
    if query.revision.is_some_and(|expected| expected != revision) {
        return Err(changed());
    }
    let size = metadata.len();
    if query.offset > size {
        return Err(invalid("offset 超出邮件大小。"));
    }
    file.seek(SeekFrom::Start(query.offset))
        .await
        .map_err(file_error)?;
    let mut content = vec![0; (size - query.offset).min(CHUNK_SIZE) as usize];
    file.read_exact(&mut content).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            changed()
        } else {
            file_error(error)
        }
    })?;
    if message_revision(&file.metadata().await.map_err(file_error)?) != revision {
        return Err(changed());
    }
    Ok(json!({
        "api_version": API_VERSION,
        "message": {
            "message_id": query.message_id,
            "offset": query.offset,
            "total_size": size,
            "revision": revision,
            "content_base64": STANDARD.encode(content)
        }
    }))
}

fn message_revision(metadata: &Metadata) -> String {
    let mut revision = Sha256::new();
    revision.update(metadata.dev().to_le_bytes());
    revision.update(metadata.ino().to_le_bytes());
    revision.update(metadata.len().to_le_bytes());
    revision.update(metadata.mtime().to_le_bytes());
    revision.update(metadata.mtime_nsec().to_le_bytes());
    revision.update(metadata.ctime().to_le_bytes());
    revision.update(metadata.ctime_nsec().to_le_bytes());
    format!("{:x}", revision.finalize())
}

fn file_error(error: std::io::Error) -> Response {
    if error.kind() == std::io::ErrorKind::NotFound {
        not_found()
    } else {
        response(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorSource::Services,
            "mail-unavailable",
            "暂时无法读取邮件原文。",
        )
    }
}

fn valid_message_id(message_id: &str) -> bool {
    message_id.len() <= 1024
        && !message_id.trim().is_empty()
        && !message_id.chars().any(char::is_control)
}

fn uncached(result: Result<Value, Response>) -> Response {
    let body = result.map_or_else(|error| error, |value| Json(value).into_response());
    ([(CACHE_CONTROL, "no-store")], body).into_response()
}

fn invalid(message: &'static str) -> Response {
    response(
        StatusCode::BAD_REQUEST,
        ErrorSource::Business,
        "invalid-request",
        message,
    )
}

fn invalid_reply() -> Response {
    response(
        StatusCode::BAD_GATEWAY,
        ErrorSource::Emacs,
        "invalid-emacs-response",
        "无法读取 mu4e 的邮件操作回执。",
    )
}

fn not_found() -> Response {
    response(
        StatusCode::NOT_FOUND,
        ErrorSource::Business,
        "mail-message-not-found",
        "找不到这封邮件。",
    )
}

fn changed() -> Response {
    response(
        StatusCode::CONFLICT,
        ErrorSource::Business,
        "mail-message-changed",
        "邮件已变化，请重新打开。",
    )
}

fn unavailable() -> Response {
    response(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorSource::Emacs,
        "mail-unavailable",
        "暂时无法访问 mu4e，请检查电脑上的 Emacs 和邮件索引。",
    )
}

fn timed_out() -> Response {
    response(
        StatusCode::GATEWAY_TIMEOUT,
        ErrorSource::Emacs,
        "mail-timeout",
        "等待 mu4e 的邮件操作超时。",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_original_mail_bytes_and_rejects_a_changed_revision() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let original: Vec<_> = (0..CHUNK_SIZE + 13).map(|byte| byte as u8).collect();
        tokio::fs::write(file.path(), &original).await.unwrap();
        let query = |offset, revision| MessageQuery {
            message_id: "fixture@example.org".into(),
            offset,
            revision,
        };
        let first = read_message_chunk(file.path(), query(0, None))
            .await
            .unwrap();
        let revision = first["message"]["revision"].as_str().unwrap();
        let last = read_message_chunk(file.path(), query(CHUNK_SIZE, Some(revision.into())))
            .await
            .unwrap();
        let read = |reply: &Value| {
            STANDARD
                .decode(reply["message"]["content_base64"].as_str().unwrap())
                .unwrap()
        };
        assert_eq!(read(&first).len(), CHUNK_SIZE as usize);
        assert_eq!(last["message"]["total_size"], original.len());
        assert_eq!([read(&first), read(&last)].concat(), original);

        tokio::fs::write(file.path(), &original[..CHUNK_SIZE as usize])
            .await
            .unwrap();
        let error = read_message_chunk(file.path(), query(CHUNK_SIZE, Some(revision.into())))
            .await
            .unwrap_err();
        assert_eq!(error.status(), StatusCode::CONFLICT);
    }
}
