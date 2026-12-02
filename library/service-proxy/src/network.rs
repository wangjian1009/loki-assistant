use futures_util::future::BoxFuture;
use http::{Method, StatusCode};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, SecretKey, Watcher,
    endpoint::{Connection, RecvStream, presets},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
};
use uuid::Uuid;

pub(crate) const PAIR_ALPN: &[u8] = b"loki-assistant/pair/1";
const SERVICES_ALPN: &[u8] = b"loki-assistant/services/1";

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
#[derive(Clone, Debug)]
pub struct ServiceRequest<B = Value> {
    pub method: Method,
    pub path: String,
    pub query: Vec<QueryParameter>,
    pub body: Option<B>,
}
impl ServiceRequest {
    pub fn get(path: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            path: path.into(),
            query: vec![],
            body: None,
        }
    }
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

#[derive(Clone, Copy, Deserialize, Serialize)]
pub enum ApiVersion {
    #[serde(rename = "1")]
    V1,
}

#[derive(Serialize)]
struct WireRequest<'a, B> {
    api_version: ApiVersion,
    request_id: Uuid,
    binding_token: &'a str,
    method: &'a str,
    path: &'a str,
    query: &'a [QueryParameter],
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a B>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_mode: Option<ResponseMode>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum ResponseMode {
    Sse,
}

#[derive(Deserialize)]
struct WireResponse {
    #[serde(rename = "api_version")]
    _api_version: ApiVersion,
    request_id: Uuid,
    status: u16,
    body: Value,
}

#[derive(Deserialize)]
struct SseResponseHead {
    #[serde(rename = "api_version")]
    _api_version: ApiVersion,
    request_id: Uuid,
    status: u16,
    content_type: StreamContentType,
    body: Option<Value>,
}

#[derive(Deserialize)]
enum StreamContentType {
    #[serde(rename = "text/event-stream")]
    Events,
    #[serde(rename = "application/json")]
    Json,
}

impl SseResponseHead {
    fn status(self, id: Uuid) -> Result<StatusCode, ResponsError> {
        if self.request_id != id {
            return Err(NetworkReason::InvalidResponse.into());
        }
        let status = StatusCode::from_u16(self.status)
            .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
        match self.content_type {
            StreamContentType::Events if status.is_success() && self.body.is_none() => Ok(status),
            StreamContentType::Json if status.is_client_error() || status.is_server_error() => {
                Err(ResponsError::api(
                    &self.body.ok_or(NetworkReason::InvalidResponse)?,
                    self.status,
                )?)
            }
            _ => Err(NetworkReason::InvalidResponse.into()),
        }
    }
}

async fn read_frame(
    recv: &mut RecvStream,
    limit: usize,
    idle: Duration,
) -> Result<Option<Vec<u8>>, ResponsError> {
    async fn fill(
        recv: &mut RecvStream,
        mut buffer: &mut [u8],
        idle: Duration,
        mut at_boundary: bool,
    ) -> Result<bool, ResponsError> {
        while !buffer.is_empty() {
            match tokio::time::timeout(idle, recv.read(buffer)).await {
                Ok(Ok(Some(n))) => {
                    at_boundary = false;
                    buffer = &mut buffer[n..];
                }
                Ok(Ok(None)) if at_boundary => return Ok(false),
                Ok(_) => return Err(NetworkReason::ReceiveFailed.into()),
                Err(_) => return Err(NetworkReason::RequestTimeout.into()),
            }
        }
        Ok(true)
    }

    let mut length = [0; 4];
    if !fill(recv, &mut length, idle, true).await? {
        return Ok(None);
    }
    let length = u32::from_be_bytes(length) as usize;
    if length > limit {
        return Err(NetworkReason::ResponseTooLarge.into());
    }
    let mut bytes = vec![0; length];
    fill(recv, &mut bytes, idle, false).await?;
    Ok(Some(bytes))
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
        let connection = self.connect(endpoint, PAIR_ALPN).await?;
        let (mut send, mut recv) = connection
            .open_bi()
            .await
            .map_err(|_| ResponsError::from(NetworkReason::SendFailed))?;
        let request = json!({"api_version":"1","type":"pairing.bind","pairing_id":invitation.pairing_id,"pairing_token":invitation.pairing_token,"device_name":device_name,"device_type":"mobile"});
        sent.store(true, Ordering::SeqCst);
        send.write_all(&serde_json::to_vec(&request).unwrap())
            .await
            .map_err(|_| ResponsError::from(NetworkReason::SendFailed))?;
        send.finish()
            .map_err(|_| ResponsError::from(NetworkReason::SendFailed))?;
        let result = async {
            let bytes = recv
                .read_to_end(16_384)
                .await
                .map_err(|_| ResponsError::from(NetworkReason::ReceiveFailed))?;
            let reply: Value = serde_json::from_slice(&bytes)
                .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
            if let Some(status) = reply["status"].as_u64() {
                let status = u16::try_from(status)
                    .ok()
                    .filter(|s| (400..600).contains(s))
                    .ok_or_else(|| ResponsError::from(NetworkReason::InvalidResponse))?;
                return Err(ResponsError::api(&reply, status)?);
            }
            if reply["api_version"] != "1"
                || reply["type"] != "pairing.bound"
                || reply["endpoint_id"] != self.id.to_string()
            {
                return Err(NetworkReason::InvalidResponse.into());
            }
            let credential: BindingCredential = serde_json::from_value(
                json!({"token":reply["binding_token"],"bound_at":reply["bound_at"]}),
            )
            .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
            Ok(credential)
        }
        .await;
        connection.close(0u32.into(), b"finished");
        result
    }
}

fn encode_request(
    credential: &BindingCredential,
    request: &ServiceRequest<impl Serialize>,
    id: Uuid,
    response_mode: Option<ResponseMode>,
) -> Result<Vec<u8>, ResponsError> {
    if !request.path.starts_with('/')
        || request.path.starts_with("//")
        || request.path.contains(['?', '#', '\\'])
        || request.path.chars().any(char::is_control)
    {
        return Err(InvalidRequestReason::InvalidPath.into());
    }
    let bytes = serde_json::to_vec(&WireRequest {
        api_version: ApiVersion::V1,
        request_id: id,
        binding_token: &credential.token,
        method: request.method.as_str(),
        path: &request.path,
        query: &request.query,
        body: request.body.as_ref(),
        response_mode,
    })
    .map_err(|_| ResponsError::from(InvalidRequestReason::InvalidBody))?;
    let upload = response_mode.is_none()
        && request.method == Method::POST
        && request
            .path
            .strip_prefix("/agent-shell/sessions/")
            .and_then(|rest| rest.strip_suffix("/attachments"))
            .is_some_and(|session| !session.is_empty() && !session.contains('/'));
    let limit = if upload { 3_145_728 } else { 1_048_576 };
    if bytes.len() > limit {
        return Err(InvalidRequestReason::RequestTooLarge.into());
    }
    Ok(bytes)
}

async fn send_request(
    connection: &Connection,
    bytes: &[u8],
    sent: &AtomicBool,
) -> Result<RecvStream, ResponsError> {
    let (mut send, recv) = connection
        .open_bi()
        .await
        .map_err(|_| ResponsError::from(NetworkReason::SendFailed))?;
    sent.store(true, Ordering::SeqCst);
    send.write_all(bytes)
        .await
        .map_err(|_| ResponsError::from(NetworkReason::SendFailed))?;
    send.finish()
        .map_err(|_| ResponsError::from(NetworkReason::SendFailed))?;
    Ok(recv)
}

async fn read_response(
    mut recv: RecvStream,
    id: Uuid,
) -> Result<(StatusCode, Value), ResponsError> {
    let bytes = recv
        .read_to_end(4_194_304)
        .await
        .map_err(|error| match error {
            iroh::endpoint::ReadToEndError::TooLong => {
                ResponsError::from(NetworkReason::ResponseTooLarge)
            }
            _ => ResponsError::from(NetworkReason::ReceiveFailed),
        })?;
    let reply: WireResponse = serde_json::from_slice(&bytes)
        .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
    if reply.request_id != id {
        return Err(NetworkReason::InvalidResponse.into());
    }
    let status = StatusCode::from_u16(reply.status)
        .ok()
        .filter(|s| s.is_success() || s.is_client_error() || s.is_server_error())
        .ok_or_else(|| ResponsError::from(NetworkReason::InvalidResponse))?;
    if !status.is_success() {
        return Err(ResponsError::api(&reply.body, status.as_u16())?);
    }
    if status == StatusCode::NO_CONTENT && !reply.body.is_null() {
        return Err(NetworkReason::InvalidResponse.into());
    }
    Ok((status, reply.body))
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
        request: ServiceRequest<impl Serialize + Send + Sync + 'static>,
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
        request: ServiceRequest<impl Serialize + Send + Sync + 'static>,
        options: RequestOptions,
        connection_policy: RequestConnection,
        on_end: impl FnOnce(Result<ServiceResponse<T>, ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        self.execute(
            expected,
            connection_policy,
            move |exchange| async move {
                validate_timeout(options.timeout)?;
                let id = exchange.id;
                let deadline = exchange.deadline(options.timeout);
                let recv = exchange.open(&request, None, options.timeout).await?;
                let (status, data) = tokio::time::timeout_at(deadline, read_response(recv, id))
                    .await
                    .map_err(|_| NetworkReason::RequestTimeout)??;
                let data =
                    serde_json::from_value(data).map_err(|_| NetworkReason::InvalidResponse)?;
                Ok((status, data))
            },
            on_end,
        )
    }

    pub fn request_sse<T: SseEventType + Send + 'static>(
        &self,
        request: ServiceRequest<impl Serialize + Send + Sync + 'static>,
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
        request: ServiceRequest<impl Serialize + Send + Sync + 'static>,
        options: SseRequestOptions,
        connection_policy: RequestConnection,
        mut on_update: impl FnMut(SseUpdate<T>) + Send + 'static,
        on_end: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        let watch_link = matches!(connection_policy, RequestConnection::Monitor);
        self.execute(expected, connection_policy, move |exchange| async move {
            validate_timeout(options.open_timeout)?;
            if options.idle_timeout.is_zero() {
                return Err(InvalidRequestReason::InvalidTimeout.into());
            }
            let id = exchange.id;
            let generation = exchange.generation;
            let deadline = exchange.deadline(options.open_timeout);
            let mut recv = exchange.open(&request, Some(ResponseMode::Sse), options.open_timeout).await?;
            let head = tokio::time::timeout_at(
                deadline, read_frame(&mut recv, 16_384, options.open_timeout),
            ).await.map_err(|_| NetworkReason::RequestTimeout)??.ok_or(NetworkReason::InvalidResponse)?;
            let head = serde_json::from_slice::<SseResponseHead>(&head).map_err(|_| NetworkReason::InvalidResponse)?;
            let status = head.status(id)?;
            on_update(SseUpdate::Opened(ServiceResponse {
                request_id: id,
                status,
                generation,
                data: (),
            }));
            let mut received = false;
            loop {
                let frame = if watch_link && !received {
                    tokio::time::timeout_at(deadline, read_frame(&mut recv, 1_048_576, options.idle_timeout))
                        .await.map_err(|_| NetworkReason::ConnectionLost)?
                } else {
                    read_frame(&mut recv, 1_048_576, options.idle_timeout).await
                };
                let frame = frame.map_err(|error| {
                    if watch_link && matches!(&error, ResponsError::Network(failure)
                        if matches!(failure.reason, NetworkReason::ReceiveFailed | NetworkReason::RequestTimeout)) {
                        NetworkReason::ConnectionLost.into()
                    } else {
                        error
                    }
                })?;
                let Some(frame) = frame else {
                    return if watch_link { Err(NetworkReason::ConnectionLost.into()) } else { Ok((status, ())) };
                };
                if !frame.is_empty() {
                    let event: T = serde_json::from_slice(&frame).map_err(|_| NetworkReason::InvalidResponse)?;
                    if event.supported() {
                        received = true;
                        on_update(SseUpdate::Event(event));
                    }
                }
                // 即使接收缓冲区已有数据，也允许取消信号优先处理。
                tokio::task::yield_now().await;
            }
        }, move |result| on_end(result.map(|_| ())))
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
        Operation: Future<Output = Result<(StatusCode, T), ResponsError>> + Send,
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
                    .map(|(status, data)| ServiceResponse {
                        request_id: id,
                        status,
                        generation,
                        data,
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

impl Exchange {
    fn deadline(&self, timeout: Duration) -> tokio::time::Instant {
        self.started + timeout
    }

    async fn open(
        self,
        request: &ServiceRequest<impl Serialize>,
        mode: Option<ResponseMode>,
        timeout: Duration,
    ) -> Result<RecvStream, ResponsError> {
        let deadline = self.deadline(timeout);
        let bytes = encode_request(&self.credential, request, self.id, mode)?;
        tokio::time::timeout_at(deadline, async {
            let (reply, result) = oneshot::channel();
            notify(&self.commands, Command::Acquire(self.id, reply));
            let connection = result.await.map_err(|_| CancelledReason::NetworkClosed)??;
            let _ = self.connection.send(connection.clone());
            send_request(&connection, &bytes, &self.sent).await
        })
        .await
        .map_err(|_| NetworkReason::RequestTimeout)?
    }
}

fn validate_timeout(timeout: Duration) -> Result<(), ResponsError> {
    if !(Duration::from_secs(1)..=Duration::from_secs(30)).contains(&timeout) {
        return Err(InvalidRequestReason::InvalidTimeout.into());
    }
    Ok(())
}
