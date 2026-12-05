use std::{fs::Metadata, os::unix::fs::MetadataExt, path::Path, sync::Arc, time::Duration};

use axum::{
    Json,
    body::Bytes,
    extract::{Path as PathExtract, State, rejection::JsonRejection, rejection::PathRejection},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, ETAG, IF_RANGE, RANGE},
    },
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use loki_services_macros::loki_api;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{fs::OpenOptions, io::AsyncReadExt, time::timeout};

use super::{MailService, decode_emacs_payload, encoded_emacs_payload};
use crate::http::{
    error::{ErrorSource, response},
    segment::{RangeError, binary_segment},
};

const REQUEST_DEADLINE: Duration = Duration::from_secs(9);
const MESSAGE_CONTENT_TYPE: &str = "message/rfc822";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageActionRequest {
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
    id = "message-read",
    method = "GET",
    path = "/mail/messages/{*message_id}",
    access = "paired",
    summary = "查看邮件",
    description = "按 Message-ID 整取 rfc822 原始字节；ETag 为强校验器，支持标准 HTTP Range。"
)]
async fn message(
    State(service): State<Arc<MailService>>,
    headers: HeaderMap,
    path: Result<PathExtract<String>, PathRejection>,
) -> Response {
    let result = match path {
        Ok(PathExtract(message_id)) if valid_message_id(&message_id) => service
            .message_detail(&message_id)
            .await
            .and_then(|(bytes, revision)| message_response(bytes, &revision, &headers)),
        _ => Err(invalid("需要提供有效的 message_id。")),
    };
    uncached(result)
}

#[loki_api(
    module = "mail",
    mount = "Arc<MailService>",
    id = "message-action",
    method = "PATCH",
    path = "/mail/messages/{*message_id}",
    access = "paired",
    summary = "处理邮件",
    description = "在 mu4e 中将路径指定的邮件标为已读、归档或移入废件箱；body 仅携带 action。"
)]
async fn message_action(
    State(service): State<Arc<MailService>>,
    path: Result<PathExtract<String>, PathRejection>,
    request: Result<Json<MessageActionRequest>, JsonRejection>,
) -> Response {
    let result = match (path, request) {
        (Ok(PathExtract(message_id)), Ok(Json(request))) if valid_message_id(&message_id) => {
            service
                .dispatch_message(request.action.dispatch_name(), &message_id)
                .await
                .map(|_| Json(json!({"applied": true})).into_response())
        }
        _ => Err(invalid("需要提供有效的 message_id 和 action。")),
    };
    uncached(result)
}

/// 组装邮件原始字节响应：强 ETag、Range 语义与 If-Range 回退。
fn message_response(
    bytes: Bytes,
    revision: &str,
    headers: &HeaderMap,
) -> Result<Response, Response> {
    let etag = format!("\"{revision}\"");
    // If-Range 与当前 ETag 不匹配时忽略 Range，回到 200 全量。
    let range = headers.get(RANGE).filter(|_| {
        headers
            .get(IF_RANGE)
            .is_none_or(|value| value.to_str().is_ok_and(|value| value == etag))
    });
    let mut reply = binary_segment(
        MESSAGE_CONTENT_TYPE,
        bytes,
        range,
        RangeError {
            code: "mail-range-not-satisfiable",
            message: "请求的数据范围超出邮件大小。",
        },
    )?;
    let etag = HeaderValue::from_str(&etag).map_err(|_| invalid_reply())?;
    reply.headers_mut().insert(ETAG, etag);
    Ok(reply)
}

impl MailService {
    async fn message_detail(&self, message_id: &str) -> Result<(Bytes, String), Response> {
        let path = self
            .dispatch_message("detail", message_id)
            .await?
            .ok_or_else(invalid_reply)?;
        if !Path::new(&path).is_absolute() {
            return Err(invalid_reply());
        }
        read_message(Path::new(&path)).await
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

/// 整读邮件原文；读取前后各做一次 stat 校验，期间文件变化视为冲突。
async fn read_message(path: &Path) -> Result<(Bytes, String), Response> {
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
    let mut content = Vec::new();
    file.read_to_end(&mut content).await.map_err(file_error)?;
    if message_revision(&file.metadata().await.map_err(file_error)?) != revision {
        return Err(changed());
    }
    Ok((Bytes::from(content), revision))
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

fn uncached(result: Result<Response, Response>) -> Response {
    (
        [(CACHE_CONTROL, "no-store")],
        result.unwrap_or_else(|error| error),
    )
        .into_response()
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
    async fn reads_whole_mail_bytes_with_a_stat_revision() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let original: Vec<_> = (0..70_000).map(|byte| byte as u8).collect();
        tokio::fs::write(file.path(), &original).await.unwrap();
        let (bytes, revision) = read_message(file.path()).await.unwrap();
        assert_eq!(bytes.as_ref(), original.as_slice());
        assert_eq!(revision.len(), 64);
        assert!(revision.bytes().all(|byte| byte.is_ascii_hexdigit()));

        tokio::fs::write(file.path(), b"shorter").await.unwrap();
        let (_, changed_revision) = read_message(file.path()).await.unwrap();
        assert_ne!(changed_revision, revision);
    }

    fn request(headers: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for &(name, value) in headers {
            map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[tokio::test]
    async fn message_response_serves_ranges_with_a_strong_etag() {
        let bytes = Bytes::from_static(b"rfc822-mail-body");
        let revision = "a".repeat(64);
        let etag = format!("\"{revision}\"");

        let full = message_response(bytes.clone(), &revision, &request(&[])).unwrap();
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(full.headers()[ETAG], etag);
        assert_eq!(full.headers()["accept-ranges"], "bytes");
        assert_eq!(full.headers()["content-type"], MESSAGE_CONTENT_TYPE);

        let partial = message_response(
            bytes.clone(),
            &revision,
            &request(&[("range", "bytes=0-5")]),
        )
        .unwrap();
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.headers()["content-range"], "bytes 0-5/16");

        // If-Range 不匹配当前 ETag 时忽略 Range，回到 200 全量。
        let stale = message_response(
            bytes.clone(),
            &revision,
            &request(&[("range", "bytes=0-5"), ("if-range", "\"stale\"")]),
        )
        .unwrap();
        assert_eq!(stale.status(), StatusCode::OK);

        let matched = message_response(
            bytes.clone(),
            &revision,
            &request(&[("range", "bytes=0-5"), ("if-range", etag.as_str())]),
        )
        .unwrap();
        assert_eq!(matched.status(), StatusCode::PARTIAL_CONTENT);

        let unsatisfiable =
            message_response(bytes, &revision, &request(&[("range", "bytes=999-")])).unwrap_err();
        assert_eq!(unsatisfiable.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(unsatisfiable.headers()["content-range"], "bytes */16");
    }
}
