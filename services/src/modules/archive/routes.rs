use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{
        DefaultBodyLimit, Path, Query, State,
        rejection::{BytesRejection, PathRejection, QueryRejection},
    },
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
};
use futures_util::stream;
use loki_services_macros::loki_api;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use tokio::io::AsyncReadExt;

use crate::http::{
    error::{ErrorSource, response as api_error},
    mount_routes,
};

use super::{
    protocol::{
        ListQuery, ListResponse, MAX_CHUNK_BYTES, Preview, UploadQuery, UploadResponse, valid_name,
    },
    service::{ArchiveError, ArchiveService},
};

pub(super) fn router(service: ArchiveService) -> Router {
    mount_routes(Router::new(), "archive")
        .layer(DefaultBodyLimit::max(MAX_CHUNK_BYTES))
        .layer(middleware::map_response(no_store))
        .with_state(service)
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[loki_api(
    module = "archive",
    mount = "ArchiveService",
    id = "put-item-chunk",
    method = "PUT",
    path = "/archive/items/{name}/chunks/{offset}",
    access = "paired",
    summary = "上传归档文件块",
    description = "协议版本 1。文件名含 YYYYMMDD-HHMMSS_ 前缀。size 为原件总字节数，sha256 为原件 SHA-256，offset 为块起始偏移。按顺序发送原始字节，每块最大 4 MiB。相同前缀的重传返回当前累计字节数。"
)]
async fn put_chunk(
    State(service): State<ArchiveService>,
    path: Result<Path<(String, u64)>, PathRejection>,
    query: Result<Query<UploadQuery>, QueryRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<UploadResponse>, Response> {
    let Path((name, offset)) = path.map_err(|_| invalid_request())?;
    if !valid_name(&name) {
        return Err(invalid_request());
    }
    let Query(query) = query.map_err(|_| invalid_request())?;
    let body = body.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            error_response(ArchiveError::ChunkTooLarge)
        } else {
            invalid_request()
        }
    })?;
    service
        .upload(name, offset, query, body)
        .await
        .map(Json)
        .map_err(error_response)
}

#[loki_api(
    module = "archive",
    mount = "ArchiveService",
    id = "list-items",
    method = "GET",
    path = "/archive/items",
    access = "paired",
    summary = "查询归档文件列表",
    description = "协议版本 1。按文件名降序返回完整条目。kind 可限制文件类型，before 指定上一页末项的文件名，limit 为 1 至 100。"
)]
async fn list_items(
    State(service): State<ArchiveService>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<ListResponse>, Response> {
    let Query(query) = query.map_err(|_| invalid_request())?;
    service.list(query).await.map(Json).map_err(error_response)
}

#[loki_api(
    module = "archive",
    mount = "ArchiveService",
    id = "get-item",
    method = "GET",
    path = "/archive/items/{name}",
    summary = "读取归档原件",
    description = "流式返回原始字节，Content-Disposition 附带原文件名。"
)]
async fn get_item(
    State(service): State<ArchiveService>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let name = item_name(path)?;
    let file_name = utf8_percent_encode(&name, NON_ALPHANUMERIC).to_string();
    let (file, size) = service.original(name).await.map_err(error_response)?;
    let file = tokio::fs::File::from_std(file).take(size);
    let stream = stream::try_unfold(file, |mut file| async move {
        let mut bytes = vec![0u8; 64 * 1024];
        let count = file.read(&mut bytes).await?;
        if count == 0 {
            return Ok::<_, std::io::Error>(None);
        }
        bytes.truncate(count);
        Ok(Some((bytes, file)))
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename*=UTF-8''{file_name}"),
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

#[loki_api(
    module = "archive",
    mount = "ArchiveService",
    id = "delete-item",
    method = "DELETE",
    path = "/archive/items/{name}",
    access = "paired",
    summary = "删除归档文件",
    description = "删除已提交的归档文件。删除成功或条目已不存在时返回 204。"
)]
async fn delete_item(
    State(service): State<ArchiveService>,
    path: Result<Path<String>, PathRejection>,
) -> Result<StatusCode, Response> {
    service
        .delete(item_name(path)?)
        .await
        .map_err(error_response)?;
    Ok(StatusCode::NO_CONTENT)
}

#[loki_api(
    module = "archive",
    mount = "ArchiveService",
    id = "get-item-preview",
    method = "GET",
    path = "/archive/items/{name}/preview",
    access = "paired",
    summary = "读取归档文字或图片的快速预览",
    description = "UTF-8 文字返回 text/plain 前缀，支持的图片返回 image/png 缩略图。"
)]
async fn get_preview(
    State(service): State<ArchiveService>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let (kind, bytes) = service
        .preview(item_name(path)?)
        .await
        .map_err(error_response)?;
    let content_type = match kind {
        Preview::Text => "text/plain; charset=utf-8",
        Preview::Image => "image/png",
    };
    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (header::CONTENT_LENGTH, bytes.len().to_string()),
        ],
        bytes,
    )
        .into_response())
}

fn item_name(path: Result<Path<String>, PathRejection>) -> Result<String, Response> {
    let Path(name) = path.map_err(|_| invalid_request())?;
    if !valid_name(&name) {
        return Err(invalid_request());
    }
    Ok(name)
}

fn invalid_request() -> Response {
    error_response(ArchiveError::InvalidRequest)
}

fn error_response(error: ArchiveError) -> Response {
    let (status, code) = match &error {
        ArchiveError::InvalidRequest => (StatusCode::BAD_REQUEST, "archive-invalid-request"),
        ArchiveError::ChunkTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "archive-chunk-too-large"),
        ArchiveError::UploadConflict => (StatusCode::CONFLICT, "archive-upload-conflict"),
        ArchiveError::NameConflict => (StatusCode::CONFLICT, "archive-name-conflict"),
        ArchiveError::DigestMismatch => {
            (StatusCode::UNPROCESSABLE_ENTITY, "archive-digest-mismatch")
        }
        ArchiveError::NotFound => (StatusCode::NOT_FOUND, "archive-item-not-found"),
        ArchiveError::PreviewUnavailable => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "archive-preview-unavailable",
        ),
        ArchiveError::Storage(source) => {
            log::warn!("归档文件操作失败，I/O 类型：{:?}", source.kind());
            (StatusCode::INTERNAL_SERVER_ERROR, "archive-storage-failed")
        }
    };
    api_error(status, ErrorSource::Services, code, error.to_string())
}
