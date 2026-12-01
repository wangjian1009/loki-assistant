use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, State,
        rejection::{JsonRejection, PathRejection},
    },
    http::{Extensions, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use loki_services_macros::loki_api;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{BLOCK_SIZE, Block, DownloadError, DownloadOwner, DownloadService};
use crate::{
    http::error::{API_VERSION, ApiError, ErrorSource, response},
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
    api_version: &'static str,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockRequest {
    block_index: u64,
    ack_through: Option<u64>,
}

#[derive(Serialize)]
struct BlockResponse {
    api_version: &'static str,
    download_id: Uuid,
    block_index: u64,
    #[serde(flatten)]
    data: BlockData,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum BlockData {
    Block {
        ack_through: Option<u64>,
        byte_count: usize,
        data_base64: String,
    },
    Pending {
        ack_through: Option<u64>,
    },
    Completed {
        ack_through: Option<u64>,
        total_bytes: u64,
    },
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
        api_version: API_VERSION,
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
    id = "blocks",
    method = "POST",
    path = "/downloads/{download_id}/blocks",
    access = "paired",
    summary = "读取下载数据块",
    description = "读取下一块并确认此前已写入的连续数据，确认后释放对应缓存。"
)]
async fn blocks(
    State(service): State<DownloadService>,
    extensions: Extensions,
    path: Result<Path<Uuid>, PathRejection>,
    body: Result<Json<BlockRequest>, JsonRejection>,
) -> Result<Response, DownloadError> {
    let Path(download_id) = path.map_err(|_| DownloadError::InvalidRequest)?;
    let Json(body) = body.map_err(|_| DownloadError::InvalidRequest)?;
    let owner = DownloadOwner::from_extensions(&extensions);
    let (status, data) = match service
        .block(owner, download_id, body.block_index, body.ack_through)
        .await?
    {
        Block::Data { ack_through, bytes } => (
            StatusCode::OK,
            BlockData::Block {
                ack_through,
                byte_count: bytes.len(),
                data_base64: STANDARD.encode(&*bytes),
            },
        ),
        Block::Pending { ack_through } => {
            (StatusCode::ACCEPTED, BlockData::Pending { ack_through })
        }
        Block::Completed {
            ack_through,
            total_bytes,
        } => (
            StatusCode::OK,
            BlockData::Completed {
                ack_through,
                total_bytes,
            },
        ),
    };
    Ok((
        status,
        Json(BlockResponse {
            api_version: API_VERSION,
            download_id,
            block_index: body.block_index,
            data,
        }),
    )
        .into_response())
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
