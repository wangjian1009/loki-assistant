use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, State,
        rejection::{JsonRejection, PathRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
};
use loki_services_macros::loki_api;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use super::{
    DocService, DocumentSummary,
    protocol::{
        CaptureInfo, CaptureResponse, CaptureResult, CaptureStatus, Document, DocumentResponse,
        Download, DownloadArtifact, Failure, FileNodeList, ReadLaterCapture, ReadLaterDelete,
        ReadLaterInfo, ReadLaterList, ReadLaterRead, ReadLaterResponse, Request,
    },
    service::{DocError, invalid_reply},
};
use crate::http::error::{API_VERSION, ErrorSource, response};

const LOCATION_ID: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-');

impl DocService {
    pub fn router(&self) -> Router {
        crate::http::mount_routes(Router::new(), "doc")
            .method_not_allowed_fallback(method_not_allowed)
            .layer(DefaultBodyLimit::max(16 * 1024 * 1024 + 4096))
            .layer(middleware::map_response(no_store))
            .with_state(self.clone())
    }

    pub(crate) async fn list_by_file_tag(
        &self,
        tag: &str,
    ) -> Result<Vec<DocumentSummary>, Response> {
        let result: FileNodeList = self
            .call(Request::ListByFileTag {
                tag: tag.to_owned(),
            })
            .await
            .map_err(error_response)?;
        if result.documents.iter().any(|entry| {
            !valid_segment(&entry.id)
                || entry.node_type != "file"
                || !entry.tags.iter().any(|value| value == tag)
        }) {
            return Err(error_response(invalid_reply()));
        }
        Ok(result.documents)
    }
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "get-document",
    method = "GET",
    path = "/doc/{id}",
    access = "local",
    summary = "按 ID 读取 Org 文档",
    description = "协议版本 1，按 Org ID 返回已保存的文件或标题子树。"
)]
async fn get_document(
    State(service): State<DocService>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<DocumentResponse>, Response> {
    let document = read_document(&service, path_segment(id)?).await?;
    Ok(Json(DocumentResponse {
        api_version: API_VERSION,
        document,
    }))
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "download-document",
    method = "GET",
    path = "/doc/{id}/download",
    access = "paired",
    summary = "按 Org ID 下载文档",
    description = "以附件下载 UTF-8 Org 正文。Org 文件经 GPG 加密时，返回原始密文和原文件名。"
)]
async fn download_document(
    State(service): State<DocService>,
    remote: Option<Extension<crate::http::RemoteRequest>>,
    headers: HeaderMap,
    id: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let id = path_segment(id)?;
    let required_file_tag = remote.is_some().then_some("阅读");
    let download: Download = service
        .call(Request::Download {
            id: id.clone(),
            required_file_tag,
        })
        .await
        .map_err(error_response)?;
    if download.summary.id != id {
        return Err(error_response(invalid_reply()));
    }
    if required_file_tag.is_some_and(|tag| {
        download.summary.node_type != "file"
            || !download.summary.tags.iter().any(|value| value == tag)
    }) {
        return Err(error_response(DocError::Business(
            Failure::DocumentNotFound,
        )));
    }
    let (content_type, disposition, bytes) = match download.artifact {
        DownloadArtifact::Plain { content } => (
            "text/plain; charset=utf-8",
            plain_disposition(&download.summary.title),
            Bytes::from(content),
        ),
        DownloadArtifact::Encrypted {
            ciphertext_path,
            filename,
        } => {
            if download.summary.node_type != "file"
                || !ciphertext_path.is_absolute()
                || !ciphertext_path
                    .as_os_str()
                    .as_encoded_bytes()
                    .ends_with(b".org.gpg")
                || !filename.ends_with(".org.gpg")
                || std::path::Path::new(&filename)
                    .file_name()
                    .and_then(|name| name.to_str())
                    != Some(filename.as_str())
            {
                return Err(error_response(invalid_reply()));
            }
            let encoded = utf8_percent_encode(&filename, NON_ALPHANUMERIC);
            let disposition =
                format!("attachment; filename=\"document.org.gpg\"; filename*=UTF-8''{encoded}");
            (
                "application/octet-stream",
                disposition,
                Bytes::from(read_ciphertext(&ciphertext_path).await?),
            )
        }
    };
    Ok(download_response(
        &headers,
        content_type,
        disposition,
        bytes,
    ))
}

fn plain_disposition(title: &str) -> String {
    let title: String = title
        .chars()
        .filter(|character| !character.is_control() && !matches!(character, '/' | '\\' | ':' | '"'))
        .take(120)
        .collect();
    let title = if title.trim().is_empty() {
        "document"
    } else {
        title.trim()
    };
    let encoded = utf8_percent_encode(title, NON_ALPHANUMERIC);
    format!("attachment; filename=\"document.org\"; filename*=UTF-8''{encoded}.org")
}

async fn read_ciphertext(path: &std::path::Path) -> Result<Vec<u8>, Response> {
    let read_failed = || error_response(DocError::Business(Failure::DocumentReadFailed));
    let mut file = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                error_response(DocError::Business(Failure::DocumentNotFound))
            }
            _ => read_failed(),
        })?;
    if !file.metadata().await.map_err(|_| read_failed())?.is_file() {
        return Err(read_failed());
    }
    let mut ciphertext = Vec::new();
    file.read_to_end(&mut ciphertext)
        .await
        .map_err(|_| read_failed())?;
    Ok(ciphertext)
}

fn download_response(
    headers: &HeaderMap,
    content_type: &str,
    disposition: String,
    bytes: Bytes,
) -> Response {
    let (status, start, end) = match headers.get(header::RANGE) {
        None => (StatusCode::OK, 0, bytes.len().saturating_sub(1)),
        Some(value) => {
            let range = value
                .to_str()
                .ok()
                .and_then(|value| parse_range(value, bytes.len()));
            let Some((start, end)) = range else {
                return (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{}", bytes.len()))],
                    "",
                )
                    .into_response();
            };
            (StatusCode::PARTIAL_CONTENT, start, end)
        }
    };
    let body = if status == StatusCode::OK {
        bytes.clone()
    } else {
        bytes.slice(start..=end)
    };
    let mut response = (
        status,
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
            (header::CONTENT_LENGTH, body.len().to_string()),
        ],
        body,
    )
        .into_response();
    if status == StatusCode::PARTIAL_CONTENT {
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{}", bytes.len()))
                .expect("字节范围响应头有效"),
        );
    }
    response
}

fn parse_range(value: &str, length: usize) -> Option<(usize, usize)> {
    let value = value.strip_prefix("bytes=")?;
    if value.contains(',') {
        return None;
    }
    let (start, end) = value.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<usize>().ok()?.max(1);
        let end = length.checked_sub(1)?;
        return Some((length.saturating_sub(suffix), end));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        length.checked_sub(1)?
    } else {
        end.parse::<usize>().ok()?.min(length.checked_sub(1)?)
    };
    (start <= end && start < length).then_some((start, end))
}

async fn read_document(service: &DocService, id: String) -> Result<Document, Response> {
    let document: Document = service
        .call(Request::Get { id: id.clone() })
        .await
        .map_err(error_response)?;
    if document.summary.id != id {
        return Err(error_response(invalid_reply()));
    }
    Ok(document)
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "capture-full",
    method = "POST",
    path = "/doc/{id}",
    access = "local",
    summary = "按目标保存网页全文",
    description = "协议版本 1，当前支持 article，可选 open_after_capture 请求在 Emacs 打开文档。"
)]
async fn capture(
    State(service): State<DocService>,
    target: Result<Path<String>, PathRejection>,
    info: Result<Json<CaptureInfo>, JsonRejection>,
) -> Result<Response, Response> {
    let target = path_segment(target)?;
    let Json(info) =
        info.map_err(|_| error_response(DocError::Business(Failure::InvalidRequest)))?;
    let url = info.url.clone();
    let result: CaptureResult = service
        .call(Request::Capture { target, info })
        .await
        .map_err(error_response)?;
    if result.url != url || !valid_segment(&result.document.id) {
        return Err(error_response(invalid_reply()));
    }
    let status = match result.status {
        CaptureStatus::Saved => StatusCode::CREATED,
        CaptureStatus::Existing => StatusCode::OK,
    };
    let location = (status == StatusCode::CREATED).then(|| {
        let id = utf8_percent_encode(&result.document.id, LOCATION_ID);
        HeaderValue::from_str(&format!("/doc/{id}")).expect("编码后的 Org ID 可用作响应头")
    });
    let mut response = (
        status,
        Json(CaptureResponse {
            api_version: API_VERSION,
            result,
        }),
    )
        .into_response();
    if let Some(location) = location {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "capture-read-later",
    method = "POST",
    path = "/doc/read-later/entries",
    access = "local",
    summary = "捕获稍后阅读链接",
    description = "协议版本 1，将网页标题和链接交给 Emacs 写入当天日记。"
)]
async fn capture_read_later(
    State(service): State<DocService>,
    info: Result<Json<ReadLaterInfo>, JsonRejection>,
) -> Result<Json<ReadLaterResponse<ReadLaterCapture>>, Response> {
    let Json(info) =
        info.map_err(|_| error_response(DocError::Business(Failure::InvalidReadLaterLink)))?;
    let result = service
        .call(Request::CaptureReadLater { info })
        .await
        .map_err(error_response)?;
    Ok(Json(ReadLaterResponse {
        api_version: API_VERSION,
        result,
    }))
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "list-read-later",
    method = "GET",
    path = "/doc/read-later/entries",
    access = "paired",
    summary = "查询稍后阅读列表",
    description = "协议版本 1，从 Emacs 获取尚未标记已读的日记记录。"
)]
async fn list_read_later(
    State(service): State<DocService>,
) -> Result<Json<ReadLaterResponse<ReadLaterList>>, Response> {
    let result = service
        .call(Request::ListReadLater)
        .await
        .map_err(error_response)?;
    Ok(Json(ReadLaterResponse {
        api_version: API_VERSION,
        result,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadLaterUpdate {
    read: bool,
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "update-read-later",
    method = "PATCH",
    path = "/doc/read-later/entries/{id}",
    access = "local",
    summary = "更新稍后阅读的已读状态",
    description = "协议版本 1，请求体 {\"read\":true} 将稍后阅读记录标记为已读。"
)]
async fn update_read_later(
    State(service): State<DocService>,
    id: Result<Path<String>, PathRejection>,
    body: Result<Json<ReadLaterUpdate>, JsonRejection>,
) -> Result<Json<ReadLaterResponse<ReadLaterRead>>, Response> {
    let id = path_segment(id)?;
    let Json(update) = body.map_err(|_| invalid_update("请求体必须是有效的 JSON。"))?;
    if !update.read {
        return Err(invalid_update("目前仅支持 {\"read\":true} 标记为已读。"));
    }
    let result = service
        .call(Request::MarkReadLaterRead { id })
        .await
        .map_err(error_response)?;
    Ok(Json(ReadLaterResponse {
        api_version: API_VERSION,
        result,
    }))
}

fn invalid_update(message: &'static str) -> Response {
    response(
        StatusCode::BAD_REQUEST,
        ErrorSource::Business,
        "invalid-request",
        message,
    )
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "delete-read-later",
    method = "DELETE",
    path = "/doc/read-later/entries/{id}",
    access = "local",
    summary = "删除稍后阅读记录",
    description = "协议版本 1，由 Emacs 删除对应的日记标题、正文、属性和子标题，并更新索引。"
)]
async fn delete_read_later(
    State(service): State<DocService>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<ReadLaterResponse<ReadLaterDelete>>, Response> {
    let id = path_segment(id)?;
    let result = service
        .call(Request::DeleteReadLater { id })
        .await
        .map_err(error_response)?;
    Ok(Json(ReadLaterResponse {
        api_version: API_VERSION,
        result,
    }))
}

fn valid_segment(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn path_segment(path: Result<Path<String>, PathRejection>) -> Result<String, Response> {
    match path {
        Ok(Path(value)) if valid_segment(&value) => Ok(value),
        _ => Err(response(
            StatusCode::BAD_REQUEST,
            ErrorSource::Services,
            "invalid-request",
            "请提供有效的文档 ID 或提交目标。",
        )),
    }
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn method_not_allowed() -> Response {
    response(
        StatusCode::METHOD_NOT_ALLOWED,
        ErrorSource::Services,
        "method-not-allowed",
        "此文档接口不支持当前 HTTP 方法。",
    )
}

fn error_response(error: DocError) -> Response {
    use ErrorSource::{Business, Emacs, Services};
    use Failure::*;

    let (status, source, code, message) = match error {
        DocError::Gateway(error) => return crate::modules::emacs::error_response(error),
        DocError::Transport => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Services,
            "doc-transport-failed",
            "无法将文档请求交给 Emacs。",
        ),
        DocError::Business(failure) => match failure {
            InvalidRequest => (
                StatusCode::BAD_REQUEST,
                Business,
                "invalid-request",
                "请提供有效的网页标题、HTTP(S) URL、UTC 抓取时间和非空 Org 正文。",
            ),
            DocumentNotFound => (
                StatusCode::NOT_FOUND,
                Business,
                "document-not-found",
                "未找到该 ID 对应的 Org 文档。",
            ),
            DocumentLocked => (
                StatusCode::FORBIDDEN,
                Business,
                "document-locked",
                "请先在 Emacs 中解锁该文档，再重试。",
            ),
            DocumentReadFailed => (
                StatusCode::BAD_GATEWAY,
                Emacs,
                "document-read-failed",
                "Emacs 无法读取文档，请检查 org-roam 索引和文件。",
            ),
            DocUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                Emacs,
                "doc-unavailable",
                "请在目标 Emacs 中加载 Loki Assistant 文档模块和 org-roam。",
            ),
            CaptureTargetNotFound => (
                StatusCode::NOT_FOUND,
                Business,
                "capture-target-not-found",
                "Emacs 不支持此全文捕获目标。",
            ),
            CaptureTemplateUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                Emacs,
                "capture-template-unavailable",
                "请在 Emacs 的文档模块中配置该目标的全文捕获模板。",
            ),
            CaptureSourceConflict => (
                StatusCode::CONFLICT,
                Business,
                "capture-source-conflict",
                "该网页对应多篇文章，请在 Emacs 中确认它们的来源。",
            ),
            CaptureSaveFailed => (
                StatusCode::BAD_GATEWAY,
                Emacs,
                "capture-save-failed",
                "Emacs 无法保存网页全文，请检查捕获模板和目标目录。",
            ),
            CaptureIndexFailed => (
                StatusCode::BAD_GATEWAY,
                Emacs,
                "capture-index-failed",
                "Emacs 无法更新网页全文的索引，请检查 org-roam 后重试。",
            ),
            InvalidReadLaterLink => (
                StatusCode::BAD_REQUEST,
                Business,
                "invalid-read-later-link",
                "请提供有效的网页标题和 HTTP(S) URL。",
            ),
            ReadLaterNotFound => (
                StatusCode::NOT_FOUND,
                Business,
                "read-later-not-found",
                "未找到该 ID 对应的稍后阅读节点。",
            ),
            ReadLaterTemplateUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                Emacs,
                "read-later-template-unavailable",
                "请在 Emacs 中为稍后阅读配置指向日记目录的捕获模板。",
            ),
            ReadLaterDailyConflict => (
                StatusCode::CONFLICT,
                Business,
                "read-later-daily-conflict",
                "日记有尚未保存或加载的更改，请在 Emacs 中处理后重试。",
            ),
            ReadLaterSaveFailed => (
                StatusCode::BAD_GATEWAY,
                Emacs,
                "read-later-save-failed",
                "Emacs 无法保存稍后阅读记录，请检查日记模板和文件。",
            ),
            ReadLaterIndexFailed => (
                StatusCode::BAD_GATEWAY,
                Emacs,
                "read-later-index-failed",
                "Emacs 无法更新稍后阅读的索引，请检查 org-roam 后重试。",
            ),
        },
    };
    response(status, source, code, message)
}
