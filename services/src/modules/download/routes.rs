use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::PathRejection},
    http::{Extensions, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
};
use loki_services_macros::loki_api;
use serde::Serialize;
use uuid::Uuid;

use super::{BLOCK_SIZE, Block, DownloadError, DownloadOwner, DownloadService};
use crate::{
    http::error::{ApiError, ErrorSource, response},
    modules::discover::registry::ModuleRegistration,
};

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static DOWNLOAD_MODULE: ModuleRegistration = ModuleRegistration {
    id: "download",
    name: "下载",
    description: "通过本机或配对连接传输业务模块登记的数据块。",
    version: env!("CARGO_PKG_VERSION"),
};

impl DownloadService {
    pub(crate) fn router(&self) -> Router {
        crate::http::mount_routes(Router::new(), "download")
            .method_not_allowed_fallback(|| async {
                response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    ErrorSource::Services,
                    "method-not-allowed",
                    "此下载接口不支持当前 HTTP 方法。",
                )
            })
            .layer(DefaultBodyLimit::max(1024))
            .layer(middleware::map_response(
                |mut response: Response| async move {
                    response
                        .headers_mut()
                        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    response
                },
            ))
            .with_state(self.clone())
    }
}

#[derive(Serialize)]
struct DownloadStatus {
    download_id: Uuid,
    state: &'static str,
    filename: String,
    content_type: String,
    block_size: usize,
    ack_through: Option<u64>,
    total_bytes: Option<u64>,
    idle_expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<ApiError>,
}

#[loki_api(
    module = "download",
    mount = "DownloadService",
    id = "status",
    method = "GET",
    path = "/downloads/{download_id}",
    access = "paired",
    summary = "查询下载状态",
    description = "返回文件名、类型、分块大小、确认进度和下载状态。"
)]
async fn status(
    State(service): State<DownloadService>,
    extensions: Extensions,
    path: Result<Path<Uuid>, PathRejection>,
) -> Result<Json<DownloadStatus>, DownloadError> {
    let Path(download_id) = path.map_err(|_| DownloadError::InvalidRequest)?;
    let owner = DownloadOwner::from_extensions(&extensions);
    let snapshot = service.status(owner, download_id).await?;
    let error = (snapshot.state == "failed").then(|| DownloadError::SourceFailed.detail());
    Ok(Json(DownloadStatus {
        download_id,
        state: snapshot.state,
        filename: snapshot.filename,
        content_type: snapshot.content_type,
        block_size: BLOCK_SIZE,
        ack_through: snapshot.ack_through,
        total_bytes: snapshot.total_bytes,
        idle_expires_at: snapshot.idle_expires_at,
        error,
    }))
}

#[loki_api(
    module = "download",
    mount = "DownloadService",
    id = "blocks-read",
    method = "GET",
    path = "/downloads/{download_id}/blocks/{index}",
    access = "paired",
    summary = "读取下载数据块",
    description = "按序读取下一数据块的原始字节；块未就绪返回 202，下载已完整结束返回 416 并在 Content-Range 头给出总字节数。"
)]
async fn block_read(
    State(service): State<DownloadService>,
    extensions: Extensions,
    path: Result<Path<(Uuid, u64)>, PathRejection>,
) -> Result<Response, DownloadError> {
    let Path((download_id, index)) = path.map_err(|_| DownloadError::InvalidRequest)?;
    let owner = DownloadOwner::from_extensions(&extensions);
    Ok(match service.block(owner, download_id, index).await? {
        Block::Data { bytes } => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response()
        }
        Block::Pending => StatusCode::ACCEPTED.into_response(),
        Block::Completed { total_bytes } => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, format!("bytes */{total_bytes}"))],
        )
            .into_response(),
    })
}

#[loki_api(
    module = "download",
    mount = "DownloadService",
    id = "ack-through",
    method = "PUT",
    path = "/downloads/{download_id}/ack-through/{n}",
    access = "paired",
    summary = "累计确认已接收的数据块",
    description = "确认已完整接收索引不大于 n 的数据块，服务端释放已确认缓存并唤醒生产者；重复确认幂等返回 204。"
)]
async fn ack_through(
    State(service): State<DownloadService>,
    extensions: Extensions,
    path: Result<Path<(Uuid, u64)>, PathRejection>,
) -> Result<StatusCode, DownloadError> {
    let Path((download_id, n)) = path.map_err(|_| DownloadError::InvalidRequest)?;
    let owner = DownloadOwner::from_extensions(&extensions);
    service.ack(owner, download_id, n).await?;
    Ok(StatusCode::NO_CONTENT)
}

impl DownloadError {
    fn properties(self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::InvalidRequest => (
                StatusCode::BAD_REQUEST,
                "invalid-request",
                "下载请求参数无效。",
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "download-not-found",
                "下载不存在、已过期或不可访问。",
            ),
            Self::BlockConflict => (
                StatusCode::CONFLICT,
                "download-block-conflict",
                "数据块已释放，或块号与累计确认不匹配。",
            ),
            Self::ConcurrencyLimit => (
                StatusCode::TOO_MANY_REQUESTS,
                "download-concurrency-limit",
                "下载任务已满，请稍后重试。",
            ),
            Self::SourceFailed => (
                StatusCode::BAD_GATEWAY,
                "download-source-failed",
                "下载数据源读取失败。",
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "download-unavailable",
                "下载服务目前不可用。",
            ),
        }
    }

    fn detail(self) -> ApiError {
        let (_, code, message) = self.properties();
        ApiError {
            source: ErrorSource::Services,
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }
}

impl IntoResponse for DownloadError {
    fn into_response(self) -> Response {
        let (status, code, message) = self.properties();
        let mut error = response(status, ErrorSource::Services, code, message);
        if self == Self::ConcurrencyLimit {
            error
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
        }
        error
    }
}
