use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use loki_services_macros::loki_api;
use uuid::Uuid;

use super::{
    DyService,
    protocol::{Accepted, Download, EncodedImage, Error, Reply, SearchPage, SearchQuery, valid_id},
    service::produce_mp4,
};
use crate::{
    http::error::{ErrorSource, response},
    modules::{
        download::{DownloadOwner, DownloadService, DownloadSource},
        network::remote::AuthenticatedPeer,
    },
};

#[derive(Clone)]
pub(super) struct DyRoutes {
    dy: DyService,
    downloads: DownloadService,
}

impl DyService {
    pub(crate) fn router(&self, downloads: DownloadService) -> Router {
        crate::http::mount_routes(Router::new(), "dy")
            .method_not_allowed_fallback(|| async {
                response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    ErrorSource::Services,
                    "method-not-allowed",
                    "此 dy 接口不支持当前 HTTP 方法。",
                )
            })
            .layer(DefaultBodyLimit::max(8 * 1024))
            .layer(middleware::from_fn(allow_local_clients))
            .layer(middleware::map_response(
                |mut response: Response| async move {
                    response
                        .headers_mut()
                        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    response
                },
            ))
            .with_state(DyRoutes {
                dy: self.clone(),
                downloads,
            })
    }
}

async fn allow_local_clients(request: Request, next: Next) -> Response {
    let headers = request.headers();
    if request.extensions().get::<AuthenticatedPeer>().is_none()
        && (headers.contains_key(header::ORIGIN)
            || headers.contains_key("sec-fetch-site")
            || headers.get(header::HOST).is_some_and(|host| {
                let authority = host
                    .to_str()
                    .ok()
                    .and_then(|host| host.parse::<axum::http::uri::Authority>().ok());
                !authority.is_some_and(|authority| {
                    let host = authority.host().trim_matches(['[', ']']);
                    host.eq_ignore_ascii_case("localhost")
                        || host
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.is_loopback())
                })
            }))
    {
        return response(
            StatusCode::FORBIDDEN,
            ErrorSource::Services,
            "dy-local-only",
            "此 dy 接口仅供本机原生客户端和已配对设备调用。",
        );
    }
    next.run(request).await
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "search",
    method = "GET",
    path = "/dy/search",
    access = "paired",
    summary = "按关键词搜索视频",
    description = "使用电脑上的 Dy 账号返回一页视频和缩略图访问路径。"
)]
async fn search(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    query: Result<Query<SearchQuery>, QueryRejection>,
) -> Result<Json<Reply<SearchPage>>, Response> {
    let Query(query) = query.map_err(|_| invalid_request())?;
    let q = query.q.trim();
    let page = query.page.unwrap_or(1);
    if q.is_empty() || q.len() > 512 || q.chars().any(char::is_control) || page == 0 {
        return Err(invalid_request());
    }
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    let page = service
        .dy
        .search(peer, q.to_owned(), page)
        .await
        .map_err(error_response)?;
    Ok(Json(page.into()))
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "thumbnail",
    method = "GET",
    path = "/dy/thumbnails/{id}",
    access = "paired",
    summary = "获取搜索结果缩略图",
    description = "按搜索结果给出的临时标识获取图片，绑定设备收到 Base64 JSON。"
)]
async fn thumbnail(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    id: Result<Path<Uuid>, PathRejection>,
) -> Result<Response, Response> {
    let Path(id) = id.map_err(|_| invalid_request())?;
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    let image = service
        .dy
        .thumbnail(peer, id)
        .await
        .map_err(error_response)?;
    if peer.is_some() {
        let reply = Reply::from(EncodedImage {
            content_type: image.content_type,
            data_base64: STANDARD.encode(image.data),
        });
        return Ok(Json(reply).into_response());
    }
    Ok((
        [
            (header::CONTENT_TYPE, image.content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        image.data,
    )
        .into_response())
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "download",
    method = "POST",
    path = "/dy/download",
    access = "paired",
    summary = "发起完整视频下载",
    description = "校验当前 Dy 账号权限，返回通用下载标识和完整视频的 HTTPS 地址。"
)]
async fn download(
    State(service): State<DyRoutes>,
    extensions: axum::http::Extensions,
    body: Result<Json<Download>, JsonRejection>,
) -> Result<(StatusCode, Json<Reply<Accepted>>), Response> {
    let Json(Download { id }) = body.map_err(|_| invalid_request())?;
    let video_id = id
        .parse::<u64>()
        .ok()
        .filter(|_| valid_id(&id))
        .ok_or_else(invalid_request)?;
    let owner = DownloadOwner::from_extensions(&extensions);
    let url = service.dy.media(video_id).await.map_err(error_response)?;
    let source_url = url.as_str().to_owned();
    let source = DownloadSource {
        key: format!("dy:{video_id}"),
        filename: format!("{video_id}.mp4"),
        content_type: "video/mp4".to_owned(),
    };
    let download_id = service
        .downloads
        .start(owner, source, move |writer| async move {
            produce_mp4(url, writer).await
        })
        .await
        .map_err(|error| error.into_response())?;
    Ok((
        StatusCode::ACCEPTED,
        Json(
            Accepted {
                download_id,
                source_url,
            }
            .into(),
        ),
    ))
}

fn invalid_request() -> Response {
    response(
        StatusCode::BAD_REQUEST,
        ErrorSource::Services,
        "invalid-request",
        "dy 请求参数无效。",
    )
}

fn error_response(error: Error) -> Response {
    use ErrorSource::{Business, Services};

    let (status, source, code, message) = match error {
        Error::ConfigRequired => (
            StatusCode::SERVICE_UNAVAILABLE,
            Services,
            "dy-config-required",
            "请先在电脑上的配置中心填写 Dy 用户名和密码。",
        ),
        Error::LoginRejected | Error::AuthRequired => (
            StatusCode::BAD_GATEWAY,
            Business,
            "dy-login-rejected",
            "Dy 账号登录失败，请检查电脑上的账号配置。",
        ),
        Error::DownloadForbidden => (
            StatusCode::FORBIDDEN,
            Business,
            "dy-download-forbidden",
            "当前会话没有可下载的完整视频。",
        ),
        Error::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            Services,
            "dy-timeout",
            "Dy 请求超时，请重试。",
        ),
        Error::Upstream => (
            StatusCode::BAD_GATEWAY,
            Business,
            "dy-upstream-error",
            "Dy 上游请求失败，请稍后重试。",
        ),
        Error::ThumbnailMissing => (
            StatusCode::NOT_FOUND,
            Business,
            "dy-thumbnail-not-found",
            "缩略图链接已失效，请重新搜索。",
        ),
        Error::ThumbnailUpstream => (
            StatusCode::BAD_GATEWAY,
            Business,
            "dy-thumbnail-unavailable",
            "暂时无法从图片服务取得缩略图。",
        ),
    };
    response(status, source, code, message)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    use super::*;
    use crate::modules::config::service::ConfigService;

    #[tokio::test]
    async fn download_rejects_invalid_ids_and_browser_requests_without_caching() {
        let service = DyService::new(Arc::new(ConfigService::from_registry()));
        let router = service.router(DownloadService::new());
        for (body, browser, status, code) in [
            (
                r#"{"id":"0"}"#,
                false,
                StatusCode::BAD_REQUEST,
                "invalid-request",
            ),
            (
                r#"{"id":"1"}"#,
                true,
                StatusCode::FORBIDDEN,
                "dy-local-only",
            ),
        ] {
            let mut request =
                Request::post("/dy/download").header(header::CONTENT_TYPE, "application/json");
            if browser {
                request = request.header(header::ORIGIN, "https://example.com");
            }
            let response = router
                .clone()
                .oneshot(request.body(Body::from(body)).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
            let reply: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(reply["error"]["code"], code);
        }
    }
}
