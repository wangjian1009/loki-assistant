use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use loki_services_macros::loki_api;
use uuid::Uuid;

use super::{
    DyService,
    protocol::{
        Accepted, Download, EncodedImage, Error, PageQuery, PlaylistReply, Reply, SearchPage,
        SearchQuery, SegmentQuery, SegmentReply, valid_id,
    },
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
    if request.extensions().get::<AuthenticatedPeer>().is_none() && !local_client_allowed(&request)
    {
        return response(
            StatusCode::FORBIDDEN,
            ErrorSource::Services,
            "dy-local-only",
            "此 dy 接口仅供本机或具有访问权限的已配对设备调用。",
        );
    }
    next.run(request).await
}

fn local_client_allowed(request: &Request) -> bool {
    let headers = request.headers();
    let host = headers.get(header::HOST);
    let authority = host
        .and_then(|host| host.to_str().ok())
        .and_then(|host| host.parse::<Authority>().ok());
    if host.is_some() && !authority.as_ref().is_some_and(loopback) {
        return false;
    }

    let origin = headers.get(header::ORIGIN);
    let fetch_site = headers.get("sec-fetch-site");
    if origin.is_none() && fetch_site.is_none() {
        return true;
    }
    let Some(authority) = authority else {
        return false;
    };
    matches!(*request.method(), Method::GET | Method::HEAD)
        && request.uri().path().starts_with("/dy/media/")
        && fetch_site.is_none_or(|value| value == "same-origin" || value == "none")
        && origin.is_none_or(|origin| {
            origin
                .to_str()
                .is_ok_and(|origin| origin.eq_ignore_ascii_case(&format!("http://{authority}")))
        })
}

fn loopback(authority: &Authority) -> bool {
    let host = authority.host().trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "search",
    method = "GET",
    path = "/dy/search",
    access = "paired",
    summary = "按关键词搜索视频",
    description = "使用电脑上的 Dy 账号返回一页视频。"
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
    id = "author-videos",
    method = "GET",
    path = "/dy/authors/{author_id}/videos",
    access = "paired",
    summary = "分页读取博主视频",
    description = "按博主 ID 从 Dy 读取一页视频。"
)]
async fn author_videos(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Json<Reply<SearchPage>>, Response> {
    let Path(author_id) = path.map_err(|_| invalid_request())?;
    let Query(query) = query.map_err(|_| invalid_request())?;
    let page = query.page.unwrap_or(1);
    if page == 0 {
        return Err(invalid_request());
    }
    let author_id = parse_id(&author_id)?;
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    let page = service
        .dy
        .author_videos(peer, author_id, page)
        .await
        .map_err(error_response)?;
    Ok(Json(page.into()))
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "thumbnail",
    method = "GET",
    path = "/dy/media/{id}/thumb",
    access = "paired",
    summary = "获取搜索结果缩略图",
    description = "按视频 ID 获取封面，绑定设备收到 Base64 JSON。"
)]
async fn thumbnail(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let Path(id) = id.map_err(|_| invalid_request())?;
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    let image = service
        .dy
        .thumbnail(peer, parse_id(&id)?)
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
    id = "watch",
    method = "GET",
    path = "/dy/media/{id}/watch",
    access = "local",
    summary = "打开本机视频播放页",
    description = "返回使用本机 HLS 播放列表的 HTML 页面。"
)]
async fn watch(id: Result<Path<String>, PathRejection>) -> Result<Response, Response> {
    let Path(id) = id.map_err(|_| invalid_request())?;
    let id = parse_id(&id)?;

    let page = format!(
        "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Dy 视频</title>\
         <style>body{{margin:0;background:#141414;display:grid;place-items:center;min-height:100vh}}video{{max-width:100%;max-height:100vh;width:1100px}}</style>\
         <video controls playsinline poster=\"/dy/media/{id}/thumb\" src=\"/dy/media/{id}/index.m3u8\" aria-label=\"Dy 视频\">浏览器无法播放此 HLS 视频。</video></html>"
    );
    Ok(([
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; media-src 'self'; img-src 'self'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ], Html(page)).into_response())
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "playlist",
    method = "GET",
    path = "/dy/media/{id}/index.m3u8",
    access = "paired",
    summary = "创建视频播放会话",
    description = "返回 HLS 播放列表。本机收到 m3u8 文本，配对设备收到 JSON。"
)]
async fn playlist(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let Path(id) = id.map_err(|_| invalid_request())?;
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    let playlist = service
        .dy
        .playlist(peer, parse_id(&id)?)
        .await
        .map_err(error_response)?;
    if peer.is_some() {
        return Ok(Json(Reply::from(PlaylistReply { playlist })).into_response());
    }
    Ok((
        [
            (header::CONTENT_TYPE, "application/vnd.apple.mpegurl"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        playlist,
    )
        .into_response())
}

const PAIRED_CHUNK_SIZE: usize = 512 * 1024;

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "segment",
    method = "GET",
    path = "/dy/media/{id}/sessions/{session_id}/segments/{segment}",
    access = "paired",
    summary = "获取已解密的 HLS 分片",
    description = "分片名称为从零开始的序号加 .ts。本机支持 HTTP Range，已配对设备按 offset 和 length 取 Base64 JSON。"
)]
async fn segment(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    path: Result<Path<(String, Uuid, String)>, PathRejection>,
    query: Result<Query<SegmentQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let Path((id, session, segment)) = path.map_err(|_| invalid_request())?;
    let index = segment
        .strip_suffix(".ts")
        .filter(|index| index.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|index| index.parse::<usize>().ok())
        .ok_or_else(invalid_request)?;
    let Query(query) = query.map_err(|_| invalid_request())?;
    let length = query.length.unwrap_or(PAIRED_CHUNK_SIZE);
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    if peer.is_some() && !(1..=PAIRED_CHUNK_SIZE).contains(&length) {
        return Err(invalid_request());
    }
    let data = service
        .dy
        .segment(peer, parse_id(&id)?, session, index)
        .await
        .map_err(error_response)?;
    if peer.is_some() {
        let offset = query.offset.unwrap_or(0);
        if offset >= data.len() {
            return Err(invalid_range(data.len()));
        }
        let end = offset.saturating_add(length).min(data.len());
        return Ok(Json(Reply::from(SegmentReply {
            data_base64: STANDARD.encode(&data[offset..end]),
            total_bytes: data.len(),
            offset,
        }))
        .into_response());
    }
    binary_segment(data, headers.get(header::RANGE))
}

fn binary_segment(data: Bytes, range: Option<&HeaderValue>) -> Result<Response, Response> {
    let headers = [
        (header::CONTENT_TYPE, "video/mp2t"),
        (header::ACCEPT_RANGES, "bytes"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    let Some(range) = range else {
        return Ok((headers, data).into_response());
    };
    let total = data.len();
    let (start, end) = range
        .to_str()
        .ok()
        .and_then(|value| byte_range(value, total))
        .ok_or_else(|| invalid_range(total))?;
    Ok((
        StatusCode::PARTIAL_CONTENT,
        headers,
        [(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}"),
        )],
        data.slice(start..=end),
    )
        .into_response())
}

fn byte_range(value: &str, total: usize) -> Option<(usize, usize)> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let last = total.checked_sub(1)?;
    if start.is_empty() {
        let count = end.parse::<usize>().ok()?;
        return (count > 0).then(|| (total.saturating_sub(count), last));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        last
    } else {
        end.parse::<usize>().ok()?.min(last)
    };
    (start <= end).then_some((start, end))
}

fn invalid_range(total: usize) -> Response {
    let mut reply = response(
        StatusCode::RANGE_NOT_SATISFIABLE,
        ErrorSource::Services,
        "dy-range-not-satisfiable",
        "请求的数据范围超出分片长度。",
    );
    let value = HeaderValue::from_str(&format!("bytes */{total}")).unwrap();
    reply.headers_mut().insert(header::CONTENT_RANGE, value);
    reply
}

fn parse_id(value: &str) -> Result<u64, Response> {
    value
        .parse::<u64>()
        .ok()
        .filter(|_| valid_id(value))
        .ok_or_else(invalid_request)
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "download",
    method = "POST",
    path = "/dy/download",
    access = "paired",
    summary = "发起完整视频下载",
    description = "校验当前 Dy 账号权限，返回通用下载标识。"
)]
async fn download(
    State(service): State<DyRoutes>,
    extensions: axum::http::Extensions,
    body: Result<Json<Download>, JsonRejection>,
) -> Result<(StatusCode, Json<Reply<Accepted>>), Response> {
    let Json(Download { id }) = body.map_err(|_| invalid_request())?;
    let video_id = parse_id(&id)?;
    let owner = DownloadOwner::from_extensions(&extensions);
    let url = service.dy.media(video_id).await.map_err(error_response)?;
    let source = DownloadSource {
        key: format!("dy:{video_id}"),
        filename: format!("{video_id}.mp4"),
        content_type: "video/mp4".to_owned(),
    };
    let dy = service.dy;
    let download_id = service
        .downloads
        .start(owner, source, move |writer| async move {
            dy.produce_mp4(url, writer).await
        })
        .await
        .map_err(|error| error.into_response())?;
    Ok((StatusCode::ACCEPTED, Json(Accepted { download_id }.into())))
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
            "此视频没有可用的封面。",
        ),
        Error::ThumbnailUpstream => (
            StatusCode::BAD_GATEWAY,
            Business,
            "dy-thumbnail-unavailable",
            "暂时无法从图片服务取得缩略图。",
        ),
        Error::PlaybackMissing => (
            StatusCode::NOT_FOUND,
            Services,
            "dy-playback-not-found",
            "播放会话或视频分片已失效，请重新打开视频。",
        ),
        Error::PlaybackBusy => (
            StatusCode::SERVICE_UNAVAILABLE,
            Services,
            "dy-playback-busy",
            "播放服务繁忙，请稍后重试。",
        ),
        Error::PlaybackUnsupported => (
            StatusCode::BAD_GATEWAY,
            Business,
            "dy-playback-unsupported",
            "上游视频使用了当前播放接口不支持的 HLS 格式。",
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
    async fn author_videos_rejects_invalid_ids_and_pages() {
        let service = DyService::new(Arc::new(ConfigService::from_registry()));
        let router = service.router(DownloadService::new());
        for path in [
            "/dy/authors/0/videos",
            "/dy/authors/abc/videos",
            "/dy/authors/456/videos?page=0",
            "/dy/authors/456/videos?page=invalid",
        ] {
            let request = Request::get(path).body(Body::empty()).unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
            let reply: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(reply["error"]["code"], "invalid-request");
        }
    }

    #[tokio::test]
    async fn playback_rewrites_a_protected_playlist_and_serves_decrypted_ranges() {
        let fixture = tempfile::tempdir().unwrap();
        let (service, expected, task) = DyService::playback_fixture(fixture.path()).await;
        let app = service.router(DownloadService::new());
        let get = |path: &str| Request::get(path).header(header::HOST, "127.0.0.1:47321");

        let response = app
            .clone()
            .oneshot(
                get("/dy/media/123/watch")
                    .header("sec-fetch-site", "none")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page = to_bytes(response.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&page).contains("/dy/media/123/index.m3u8"));

        let response = app
            .clone()
            .oneshot(
                get("/dy/media/123/index.m3u8")
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = app
            .clone()
            .oneshot(
                get("/dy/media/123/index.m3u8")
                    .header("sec-fetch-site", "same-origin")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/vnd.apple.mpegurl"
        );
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let manifest = std::str::from_utf8(&bytes).unwrap();
        assert!(!manifest.contains("#EXT-X-KEY"));
        assert!(!manifest.contains("media.tjyyjk.cn"));
        let path = manifest
            .lines()
            .find(|line| line.starts_with("/dy/"))
            .unwrap();
        let response = app
            .clone()
            .oneshot(
                get(path)
                    .header(header::RANGE, "bytes=188-193")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers()[header::CONTENT_RANGE],
            format!("bytes 188-193/{}", expected.len())
        );
        assert_eq!(
            to_bytes(response.into_body(), 188).await.unwrap().as_ref(),
            &expected[188..194]
        );

        let wrong_video = path.replacen("/123/", "/124/", 1);
        let response = app
            .clone()
            .oneshot(get(&wrong_video).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .oneshot(
                get(path)
                    .header(header::RANGE, "bytes=999999-")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        task.abort();
    }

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
