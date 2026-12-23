#[cfg(target_env = "ohos")]
use crate::agent_conversations::ConversationSubscriptions;
use crate::{
    actor::Actor,
    archive::Archive,
    health::Health,
    network::{
        AutoBinding, BindingState, DeviceConnection, InvalidRequestReason, Network, ResponsError,
        Service,
    },
    password::Password,
    reader::Reader,
    storage,
    xbloom::Xbloom,
};
#[cfg(feature = "assistant_private")]
use loki_service_proxy::dy::{Dy, DyLibrary};
use loki_service_proxy::{
    agent_shell::{AgentShell, AgentShellSession},
    alert::Alert,
    debug_http::{HttpDispatch, HttpRoutes, HttpServer},
    download::Download,
    mail::{Mail, MailActivity, MailStatus},
    service_proxy::{ComputerStatus, ServiceProxy, ServiceSnapshot, StatusSubscription},
    slack::SlackStatus,
};
use serde_json::Value;
#[cfg(not(target_env = "ohos"))]
use serde_json::json;
use std::sync::OnceLock;
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::{runtime::Runtime, sync::watch};

pub struct WorkspaceOptions {
    pub directory: PathBuf,
}
impl WorkspaceOptions {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }
}

#[derive(Clone, PartialEq, serde::Serialize)]
pub struct DashboardUpdate {
    generation: u64,
    endpoint_id: Option<String>,
    checked_at: u64,
    connection: DeviceConnection,
    reconnecting: bool,
    error: Option<ResponsError>,
    status: Option<std::collections::BTreeMap<String, std::collections::BTreeMap<String, Value>>>,
    service: Option<ComputerStatus>,
    mail: Option<MailStatus>,
    mail_activity: Option<MailActivity>,
    slack: Option<SlackStatus>,
    agent_shell_sessions: Option<Vec<AgentShellSession>>,
}

impl From<&ServiceSnapshot> for DashboardUpdate {
    fn from(snapshot: &ServiceSnapshot) -> Self {
        Self {
            generation: snapshot.generation,
            endpoint_id: snapshot.endpoint_id.clone(),
            checked_at: snapshot.checked_at,
            connection: snapshot.connection,
            reconnecting: snapshot.reconnecting,
            error: snapshot.error.clone(),
            status: snapshot.status.clone(),
            service: ComputerStatus::from_snapshot(snapshot),
            mail: MailStatus::from_snapshot(snapshot),
            mail_activity: MailActivity::from_snapshot(snapshot),
            slack: SlackStatus::from_snapshot(snapshot),
            agent_shell_sessions: AgentShellSession::from_snapshot(snapshot),
        }
    }
}

#[derive(serde::Serialize)]
pub struct ApplicationData {
    pub state: serde_json::Map<String, Value>,
    pub endpoint_id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceConfiguration {
    pub endpoint_id: String,
    pub relay_url: String,
    pub relay_token: String,
    pub binding: BindingState,
    #[serde(default)]
    pub auto_binding: Option<AutoBinding>,
}

pub struct Workspace {
    network: Arc<Network>,
    proxy: Arc<ServiceProxy>,
    mail: Mail,
    archive: Archive,
    reader: Reader,
    health: Health,
    #[cfg(feature = "assistant_private")]
    dy_library: OnceLock<DyLibrary>,
    #[cfg(feature = "assistant_private")]
    dy_directory: PathBuf,
    password: OnceLock<Password>,
    password_directory: PathBuf,
    rss_image_directory: PathBuf,
    #[cfg(target_env = "ohos")]
    agent_conversations: Arc<ConversationSubscriptions>,
    storage: Actor<WorkspaceStorage>,
    lifecycle: Actor<WorkspaceLifecycle>,
    executor: tokio::runtime::Handle,
}

struct WorkspaceStorage {
    path: PathBuf,
    store: storage::Store,
    xbloom: Option<Arc<Xbloom>>,
}

struct WorkspaceLifecycle {
    network: Arc<Network>,
    runtime: Option<Runtime>,
    http: Option<HttpServer>,
    routes: Arc<HttpRoutes>,
    stopping: bool,
    stopped: Option<watch::Receiver<()>>,
    shutdown: Option<watch::Receiver<()>>,
}

impl WorkspaceLifecycle {
    fn begin_stop(&mut self) {
        if !self.stopping {
            self.stopping = true;
            self.routes.clear();
            if let Some(server) = &mut self.http {
                server.begin_stop();
            }
        }
    }

    fn stop(&mut self) -> watch::Receiver<()> {
        self.begin_stop();
        self.stopped
            .get_or_insert_with(|| {
                let (done, finished) = watch::channel(());
                let http = self.http.take();
                let network = self.network.clone();
                self.runtime
                    .as_ref()
                    .expect("工作空间尚未释放")
                    .spawn(async move {
                        if let Some(server) = http {
                            server.stop().await;
                        }
                        network.shutdown().await;
                        drop(done);
                    });
                finished
            })
            .clone()
    }

    fn shutdown(&mut self) -> watch::Receiver<()> {
        let mut stopped = self.stop();
        self.shutdown
            .get_or_insert_with(|| {
                let (done, finished) = watch::channel(());
                let runtime = self.runtime.take().expect("工作空间尚未释放");
                // 等待运行时退出时，状态线程仍可处理回调发来的请求。
                std::thread::spawn(move || {
                    runtime.block_on(stopped.changed()).ok();
                    runtime.shutdown_timeout(Duration::from_secs(2));
                    drop(done);
                });
                finished
            })
            .clone()
    }
}

impl Drop for WorkspaceLifecycle {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            let http = self.http.take();
            runtime.block_on(async {
                self.network.begin_shutdown();
                if let Some(server) = http {
                    server.stop().await;
                }
                self.network.shutdown().await;
            });
            runtime.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

impl Workspace {
    /// 初始化只读取本机存储，不连接预设服务器；统一持有执行环境。
    pub fn open(options: WorkspaceOptions) -> Result<Self, String> {
        let path = options.directory.join("devices.json");
        let store = storage::load(&path)?;
        let storage = Actor::start(
            "loki-workspace-storage",
            WorkspaceStorage {
                path,
                store,
                xbloom: None,
            },
        )
        .map_err(|_| "无法启动工作空间")?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|_| "无法启动工作空间")?;
        let network = {
            let _enter = runtime.enter();
            Arc::new(Network::new())
        };
        let executor = runtime.handle().clone();
        let proxy = ServiceProxy::new(network.clone(), executor.clone());
        #[cfg(target_env = "ohos")]
        let agent_conversations = Arc::new(ConversationSubscriptions::new(
            proxy.clone(),
            executor.clone(),
        )?);
        let lifecycle = Actor::start(
            "loki-workspace-lifecycle",
            WorkspaceLifecycle {
                network: network.clone(),
                runtime: Some(runtime),
                http: None,
                routes: Arc::new(HttpRoutes::default()),
                stopping: false,
                stopped: None,
                shutdown: None,
            },
        )
        .map_err(|_| "无法启动工作空间")?;
        let mail = Mail::new(proxy.clone());
        let archive = Archive::start(
            options.directory.clone(),
            network.clone(),
            proxy.clone(),
            &executor,
        )
        .map_err(|_| "无法启动归档缓存")?;
        let reader = Reader::start(
            options.directory.join("reader"),
            network.clone(),
            proxy.clone(),
        )?;
        let health = Health::new(options.directory.join("health-cache.db")).with_diary_sync(
            network.clone(),
            proxy.clone(),
            &executor,
        );
        Ok(Self {
            #[cfg(target_env = "ohos")]
            agent_conversations,
            network,
            proxy,
            mail,
            archive,
            reader,
            health,
            #[cfg(feature = "assistant_private")]
            dy_library: OnceLock::new(),
            #[cfg(feature = "assistant_private")]
            dy_directory: options.directory.join("dy"),
            password: OnceLock::new(),
            password_directory: options.directory.join("password"),
            rss_image_directory: options.directory.clone(),
            storage,
            lifecycle,
            executor,
        })
    }
    pub fn network(&self) -> Arc<Network> {
        self.network.clone()
    }
    pub fn doc(&self) -> crate::doc::Doc {
        crate::doc::Doc::new(self.proxy.clone())
    }

    pub fn reader(&self) -> Reader {
        self.reader.clone()
    }

    pub fn archive(&self) -> Archive {
        self.archive.clone()
    }
    pub fn load_state(&self) -> ApplicationData {
        self.storage.call(|state| ApplicationData {
            state: state.store.application.clone(),
            endpoint_id: state.store.endpoint_id.clone(),
        })
    }

    pub fn save_state(&self, state: serde_json::Map<String, Value>) -> Result<(), String> {
        if ["secret_key", "endpoint_id", "version"]
            .iter()
            .any(|key| state.contains_key(*key))
        {
            return Err("应用数据格式无效".into());
        }
        self.storage.call(move |owner| {
            let mut candidate = owner.store.clone();
            candidate.application = state;
            storage::save(&owner.path, &candidate)?;
            owner.store = candidate;
            Ok(())
        })
    }

    pub fn set_service(&self, config: ServiceConfiguration) -> Result<(), ResponsError> {
        let key = self
            .storage
            .call(|owner| owner.store.secret_key.parse())
            .map_err(|_| InvalidRequestReason::InvalidService)?;
        let id = config
            .endpoint_id
            .parse()
            .map_err(|_| InvalidRequestReason::InvalidService)?;
        let mut service = Service::new(key, id, config.relay_url, config.relay_token)?
            .with_binding(config.binding);
        if let Some(options) = config.auto_binding {
            service = service.with_auto_binding(options);
        }
        self.network.set_service(service)?;
        self.archive.resume();
        Ok(())
    }

    pub fn clear_service(&self) {
        self.network.clear_service();
        self.archive.resume();
    }

    pub fn service(&self) -> Option<crate::network::ServiceState> {
        self.network.service()
    }

    pub fn parse_invitation(
        &self,
        payload: &str,
    ) -> Result<crate::pairing::Invitation, ResponsError> {
        crate::pairing::Invitation::decode(payload)
    }

    pub fn set_local_network_available(&self, available: bool) {
        self.network.set_local_network_available(available);
        if available {
            self.archive.resume();
        }
    }

    pub fn reconnect(&self) {
        drop(self.network.sync());
    }

    pub fn xbloom(&self, directory: PathBuf) -> Result<Arc<Xbloom>, String> {
        let proxy = self.proxy.clone();
        let executor = self.executor.clone();
        self.storage.call(move |state| {
            if let Some(xbloom) = &state.xbloom {
                if xbloom.directory() != directory {
                    return Err("xBloom 模块已使用另一个本地目录".into());
                }
                return Ok(xbloom.clone());
            }
            let xbloom = Arc::new(Xbloom::new(proxy, directory, &executor)?);
            state.xbloom = Some(xbloom.clone());
            Ok(xbloom)
        })
    }

    pub fn mail(&self) -> Mail {
        self.mail.clone()
    }

    pub fn health(&self) -> Health {
        self.health.clone()
    }

    pub fn download(&self) -> Download {
        Download::new(self.proxy.clone())
    }

    #[cfg(feature = "assistant_private")]
    pub fn dy(&self) -> Dy {
        Dy::new(self.proxy.clone())
    }

    #[cfg(feature = "assistant_private")]
    pub fn dy_library(&self) -> DyLibrary {
        self.dy_library
            .get_or_init(|| DyLibrary::new(self.proxy.clone(), self.dy_directory.clone()))
            .clone()
    }

    /// 密码库模块：本地镜像根目录为 filesDir/password，首次调用时才创建密钥保险库线程。
    pub fn password(&self) -> Password {
        self.password
            .get_or_init(|| Password::new(self.proxy.clone(), self.password_directory.clone()))
            .clone()
    }

    pub fn alert(&self) -> Alert {
        Alert::new(self.proxy.clone())
    }

    pub fn agent_shell(&self) -> AgentShell {
        AgentShell::new(self.proxy.clone())
    }

    #[cfg(target_env = "ohos")]
    pub(crate) fn agent_conversations(&self) -> Arc<ConversationSubscriptions> {
        self.agent_conversations.clone()
    }

    pub fn slack(&self) -> loki_service_proxy::slack::Slack {
        loki_service_proxy::slack::Slack::new(self.proxy.clone())
    }

    pub fn rss(&self) -> loki_service_proxy::rss::Rss {
        loki_service_proxy::rss::Rss::new(self.proxy.clone())
            .with_image_directory(self.rss_image_directory.clone())
    }

    pub fn register_http_route(
        &self,
        path: &str,
        methods: &[String],
        dispatch: Box<HttpDispatch>,
    ) -> Result<(), String> {
        let path = path.to_owned();
        let methods = methods.to_vec();
        self.lifecycle.call(move |state| {
            if state.stopping {
                return Err("工作空间已停止".into());
            }
            state.routes.register(&path, &methods, dispatch)
        })
    }

    /// 使用当前工作空间的 Network 监听设备回环地址，端口 0 由系统分配。
    pub fn start_http_server(&self, port: u16) -> Result<SocketAddr, String> {
        self.lifecycle.call(move |state| {
            if state.stopping {
                return Err("工作空间已停止".into());
            }
            if let Some(active) = state.http.as_ref().filter(|server| server.is_running()) {
                return Ok(active.address);
            }
            let started = HttpServer::start(
                state.runtime.as_ref().expect("工作空间正在运行").handle(),
                state.network.clone(),
                port,
                state.routes.clone(),
            )
            .map_err(|error| format!("无法启动调试 HTTP 服务：{error}"))?;
            let address = started.address;
            state.http = Some(started);
            Ok(address)
        })
    }

    pub fn respond_http(&self, id: u64, status: u16, body: &str) {
        let body = body.to_owned();
        self.lifecycle.call(move |state| {
            if let Some(server) = &state.http {
                server.respond(id, status, &body);
            }
        });
    }

    pub async fn stop_http_server(&self) {
        if let Some(server) = self.lifecycle.call(|state| state.http.take()) {
            server.stop().await;
        }
    }

    /// 停止新操作并主动取消当前目标的所有请求。
    pub fn begin_stop(&self) {
        self.network.begin_shutdown();
        #[cfg(target_env = "ohos")]
        self.agent_conversations.close();
        self.lifecycle.call(WorkspaceLifecycle::begin_stop);
    }

    pub async fn stop(&self) {
        self.begin_stop();
        let mut stopped = self.lifecycle.call(WorkspaceLifecycle::stop);
        let _ = stopped.changed().await;
    }

    pub async fn close(&self) {
        self.stop().await;
    }

    pub fn shutdown(&self) {
        self.begin_stop();
        let mut finished = self.lifecycle.call(WorkspaceLifecycle::shutdown);
        let _ = self.executor.block_on(finished.changed());
    }

    #[cfg(not(target_env = "ohos"))]
    pub fn execute(&self, operation: &str, payload: &str) -> Value {
        if matches!(operation, "stop" | "close") {
            self.shutdown();
            return json!({"ok":true});
        }
        if operation == "stop_http" {
            self.executor.block_on(self.stop_http_server());
            return json!({"ok":true});
        }
        if self.lifecycle.call(|state| state.stopping) {
            return failure(crate::error::CancelledReason::NetworkClosed.into());
        }
        match operation {
            "load_state" => {
                let data = self.load_state();
                json!({"ok":true,"state":data.state,"endpoint_id":data.endpoint_id})
            }
            "save_state" => match serde_json::from_str(payload)
                .map_err(|_| "应用数据格式无效".to_owned())
                .and_then(|state| self.save_state(state))
            {
                Ok(()) => json!({"ok":true}),
                Err(error) => json!({"ok":false,"error":error}),
            },
            "set_service" => match serde_json::from_str(payload)
                .map_err(|_| InvalidRequestReason::InvalidService.into())
                .and_then(|config| self.set_service(config))
            {
                Ok(()) => json!({"ok":true}),
                Err(error) => failure(error),
            },
            "clear_service" => {
                self.clear_service();
                json!({"ok":true})
            }
            "service" => json!({"ok":true,"service":self.network.service()}),
            "parse_invitation" => match crate::pairing::Invitation::decode(payload) {
                Ok(invitation) => json!({"ok":true,"invitation":invitation}),
                Err(error) => failure(error),
            },
            _ => json!({"ok":false,"error":"未知工作空间操作"}),
        }
    }
    pub fn watch_status(
        &self,
        notify: impl FnMut(DashboardUpdate) -> bool + Send + 'static,
    ) -> StatusSubscription {
        self.proxy
            .subscribe(|snapshot| DashboardUpdate::from(snapshot), notify)
    }
}

#[cfg(not(target_env = "ohos"))]
fn failure(error: ResponsError) -> Value {
    json!({"ok":false,"respons_error":error})
}
impl Drop for Workspace {
    fn drop(&mut self) {
        #[cfg(target_env = "ohos")]
        self.agent_conversations.close();
    }
}
