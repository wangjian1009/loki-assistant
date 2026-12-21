use futures_util::future::BoxFuture;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    client::conn::http1 as client_http1,
};
use hyper_util::rt::TokioIo;
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, SecretKey, Watcher,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
};
use uuid::Uuid;

const SERVICES_ALPN: &[u8] = b"loki-assistant/services/1";
/// 合成 Host 头；服务端忽略其取值。
const SYNTHETIC_HOST: &str = "loki.assistant.local";
/// 请求头（含请求行）序列化上限，超出在手机端提前拒绝。
const HEADER_LIMIT: usize = 16_384;
/// 请求体上限，与服务端一致。
const REQUEST_BODY_LIMIT: usize = 4_194_304;
/// 响应体读取上限，与请求体一致。
const RESPONSE_BODY_LIMIT: usize = 4_194_304;
/// SSE 单事件缓冲上限。
const SSE_EVENT_LIMIT: usize = 1_048_576;
/// 绑定请求路径：远程通道内特判，免绑定凭据、免已绑定检查。
const BINDINGS_PATH: &str = "/network/bindings";

/// 通道统一管理的请求头：调用者提供时静默丢弃（含禁发设备身份头）。
const MANAGED_HEADERS: [&str; 15] = [
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
    "accept",
    "authorization",
    "x-request-id",
    "x-loki-device",
    "x-loki-remote-devices",
];

pub use crate::error::*;
use crate::pairing::Invitation;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(try_from = "CredentialData")]
pub struct BindingCredential {
    token: String,
    bound_at: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialData {
    token: String,
    bound_at: u64,
}
impl TryFrom<CredentialData> for BindingCredential {
    type Error = &'static str;
    fn try_from(value: CredentialData) -> Result<Self, Self::Error> {
        if value.token.len() != 64
            || !value
                .token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || value.bound_at == 0
        {
            return Err("绑定凭据格式无效");
        }
        Ok(Self {
            token: value.token,
            bound_at: value.bound_at,
        })
    }
}
impl std::fmt::Debug for BindingCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BindingCredential")
            .field("token", &"[REDACTED]")
            .field("bound_at", &self.bound_at)
            .finish()
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", try_from = "BindingData")]
pub enum BindingState {
    #[default]
    Unbound,
    Binding,
    Failed {
        error: ResponsError,
    },
    Bound {
        credential: BindingCredential,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingData {
    status: String,
    credential: Option<BindingCredential>,
    error: Option<ResponsError>,
}
impl TryFrom<BindingData> for BindingState {
    type Error = &'static str;
    fn try_from(data: BindingData) -> Result<Self, Self::Error> {
        match (data.status.as_str(), data.credential, data.error) {
            ("unbound", None, None) => Ok(Self::Unbound),
            ("binding", None, None) => Ok(Self::Binding),
            ("failed", None, Some(error)) => Ok(Self::Failed { error }),
            ("bound", Some(credential), None) => Ok(Self::Bound { credential }),
            _ => Err("绑定状态与协议数据不一致"),
        }
    }
}

/// 仅自动绑定使用，成功或失败后均丢弃一次性邀请；不实现 Debug。
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AutoBinding {
    pub invitation: Invitation,
    pub device_name: String,
}
#[derive(Clone, Serialize, PartialEq, Eq)]
pub struct ServiceState {
    pub endpoint_id: String,
    pub relay_url: String,
    pub relay_token: String,
    pub binding: BindingState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_binding: Option<AutoBinding>,
    pub generation: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryParameter {
    pub name: String,
    pub value: String,
}
/// 业务可自定义的 HTTP 头；通道管理的头（鉴权、Host 等）不在此列。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HeaderField {
    pub name: String,
    pub value: String,
}
/// 请求体两种形态：JSON 值或原始字节（附件、密码库文件等透传场景）。
#[derive(Clone, Debug)]
pub enum RequestBody {
    Json(Value),
    Raw(Vec<u8>),
}
impl RequestBody {
    /// 把可序列化值转换为 JSON 请求体。
    pub fn json<T: Serialize>(value: T) -> Result<Self, ResponsError> {
        serde_json::to_value(value)
            .map(Self::Json)
            .map_err(|_| InvalidRequestReason::InvalidBody.into())
    }
}
impl From<Value> for RequestBody {
    fn from(value: Value) -> Self {
        Self::Json(value)
    }
}
impl From<Vec<u8>> for RequestBody {
    fn from(value: Vec<u8>) -> Self {
        Self::Raw(value)
    }
}
#[derive(Clone, Debug)]
pub struct ServiceRequest<B = Value> {
    pub method: Method,
    pub path: String,
    pub query: Vec<QueryParameter>,
    pub headers: Vec<HeaderField>,
    pub body: Option<B>,
}
impl ServiceRequest {
    pub fn get(path: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            path: path.into(),
            query: vec![],
            headers: vec![],
            body: None,
        }
    }
}
/// URL 路径段编码集：控制字符与 RFC 3986 路径保留字符（含 `%` 本身）；
/// `/` 用作段分隔符，逐段编码后拼接，无需加入。
const PATH_SET: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'`')
    .add(b'#')
    .add(b'?')
    .add(b'{')
    .add(b'}');

/// 把资源标识逐段编码为 URL 路径（`/` 保留为段分隔符），
/// 供 `{*file}`、`{*message_id}`、`{*source}` 等通配路径参数共用。
pub(crate) fn encode_path(value: &str) -> String {
    value
        .split('/')
        .map(|segment| percent_encoding::utf8_percent_encode(segment, PATH_SET).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// 从响应头提取强 ETag 并去除引号；缺失、弱校验器或非 64 位 hex 视为响应非法。
pub(crate) fn response_etag(headers: &[HeaderField]) -> Result<String, ResponsError> {
    headers
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case("etag"))
        .map(|field| field.value.trim().trim_matches('"').to_owned())
        .filter(|value| {
            value.len() == 64 && value.chars().all(|character| character.is_ascii_hexdigit())
        })
        .ok_or_else(|| NetworkReason::InvalidResponse.into())
}
#[derive(Clone, Copy)]
pub struct RequestOptions {
    pub timeout: Duration,
}
impl Default for RequestOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
        }
    }
}
#[derive(Debug)]
pub struct ServiceResponse<T> {
    pub request_id: Uuid,
    pub status: StatusCode,
    /// 电脑返回的真实响应头（ETag、Content-Type、Location 等）。
    pub headers: Vec<HeaderField>,
    pub data: T,
    pub generation: u64,
}

#[derive(Clone, Copy)]
pub struct SseRequestOptions {
    pub open_timeout: Duration,
    pub idle_timeout: Duration,
}

impl Default for SseRequestOptions {
    fn default() -> Self {
        Self {
            open_timeout: RequestOptions::default().timeout,
            idle_timeout: Duration::from_secs(40),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SseEvent<T> {
    pub event: String,
    pub data: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Debug)]
pub enum SseUpdate<T> {
    Opened(ServiceResponse<()>),
    Event(T),
}

pub trait SseEventType: DeserializeOwned {
    fn supported(&self) -> bool {
        true
    }
}

impl<T: DeserializeOwned> SseEventType for SseEvent<T> {}

/// 旧接口响应 body 内的版本标记；随后续接口 RESTful 化逐模块删除。
#[derive(Clone, Copy, Deserialize, Serialize)]
pub enum ApiVersion {
    #[serde(rename = "1")]
    V1,
}

/// 把 iroh 双向流的收发两半组合为 hyper 可驱动的单个 IO 对象。
struct StreamIo {
    send: SendStream,
    recv: RecvStream,
}
// SendStream/RecvStream 存在同名 inherent 方法，必须全限定调用 tokio trait 版本。
impl AsyncRead for StreamIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.get_mut().recv), cx, buf)
    }
}
impl AsyncWrite for StreamIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.get_mut().send), cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.get_mut().send), cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_shutdown(Pin::new(&mut self.get_mut().send), cx)
    }
}

/// 已校验、可直接写入 HTTP/1.1 请求行的完整请求。
struct BuiltRequest {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Vec<u8>,
}

fn build_request<B>(
    request: ServiceRequest<B>,
    id: Uuid,
    sse: bool,
    credential: Option<&BindingCredential>,
) -> Result<BuiltRequest, ResponsError>
where
    B: Into<RequestBody>,
{
    if !request.path.starts_with('/')
        || request.path.starts_with("//")
        || request.path.contains(['?', '#', '\\'])
        || request.path.chars().any(char::is_control)
    {
        return Err(InvalidRequestReason::InvalidPath.into());
    }
    let mut target = request.path.clone();
    if !request.query.is_empty() {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                request
                    .query
                    .iter()
                    .map(|parameter| (parameter.name.as_str(), parameter.value.as_str())),
            )
            .finish();
        target.push('?');
        target.push_str(&query);
    }
    let uri = target
        .parse::<Uri>()
        .map_err(|_| ResponsError::from(InvalidRequestReason::InvalidPath))?;

    let (body, json_body) = match request.body.map(Into::into) {
        None => (Vec::new(), false),
        Some(RequestBody::Json(value)) => (
            serde_json::to_vec(&value)
                .map_err(|_| ResponsError::from(InvalidRequestReason::InvalidBody))?,
            true,
        ),
        Some(RequestBody::Raw(bytes)) => (bytes, false),
    };
    if body.len() > REQUEST_BODY_LIMIT {
        return Err(InvalidRequestReason::RequestTooLarge.into());
    }

    let mut headers = HeaderMap::new();
    let mut size = request.method.as_str().len() + target.len() + 11;
    for field in &request.headers {
        let name = HeaderName::from_bytes(field.name.as_bytes())
            .map_err(|_| ResponsError::from(InvalidRequestReason::InvalidHeader))?;
        if MANAGED_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let value = HeaderValue::from_str(&field.value)
            .map_err(|_| ResponsError::from(InvalidRequestReason::InvalidHeader))?;
        size += name.as_str().len() + value.len() + 4;
        headers.append(name, value);
    }
    let mut managed = |name: HeaderName, value: &str| -> Result<(), ResponsError> {
        let value = HeaderValue::from_str(value)
            .map_err(|_| ResponsError::from(InvalidRequestReason::InvalidHeader))?;
        size += name.as_str().len() + value.len() + 4;
        headers.insert(name, value);
        Ok(())
    };
    managed(http::header::HOST, SYNTHETIC_HOST)?;
    managed(http::header::CONNECTION, "close")?;
    managed(HeaderName::from_static("x-request-id"), &id.to_string())?;
    if let Some(credential) = credential {
        managed(
            http::header::AUTHORIZATION,
            &format!("Bearer {}", credential.token),
        )?;
    }
    if sse {
        managed(http::header::ACCEPT, "text/event-stream")?;
    }
    if json_body {
        // JSON 请求体强制标准 Content-Type，覆盖调用者提供的值。
        managed(http::header::CONTENT_TYPE, "application/json")?;
    }
    if size > HEADER_LIMIT {
        return Err(InvalidRequestReason::RequestTooLarge.into());
    }
    Ok(BuiltRequest {
        method: request.method,
        uri,
        headers,
        body,
    })
}

/// 在新的 QUIC 双向流上完成一次 HTTP/1.1 交换；Connection: close，不做连接复用。
async fn exchange_http(
    connection: &Connection,
    built: BuiltRequest,
    sent: &AtomicBool,
) -> Result<Response<Incoming>, ResponsError> {
    let (send, recv) = connection
        .open_bi()
        .await
        .map_err(|_| ResponsError::from(NetworkReason::SendFailed))?;
    sent.store(true, Ordering::SeqCst);
    let (mut sender, driver) = client_http1::Builder::new()
        .handshake::<_, Full<Bytes>>(TokioIo::new(StreamIo { send, recv }))
        .await
        .map_err(|_| ResponsError::from(NetworkReason::SendFailed))?;
    tokio::spawn(async move {
        let _ = driver.await;
    });
    let mut request = Request::new(Full::<Bytes>::from(built.body));
    *request.method_mut() = built.method;
    *request.uri_mut() = built.uri;
    *request.headers_mut() = built.headers;
    sender
        .send_request(request)
        .await
        .map_err(|_| ResponsError::from(NetworkReason::SendFailed))
}

/// 读取完整响应体（限额内），返回状态、真实响应头与原始字节。
async fn read_body(
    response: Response<Incoming>,
) -> Result<(StatusCode, Vec<HeaderField>, Vec<u8>), ResponsError> {
    read_body_with_progress(response, |_, _| {}).await
}

async fn read_body_with_progress(
    response: Response<Incoming>,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<(StatusCode, Vec<HeaderField>, Vec<u8>), ResponsError> {
    let (parts, body) = response.into_parts();
    let total = if parts.status == StatusCode::PARTIAL_CONTENT {
        parts
            .headers
            .get(http::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.rsplit_once('/'))
            .and_then(|(_, total)| total.parse().ok())
    } else {
        parts
            .headers
            .get(http::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
    };
    let headers = header_fields(&parts.headers);
    let mut body = Limited::new(body, RESPONSE_BODY_LIMIT);
    let mut bytes = Vec::new();
    if parts.status.is_success() {
        progress(0, total);
    }
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| {
            if error.is::<http_body_util::LengthLimitError>() {
                ResponsError::from(NetworkReason::ResponseTooLarge)
            } else {
                ResponsError::from(NetworkReason::ReceiveFailed)
            }
        })?;
        if let Ok(data) = frame.into_data() {
            bytes.extend_from_slice(&data);
            if parts.status.is_success() {
                progress(bytes.len() as u64, total);
            }
        }
    }
    Ok((parts.status, headers, bytes))
}

fn header_fields(headers: &HeaderMap) -> Vec<HeaderField> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            Some(HeaderField {
                name: name.as_str().to_owned(),
                // X-Loki-Filename 等业务响应头直接携带 UTF-8 字节。
                value: std::str::from_utf8(value.as_bytes()).ok()?.to_owned(),
            })
        })
        .collect()
}

/// 解码 JSON 响应：4xx/5xx 按错误壳解析为 ResponsError，2xx/3xx 返回 JSON 正文。
fn decode_json(
    status: StatusCode,
    headers: Vec<HeaderField>,
    bytes: Vec<u8>,
) -> Result<(StatusCode, Vec<HeaderField>, Value), ResponsError> {
    let value: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?
    };
    if status.is_client_error() || status.is_server_error() {
        return Err(ResponsError::api(&value, status.as_u16())?);
    }
    if !status.is_success() {
        return Err(NetworkReason::InvalidResponse.into());
    }
    if status == StatusCode::NO_CONTENT && !value.is_null() {
        return Err(NetworkReason::InvalidResponse.into());
    }
    Ok((status, headers, value))
}

/// text/event-stream 增量解析器：按行切分并派发事件，注释行仅作心跳保活。
#[derive(Default)]
struct SseParser {
    buffer: Vec<u8>,
    event: Option<String>,
    id: Option<String>,
    data: Vec<u8>,
}

impl SseParser {
    /// 喂入新收到的字节，返回本次解析出的完整事件（SseEvent 的 JSON 形态）。
    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Value>, ResponsError> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() > SSE_EVENT_LIMIT {
            return Err(NetworkReason::ResponseTooLarge.into());
        }
        let mut events = Vec::new();
        while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let raw: Vec<u8> = self.buffer.drain(..=position).collect();
            let line = raw.strip_suffix(b"\n").unwrap_or(raw.as_slice());
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                if !self.data.is_empty() {
                    let data: Value = serde_json::from_slice(&self.data)
                        .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
                    let mut event = json!({
                        "event": self.event.take().unwrap_or_else(|| "message".to_owned()),
                        "data": data,
                    });
                    if let Some(id) = self.id.take() {
                        event["id"] = Value::String(id);
                    }
                    events.push(event);
                }
                self.event = None;
                self.id = None;
                self.data.clear();
            } else if line.starts_with(b":") {
                // 心跳注释行：刷新空闲计时即可，不产生事件。
            } else {
                let (field, value) = match line.iter().position(|byte| *byte == b':') {
                    Some(position) => {
                        let value = &line[position + 1..];
                        let value = value.strip_prefix(b" ").unwrap_or(value);
                        (&line[..position], value)
                    }
                    None => (line, &[][..]),
                };
                match field {
                    b"event" => self.event = Some(String::from_utf8_lossy(value).into_owned()),
                    b"id" => self.id = Some(String::from_utf8_lossy(value).into_owned()),
                    b"data" => {
                        if !self.data.is_empty() {
                            self.data.push(b'\n');
                        }
                        self.data.extend_from_slice(value);
                        if self.data.len() > SSE_EVENT_LIMIT {
                            return Err(NetworkReason::ResponseTooLarge.into());
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(events)
    }
}

/// 与当前电脑的连接状态；由 Network 维护，界面订阅后驱动全部显示。
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceConnection {
    #[default]
    Checking,
    LocalNetworkUnavailable,
    RelayUnavailable,
    ComputerOffline,
    Online,
}

/// 应用设置的唯一电脑服务；凭据不进入状态快照或错误。
pub struct Service {
    target: Target,
    binding: BindingState,
    auto_binding: Option<AutoBinding>,
}

#[derive(Clone)]
struct Target {
    identity: SecretKey,
    id: EndpointId,
    relay_url: String,
    relay_token: String,
}

impl Service {
    pub fn new(
        identity: SecretKey,
        id: EndpointId,
        relay_url: String,
        relay_token: String,
    ) -> Result<Self, ResponsError> {
        if identity.public() == id || !crate::pairing::valid_relay(&relay_url, &relay_token) {
            return Err(InvalidRequestReason::InvalidService.into());
        }
        Ok(Self {
            target: Target {
                identity,
                id,
                relay_url,
                relay_token,
            },
            binding: BindingState::Unbound,
            auto_binding: None,
        })
    }

    pub fn with_binding(mut self, binding: BindingState) -> Self {
        self.binding = binding;
        self
    }

    pub fn with_auto_binding(mut self, options: AutoBinding) -> Self {
        // 已有票据或最终失败结果不因残留邀请数据而重新握手。
        if !matches!(
            self.binding,
            BindingState::Bound { .. } | BindingState::Failed { .. }
        ) {
            self.auto_binding = Some(options);
            self.binding = BindingState::Unbound;
        }
        self
    }

    pub fn binding(&self) -> BindingState {
        self.binding.clone()
    }

    pub fn endpoint_id(&self) -> EndpointId {
        self.target.id
    }

    fn same_binding(&self, other: &Self) -> bool {
        self.target.id == other.target.id
            && self.target.identity.public() == other.target.identity.public()
            && self.target.relay_url == other.target.relay_url
            && self.target.relay_token == other.target.relay_token
            && (self.binding == other.binding
                || matches!(
                    (&self.binding, &other.binding),
                    (BindingState::Binding, BindingState::Unbound)
                ))
            && self.auto_binding == other.auto_binding
    }
}

impl Target {
    async fn endpoint(&self) -> Result<Endpoint, ResponsError> {
        let relay = self
            .relay_url
            .parse::<iroh::RelayUrl>()
            .map_err(|_| InvalidRequestReason::InvalidService)?;
        let relays: RelayMap = [relay].into_iter().collect();
        Endpoint::builder(presets::Minimal)
            .secret_key(self.identity.clone())
            .clear_ip_transports()
            .relay_mode(RelayMode::Custom(
                relays.with_auth_token(self.relay_token.clone()),
            ))
            .bind()
            .await
            .map_err(|_| NetworkReason::ConnectFailed.into())
    }

    async fn connect(&self, endpoint: &Endpoint, alpn: &[u8]) -> Result<Connection, ResponsError> {
        let remote = EndpointAddr::new(self.id).with_relay_url(
            self.relay_url
                .parse()
                .map_err(|_| InvalidRequestReason::InvalidService)?,
        );
        tokio::time::timeout(Duration::from_secs(10), endpoint.connect(remote, alpn))
            .await
            .map_err(|_| ResponsError::from(NetworkReason::ConnectTimeout))?
            .map_err(|_| NetworkReason::ConnectFailed.into())
    }

    async fn pair(
        &self,
        endpoint: &Endpoint,
        invitation: &Invitation,
        device_name: &str,
        sent: &AtomicBool,
    ) -> Result<BindingCredential, ResponsError> {
        if invitation.endpoint_id != self.id.to_string()
            || invitation.relay_url != self.relay_url
            || invitation.relay_token != self.relay_token
        {
            return Err(InvalidRequestReason::InvitationTargetMismatch.into());
        }
        let request = ServiceRequest {
            method: Method::POST,
            path: BINDINGS_PATH.to_owned(),
            query: vec![],
            headers: vec![],
            body: Some(json!({
                "pairing_id": invitation.pairing_id,
                "pairing_token": invitation.pairing_token,
                "device_name": device_name,
                "device_type": "mobile",
            })),
        };
        let built = build_request(request, Uuid::new_v4(), false, None)?;
        let connection = self.connect(endpoint, SERVICES_ALPN).await?;
        let response = exchange_http(&connection, built, sent).await;
        let result = async {
            let (status, _headers, bytes) = read_body(response?).await?;
            let (_status, _headers, value) = decode_json(status, Vec::new(), bytes)?;
            if value["endpoint_id"] != self.id.to_string() {
                return Err(NetworkReason::InvalidResponse.into());
            }
            let credential: BindingCredential = serde_json::from_value(json!({
                "token": value["binding_token"],
                "bound_at": value["bound_at"],
            }))
            .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
            Ok(credential)
        }
        .await;
        connection.close(0u32.into(), b"finished");
        result
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ConnectionSnapshot {
    pub generation: u64,
    pub connection: DeviceConnection,
    pub reconnecting: bool,
    pub error: Option<ResponsError>,
    pub closed: bool,
    target: Option<Arc<ServiceState>>,
}

impl ConnectionSnapshot {
    pub(crate) fn endpoint_id(&self) -> Option<&str> {
        self.target
            .as_ref()
            .map(|target| target.endpoint_id.as_str())
    }

    pub(crate) fn is_bound(&self) -> bool {
        self.target
            .as_ref()
            .is_some_and(|target| matches!(target.binding, BindingState::Bound { .. }))
    }

    pub(crate) fn binding_error(&self) -> Option<&ResponsError> {
        match &self.target.as_ref()?.binding {
            BindingState::Failed { error } => Some(error),
            _ => None,
        }
    }
}

type Commands = mpsc::UnboundedSender<Command>;
type WeakCommands = mpsc::WeakUnboundedSender<Command>;
type Reply<T> = oneshot::Sender<Result<T, ResponsError>>;
type IoJob = BoxFuture<'static, ()>;
type RequestJob = Box<dyn FnOnce(Result<Admission, ResponsError>, bool) -> IoJob + Send>;

struct Admission {
    credential: BindingCredential,
    generation: u64,
    cancelled: oneshot::Receiver<ResponsError>,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum RequestConnection {
    #[default]
    Dial,
    Existing,
    Monitor,
}

#[derive(Default)]
struct PendingRequest {
    connection_policy: RequestConnection,
    cancel: Option<oneshot::Sender<ResponsError>>,
    error: Option<ResponsError>,
    connection: Option<Reply<Connection>>,
    link: Option<Uuid>,
}

enum Command {
    SetService(
        Service,
        std::sync::mpsc::SyncSender<Result<(), ResponsError>>,
    ),
    ClearService(std::sync::mpsc::SyncSender<()>),
    LocalNetwork(bool),
    Sync(Option<u64>, Reply<()>),
    Request {
        id: Uuid,
        expected: Option<u64>,
        connection_policy: RequestConnection,
        run: RequestJob,
    },
    Acquire(Uuid, Reply<Connection>),
    Cancel(Uuid),
    Completed {
        id: Uuid,
        error: Option<ResponsError>,
        commit: oneshot::Sender<Option<ResponsError>>,
    },
    Delivered(Uuid),
    Opened(Opened),
    LinkLost(Uuid, DeviceConnection),
    Retired,
    Shutdown,
}

enum Opened {
    Binding(Result<BindingCredential, ResponsError>),
    Dial(Result<(Endpoint, Connection), (ResponsError, DeviceConnection)>),
    Cancelled,
}

enum Transport {
    Idle,
    Opening {
        generation: u64,
        cancel: Option<oneshot::Sender<ResponsError>>,
    },
    Connected {
        id: Uuid,
        endpoint: Endpoint,
        connection: Connection,
    },
    Closing,
}

struct State {
    service: Option<Service>,
    view: ConnectionSnapshot,
    available: bool,
    transport: Transport,
    requests: BTreeMap<Uuid, PendingRequest>,
    sync: Vec<Reply<()>>,
    commands: WeakCommands,
    io: mpsc::UnboundedSender<IoJob>,
    updates: watch::Sender<ConnectionSnapshot>,
    stopped: watch::Sender<bool>,
}

impl State {
    fn process(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        while let Some(command) = commands.blocking_recv() {
            match command {
                Command::SetService(service, reply) => {
                    let result = if self.view.closed {
                        Err(CancelledReason::NetworkClosed.into())
                    } else {
                        if !self
                            .service
                            .as_ref()
                            .is_some_and(|old| old.same_binding(&service))
                        {
                            self.replace_service(
                                Some(service),
                                CancelledReason::ServiceChanged.into(),
                            );
                        }
                        Ok(())
                    };
                    let _ = reply.send(result);
                }
                Command::ClearService(reply) => {
                    if !self.view.closed {
                        self.replace_service(None, CancelledReason::ServiceChanged.into());
                    }
                    let _ = reply.send(());
                }
                Command::LocalNetwork(available) => {
                    if !self.view.closed && self.available != available {
                        self.available = available;
                        self.view.error = None;
                        self.view.connection = self.initial_connection();
                        if !available {
                            self.interrupt(NetworkReason::ConnectionLost.into());
                        }
                    }
                }
                Command::Sync(expected, reply) => {
                    self.check_link();
                    match self
                        .credential(expected)
                        .and_then(|_| self.require_network())
                    {
                        Err(error) => {
                            let _ = reply.send(Err(error));
                        }
                        Ok(()) => match self.transport {
                            Transport::Connected { .. } => {
                                let _ = reply.send(Ok(()));
                            }
                            _ => self.sync.push(reply),
                        },
                    }
                }
                Command::Request {
                    id,
                    expected,
                    connection_policy,
                    run,
                } => {
                    let mut pending = PendingRequest {
                        connection_policy,
                        ..Default::default()
                    };
                    let admission = self.credential(expected).map(|credential| {
                        let (cancel, cancelled) = oneshot::channel();
                        pending.cancel = Some(cancel);
                        Admission {
                            credential,
                            generation: self.view.generation,
                            cancelled,
                        }
                    });
                    if self.view.closed {
                        // runtime 可能已释放，同步入口与关闭同时发生时仍须交付回调。
                        std::thread::spawn(move || finish_closed(run));
                    } else {
                        self.requests.insert(id, pending);
                        let _ = self.io.send(run(admission, true));
                    }
                }
                Command::Acquire(id, reply) => self.acquire(id, reply),
                Command::Cancel(id) => {
                    if let Some(request) = self.requests.get_mut(&id) {
                        request.cancel(CancelledReason::UserRequested.into());
                    }
                }
                Command::Completed { id, error, commit } => {
                    let reason = self.complete(id, error);
                    self.publish();
                    let _ = commit.send(reason);
                }
                Command::Delivered(id) => {
                    self.requests.remove(&id);
                }
                Command::Opened(result) => self.opened(result),
                Command::LinkLost(id, connection) => self.lose_link(id, connection),
                Command::Retired => self.transport = Transport::Idle,
                Command::Shutdown => {
                    if !self.view.closed {
                        self.view.closed = true;
                        self.replace_service(None, CancelledReason::NetworkClosed.into());
                    }
                }
            }
            self.start_opening();
            self.publish();
            if self.view.closed
                && self.requests.is_empty()
                && matches!(self.transport, Transport::Idle)
            {
                self.stopped
                    .send_if_modified(|stopped| !std::mem::replace(stopped, true));
            }
        }
    }

    fn publish(&self) {
        self.updates.send_if_modified(|view| {
            if *view == self.view {
                return false;
            }
            *view = self.view.clone();
            true
        });
    }

    fn publish_target(&mut self) {
        self.view.target = self.service.as_ref().map(|service| {
            Arc::new(ServiceState {
                endpoint_id: service.target.id.to_string(),
                relay_url: service.target.relay_url.clone(),
                relay_token: service.target.relay_token.clone(),
                binding: service.binding(),
                auto_binding: service.auto_binding.clone(),
                generation: self.view.generation,
            })
        });
    }

    fn initial_connection(&self) -> DeviceConnection {
        if self.available {
            DeviceConnection::Checking
        } else {
            DeviceConnection::LocalNetworkUnavailable
        }
    }

    fn replace_service(&mut self, service: Option<Service>, error: ResponsError) {
        self.interrupt(error);
        self.view.generation += 1;
        self.view.connection = self.initial_connection();
        self.view.error = None;
        self.service = service.map(|mut service| {
            if matches!(
                service.binding,
                BindingState::Unbound | BindingState::Binding
            ) {
                service.binding = BindingState::Binding;
            }
            service
        });
        self.publish_target();
        self.publish();
    }

    fn credential(&self, expected: Option<u64>) -> Result<BindingCredential, ResponsError> {
        if self.view.closed {
            return Err(CancelledReason::NetworkClosed.into());
        }
        if expected.is_some_and(|expected| expected != self.view.generation) {
            return Err(CancelledReason::ServiceChanged.into());
        }
        let service = self
            .service
            .as_ref()
            .ok_or(NotConfiguredReason::ServiceNotSet)?;
        match &service.binding {
            BindingState::Bound { credential } => Ok(credential.clone()),
            _ => Err(NotBoundReason::BindingRequired.into()),
        }
    }

    fn require_network(&self) -> Result<(), ResponsError> {
        if !self.available {
            return Err(NetworkReason::ConnectionLost.into());
        }
        Ok(())
    }

    fn acquire(&mut self, id: Uuid, reply: Reply<Connection>) {
        self.check_link();
        let available = self.require_network();
        let Some(request) = self.requests.get_mut(&id) else {
            return;
        };
        if let Err(error) = request.error.clone().map_or(available, Err) {
            let _ = reply.send(Err(error));
        } else if let Transport::Connected { id, connection, .. } = &self.transport {
            request.link = Some(*id);
            let _ = reply.send(Ok(connection.clone()));
        } else if !matches!(request.connection_policy, RequestConnection::Dial) {
            let _ = reply.send(Err(NetworkReason::ConnectionLost.into()));
        } else {
            request.connection = Some(reply);
        }
    }

    fn start_opening(&mut self) {
        if !matches!(self.transport, Transport::Idle) {
            return;
        }
        let Some(service) = &self.service else { return };
        let binding = matches!(service.binding, BindingState::Binding);
        let waiting =
            !self.sync.is_empty() || self.requests.values().any(|r| r.connection.is_some());
        if !self.available || (!binding && !waiting) {
            return;
        }
        let target = service.target.clone();
        let options = service.auto_binding.clone();
        let (cancel, mut cancelled) = oneshot::channel();
        self.transport = Transport::Opening {
            generation: self.view.generation,
            cancel: Some(cancel),
        };
        if !binding {
            self.view.reconnecting = true;
        }
        let commands = self.commands.clone();
        let _ = self.io.send(Box::pin(async move {
            let result = if binding {
                Opened::Binding(bind(target, options, &mut cancelled).await)
            } else {
                dial(target, &mut cancelled).await
            };
            notify(&commands, Command::Opened(result));
        }));
    }

    fn opened(&mut self, result: Opened) {
        let Transport::Opening { generation, cancel } =
            std::mem::replace(&mut self.transport, Transport::Idle)
        else {
            unreachable!("只有进行中的连接操作能返回打开结果");
        };
        let active = cancel.is_some();
        match result {
            Opened::Dial(Ok((endpoint, connection))) => {
                if !active {
                    self.retire(endpoint, connection);
                    return;
                }
                let id = Uuid::new_v4();
                let commands = self.commands.clone();
                let watched = connection.clone();
                let relays = endpoint.clone();
                let _ = self.io.send(Box::pin(async move {
                    let status = watch_link(&relays, &watched).await;
                    notify(&commands, Command::LinkLost(id, status));
                }));
                self.transport = Transport::Connected {
                    id,
                    endpoint,
                    connection: connection.clone(),
                };
                self.view.connection = DeviceConnection::Online;
                self.view.error = None;
                self.view.reconnecting = false;
                self.publish();
                self.finish_waiters(Ok((id, connection)));
            }
            Opened::Dial(Err((error, connection))) if active => {
                self.view.connection = connection;
                self.view.error = Some(error.clone());
                self.view.reconnecting = false;
                self.publish();
                self.finish_waiters(Err(error));
            }
            Opened::Binding(result) if generation == self.view.generation => {
                if let Some(service) = &mut self.service {
                    service.binding = match result {
                        Ok(credential) => BindingState::Bound { credential },
                        Err(error) => BindingState::Failed { error },
                    };
                    service.auto_binding = None;
                }
                self.publish_target();
            }
            _ => {}
        }
    }

    fn finish_waiters(&mut self, result: Result<(Uuid, Connection), ResponsError>) {
        for waiter in self.sync.drain(..) {
            let _ = waiter.send(result.as_ref().map(|_| ()).map_err(Clone::clone));
        }
        for request in self.requests.values_mut() {
            if let Some(waiter) = request.connection.take() {
                let _ = waiter.send(result.clone().map(|(id, connection)| {
                    request.link = Some(id);
                    connection
                }));
            }
        }
    }

    fn interrupt(&mut self, error: ResponsError) {
        self.view.reconnecting = false;
        for request in self.requests.values_mut() {
            request.cancel(error.clone());
        }
        self.finish_waiters(Err(error.clone()));
        match std::mem::replace(&mut self.transport, Transport::Idle) {
            Transport::Connected {
                endpoint,
                connection,
                ..
            } => self.retire(endpoint, connection),
            Transport::Opening { generation, cancel } => {
                if let Some(cancel) = cancel {
                    let _ = cancel.send(error);
                }
                self.transport = Transport::Opening {
                    generation,
                    cancel: None,
                };
            }
            phase => self.transport = phase,
        }
    }

    fn retire(&mut self, endpoint: Endpoint, connection: Connection) {
        self.transport = Transport::Closing;
        let commands = self.commands.clone();
        let _ = self.io.send(Box::pin(async move {
            connection.close(0u32.into(), b"connection retired");
            endpoint.close().await;
            notify(&commands, Command::Retired);
        }));
    }

    fn lose_link(&mut self, id: Uuid, connection: DeviceConnection) {
        if matches!(self.transport, Transport::Connected { id: active, .. } if id == active) {
            let error = ResponsError::from(NetworkReason::ConnectionLost);
            self.view.connection = connection;
            self.view.error = Some(error.clone());
            self.interrupt(error);
        }
    }

    fn check_link(&mut self) {
        if let Transport::Connected {
            id,
            endpoint,
            connection,
        } = &self.transport
            && connection.close_reason().is_some()
        {
            self.lose_link(*id, relay_connection(endpoint));
        }
    }

    fn complete(&mut self, id: Uuid, error: Option<ResponsError>) -> Option<ResponsError> {
        let request = self.requests.get_mut(&id)?;
        request.cancel = None;
        request.connection = None;
        let forced = request.error.take();
        if forced.is_some() {
            return forced;
        }
        let link = request.link?;
        match error {
            Some(ResponsError::Network(error)) if error.reason == NetworkReason::ConnectionLost => {
                let connection = match &self.transport {
                    Transport::Connected { endpoint, .. } => relay_connection(endpoint),
                    _ => return None,
                };
                self.lose_link(link, connection);
            }
            Some(error @ ResponsError::NotBound(_)) => {
                if let Some(service) = &mut self.service {
                    service.binding = BindingState::Failed {
                        error: error.clone(),
                    };
                }
                self.publish_target();
                self.view.connection = self.initial_connection();
                self.view.error = Some(error.clone());
                self.interrupt(error);
            }
            _ => {}
        }
        None
    }
}

impl PendingRequest {
    fn cancel(&mut self, error: ResponsError) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(error.clone());
            self.error = Some(error);
            self.connection = None;
        }
    }
}

fn notify(commands: &WeakCommands, command: Command) {
    if let Some(commands) = commands.upgrade() {
        let _ = commands.send(command);
    }
}

async fn run_io(mut jobs: mpsc::UnboundedReceiver<IoJob>) {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            job = jobs.recv() => match job {
                Some(job) => { tasks.spawn(job); }
                None => break,
            },
            _ = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
}

fn relay_connection(endpoint: &Endpoint) -> DeviceConnection {
    if endpoint
        .home_relay_status()
        .get()
        .iter()
        .any(|relay| relay.is_connected())
    {
        DeviceConnection::ComputerOffline
    } else {
        DeviceConnection::RelayUnavailable
    }
}

async fn watch_link(endpoint: &Endpoint, connection: &Connection) -> DeviceConnection {
    let mut relays = endpoint.home_relay_status();
    let mut status = relays.get();
    let mut was_connected = false;
    loop {
        if status.iter().any(|relay| relay.is_connected()) {
            was_connected = true;
        } else if was_connected {
            return DeviceConnection::RelayUnavailable;
        }
        tokio::select! {
            _ = connection.closed() => return relay_connection(endpoint),
            result = relays.updated() => match result {
                Ok(next) => status = next,
                Err(_) => return DeviceConnection::RelayUnavailable,
            },
        }
    }
}

async fn dial(target: Target, cancel: &mut oneshot::Receiver<ResponsError>) -> Opened {
    let endpoint = tokio::select! {
        biased;
        _ = &mut *cancel => return Opened::Cancelled,
        result = target.endpoint() => match result {
            Ok(endpoint) => endpoint,
            Err(error) => return Opened::Dial(Err((error, DeviceConnection::RelayUnavailable))),
        },
    };
    let result = tokio::select! {
        biased;
        _ = cancel => None,
        result = target.connect(&endpoint, SERVICES_ALPN) => Some(result),
    };
    let failure = match result {
        Some(Ok(connection)) => return Opened::Dial(Ok((endpoint, connection))),
        Some(Err(error)) => Opened::Dial(Err((error, relay_connection(&endpoint)))),
        None => Opened::Cancelled,
    };
    endpoint.close().await;
    failure
}

async fn bind(
    target: Target,
    options: Option<AutoBinding>,
    cancel: &mut oneshot::Receiver<ResponsError>,
) -> Result<BindingCredential, ResponsError> {
    let id = Uuid::new_v4();
    let sent = AtomicBool::new(false);
    let mut endpoint = None;
    let operation = async {
        let options = options.ok_or(InvalidRequestReason::InvalidInvitation)?;
        let invitation = Invitation::parse(&serde_json::to_string(&options.invitation).unwrap())?;
        let name = options.device_name.trim();
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            return Err(InvalidRequestReason::InvalidDeviceName.into());
        }
        let endpoint = endpoint.insert(target.endpoint().await?);
        target.pair(endpoint, &invitation, name, &sent).await
    };
    let result = tokio::select! {
        biased;
        reason = cancel => Err(reason.unwrap_or_else(|_| CancelledReason::NetworkClosed.into())),
        result = tokio::time::timeout(Duration::from_secs(20), operation) =>
            result.unwrap_or_else(|_| Err(NetworkReason::RequestTimeout.into())),
    };
    if let Some(endpoint) = endpoint {
        endpoint.close().await;
    }
    result.map_err(|error| request_context(error, id, &sent))
}

fn request_context(mut error: ResponsError, id: Uuid, sent: &AtomicBool) -> ResponsError {
    let outcome = if sent.load(Ordering::Relaxed) && error.outcome() != Outcome::Rejected {
        Outcome::Unknown
    } else {
        error.outcome()
    };
    error.set_context(Some(id.to_string()), outcome);
    error
}

#[derive(Clone)]
pub struct Network {
    commands: Commands,
    updates: watch::Receiver<ConnectionSnapshot>,
    stopped: watch::Receiver<bool>,
}

pub struct RequestHandle {
    id: Uuid,
    commands: WeakCommands,
}

impl RequestHandle {
    pub fn cancel(&self) {
        notify(&self.commands, Command::Cancel(self.id));
    }
}

impl Default for Network {
    fn default() -> Self {
        Self::new()
    }
}

impl Network {
    pub fn new() -> Self {
        let (commands, incoming) = mpsc::unbounded_channel();
        let (io, jobs) = mpsc::unbounded_channel();
        let (publish, updates) = watch::channel(ConnectionSnapshot::default());
        let (done, stopped) = watch::channel(false);
        let state = State {
            service: None,
            view: ConnectionSnapshot::default(),
            available: true,
            transport: Transport::Idle,
            requests: BTreeMap::new(),
            sync: Vec::new(),
            commands: commands.downgrade(),
            io,
            updates: publish,
            stopped: done,
        };
        tokio::spawn(run_io(jobs));
        // 同步设置接口等待命令确认，状态任务独立于调用者的 Tokio runtime。
        std::thread::spawn(move || state.process(incoming));
        Self {
            commands,
            updates,
            stopped,
        }
    }

    pub fn set_service(&self, service: Service) -> Result<(), ResponsError> {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        self.commands
            .send(Command::SetService(service, reply))
            .map_err(|_| CancelledReason::NetworkClosed)?;
        result.recv().map_err(|_| CancelledReason::NetworkClosed)?
    }

    pub fn clear_service(&self) {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        if self.commands.send(Command::ClearService(reply)).is_ok() {
            let _ = result.recv();
        }
    }

    pub fn has_service(&self) -> bool {
        self.updates.borrow().target.is_some()
    }

    pub fn generation(&self) -> u64 {
        self.updates.borrow().generation
    }

    pub fn service(&self) -> Option<ServiceState> {
        self.updates.borrow().target.as_deref().cloned()
    }

    pub(crate) fn with_target<T>(
        &self,
        read: impl FnOnce(u64, Option<(EndpointId, BindingState)>, bool) -> T,
    ) -> T {
        let view = self.updates.borrow().clone();
        let target = view.target.as_ref().map(|service| {
            (
                service.endpoint_id.parse().expect("EndpointId 已通过验证"),
                service.binding.clone(),
            )
        });
        read(view.generation, target, view.closed)
    }

    pub(crate) fn connection_updates(&self) -> watch::Receiver<ConnectionSnapshot> {
        self.updates.clone()
    }

    pub(crate) fn connection_snapshot(&self) -> ConnectionSnapshot {
        self.updates.borrow().clone()
    }

    pub fn set_local_network_available(&self, available: bool) {
        let _ = self.commands.send(Command::LocalNetwork(available));
    }

    /// 同步当前连接。连接和拨号中的调用者共享结果，拨号失败后由调用者决定何时重试。
    pub fn sync(&self) -> impl Future<Output = Result<(), ResponsError>> + use<> {
        self.sync_for(None)
    }

    pub(crate) fn sync_for(
        &self,
        expected: Option<u64>,
    ) -> impl Future<Output = Result<(), ResponsError>> + use<> {
        let (reply, result) = oneshot::channel();
        let _ = self.commands.send(Command::Sync(expected, reply));
        async move { result.await.map_err(|_| CancelledReason::NetworkClosed)? }
    }

    pub fn request<T, OnSuccess, OnError>(
        &self,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        options: RequestOptions,
        on_success: OnSuccess,
        on_error: OnError,
    ) -> RequestHandle
    where
        T: DeserializeOwned + Send + 'static,
        OnSuccess: FnOnce(ServiceResponse<T>) + Send + 'static,
        OnError: FnOnce(ResponsError) + Send + 'static,
    {
        self.request_for(
            None,
            request,
            options,
            RequestConnection::Dial,
            move |result| match result {
                Ok(response) => on_success(response),
                Err(error) => on_error(error),
            },
        )
    }

    pub(crate) fn request_for<T: DeserializeOwned + Send + 'static>(
        &self,
        expected: Option<u64>,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        options: RequestOptions,
        connection_policy: RequestConnection,
        on_end: impl FnOnce(Result<ServiceResponse<T>, ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        self.execute(
            expected,
            connection_policy,
            move |exchange| async move {
                validate_timeout(options.timeout)?;
                let deadline = exchange.deadline(options.timeout);
                let (status, headers, data) =
                    tokio::time::timeout_at(deadline, exchange.send_json(request))
                        .await
                        .map_err(|_| NetworkReason::RequestTimeout)??;
                let data =
                    serde_json::from_value(data).map_err(|_| NetworkReason::InvalidResponse)?;
                Ok(RawOutcome {
                    status,
                    headers,
                    data,
                })
            },
            on_end,
        )
    }

    /// 原始字节透传请求：不做 JSON 解码，原样返回状态、真实响应头与正文。
    pub(crate) fn request_raw_for(
        &self,
        expected: Option<u64>,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        options: RequestOptions,
        connection_policy: RequestConnection,
        on_end: impl FnOnce(Result<ServiceResponse<Vec<u8>>, ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        self.request_raw_progress_for(
            expected,
            request,
            options,
            connection_policy,
            |_, _| {},
            on_end,
        )
    }

    pub(crate) fn request_raw_progress_for(
        &self,
        expected: Option<u64>,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        options: RequestOptions,
        connection_policy: RequestConnection,
        progress: impl FnMut(u64, Option<u64>) + Send + 'static,
        on_end: impl FnOnce(Result<ServiceResponse<Vec<u8>>, ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        self.execute(
            expected,
            connection_policy,
            move |exchange| async move {
                validate_timeout(options.timeout)?;
                let deadline = exchange.deadline(options.timeout);
                let (status, headers, data) =
                    tokio::time::timeout_at(deadline, exchange.send_raw(request, progress))
                        .await
                        .map_err(|_| NetworkReason::RequestTimeout)??;
                Ok(RawOutcome {
                    status,
                    headers,
                    data,
                })
            },
            on_end,
        )
    }

    pub fn request_sse<T: SseEventType + Send + 'static>(
        &self,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        options: SseRequestOptions,
        on_update: impl FnMut(SseUpdate<T>) + Send + 'static,
        on_end: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        self.request_sse_for(
            None,
            request,
            options,
            RequestConnection::Dial,
            on_update,
            on_end,
        )
    }

    pub(crate) fn request_sse_for<T: SseEventType + Send + 'static>(
        &self,
        expected: Option<u64>,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        options: SseRequestOptions,
        connection_policy: RequestConnection,
        mut on_update: impl FnMut(SseUpdate<T>) + Send + 'static,
        on_end: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        let watch_link = matches!(connection_policy, RequestConnection::Monitor);
        self.execute(
            expected,
            connection_policy,
            move |exchange| async move {
                validate_timeout(options.open_timeout)?;
                if options.idle_timeout.is_zero() {
                    return Err(InvalidRequestReason::InvalidTimeout.into());
                }
                let id = exchange.id;
                let generation = exchange.generation;
                let deadline = exchange.deadline(options.open_timeout);
                let response = tokio::time::timeout_at(deadline, exchange.open(request, true))
                    .await
                    .map_err(|_| ResponsError::from(NetworkReason::RequestTimeout))??;
                let (parts, mut body) = response.into_parts();
                let status = parts.status;
                let headers = header_fields(&parts.headers);
                if !status.is_success() {
                    // 非成功响应按错误壳解析后返回业务错误。
                    let bytes = Limited::new(body, RESPONSE_BODY_LIMIT)
                        .collect()
                        .await
                        .map_err(|_| ResponsError::from(NetworkReason::ReceiveFailed))?
                        .to_bytes()
                        .to_vec();
                    let value: Value = if bytes.is_empty() {
                        Value::Null
                    } else {
                        serde_json::from_slice(&bytes)
                            .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?
                    };
                    return Err(ResponsError::api(&value, status.as_u16())?);
                }
                if !headers.iter().any(|field| {
                    field.name == "content-type" && field.value.starts_with("text/event-stream")
                }) {
                    return Err(NetworkReason::InvalidResponse.into());
                }
                on_update(SseUpdate::Opened(ServiceResponse {
                    request_id: id,
                    status,
                    headers,
                    generation,
                    data: (),
                }));
                let mut parser = SseParser::default();
                let mut received = false;
                loop {
                    // 监测模式下首个事件到来前，任何读取失败都视为链路断开。
                    let strict = watch_link && !received;
                    let frame = if strict {
                        tokio::time::timeout_at(deadline, body.frame()).await
                    } else {
                        tokio::time::timeout(options.idle_timeout, body.frame()).await
                    };
                    let frame = match frame {
                        Ok(Some(Ok(frame))) => frame,
                        Ok(Some(Err(_))) | Ok(None) if strict => {
                            return Err(NetworkReason::ConnectionLost.into());
                        }
                        Ok(Some(Err(_))) => return Err(NetworkReason::ReceiveFailed.into()),
                        Ok(None) => {
                            return if watch_link {
                                Err(NetworkReason::ConnectionLost.into())
                            } else {
                                Ok(RawOutcome {
                                    status,
                                    headers: Vec::new(),
                                    data: (),
                                })
                            };
                        }
                        Err(_) if strict => return Err(NetworkReason::ConnectionLost.into()),
                        Err(_) => return Err(NetworkReason::RequestTimeout.into()),
                    };
                    let Some(bytes) = frame.into_data().ok() else {
                        continue;
                    };
                    for value in parser.feed(&bytes)? {
                        let event: T = serde_json::from_value(value)
                            .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
                        if event.supported() {
                            received = true;
                            on_update(SseUpdate::Event(event));
                        }
                    }
                    // 即使接收缓冲区已有数据，也允许取消信号优先处理。
                    tokio::task::yield_now().await;
                }
            },
            move |result| on_end(result.map(|_| ())),
        )
    }

    fn execute<T, Work, Operation>(
        &self,
        expected: Option<u64>,
        connection_policy: RequestConnection,
        work: Work,
        on_end: impl FnOnce(Result<ServiceResponse<T>, ResponsError>) + Send + 'static,
    ) -> RequestHandle
    where
        T: Send + 'static,
        Work: FnOnce(Exchange) -> Operation + Send + 'static,
        Operation: Future<Output = Result<RawOutcome<T>, ResponsError>> + Send,
    {
        let id = Uuid::new_v4();
        let commands = self.commands.downgrade();
        let reply_to = commands.clone();
        let run: RequestJob = Box::new(move |admission, tracked| {
            Box::pin(async move {
                let sent = Arc::new(AtomicBool::new(false));
                let (generation, result) = match admission {
                    Err(error) => (0, Err(error)),
                    Ok(Admission {
                        credential,
                        generation,
                        mut cancelled,
                    }) => {
                        let (connection, mut link) = oneshot::channel();
                        let exchange = Exchange {
                            commands: reply_to.clone(),
                            id,
                            generation,
                            credential,
                            sent: sent.clone(),
                            connection,
                            started: tokio::time::Instant::now(),
                        };
                        let result = tokio::select! {
                            biased;
                            reason = &mut cancelled => Err(reason.unwrap_or_else(|_| CancelledReason::NetworkClosed.into())),
                            result = futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(work(exchange))) =>
                                result.unwrap_or_else(|_| Err(CancelledReason::UserRequested.into())),
                        };
                        let result = match result {
                            Err(ResponsError::Network(_))
                                if link
                                    .try_recv()
                                    .ok()
                                    .is_some_and(|c: Connection| c.close_reason().is_some()) =>
                            {
                                Err(NetworkReason::ConnectionLost.into())
                            }
                            result => result,
                        };
                        (generation, result)
                    }
                };
                let result = if tracked {
                    let error = result
                        .as_ref()
                        .err()
                        .map(|error| request_context(error.clone(), id, &sent));
                    let (commit, committed) = oneshot::channel();
                    notify(&reply_to, Command::Completed { id, error, commit });
                    match committed.await {
                        Ok(Some(reason)) => Err(reason),
                        Ok(None) => result,
                        Err(_) => Err(CancelledReason::NetworkClosed.into()),
                    }
                } else {
                    result
                };
                let result = result
                    .map(|outcome| ServiceResponse {
                        request_id: id,
                        status: outcome.status,
                        headers: outcome.headers,
                        generation,
                        data: outcome.data,
                    })
                    .map_err(|error| request_context(error, id, &sent));
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_end(result)));
                if tracked {
                    notify(&reply_to, Command::Delivered(id));
                }
            })
        });

        if self.updates.borrow().closed {
            finish_closed(run);
            return RequestHandle { id, commands };
        }
        let command = Command::Request {
            id,
            expected,
            connection_policy,
            run,
        };
        if let Err(mpsc::error::SendError(Command::Request { run, .. })) =
            self.commands.send(command)
        {
            finish_closed(run);
        }
        RequestHandle { id, commands }
    }

    pub fn begin_shutdown(&self) {
        let _ = self.commands.send(Command::Shutdown);
    }

    pub async fn shutdown(&self) {
        self.begin_shutdown();
        let _ = self.stopped.clone().wait_for(|stopped| *stopped).await;
    }

    pub async fn close(&self) {
        self.shutdown().await;
    }
}

fn finish_closed(run: RequestJob) {
    // 已关闭的请求无需进入 I/O 或等待状态确认。
    let result = futures_util::FutureExt::now_or_never(run(
        Err(CancelledReason::NetworkClosed.into()),
        false,
    ));
    debug_assert!(result.is_some());
}

struct Exchange {
    commands: WeakCommands,
    id: Uuid,
    generation: u64,
    credential: BindingCredential,
    sent: Arc<AtomicBool>,
    connection: oneshot::Sender<Connection>,
    started: tokio::time::Instant,
}

/// 传输层返回的中间结果：状态、真实响应头与解码后的正文。
struct RawOutcome<T> {
    status: StatusCode,
    headers: Vec<HeaderField>,
    data: T,
}

impl Exchange {
    fn deadline(&self, timeout: Duration) -> tokio::time::Instant {
        self.started + timeout
    }

    /// 获取连接并发送 HTTP 请求，返回响应（正文为流式，由调用方决定读取方式）。
    async fn open<B>(
        self,
        request: ServiceRequest<B>,
        sse: bool,
    ) -> Result<Response<Incoming>, ResponsError>
    where
        B: Into<RequestBody>,
    {
        let built = build_request(request, self.id, sse, Some(&self.credential))?;
        let (reply, result) = oneshot::channel();
        notify(&self.commands, Command::Acquire(self.id, reply));
        let connection = result.await.map_err(|_| CancelledReason::NetworkClosed)??;
        let _ = self.connection.send(connection.clone());
        exchange_http(&connection, built, &self.sent).await
    }

    /// 发送 JSON 请求并读取完整响应后解码。
    async fn send_json<B>(
        self,
        request: ServiceRequest<B>,
    ) -> Result<(StatusCode, Vec<HeaderField>, Value), ResponsError>
    where
        B: Into<RequestBody>,
    {
        let response = self.open(request, false).await?;
        let (status, headers, bytes) = read_body(response).await?;
        decode_json(status, headers, bytes)
    }

    /// 原始透传：不解码错误壳，原样返回状态、响应头与正文字节。
    async fn send_raw<B>(
        self,
        request: ServiceRequest<B>,
        progress: impl FnMut(u64, Option<u64>),
    ) -> Result<(StatusCode, Vec<HeaderField>, Vec<u8>), ResponsError>
    where
        B: Into<RequestBody>,
    {
        let response = self.open(request, false).await?;
        read_body_with_progress(response, progress).await
    }
}

fn validate_timeout(timeout: Duration) -> Result<(), ResponsError> {
    if !(Duration::from_secs(1)..=Duration::from_secs(30)).contains(&timeout) {
        return Err(InvalidRequestReason::InvalidTimeout.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 附件响应头保留_utf8_文件名() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-loki-filename",
            HeaderValue::from_bytes("附件 报告.org".as_bytes()).unwrap(),
        );
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/org"),
        );
        headers.insert("x-invalid-utf8", HeaderValue::from_bytes(b"\xff").unwrap());

        let fields = header_fields(&headers);
        assert_eq!(fields.len(), 2);
        assert!(fields.iter().any(|field| {
            field.name == "x-loki-filename" && field.value == "附件 报告.org"
        }));
        assert!(
            fields
                .iter()
                .any(|field| field.name == "content-type" && field.value == "text/org")
        );
    }

    #[tokio::test]
    async fn 分段响应在接收正文时报告全文件大小() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (stream, mut peer) = tokio::io::duplex(1024);
        let (first_part, wait_for_progress) = oneshot::channel();
        let server = tokio::spawn(async move {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(peer.read_u8().await.unwrap());
            }
            peer.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-5/9\r\nContent-Length: 4\r\n\r\ncd").await.unwrap();
            wait_for_progress.await.unwrap();
            peer.write_all(b"ef").await.unwrap();
        });
        let (mut sender, connection) =
            client_http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(connection);
        let response = sender
            .send_request(
                Request::builder()
                    .uri("/book")
                    .body(Full::default())
                    .unwrap(),
            )
            .await
            .unwrap();
        let mut first_part = Some(first_part);
        let mut progress = Vec::new();
        let (_, _, bytes) = tokio::time::timeout(
            Duration::from_secs(5),
            read_body_with_progress(response, |received, total| {
                progress.push((received, total));
                if received == 2
                    && let Some(release) = first_part.take()
                {
                    release.send(()).unwrap();
                }
            }),
        )
        .await
        .unwrap()
        .unwrap();
        server.await.unwrap();
        assert_eq!(bytes, b"cdef");
        assert_eq!(progress, [(0, Some(9)), (2, Some(9)), (4, Some(9))]);
    }

    #[test]
    fn path_encoding_keeps_structure_and_escapes_specials() {
        assert_eq!(encode_path("a.gpg"), "a.gpg");
        assert_eq!(encode_path("dir/sub/x.gpg"), "dir/sub/x.gpg");
        // CJK 与空格必须被百分号编码，`%` 本身也要转义
        assert_eq!(encode_path("苹果/x y.gpg"), "%E8%8B%B9%E6%9E%9C/x%20y.gpg");
        assert_eq!(encode_path("100%.gpg"), "100%25.gpg");
    }

    #[test]
    fn etag_header_parsing_requires_quoted_sha256() {
        let sha = "a".repeat(64);
        let headers = vec![HeaderField {
            name: "ETag".into(),
            value: format!("\"{sha}\""),
        }];
        assert_eq!(response_etag(&headers).unwrap(), sha);
        // 裸值（无引号）也接受
        let bare = vec![HeaderField {
            name: "etag".into(),
            value: sha.clone(),
        }];
        assert_eq!(response_etag(&bare).unwrap(), sha);
        // 缺失、弱校验器或长度不符均视为非法
        assert!(response_etag(&[]).is_err());
        let weak = vec![HeaderField {
            name: "etag".into(),
            value: format!("W/\"{sha}\""),
        }];
        assert!(response_etag(&weak).is_err());
        let short = vec![HeaderField {
            name: "etag".into(),
            value: "\"abc\"".into(),
        }];
        assert!(response_etag(&short).is_err());
    }
}
