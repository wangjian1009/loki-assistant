use crate::{
    actor::Actor,
    error::{InvalidRequestReason, NetworkReason, ResponsError},
    network::{
        HeaderField, Network, QueryParameter, RequestBody, RequestConnection, RequestHandle,
        RequestOptions, ServiceRequest, ServiceResponse,
    },
};
use http::{
    HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, header,
    uri::PathAndQuery,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::oneshot,
    task::{JoinHandle, JoinSet},
};

type HttpResponse = Response<Full<Bytes>>;
pub type HttpDispatch = dyn Fn(u64, &str, &str) -> bool + Send + Sync;
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

pub struct HttpRoutes {
    handlers: Actor<HashMap<String, Arc<HttpRoute>>>,
}

impl Default for HttpRoutes {
    fn default() -> Self {
        Self {
            handlers: Actor::start(HashMap::new(), "loki-http-routes"),
        }
    }
}

struct HttpRoute {
    methods: Vec<Method>,
    allow: String,
    dispatch: Box<HttpDispatch>,
}

impl HttpRoutes {
    pub fn register(
        &self,
        path: &str,
        methods: &[String],
        dispatch: Box<HttpDispatch>,
    ) -> Result<(), String> {
        let path_and_query = path
            .parse::<PathAndQuery>()
            .map_err(|_| "调试 HTTP 路径无效")?;
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.contains(['?', '#'])
            || path_and_query.path() != path
        {
            return Err("调试 HTTP 路径必须是绝对路径".into());
        }
        if path.starts_with("/service/") {
            return Err("路径已由调试 HTTP 服务使用".into());
        }
        if methods.is_empty() {
            return Err("请指定至少一个 HTTP 方法".into());
        }
        let methods = methods
            .iter()
            .map(|method| Method::from_bytes(method.as_bytes()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "调试 HTTP 方法无效")?;
        let allow = methods
            .iter()
            .map(Method::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let route = Arc::new(HttpRoute {
            methods,
            allow,
            dispatch,
        });
        let path = path.to_owned();
        self.handlers
            .call(move |handlers| handlers.insert(path, route));
        Ok(())
    }

    pub fn clear(&self) {
        self.handlers.call(HashMap::clear);
    }

    fn find(&self, path: &str) -> Option<Arc<HttpRoute>> {
        let path = path.to_owned();
        self.handlers
            .call(move |handlers| handlers.get(&path).cloned())
    }
}

pub struct HttpServer {
    pub address: SocketAddr,
    ui: Arc<HttpBridge>,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl HttpServer {
    pub fn start(
        runtime: &tokio::runtime::Handle,
        network: Arc<Network>,
        port: u16,
        routes: Arc<HttpRoutes>,
    ) -> std::io::Result<Self> {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let _runtime = runtime.enter();
        let listener = TcpListener::from_std(listener)?;
        let ui = Arc::new(HttpBridge {
            routes,
            pending: Actor::start(HashMap::new(), "loki-http-pending"),
        });
        let (shutdown, stopped) = oneshot::channel();
        let task = runtime.spawn(serve(listener, network, ui.clone(), stopped));
        Ok(Self {
            address,
            ui,
            shutdown: Some(shutdown),
            task,
        })
    }

    pub fn is_running(&self) -> bool {
        self.shutdown.is_some() && !self.task.is_finished()
    }

    pub fn respond(&self, id: u64, status: u16, body: &str) {
        if let Some(sender) = self.ui.pending.call(move |pending| pending.remove(&id)) {
            let status = StatusCode::from_u16(status)
                .ok()
                .filter(|status| !status.is_informational() && status.as_u16() < 600);
            let response = match (status, serde_json::from_str::<Value>(body)) {
                (Some(status), Ok(body)) => json_response(status, body),
                _ => error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internalError",
                    "界面响应格式无效",
                ),
            };
            let _ = sender.send(response);
        }
    }

    pub fn begin_stop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }

    pub async fn stop(mut self) {
        self.begin_stop();
        let _ = (&mut self.task).await;
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    listener: TcpListener,
    network: Arc<Network>,
    ui: Arc<HttpBridge>,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break,
            _ = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept(), if connections.len() < 32 => {
                let Ok((stream, _)) = accepted else { break };
                let network = network.clone();
                let ui = ui.clone();
                connections.spawn(async move {
                    let handler = service_fn(move |request| request_http(request, network.clone(), ui.clone()));
                    let _ = http1::Builder::new()
                        .keep_alive(false)
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5))
                        .serve_connection(TokioIo::new(stream), handler)
                        .await;
                });
            }
        }
    }
    drop(listener);
    connections.shutdown().await;
}

async fn request_http(
    request: Request<Incoming>,
    network: Arc<Network>,
    ui: Arc<HttpBridge>,
) -> Result<HttpResponse, Infallible> {
    let path = request.uri().path().to_owned();
    let response = if let Some(path) = path
        .strip_prefix("/service/")
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
    {
        // 透传调试：任意方法、请求头与原始请求体都转发给电脑，响应原样返回。
        let (parts, body) = request.into_parts();
        let body = match read_raw_body(body, &parts.method).await {
            Ok(body) => body,
            Err(response) => return Ok(response),
        };
        let query = ServiceRequest {
            method: parts.method,
            path: format!("/{path}"),
            query: url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
                .map(|(name, value)| QueryParameter {
                    name: name.into_owned(),
                    value: value.into_owned(),
                })
                .collect(),
            headers: forward_headers(&parts.headers),
            body,
        };
        query_service(&network, query).await
    } else if let Some(route) = ui.routes.find(&path) {
        if route.methods.contains(request.method()) {
            let method = request.method().clone();
            match read_body(request).await {
                Ok(body) => ui.request(&route, method.as_str(), &body).await,
                Err(response) => response,
            }
        } else {
            method_not_allowed(&route.allow)
        }
    } else {
        error(StatusCode::NOT_FOUND, "notFound", "接口不存在")
    };
    Ok(response)
}

async fn read_body(request: Request<Incoming>) -> Result<String, HttpResponse> {
    if matches!(*request.method(), Method::GET | Method::HEAD) {
        return Ok(String::new());
    }
    let body = tokio::time::timeout(
        Duration::from_secs(5),
        Limited::new(request.into_body(), 8192).collect(),
    )
    .await;
    match body {
        Ok(Ok(body)) => String::from_utf8(body.to_bytes().to_vec()).map_err(|_| {
            error(
                StatusCode::BAD_REQUEST,
                "invalidInput",
                "请求体必须为 UTF-8",
            )
        }),
        Ok(Err(failure)) if failure.is::<http_body_util::LengthLimitError>() => Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalidInput",
            "请求过大",
        )),
        Ok(Err(_)) => Err(error(
            StatusCode::BAD_REQUEST,
            "invalidInput",
            "读取请求体失败",
        )),
        Err(_) => Err(error(
            StatusCode::REQUEST_TIMEOUT,
            "unavailable",
            "读取请求体超时",
        )),
    }
}

async fn query_service(network: &Network, request: ServiceRequest<RequestBody>) -> HttpResponse {
    let (sender, receiver) = oneshot::channel();
    let _cancel = CancelOnDrop(network.request_raw_for(
        None,
        request,
        RequestOptions::default(),
        RequestConnection::Dial,
        move |result| {
            let response = match result {
                Ok(response) => passthrough_response(response),
                Err(failure) => request_error(failure),
            };
            let _ = sender.send(response);
        },
    ));
    receiver.await.unwrap_or_else(|_| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "服务请求已停止",
        )
    })
}

/// 逐跳头与成帧头由本地 hyper 管理，不转发给电脑。
const HOP_BY_HOP_HEADERS: [&str; 10] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
    "content-length",
];

fn forward_headers(headers: &HeaderMap) -> Vec<HeaderField> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            if HOP_BY_HOP_HEADERS.contains(&name.as_str()) {
                return None;
            }
            Some(HeaderField {
                name: name.as_str().to_owned(),
                value: value.to_str().ok()?.to_owned(),
            })
        })
        .collect()
}

/// 读取原始请求体（4 MiB 限额内）；GET/HEAD 无请求体。
async fn read_raw_body(
    body: Incoming,
    method: &Method,
) -> Result<Option<RequestBody>, HttpResponse> {
    if matches!(*method, Method::GET | Method::HEAD) {
        return Ok(None);
    }
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        Limited::new(body, 4_194_304).collect(),
    )
    .await;
    match result {
        Ok(Ok(body)) => Ok(Some(RequestBody::Raw(body.to_bytes().to_vec()))),
        Ok(Err(failure)) if failure.is::<http_body_util::LengthLimitError>() => Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalidInput",
            "请求过大",
        )),
        Ok(Err(_)) => Err(error(
            StatusCode::BAD_REQUEST,
            "invalidInput",
            "读取请求体失败",
        )),
        Err(_) => Err(error(
            StatusCode::REQUEST_TIMEOUT,
            "unavailable",
            "读取请求体超时",
        )),
    }
}

/// 把电脑的原始响应（状态、响应头、正文）原样透传给本地调试调用者。
fn passthrough_response(response: ServiceResponse<Vec<u8>>) -> HttpResponse {
    let mut builder = Response::builder().status(response.status);
    for field in &response.headers {
        if HOP_BY_HOP_HEADERS.contains(&field.name.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(field.name.as_bytes()),
            HeaderValue::from_str(&field.value),
        ) {
            builder = builder.header(name, value);
        }
    }
    builder
        .body(Full::new(Bytes::from(response.data)))
        .unwrap_or_else(|_| error(StatusCode::BAD_GATEWAY, "unavailable", "电脑响应无法透传"))
}

fn request_error(failure: ResponsError) -> HttpResponse {
    let status = match &failure {
        ResponsError::NotConfigured(_) => StatusCode::SERVICE_UNAVAILABLE,
        ResponsError::NotBound(_) => StatusCode::FORBIDDEN,
        ResponsError::Cancelled(_) => StatusCode::SERVICE_UNAVAILABLE,
        ResponsError::Services(failure) => {
            StatusCode::from_u16(failure.status).unwrap_or(StatusCode::BAD_GATEWAY)
        }
        ResponsError::Network(failure) => match failure.reason {
            NetworkReason::ConnectTimeout | NetworkReason::RequestTimeout => {
                StatusCode::GATEWAY_TIMEOUT
            }
            _ => StatusCode::BAD_GATEWAY,
        },
        ResponsError::InvalidRequest(failure)
            if failure.reason == InvalidRequestReason::RequestTooLarge =>
        {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        ResponsError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
    };
    let body = serde_json::to_value(failure).expect("请求错误可序列化为 JSON");
    json_response(status, body)
}

struct CancelOnDrop(RequestHandle);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct HttpBridge {
    routes: Arc<HttpRoutes>,
    pending: Actor<HashMap<u64, oneshot::Sender<HttpResponse>>>,
}

impl HttpBridge {
    async fn request(&self, route: &HttpRoute, method: &str, body: &str) -> HttpResponse {
        let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.call(move |pending| pending.insert(id, sender));
        let _cleanup = PendingResponse { bridge: self, id };
        if (route.dispatch)(id, method, body) {
            if let Ok(Ok(response)) = tokio::time::timeout(Duration::from_secs(15), receiver).await
            {
                return response;
            }
        }
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "主窗口尚未就绪或请求超时",
        )
    }
}

struct PendingResponse<'a> {
    bridge: &'a HttpBridge,
    id: u64,
}
impl Drop for PendingResponse<'_> {
    fn drop(&mut self) {
        let id = self.id;
        self.bridge.pending.post(move |pending| {
            pending.remove(&id);
        });
    }
}

fn method_not_allowed(allowed: &str) -> HttpResponse {
    let mut response = error(
        StatusCode::METHOD_NOT_ALLOWED,
        "invalidInput",
        "不支持此请求方法",
    );
    response.headers_mut().insert(
        header::ALLOW,
        header::HeaderValue::from_str(allowed).expect("已验证的 HTTP 方法"),
    );
    response
}

fn error(status: StatusCode, code: &str, message: &str) -> HttpResponse {
    json_response(status, json!({"error": {"code": code, "message": message}}))
}

fn json_response(status: StatusCode, body: Value) -> HttpResponse {
    if status == StatusCode::NO_CONTENT || status == StatusCode::RESET_CONTENT {
        let mut response = Response::new(Full::new(Bytes::new()));
        *response.status_mut() = status;
        return response;
    }
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}
