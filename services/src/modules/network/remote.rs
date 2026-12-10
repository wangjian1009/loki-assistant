use std::{
    collections::BTreeMap,
    convert::Infallible,
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Weak},
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::MatchedPath,
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header::AUTHORIZATION,
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use http_body::Frame;
use http_body_util::{BodyExt, Limited};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use tokio::{
    sync::{Notify, OwnedSemaphorePermit, Semaphore},
    time::timeout,
};
use tower::ServiceExt;

use super::{protocol::NetworkError, relay::RelaySession, service::RelayContext};
use crate::{
    http::{
        ResponseBodyLimit,
        error::{ErrorSource, response as api_error},
        sse,
    },
    modules::discover::registry::API_DESCRIPTORS,
};

pub struct RequestContext {
    pub request_id: uuid::Uuid,
    pub peer_id: EndpointId,
}

pub struct QueryParameter {
    pub name: String,
    pub value: String,
}

/// 远程通道分发请求：真实 HTTP 头与原始请求体，SSE 由 Accept 头推导。
pub struct DispatchRequest {
    pub method: Method,
    pub path: String,
    pub query: Vec<QueryParameter>,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}
pub type DispatchFuture = Pin<Box<dyn Future<Output = Response> + Send>>;
pub trait RequestDispatcher: Send + Sync {
    fn dispatch(&self, context: RequestContext, request: DispatchRequest) -> DispatchFuture;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ResponseMode {
    #[default]
    Json,
    Sse,
}

#[derive(Clone)]
pub(crate) struct AuthenticatedPeer(pub(super) EndpointId);

impl AuthenticatedPeer {
    pub(crate) fn endpoint_id(&self) -> EndpointId {
        self.0
    }

    /// 供绕过 HttpDispatcher 的单元测试注入远端身份。
    #[cfg(test)]
    pub(crate) fn for_test(id: EndpointId) -> Self {
        Self(id)
    }
}

const DEVICE_HEADER: HeaderName = HeaderName::from_static("x-loki-device");
const REMOTE_DEVICES_HEADER: HeaderName = HeaderName::from_static("x-loki-remote-devices");
const REQUEST_ID_HEADER: HeaderName = HeaderName::from_static("x-request-id");
/// 绑定路径只在远程通道有意义，loopback 调用因缺少认证扩展返回 401。
const BINDINGS_PATH: &str = "/network/bindings";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 请求体统一上限 4 MiB。
const BODY_LIMIT: usize = 4 * 1024 * 1024;
/// 远程通道的 JSON 响应体上限。
const RESPONSE_BODY_LIMIT: usize = 4 * 1024 * 1024;
/// hyper 请求头缓冲防御上限；手机端另行预检 ≤16 KiB。
const HEADER_BUF_LIMIT: usize = 64 * 1024;

pub(crate) async fn strip_device_headers(mut request: Request<Body>, next: Next) -> Response {
    request.headers_mut().remove(DEVICE_HEADER);
    request.headers_mut().remove(REMOTE_DEVICES_HEADER);
    next.run(request).await
}

use crate::process::Process;

pub(super) struct Gateway {
    dispatcher: Process<Option<Arc<dyn RequestDispatcher>>>,
    policy: Router,
    total: RequestLimits,
    peers: Process<BTreeMap<EndpointId, Weak<RequestLimits>>>,
}

struct RequestLimits {
    json: Arc<Semaphore>,
    sse: Arc<Semaphore>,
}

impl RequestLimits {
    fn new(json: usize, sse: usize) -> Self {
        Self {
            json: Arc::new(Semaphore::new(json)),
            sse: Arc::new(Semaphore::new(sse)),
        }
    }

    fn for_mode(&self, mode: ResponseMode) -> &Arc<Semaphore> {
        match mode {
            ResponseMode::Json => &self.json,
            ResponseMode::Sse => &self.sse,
        }
    }
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gateway")
    }
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    api_error(status, ErrorSource::Services, code, message)
}

fn business_error(reason: NetworkError) -> Response {
    api_error(
        StatusCode::from_u16(reason.status()).unwrap(),
        ErrorSource::Business,
        reason.code(),
        reason.to_string(),
    )
}

fn remote_api_forbidden() -> Response {
    error(
        StatusCode::FORBIDDEN,
        "remote-api-forbidden",
        "此接口仅限电脑本机调用",
    )
}

fn sse_not_supported() -> Response {
    error(
        StatusCode::NOT_ACCEPTABLE,
        "sse-not-supported",
        "此接口不支持 SSE 响应",
    )
}

fn request_too_large() -> Response {
    error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "request-too-large",
        "请求超过大小限制",
    )
}

fn too_many_requests() -> Response {
    error(
        StatusCode::TOO_MANY_REQUESTS,
        "too-many-requests",
        "同时处理的请求过多",
    )
}

impl Gateway {
    pub fn new() -> Self {
        let mut paths: BTreeMap<&str, BTreeMap<&str, (&str, bool)>> = BTreeMap::new();
        for api in API_DESCRIPTORS {
            paths
                .entry(api.path)
                .or_default()
                .insert(api.method, (api.access, api.sse_event.is_some()));
        }
        let mut policy = Router::new().fallback(|| async {
            error(StatusCode::NOT_FOUND, "api-not-found", "未找到接口")
        });
        for (path, methods) in paths {
            policy = policy.route(
                path,
                any(move |method: Method, headers: HeaderMap| {
                    let access = methods
                        .get(method.as_str())
                        .or_else(|| methods.get("ANY"))
                        .copied();
                    let sse = sse::accepts_event_stream(&headers);
                    async move {
                        match access {
                            Some(("paired", false)) if sse => sse_not_supported(),
                            Some(("paired", _)) => StatusCode::NO_CONTENT.into_response(),
                            Some(_) => remote_api_forbidden(),
                            None => error(
                                StatusCode::METHOD_NOT_ALLOWED,
                                "method-not-allowed",
                                "此接口不支持该请求方法",
                            ),
                        }
                    }
                }),
            );
        }
        Self {
            dispatcher: Process::start(None),
            policy,
            total: RequestLimits::new(64, 16),
            peers: Process::start(BTreeMap::new()),
        }
    }

    async fn peer_limit(&self, id: EndpointId) -> Arc<RequestLimits> {
        self.peers
            .call(move |peers| {
                peers.retain(|_, limit| limit.strong_count() > 0);
                if let Some(limit) = peers.get(&id).and_then(Weak::upgrade) {
                    return limit;
                }
                // SSE 限额与 JSON 一致为 8：SSE 许可在整条订阅流存续期间持有，
                // 手机端常驻订阅较多，额度太低会挤占其他订阅请求。
                let limit = Arc::new(RequestLimits::new(8, 8));
                peers.insert(id, Arc::downgrade(&limit));
                limit
            })
            .await
    }
}

impl Gateway {
    pub(super) fn set_dispatcher(&self, dispatcher: Arc<dyn RequestDispatcher>) {
        self.dispatcher
            .post(move |current| *current = Some(dispatcher));
    }
}

/// 把 iroh 双向流的收发两端合并为单条 IO 流，交给 hyper 驱动一次 HTTP/1.1 交换。
/// noq 的 SendStream 丢弃时隐式 finish；响应头超时须显式 reset，故记录超时标志。
struct StreamIo {
    send: SendStream,
    recv: RecvStream,
    timed_out: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for StreamIo {
    fn drop(&mut self) {
        if self.timed_out.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = self.send.reset(1u8.into());
        }
    }
}

impl tokio::io::AsyncRead for StreamIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        // noq 流有同名固有方法，显式走 tokio trait 实现。
        tokio::io::AsyncRead::poll_read(Pin::new(&mut self.recv), cx, buf)
    }
}

impl tokio::io::AsyncWrite for StreamIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(Pin::new(&mut self.send), cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(Pin::new(&mut self.send), cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        tokio::io::AsyncWrite::poll_shutdown(Pin::new(&mut self.send), cx)
    }
}

/// 并发许可附着在响应体上，流式响应写完后才释放名额。
struct GuardedBody {
    inner: Body,
    _permits: (Option<OwnedSemaphorePermit>, Option<OwnedSemaphorePermit>),
}

impl http_body::Body for GuardedBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        http_body::Body::is_end_stream(&self.inner)
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

type Permits = (Option<OwnedSemaphorePermit>, Option<OwnedSemaphorePermit>);

fn guarded(response: Response, permits: Permits) -> Response<GuardedBody> {
    let (parts, body) = response.into_parts();
    Response::from_parts(
        parts,
        GuardedBody {
            inner: body,
            _permits: permits,
        },
    )
}

impl RelayContext {
    pub(super) async fn handle_remote(
        &self,
        session: &Arc<dyn RelaySession>,
        connection: &Connection,
    ) {
        let peer_id = connection.remote_id();
        let limit = self.remote.peer_limit(peer_id).await;
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = connection.closed() => break,
                _ = tasks.join_next(), if !tasks.is_empty() => {},
                stream = connection.accept_bi(), if tasks.len() < 16 => {
                    let Ok((send, recv)) = stream else { break; };
                    let service = self.clone();
                    let session = session.clone();
                    let limit = limit.clone();
                    tasks.spawn(async move {
                        service.handle_http(&session, &limit, peer_id, send, recv).await;
                    });
                }
            }
        }
    }

    /// 每条双向流上跑一次标准 HTTP/1.1 交换；响应头 30 秒未产出则丢弃连接以 reset 该流。
    async fn handle_http(
        &self,
        session: &Arc<dyn RelaySession>,
        limit: &Arc<RequestLimits>,
        peer_id: EndpointId,
        send: SendStream,
        recv: RecvStream,
    ) {
        let responded = Arc::new(Notify::new());
        let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let io = TokioIo::new(StreamIo {
            send,
            recv,
            timed_out: timed_out.clone(),
        });
        let context = self.clone();
        let session = session.clone();
        let limit = limit.clone();
        let notified = responded.clone();
        let service = service_fn(move |request: Request<Incoming>| {
            let context = context.clone();
            let session = session.clone();
            let limit = limit.clone();
            let responded = notified.clone();
            async move {
                let response = context.handle_one(&session, &limit, peer_id, request).await;
                responded.notify_one();
                Ok::<_, Infallible>(response)
            }
        });
        let connection = http1::Builder::new()
            .max_buf_size(HEADER_BUF_LIMIT)
            .serve_connection(io, service);
        tokio::pin!(connection);
        tokio::select! {
            result = &mut connection => {
                if let Err(error) = result {
                    log::debug!("远程 HTTP 流结束：{error}");
                }
            }
            // 超时语义沿用 REQUEST_TIMEOUT：只约束响应头生成，SSE body 流式期间不设整体超时。
            _ = async {
                if timeout(REQUEST_TIMEOUT, responded.notified()).await.is_ok() {
                    std::future::pending::<()>().await;
                }
            } => {
                log::debug!("远程请求 30 秒内未产出响应，reset 该流");
                timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    async fn handle_one(
        &self,
        session: &Arc<dyn RelaySession>,
        limit: &RequestLimits,
        peer_id: EndpointId,
        request: Request<Incoming>,
    ) -> Response<GuardedBody> {
        let (parts, incoming) = request.into_parts();
        let method = parts.method;
        let uri = parts.uri;
        let mut headers = parts.headers;
        let mode = if sse::accepts_event_stream(&headers) {
            ResponseMode::Sse
        } else {
            ResponseMode::Json
        };
        // 诊断头只用于日志，不回显；Host 为客户端合成值，一并忽略。
        let request_id = headers
            .get(REQUEST_ID_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| uuid::Uuid::parse_str(value).ok());
        if let Some(id) = request_id {
            log::debug!("远程请求 {method} {uri} x-request-id={id}");
        }
        // 剥离可伪造的身份头；认证凭据取出后移除，不透传给业务 handler。
        headers.remove(DEVICE_HEADER);
        headers.remove(REMOTE_DEVICES_HEADER);
        let authorization = headers.remove(AUTHORIZATION);

        let body = match Limited::new(incoming, BODY_LIMIT).collect().await {
            Ok(body) => body.to_bytes().to_vec(),
            Err(error) if error.is::<http_body_util::LengthLimitError>() => {
                return guarded(request_too_large(), (None, None));
            }
            Err(_) => {
                return guarded(
                    error(StatusCode::BAD_REQUEST, "invalid-request", "请求体读取失败"),
                    (None, None),
                );
            }
        };

        let total = self.remote.total.for_mode(mode).clone().try_acquire_owned();
        let peer = limit.for_mode(mode).clone().try_acquire_owned();
        let (Ok(total), Ok(peer)) = (total, peer) else {
            return guarded(too_many_requests(), (None, None));
        };
        let permits = (Some(total), Some(peer));

        let path = uri.path();
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.contains(['?', '#', '\\'])
            || path.chars().any(char::is_control)
        {
            return guarded(
                error(StatusCode::BAD_REQUEST, "invalid-request", "接口路径无效"),
                permits,
            );
        }
        let query = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .map(|(name, value)| QueryParameter {
                name: name.into_owned(),
                value: value.into_owned(),
            })
            .collect::<Vec<_>>();
        let context = RequestContext {
            request_id: uuid::Uuid::new_v4(),
            peer_id,
        };

        if method == Method::POST && path == BINDINGS_PATH {
            // 绑定路径特判：免 binding_token 与「已绑定」检查，但要求 relay 会话活跃。
            return guarded(
                self.handle_binding(session, context, headers, query, body)
                    .await,
                permits,
            );
        }

        if let Err(reason) = self.authenticated_peer(session, peer_id).await {
            return guarded(business_error(reason), permits);
        }
        let token = authorization
            .as_ref()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "));
        let Some(token) = token else {
            return guarded(business_error(NetworkError::InvalidBindingToken), permits);
        };
        if let Err(reason) = self.pairings.authenticate(peer_id, token).await {
            return guarded(business_error(reason), permits);
        }

        let mut probe = match Request::builder()
            .method(method.clone())
            .uri(uri.clone())
            .body(Body::empty())
        {
            Ok(probe) => probe,
            Err(_) => {
                return guarded(
                    error(StatusCode::BAD_REQUEST, "invalid-request", "接口路径无效"),
                    permits,
                );
            }
        };
        *probe.headers_mut() = headers.clone();
        let authorized = self.remote.policy.clone().oneshot(probe).await.unwrap();
        if authorized.status() != StatusCode::NO_CONTENT {
            return guarded(authorized, permits);
        }
        let Some(dispatcher) = self.dispatcher().await else {
            return guarded(
                error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "network-not-ready",
                    "服务分发尚未就绪",
                ),
                permits,
            );
        };
        let request = DispatchRequest {
            method,
            path: path.to_owned(),
            query,
            headers,
            body,
        };
        guarded(dispatcher.dispatch(context, request).await, permits)
    }

    async fn handle_binding(
        &self,
        session: &Arc<dyn RelaySession>,
        context: RequestContext,
        headers: HeaderMap,
        query: Vec<QueryParameter>,
        body: Vec<u8>,
    ) -> Response {
        // 沿用 handle_pairing 的会话检查：配置切换后的旧连接不得完成绑定。
        if !self.session_active(session).await {
            return business_error(NetworkError::NotReady);
        }
        let Some(dispatcher) = self.dispatcher().await else {
            return business_error(NetworkError::NotReady);
        };
        dispatcher
            .dispatch(
                context,
                DispatchRequest {
                    method: Method::POST,
                    path: BINDINGS_PATH.to_owned(),
                    query,
                    headers,
                    body,
                },
            )
            .await
    }

    async fn dispatcher(&self) -> Option<Arc<dyn RequestDispatcher>> {
        self.remote
            .dispatcher
            .call(|dispatcher| dispatcher.clone())
            .await
    }
}

pub struct HttpDispatcher {
    router: Arc<dyn Fn() -> Option<Router> + Send + Sync>,
}
impl HttpDispatcher {
    pub fn new(router: impl Fn() -> Option<Router> + Send + Sync + 'static) -> Self {
        Self {
            router: Arc::new(router),
        }
    }
}

async fn authorize_http_route(request: Request<Body>, next: Next) -> Response {
    let Some(path) = request.extensions().get::<MatchedPath>() else {
        return error(StatusCode::NOT_FOUND, "api-not-found", "未找到接口");
    };
    // 校验实际选中的路由，防止动态路径的访问权限被继承到其他 handler。
    let api = API_DESCRIPTORS.iter().find(|api| {
        api.path == path.as_str()
            && api.method == request.method().as_str()
            && matches!(api.access, "paired" | "pairing")
    });
    let Some(api) = api else {
        return remote_api_forbidden();
    };
    // 远程通道请求 SSE 但路由未声明事件类型时拒绝，避免业务返回无法透传的格式。
    if sse::accepts_event_stream(request.headers()) && api.sse_event.is_none() {
        return sse_not_supported();
    }
    next.run(request).await
}

impl RequestDispatcher for HttpDispatcher {
    fn dispatch(&self, context: RequestContext, request: DispatchRequest) -> DispatchFuture {
        let router = self.router.clone();
        Box::pin(async move {
            let Some(router) = router() else {
                return error(
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    "service-closed",
                    "服务已关闭",
                );
            };
            let query = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(request.query.iter().map(|q| (&q.name, &q.value)))
                .finish();
            let uri = if query.is_empty() {
                request.path
            } else {
                format!("{}?{query}", request.path)
            };
            let device = HeaderValue::from_str(&context.peer_id.to_string())
                .expect("Endpoint ID 可以作为 HTTP 请求头值");
            let mut builder = axum::http::Request::builder()
                .method(request.method)
                .uri(uri);
            let headers = builder.headers_mut().expect("构造中的请求头可写");
            *headers = request.headers;
            headers.insert(DEVICE_HEADER, device.clone());
            headers.insert(REMOTE_DEVICES_HEADER, device);
            let mut http = builder.body(axum::body::Body::from(request.body)).unwrap();
            http.extensions_mut().insert(crate::http::RemoteRequest);
            http.extensions_mut()
                .insert(ResponseBodyLimit(RESPONSE_BODY_LIMIT));
            http.extensions_mut()
                .insert(AuthenticatedPeer(context.peer_id));
            // 请求体已在通道层完整收集并限长，axum 层无需再次限制。
            let router = router
                .layer(middleware::from_fn(authorize_http_route))
                .layer(axum::extract::DefaultBodyLimit::disable());
            router.oneshot(http).await.unwrap()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 每个手机的 JSON 与 SSE 并发额度均为 8，第 9 个同类许可获取失败，handle_one 据此返回 429。
    #[tokio::test]
    async fn peer_limit_allows_eight_json_and_eight_sse_requests() {
        let gateway = Gateway::new();
        let limit = gateway
            .peer_limit(iroh::SecretKey::generate().public())
            .await;
        let mut json = Vec::new();
        let mut sse = Vec::new();
        for _ in 0..8 {
            json.push(
                limit
                    .for_mode(ResponseMode::Json)
                    .clone()
                    .try_acquire_owned()
                    .unwrap(),
            );
            sse.push(
                limit
                    .for_mode(ResponseMode::Sse)
                    .clone()
                    .try_acquire_owned()
                    .unwrap(),
            );
        }
        assert!(limit.for_mode(ResponseMode::Json).try_acquire().is_err());
        assert!(limit.for_mode(ResponseMode::Sse).try_acquire().is_err());
    }
}
