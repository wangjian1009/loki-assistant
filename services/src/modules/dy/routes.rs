use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
};
use loki_services_macros::loki_api;
use uuid::Uuid;

use super::{
    DyService,
    protocol::{
        Accepted, CreateDownload, Error, PageQuery, SearchPage, SearchQuery, SessionCreated,
        valid_id,
    },
};
use crate::{
    http::{
        error::{ErrorSource, response},
        segment::{RangeError, binary_segment},
    },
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
    // 播放页脚本需要同源 POST 创建播放会话；其余浏览器写入请求仍然禁止。
    let path = request.uri().path();
    let media_request = match *request.method() {
        Method::GET | Method::HEAD => path.starts_with("/dy/media/"),
        Method::POST => path.starts_with("/dy/media/") && path.ends_with("/sessions"),
        _ => false,
    };
    media_request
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
) -> Result<Json<SearchPage>, Response> {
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
    Ok(Json(page))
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
) -> Result<Json<SearchPage>, Response> {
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
    Ok(Json(page))
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "thumbnail",
    method = "GET",
    path = "/dy/media/{id}/thumb",
    access = "paired",
    summary = "获取搜索结果缩略图",
    description = "按视频 ID 获取封面，本机和已配对设备均返回原始图片字节。"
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
    description = "返回 HTML 页面，页面脚本创建播放会话后加载本机 HLS 播放列表。"
)]
async fn watch(id: Result<Path<String>, PathRejection>) -> Result<Response, Response> {
    let Path(id) = id.map_err(|_| invalid_request())?;
    let id = parse_id(&id)?;

    let page = format!(
        "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Dy 视频</title>\
         <style>body{{margin:0;background:#141414;display:grid;place-items:center;min-height:100vh}}video{{max-width:100%;max-height:100vh;width:1100px}}</style>\
         <video id=\"player\" controls playsinline poster=\"/dy/media/{id}/thumb\" aria-label=\"Dy 视频\">浏览器无法播放此 HLS 视频。</video>\
         <script>fetch(\"/dy/media/{id}/sessions\",{{method:\"POST\"}}).then(function(reply){{if(!reply.ok){{throw new Error(reply.status)}}return reply.json()}}).then(function(created){{document.getElementById(\"player\").src=\"/dy/media/{id}/sessions/\"+created.session_id+\"/index.m3u8\"}}).catch(function(error){{console.error(\"创建播放会话失败\",error)}})</script></html>"
    );
    Ok(([
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; media-src 'self'; img-src 'self'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ], Html(page)).into_response())
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "create-playback-session",
    method = "POST",
    path = "/dy/media/{id}/sessions",
    access = "paired",
    summary = "创建视频播放会话",
    description = "校验当前 Dy 账号权限并创建播放会话，返回会话标识；播放列表和分片经此会话读取。"
)]
async fn create_playback_session(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let Path(id) = id.map_err(|_| invalid_request())?;
    let video_id = parse_id(&id)?;
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    let session_id = service
        .dy
        .create_session(peer, video_id)
        .await
        .map_err(error_response)?;
    Ok((
        StatusCode::CREATED,
        [(
            header::LOCATION,
            format!("/dy/media/{video_id}/sessions/{session_id}"),
        )],
        Json(SessionCreated { session_id }),
    )
        .into_response())
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "playlist",
    method = "GET",
    path = "/dy/media/{id}/sessions/{session_id}/index.m3u8",
    access = "paired",
    summary = "读取播放会话的 HLS 列表",
    description = "返回会话对应的 m3u8 原始文本，段路径指向本服务的分片接口。"
)]
async fn playlist(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    path: Result<Path<(String, Uuid)>, PathRejection>,
) -> Result<Response, Response> {
    let Path((id, session)) = path.map_err(|_| invalid_request())?;
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    let playlist = service
        .dy
        .playlist(peer, parse_id(&id)?, session)
        .await
        .map_err(error_response)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/vnd.apple.mpegurl"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        playlist,
    )
        .into_response())
}

#[loki_api(
    module = "dy",
    mount = "DyRoutes",
    id = "segment",
    method = "GET",
    path = "/dy/media/{id}/sessions/{session_id}/segments/{segment}",
    access = "paired",
    summary = "获取已解密的 HLS 分片",
    description = "分片名称为从零开始的序号加 .ts。返回 video/mp2t 原始字节，支持标准 HTTP Range，本机和已配对设备一致。"
)]
async fn segment(
    State(service): State<DyRoutes>,
    peer: Option<Extension<AuthenticatedPeer>>,
    path: Result<Path<(String, Uuid, String)>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let Path((id, session, segment)) = path.map_err(|_| invalid_request())?;
    let index = segment
        .strip_suffix(".ts")
        .filter(|index| index.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|index| index.parse::<usize>().ok())
        .ok_or_else(invalid_request)?;
    let peer = peer.map(|Extension(peer)| peer.endpoint_id());
    let data = service
        .dy
        .segment(peer, parse_id(&id)?, session, index)
        .await
        .map_err(error_response)?;
    binary_segment(
        "video/mp2t",
        data,
        headers.get(header::RANGE),
        RangeError {
            code: "dy-range-not-satisfiable",
            message: "请求的数据范围超出分片长度。",
        },
    )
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
    id = "create-download",
    method = "POST",
    path = "/dy/downloads",
    access = "paired",
    summary = "发起完整视频下载",
    description = "校验当前 Dy 账号权限，返回通用下载标识，Location 头指向下载状态接口。"
)]
async fn create_download(
    State(service): State<DyRoutes>,
    extensions: axum::http::Extensions,
    body: Result<Json<CreateDownload>, JsonRejection>,
) -> Result<Response, Response> {
    let Json(CreateDownload { video_id }) = body.map_err(|_| invalid_request())?;
    let video_id = parse_id(&video_id)?;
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
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, format!("/downloads/{download_id}"))],
        Json(Accepted { download_id }),
    )
        .into_response())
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
    async fn playback_creates_sessions_and_serves_decrypted_ranges() {
        let fixture = tempfile::tempdir().unwrap();
        let (service, expected, task) = DyService::playback_fixture(fixture.path()).await;
        let app = service.router(DownloadService::new());
        let get = |path: &str| Request::get(path).header(header::HOST, "127.0.0.1:47321");
        let post = |path: &str| Request::post(path).header(header::HOST, "127.0.0.1:47321");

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
        let page = String::from_utf8_lossy(&page);
        assert!(page.contains("fetch(\"/dy/media/123/sessions\",{method:\"POST\"})"));
        assert!(!page.contains("/dy/media/123/index.m3u8"));

        // 旧的 GET 创建会话路由已删除。
        let response = app
            .clone()
            .oneshot(get("/dy/media/123/index.m3u8").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // 跨站浏览器请求不得创建会话。
        let response = app
            .clone()
            .oneshot(
                post("/dy/media/123/sessions")
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = app
            .clone()
            .oneshot(post("/dy/media/123/sessions").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let location_header = response.headers()[header::LOCATION].clone();
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        let created: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(created.get("api_version").is_none());
        let session_id = created["session_id"].as_str().unwrap().to_owned();
        let location = format!("/dy/media/123/sessions/{session_id}");
        assert_eq!(location_header, location);

        let response = app
            .clone()
            .oneshot(
                get(&format!("{location}/index.m3u8"))
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        // 会话与视频不匹配时返回 404。
        let response = app
            .clone()
            .oneshot(
                get(&format!("/dy/media/124/sessions/{session_id}/index.m3u8"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = app
            .clone()
            .oneshot(
                get(&format!("{location}/index.m3u8"))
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
        assert!(path.starts_with(&format!("{location}/segments/")));

        // 旧 offset/length 查询参数被忽略，无 Range 时返回全量分片。
        let response = app
            .clone()
            .oneshot(
                get(&format!("{path}?offset=188&length=6"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(
            to_bytes(response.into_body(), expected.len())
                .await
                .unwrap()
                .as_ref(),
            &expected[..]
        );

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
            .clone()
            .oneshot(
                get(path)
                    .header(header::RANGE, "bytes=999999-")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            response.headers()[header::CONTENT_RANGE],
            format!("bytes */{}", expected.len())
        );
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["error"]["code"], "dy-range-not-satisfiable");
        task.abort();
    }

    #[tokio::test]
    async fn download_rejects_invalid_ids_and_browser_requests_without_caching() {
        let service = DyService::new(Arc::new(ConfigService::from_registry()));
        let router = service.router(DownloadService::new());
        for (path, body, browser, status, code) in [
            (
                "/dy/downloads",
                r#"{"video_id":"0"}"#,
                false,
                StatusCode::BAD_REQUEST,
                "invalid-request",
            ),
            (
                "/dy/downloads",
                r#"{"video_id":"1","id":"1"}"#,
                false,
                StatusCode::BAD_REQUEST,
                "invalid-request",
            ),
            (
                "/dy/downloads",
                r#"{"video_id":"1"}"#,
                true,
                StatusCode::FORBIDDEN,
                "dy-local-only",
            ),
            (
                "/dy/download",
                r#"{"video_id":"1"}"#,
                false,
                StatusCode::NOT_FOUND,
                "",
            ),
        ] {
            let mut request = Request::post(path).header(header::CONTENT_TYPE, "application/json");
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
            if code.is_empty() {
                continue;
            }
            let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
            let reply: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(reply["error"]["code"], code);
        }
    }
}
