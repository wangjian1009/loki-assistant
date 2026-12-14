use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::{
    sync::{Notify, oneshot, watch},
    task::JoinHandle,
};

use crate::actor::Actor;
use crate::network::{
    ApiVersion, BindingState, CancelledReason, ConnectionSnapshot, InvalidRequestReason, Network,
    NetworkReason, NotBoundReason, NotConfiguredReason, RequestBody, RequestConnection,
    RequestHandle, RequestOptions, ResponsError, ServiceRequest, ServiceResponse, SseEventType,
    SseRequestOptions, SseUpdate,
};

type Values = BTreeMap<String, Value>;
type StatusValues = BTreeMap<String, Values>;

#[derive(Clone, Default, PartialEq, Serialize)]
pub struct ServiceSnapshot {
    pub generation: u64,
    pub endpoint_id: Option<String>,
    pub checked_at: u64,
    pub error: Option<ResponsError>,
    pub status: Option<StatusValues>,
    pub connection: DeviceConnection,
    pub reconnecting: bool,
    local: StatusValues,
}

pub use crate::network::DeviceConnection;

impl ServiceSnapshot {
    fn with_connection(mut self, connection: &ConnectionSnapshot) -> Self {
        let target_changed = self.generation != connection.generation;
        if target_changed {
            self = Self {
                generation: connection.generation,
                endpoint_id: connection.endpoint_id().map(str::to_owned),
                ..Self::default()
            };
        }
        let binding_error = connection.binding_error();
        if target_changed
            || self.connection != connection.connection
            || self.reconnecting != connection.reconnecting
            || connection.error.is_some()
            || binding_error.is_some()
        {
            self.error = connection.error.clone().or_else(|| binding_error.cloned());
        }
        self.connection = connection.connection;
        self.reconnecting = connection.reconnecting;
        if binding_error.is_some() {
            self.status = None;
            self.local.clear();
        }
        self
    }

    pub fn status<T: DeserializeOwned>(&self, module: &str) -> Option<T> {
        let values = self.status.as_ref()?.get(module)?;
        serde_json::from_value(serde_json::to_value(values).ok()?).ok()
    }

    pub fn local<T: DeserializeOwned>(&self, module: &str, key: &str) -> Option<T> {
        serde_json::from_value(self.local.get(module)?.get(key)?.clone()).ok()
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct ComputerStatus {
    pub name: String,
    pub device_type: ComputerDeviceType,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerDeviceType {
    Computer,
}

impl ComputerStatus {
    pub fn from_snapshot(snapshot: &ServiceSnapshot) -> Option<Self> {
        let status: Self = snapshot.status("service")?;
        (!status.name.trim().is_empty()
            && status.name.len() <= 128
            && !status.name.chars().any(char::is_control))
        .then_some(status)
    }
}

#[derive(Deserialize)]
struct StatusResponse {
    #[serde(rename = "api_version")]
    _api_version: ApiVersion,
    status: StatusValues,
}

impl StatusResponse {
    fn into_status(self) -> Result<StatusValues, ResponsError> {
        let snapshot = ServiceSnapshot {
            status: Some(self.status),
            ..Default::default()
        };
        ComputerStatus::from_snapshot(&snapshot)
            .and(snapshot.status)
            .ok_or_else(|| NetworkReason::InvalidResponse.into())
    }
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum StatusEvent {
    Status {
        data: StatusResponse,
    },
    #[serde(other)]
    Unsupported,
}

impl SseEventType for StatusEvent {}

#[derive(Clone, Deserialize, Serialize)]
pub struct ApiModuleMetadata {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub apis: Vec<ApiMetadata>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ApiMetadata {
    pub id: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub access: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub parameters: Vec<ApiParameter>,
    pub request: Option<ApiDataMetadata>,
    pub response: Option<ApiDataMetadata>,
    #[serde(default)]
    pub supports_sse: bool,
    #[serde(default)]
    pub sse_events: Vec<SseEventMetadata>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ApiParameter {
    pub location: String,
    #[serde(flatten)]
    pub field: ApiField,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ApiDataMetadata {
    pub name: String,
    pub fields: Vec<ApiField>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ApiField {
    pub name: String,
    pub type_name: String,
    pub required: bool,
    pub description: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct SseEventMetadata {
    pub event: String,
    pub data_schema: Value,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ConfigMetadata {
    pub modules: Vec<ConfigModuleMetadata>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ConfigModuleMetadata {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub items: Vec<ConfigItemMetadata>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ConfigItemMetadata {
    pub key: String,
    pub name: String,
    pub description: String,
    pub data_type: ConfigDataType,
    pub required: bool,
    pub default: Option<Value>,
    #[serde(flatten)]
    pub attributes: Values,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ConfigDataType {
    Basic(ConfigBasicType),
    Password { password: PasswordConfigType },
    Reference { r#ref: String },
    Unknown(Value),
}

#[derive(Clone, Deserialize, Serialize)]
pub struct PasswordConfigType {
    pub path: String,
    pub key: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigBasicType {
    String,
    Key,
    Integer,
    Number,
    Boolean,
    Dictionary,
    Structure,
    PasswordReference,
    List,
    FilePath,
    Executable,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StatusMetadata {
    pub api_version: ApiVersion,
    pub modules: Vec<StatusModuleMetadata>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StatusModuleMetadata {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub items: Vec<StatusItemMetadata>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StatusItemMetadata {
    pub key: String,
    pub name: String,
    pub description: String,
    pub remote_access: bool,
    pub schema: StatusSchema,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "data_type", rename_all = "snake_case")]
pub enum StatusSchema {
    String {
        #[serde(default)]
        choices: Vec<StatusChoice>,
    },
    Integer,
    Number,
    Boolean,
    Null,
    Object {
        fields: Vec<StatusField>,
    },
    Array {
        items: Box<StatusSchema>,
    },
    Any,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StatusField {
    pub key: String,
    pub name: String,
    pub description: String,
    pub required: bool,
    pub nullable: bool,
    pub schema: StatusSchema,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StatusChoice {
    pub value: Value,
    pub label: String,
    pub description: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ModuleConfig {
    pub module_id: String,
    pub values: BTreeMap<String, ConfigValue>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ConfigValue {
    pub value: Value,
    pub source: ConfigSource,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    User,
    Default,
    #[serde(other)]
    Unknown,
}

#[derive(Default)]
struct Cache {
    generation: u64,
    apis: BTreeMap<String, ApiModuleMetadata>,
    config_meta: Option<ConfigMetadata>,
    status_meta: Option<StatusMetadata>,
    config: BTreeMap<String, ModuleConfig>,
}

pub struct StatusSubscription {
    task: JoinHandle<()>,
}

impl StatusSubscription {
    pub fn cancel(&self) {
        self.task.abort();
    }
}

impl Drop for StatusSubscription {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub struct ServiceProxy {
    network: Arc<Network>,
    runtime: tokio::runtime::Handle,
    state: watch::Sender<ServiceSnapshot>,
    observer_added: Arc<Notify>,
    active_playbacks: watch::Sender<usize>,
    actor: Actor<ProxyState>,
}

struct ProxyState {
    network: Arc<Network>,
    snapshot: watch::Sender<ServiceSnapshot>,
    // 播放计数只服务于 Dy 的播放让路，public 变体不需要。
    #[cfg(feature = "assistant_private")]
    playbacks: watch::Sender<usize>,
    cache: Cache,
}

struct StatusStream {
    request: CancelOnDrop,
    ended: oneshot::Receiver<Result<(), ResponsError>>,
}

impl StatusStream {
    async fn close(stream: &mut Option<Self>) {
        if let Some(stream) = stream.take() {
            stream.request.0.cancel();
            let _ = stream.ended.await;
        }
    }
}

impl ServiceProxy {
    pub fn new(network: Arc<Network>, runtime: tokio::runtime::Handle) -> Arc<Self> {
        let state = watch::Sender::new(ServiceSnapshot::default());
        let active_playbacks = watch::Sender::new(0);
        let actor = Actor::start(
            ProxyState {
                network: network.clone(),
                snapshot: state.clone(),
                #[cfg(feature = "assistant_private")]
                playbacks: active_playbacks.clone(),
                cache: Cache::default(),
            },
            "loki-service-proxy",
        );
        let proxy = Arc::new(Self {
            network,
            runtime,
            state,
            observer_added: Arc::new(Notify::new()),
            active_playbacks,
            actor,
        });
        let worker = Arc::downgrade(&proxy);
        let connections = proxy.network.connection_updates();
        proxy.runtime.spawn(Self::monitor(worker, connections));
        proxy
    }

    #[cfg(feature = "assistant_private")]
    pub(crate) fn runtime_handle(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    pub(crate) fn spawn(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        self.runtime.spawn(future);
    }

    pub fn snapshot(&self) -> ServiceSnapshot {
        self.state
            .borrow()
            .clone()
            .with_connection(&self.network.connection_snapshot())
    }

    pub fn subscribe<T, P, F>(&self, project: P, changed: F) -> StatusSubscription
    where
        T: Clone + PartialEq + Send + 'static,
        P: Fn(&ServiceSnapshot) -> T + Send + 'static,
        F: FnMut(T) -> bool + Send + 'static,
    {
        StatusSubscription {
            task: self.listen(project, changed),
        }
    }

    pub fn listen<T, P, F>(&self, project: P, mut changed: F) -> JoinHandle<()>
    where
        T: Clone + PartialEq + Send + 'static,
        P: Fn(&ServiceSnapshot) -> T + Send + 'static,
        F: FnMut(T) -> bool + Send + 'static,
    {
        let mut state = self.status_updates();
        let mut connections = self.network.connection_updates();
        self.runtime.spawn(async move {
            let mut previous = None;
            loop {
                let snapshot = state.borrow_and_update().clone();
                let connection = connections.borrow_and_update().clone();
                if connection.closed {
                    break;
                }
                let value = project(&snapshot.with_connection(&connection));
                if previous.as_ref() != Some(&value) {
                    previous = Some(value.clone());
                    if !changed(value) {
                        break;
                    }
                }
                tokio::select! {
                    result = state.changed() => { if result.is_err() { break; } }
                    result = connections.changed() => { if result.is_err() { break; } }
                }
            }
        })
    }

    pub(crate) fn status_updates(&self) -> watch::Receiver<ServiceSnapshot> {
        self.update_target();
        let idle = self.state.receiver_count() == 0;
        let state = self.state.subscribe();
        if idle {
            self.observer_added.notify_one();
        }
        state
    }

    fn update_target(&self) {
        let connection = self.network.connection_snapshot();
        if self.state.borrow().generation < connection.generation {
            self.apply_connection(connection);
        }
    }

    fn apply_connection(&self, connection: ConnectionSnapshot) {
        self.actor.call(move |owner| {
            owner.snapshot.send_if_modified(|state| {
                if state.generation > connection.generation {
                    return false;
                }
                let next = state.clone().with_connection(&connection);
                if *state == next {
                    return false;
                }
                *state = next;
                true
            });
        });
    }

    pub(crate) fn playback_updates(&self) -> watch::Receiver<usize> {
        self.active_playbacks.subscribe()
    }

    #[cfg(feature = "assistant_private")]
    pub(crate) fn start_playback(&self) {
        self.actor
            .call(|owner| owner.playbacks.send_modify(|count| *count += 1));
    }

    #[cfg(feature = "assistant_private")]
    pub(crate) fn end_playback(&self) {
        self.actor
            .call(|owner| owner.playbacks.send_modify(|count| *count -= 1));
    }

    pub(crate) fn publish_local<T: Serialize>(
        &self,
        generation: u64,
        module: &str,
        key: &str,
        value: &T,
    ) {
        let Ok(value) = serde_json::to_value(value) else {
            return;
        };
        self.update_target();
        let module = module.to_owned();
        let key = key.to_owned();
        self.actor.call(move |owner| {
            if owner.network.generation() != generation {
                return;
            }
            owner.snapshot.send_if_modified(|state| {
                if state.generation != generation {
                    return false;
                }
                let module = state.local.entry(module).or_default();
                if module.get(&key) == Some(&value) {
                    return false;
                }
                module.insert(key, value);
                true
            });
        });
    }

    async fn monitor(proxy: Weak<Self>, mut connections: watch::Receiver<ConnectionSnapshot>) {
        let mut stream = None;
        let mut attempted = false;
        let mut generation = 0;
        while let Some(current) = proxy.upgrade() {
            let connection = connections.borrow_and_update().clone();
            current.apply_connection(connection.clone());
            if connection.closed {
                break;
            }
            if generation != connection.generation
                || connection.connection == DeviceConnection::LocalNetworkUnavailable
            {
                generation = connection.generation;
                attempted = false;
            }
            attempted |= connection.reconnecting;
            let state = current.state.clone();
            let observer_added = current.observer_added.clone();
            let network = current.network.clone();
            let observed = state.receiver_count() > 0;
            drop(current);

            let work = async {
                if !connection.is_bound()
                    || connection.connection == DeviceConnection::LocalNetworkUnavailable
                {
                    std::future::pending().await
                }
                if connection.connection == DeviceConnection::Online {
                    attempted = true;
                    Self::watch_status(&proxy, &network, generation, &mut stream).await;
                } else if !connection.reconnecting {
                    if attempted {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    attempted = true;
                    let _ = network.sync_for(Some(generation)).await;
                }
                // 连接或绑定变化由 Network 发布，避免失败结果触发立即再次拨号。
                std::future::pending::<()>().await
            };
            tokio::select! {
                biased;
                result = connections.changed() => { if result.is_err() { break; } }
                _ = observer_added.notified(), if !observed => {}
                _ = state.closed(), if observed => { attempted = false; }
                _ = work, if observed => {}
            }
            StatusStream::close(&mut stream).await;
        }
        StatusStream::close(&mut stream).await;
    }

    async fn watch_status(
        proxy: &Weak<Self>,
        network: &Network,
        generation: u64,
        stream: &mut Option<StatusStream>,
    ) {
        loop {
            let error = Self::subscribe_status(proxy, network, generation, stream).await;
            StatusStream::close(stream).await;
            if matches!(&error, ResponsError::Services(error) if error.code == "sse-not-supported")
            {
                // 旧服务仍可读取一次状态，后续断联由 Network 监视。
                let Some(current) = proxy.upgrade() else {
                    return;
                };
                match current.read_status_for(generation).await {
                    Ok(snapshot) => {
                        if let Some(status) = snapshot.status {
                            current.apply_status(generation, Ok(status));
                        }
                        return;
                    }
                    Err(error) => current.apply_status(generation, Err(error)),
                }
            } else if !matches!(error, ResponsError::Cancelled(_)) {
                let Some(current) = proxy.upgrade() else {
                    return;
                };
                current.apply_status(generation, Err(error));
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    async fn subscribe_status(
        proxy: &Weak<Self>,
        network: &Network,
        generation: u64,
        stream: &mut Option<StatusStream>,
    ) -> ResponsError {
        let (updates, mut snapshots) = watch::channel(None);
        let (done, ended) = oneshot::channel();
        let request = CancelOnDrop(network.request_sse_for::<StatusEvent>(
            Some(generation),
            ServiceRequest::get("/status"),
            SseRequestOptions::default(),
            RequestConnection::Monitor,
            move |update| {
                if let SseUpdate::Event(StatusEvent::Status { data }) = update {
                    updates.send_replace(Some(data.into_status()));
                }
            },
            move |result| {
                let _ = done.send(result);
            },
        ));
        let active = stream.insert(StatusStream { request, ended });
        loop {
            let result = tokio::select! {
                biased;
                Ok(()) = snapshots.changed() => {
                    let Some(current) = proxy.upgrade() else {
                        return CancelledReason::UserRequested.into();
                    };
                    if let Some(result) = snapshots.borrow_and_update().clone() {
                        match result {
                            Ok(status) => current.apply_status(generation, Ok(status)),
                            Err(error) => return error,
                        }
                    }
                    continue;
                }
                result = &mut active.ended => result,
            };
            stream.take();
            return result
                .ok()
                .and_then(Result::err)
                .unwrap_or_else(|| NetworkReason::ConnectionLost.into());
        }
    }

    pub(crate) async fn read_status_for(
        &self,
        generation: u64,
    ) -> Result<ServiceSnapshot, ResponsError> {
        let response = self
            .request::<StatusResponse>(generation, ServiceRequest::get("/status"))
            .await?;
        Ok(ServiceSnapshot {
            generation,
            status: Some(response.data.into_status()?),
            ..ServiceSnapshot::default()
        })
    }

    fn apply_status(&self, generation: u64, result: Result<StatusValues, ResponsError>) {
        let checked_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.actor.call(move |owner| {
            if owner.network.generation() != generation {
                return;
            }
            owner.snapshot.send_if_modified(|state| {
                if state.generation != generation {
                    return false;
                }
                let mut next = state.clone();
                next.checked_at = checked_at;
                match result {
                    Ok(status) => {
                        next.status = Some(status);
                        next.error = None;
                    }
                    Err(error) => next.error = Some(error),
                }
                if *state == next {
                    return false;
                }
                *state = next;
                true
            });
        });
    }

    pub async fn request<T: DeserializeOwned + Send + 'static>(
        &self,
        generation: u64,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
    ) -> Result<ServiceResponse<T>, ResponsError> {
        self.request_with(generation, request, RequestConnection::Dial)
            .await
    }

    pub async fn wait_for_connection(&self, generation: u64) -> Result<(), ResponsError> {
        let mut connections = self.network.connection_updates();
        let _observer = self.status_updates();
        loop {
            {
                let state = connections.borrow_and_update();
                if state.closed {
                    return Err(CancelledReason::NetworkClosed.into());
                }
                if state.generation != generation {
                    return Err(CancelledReason::ServiceChanged.into());
                }
                if let Some(error) = state.binding_error() {
                    return Err(error.clone());
                }
                if state.endpoint_id().is_none() {
                    return Err(NotConfiguredReason::ServiceNotSet.into());
                }
                if state.connection == DeviceConnection::Online {
                    return Ok(());
                }
            }
            connections
                .changed()
                .await
                .map_err(|_| CancelledReason::NetworkClosed)?;
        }
    }

    pub(crate) async fn request_with<T: DeserializeOwned + Send + 'static>(
        &self,
        generation: u64,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        connection_policy: RequestConnection,
    ) -> Result<ServiceResponse<T>, ResponsError> {
        let (sender, receiver) = oneshot::channel();
        let handle = self.network.request_for(
            Some(generation),
            request,
            RequestOptions::default(),
            connection_policy,
            move |result| {
                let _ = sender.send(result);
            },
        );
        let _request = CancelOnDrop(handle);
        receiver
            .await
            .map_err(|_| ResponsError::from(NetworkReason::ReceiveFailed))?
    }

    /// 原始字节透传请求：不做 JSON 解码，返回真实状态、响应头与正文。
    pub(crate) async fn request_raw(
        &self,
        generation: u64,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
    ) -> Result<ServiceResponse<Vec<u8>>, ResponsError> {
        self.request_raw_with(generation, request, RequestConnection::Dial)
            .await
    }

    pub(crate) async fn request_raw_with(
        &self,
        generation: u64,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        connection_policy: RequestConnection,
    ) -> Result<ServiceResponse<Vec<u8>>, ResponsError> {
        let (sender, receiver) = oneshot::channel();
        let handle = self.network.request_raw_for(
            Some(generation),
            request,
            RequestOptions::default(),
            connection_policy,
            move |result| {
                let _ = sender.send(result);
            },
        );
        let _request = CancelOnDrop(handle);
        receiver
            .await
            .map_err(|_| ResponsError::from(NetworkReason::ReceiveFailed))?
    }

    pub(crate) async fn request_raw_with_progress(
        &self,
        generation: u64,
        request: ServiceRequest<Value>,
        progress: impl FnMut(u64, Option<u64>) + Send + 'static,
    ) -> Result<ServiceResponse<Vec<u8>>, ResponsError> {
        let (sender, receiver) = oneshot::channel();
        let handle = self.network.request_raw_progress_for(
            Some(generation),
            request,
            RequestOptions::default(),
            RequestConnection::Dial,
            progress,
            move |result| {
                let _ = sender.send(result);
            },
        );
        let _request = CancelOnDrop(handle);
        receiver
            .await
            .map_err(|_| ResponsError::from(NetworkReason::ReceiveFailed))?
    }

    pub fn request_sse<T: SseEventType + Send + 'static>(
        &self,
        generation: u64,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        update: impl FnMut(SseUpdate<T>) + Send + 'static,
        end: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        self.request_sse_with(generation, request, RequestConnection::Dial, update, end)
    }

    pub(crate) fn request_sse_with<T: SseEventType + Send + 'static>(
        &self,
        generation: u64,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        connection_policy: RequestConnection,
        update: impl FnMut(SseUpdate<T>) + Send + 'static,
        end: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> RequestHandle {
        self.network.request_sse_for(
            Some(generation),
            request,
            SseRequestOptions::default(),
            connection_policy,
            update,
            end,
        )
    }

    pub async fn api_metadata(
        &self,
        generation: u64,
        module: &str,
    ) -> Result<ApiModuleMetadata, ResponsError> {
        let key = module.to_owned();
        if let Some(value) = self.cached(generation, move |cache| cache.apis.get(&key).cloned())? {
            return Ok(value);
        }
        let path = module_path("/discover/modules/", module)?;
        let value = self
            .request::<ApiModuleMetadata>(generation, ServiceRequest::get(path))
            .await?
            .data;
        if value.id != module {
            return Err(NetworkReason::InvalidResponse.into());
        }
        let saved = value.clone();
        self.cached(generation, move |cache| {
            cache.apis.insert(saved.id.clone(), saved)
        })?;
        Ok(value)
    }

    pub async fn config_metadata(&self, generation: u64) -> Result<ConfigMetadata, ResponsError> {
        if let Some(value) = self.cached(generation, |cache| cache.config_meta.clone())? {
            return Ok(value);
        }
        let value = self
            .request::<ConfigMetadata>(generation, ServiceRequest::get("/meta"))
            .await?
            .data;
        let saved = value.clone();
        self.cached(generation, move |cache| cache.config_meta = Some(saved))?;
        Ok(value)
    }

    pub async fn status_metadata(&self, generation: u64) -> Result<StatusMetadata, ResponsError> {
        if let Some(value) = self.cached(generation, |cache| cache.status_meta.clone())? {
            return Ok(value);
        }
        let value = self
            .request::<StatusMetadata>(generation, ServiceRequest::get("/stats/meta"))
            .await?
            .data;
        let saved = value.clone();
        self.cached(generation, move |cache| cache.status_meta = Some(saved))?;
        Ok(value)
    }

    pub fn cached_config(
        &self,
        generation: u64,
        module: &str,
    ) -> Result<Option<ModuleConfig>, ResponsError> {
        let module = module.to_owned();
        self.cached(generation, move |cache| cache.config.get(&module).cloned())
    }

    pub async fn refresh_config(
        &self,
        generation: u64,
        module: &str,
    ) -> Result<ModuleConfig, ResponsError> {
        let path = module_path("/data/", module)?;
        let value = self
            .request::<ModuleConfig>(generation, ServiceRequest::get(path))
            .await?
            .data;
        if value.module_id != module {
            return Err(NetworkReason::InvalidResponse.into());
        }
        let saved = value.clone();
        self.cached(generation, move |cache| {
            cache.config.insert(saved.module_id.clone(), saved)
        })?;
        Ok(value)
    }

    fn cached<T: Send + 'static>(
        &self,
        generation: u64,
        action: impl FnOnce(&mut Cache) -> T + Send + 'static,
    ) -> Result<T, ResponsError> {
        self.actor.call(move |owner| {
            owner.network.with_target(|current, target, closed| {
                if closed {
                    return Err(CancelledReason::NetworkClosed.into());
                }
                if current != generation {
                    return Err(CancelledReason::ServiceChanged.into());
                }
                require_bound(target.map(|(_, binding)| binding))?;
                if owner.cache.generation != generation {
                    owner.cache = Cache {
                        generation,
                        ..Cache::default()
                    };
                }
                Ok(action(&mut owner.cache))
            })
        })
    }

    pub(crate) fn bound_generation(&self, endpoint: &str) -> Result<u64, ResponsError> {
        self.network.with_target(|generation, target, closed| {
            if closed {
                return Err(CancelledReason::NetworkClosed.into());
            }
            let (id, binding) = target.ok_or(NotConfiguredReason::ServiceNotSet)?;
            if id.to_string() != endpoint {
                return Err(CancelledReason::ServiceChanged.into());
            }
            require_bound(Some(binding))?;
            Ok(generation)
        })
    }
}

impl Drop for ServiceProxy {
    fn drop(&mut self) {
        self.observer_added.notify_one();
    }
}

fn require_bound(binding: Option<BindingState>) -> Result<(), ResponsError> {
    match binding {
        Some(BindingState::Bound { .. }) => Ok(()),
        Some(BindingState::Failed { error }) => Err(error),
        Some(_) => Err(NotBoundReason::BindingRequired.into()),
        None => Err(NotConfiguredReason::ServiceNotSet.into()),
    }
}

struct CancelOnDrop(RequestHandle);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn module_path(prefix: &str, module: &str) -> Result<String, ResponsError> {
    if module.is_empty()
        || !module
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(InvalidRequestReason::InvalidPath.into());
    }
    Ok(format!("{prefix}{module}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn listener_deduplicates_selected_values_and_drops_old_target_data() {
        let network = Arc::new(Network::new());
        let proxy = ServiceProxy::new(network.clone(), tokio::runtime::Handle::current());
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        let listener = proxy.listen(
            |state| (state.generation, state.local::<u64>("test", "value")),
            move |value| send.send(value).is_ok(),
        );
        let update = async |receive: &mut tokio::sync::mpsc::UnboundedReceiver<_>| {
            tokio::time::timeout(Duration::from_secs(2), receive.recv())
                .await
                .unwrap()
                .unwrap()
        };
        assert_eq!(update(&mut receive).await, (0, None));
        proxy.publish_local(0, "test", "value", &42);
        assert_eq!(update(&mut receive).await, (0, Some(42)));
        proxy.publish_local(0, "test", "something_else", &true);
        network.clear_service();
        proxy.update_target();
        proxy.publish_local(0, "test", "value", &100);
        assert_eq!(update(&mut receive).await, (1, None));
        assert_eq!(proxy.snapshot().local::<u64>("test", "value"), None);
        network.shutdown().await;
        listener.await.unwrap();
    }

    #[tokio::test]
    async fn requests_requiring_an_existing_connection_do_not_dial() {
        use crate::network::Service;
        use iroh::SecretKey;

        let network = Arc::new(Network::new());
        let credential =
            serde_json::from_value(json!({"token": "b".repeat(64), "bound_at": 1})).unwrap();
        let service = Service::new(
            SecretKey::generate(),
            SecretKey::generate().public(),
            "http://127.0.0.1:9/".into(),
            "test-token".into(),
        )
        .unwrap()
        .with_binding(BindingState::Bound { credential });
        network.set_service(service).unwrap();
        let proxy = ServiceProxy::new(network.clone(), tokio::runtime::Handle::current());
        let generation = network.generation();
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            proxy.request_with::<Value>(
                generation,
                ServiceRequest::get("/status"),
                RequestConnection::Existing,
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.is_connection_lost());

        let (done, result) = oneshot::channel();
        let _stream = proxy.request_sse_with::<crate::network::SseEvent<Value>>(
            generation,
            ServiceRequest::get("/status"),
            RequestConnection::Existing,
            |_| panic!("未连接时不得收到事件"),
            move |result| {
                let _ = done.send(result);
            },
        );
        let error = tokio::time::timeout(Duration::from_secs(1), result)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.is_connection_lost());
        assert!(!network.connection_snapshot().reconnecting);
        network.shutdown().await;
    }

    #[test]
    fn absent_sse_metadata_is_compatible_with_older_services() {
        let metadata: ApiMetadata = serde_json::from_value(json!({
            "id": "start-sync", "method": "POST", "path": "/mail/sync-runs"
        }))
        .unwrap();
        assert!(!metadata.supports_sse);
        assert!(metadata.sse_events.is_empty());
    }
}
