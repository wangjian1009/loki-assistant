use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::Router;

use crate::{
    modules::{
        alert::AlertService, archive, config, control_center, discover, doc, download, dy, elfeed,
        emacs, health, llm, network, notification::NotificationService, password, service,
        status::StatusService, xbloom,
    },
    runtime::RuntimeState,
};

pub struct ExtensionContext<'a> {
    pub alert: &'a Arc<AlertService>,
    pub config: &'a Arc<config::service::ConfigService>,
    pub notification: &'a Arc<NotificationService>,
    pub status: &'a Arc<StatusService>,
    pub password: &'a password::Module,
    pub emacs: &'a emacs::Module,
}

pub type ExtensionFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

pub trait ServiceExtension: std::fmt::Debug + Send + Sync {
    fn router(&self) -> Router;
    fn config_notification_router(&self) -> Router {
        Router::new()
    }
    fn run(self: Arc<Self>, port: u16) -> ExtensionFuture<'static>;
    fn stop(&self) -> ExtensionFuture<'_>;
}

pub struct ExtensionRegistration {
    pub build: fn(&ExtensionContext<'_>) -> Arc<dyn ServiceExtension>,
}

#[linkme::distributed_slice]
pub static EXTENSIONS: [ExtensionRegistration];

/// 控制中心服务模块的组合根。
#[derive(Debug)]
pub struct Services {
    pub health: health::Module,
    pub discover: discover::Module,
    pub config: config::Module,
    pub service: service::Module,
    pub notification: Arc<NotificationService>,
    pub status: Arc<StatusService>,
    pub alert: Arc<AlertService>,
    pub emacs: emacs::Module,
    pub elfeed: elfeed::ElfeedService,
    pub doc: doc::DocService,
    archive: archive::Module,
    dy: dy::DyService,
    downloads: download::DownloadService,
    pub xbloom: xbloom::XbloomService,
    llm: Arc<llm::LlmService>,
    pub network: Arc<network::NetworkService>,
    pub password: password::Module,
    extensions: Vec<Arc<dyn ServiceExtension>>,
    _config_notification_router: Arc<Router>,
}

/// 与需求文档中的 CoreService 名称兼容的别名。
pub type CoreService = Services;

fn prepare_config_migration(
    document: &mut serde_json::Value,
) -> Result<bool, config::service::ConfigServiceError> {
    crate::modules::webdav::migrate_node_registration(document)
}

impl Services {
    pub fn build() -> Self {
        Self::with_config(
            config::service::ConfigService::from_registry(),
            NotificationService::new(),
            None,
            llm::Monitor::memory(),
            None,
            None,
        )
    }

    pub fn migrate_config(
        path: impl AsRef<std::path::Path>,
    ) -> Result<bool, config::service::ConfigServiceError> {
        let path = path.as_ref();
        let store = password::service::PasswordEnvironment::store_from_env()
            .map_err(|error| config::service::ConfigServiceError::Storage(error.to_string()))?;
        let legacy = config::service::ConfigService::rewrite_storage(
            path,
            |document| {
                prepare_config_migration(document)?;
                Ok(true)
            },
            false,
        )?;
        let webdav = crate::modules::webdav::migrate_credentials(path, &store)?;
        Ok(legacy || webdav)
    }

    pub async fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let password_environment = password::service::PasswordEnvironment::from_env()?;
        let config_path = config::service::ConfigService::storage_path()?;
        config::service::ConfigService::rewrite_storage(
            &config_path,
            prepare_config_migration,
            false,
        )?;
        crate::modules::webdav::migrate_credentials(&config_path, &password_environment.store)?;
        let home = config_path
            .parent()
            .and_then(std::path::Path::parent)
            .ok_or(std::io::Error::other("无法确定本机缓存目录"))?;
        let notification = NotificationService::load(home.join(".cache/assistant/notification"))?;
        let llm_archive = home.join(".cache/assistant/llm/requests");
        let llm_monitor = llm::Monitor::load(config_path.with_file_name("llm-usage.json"))?;
        let brew_log = config_path.with_file_name("xbloom-brews.json");
        crate::modules::slack::migrate_legacy_cache(&home.join(".cache"))?;
        let services = Self::with_config(
            config::service::ConfigService::load(config_path)?,
            notification,
            Some(password_environment),
            llm_monitor,
            Some(llm_archive),
            Some(brew_log),
        );
        services.llm.reload_authorization().await?;
        Ok(services)
    }

    fn with_config(
        config: config::service::ConfigService,
        notification: NotificationService,
        password_environment: Option<password::service::PasswordEnvironment>,
        llm_monitor: llm::Monitor,
        llm_archive: Option<PathBuf>,
        brew_log: Option<PathBuf>,
    ) -> Self {
        let discover = discover::Module::new();
        let notification = Arc::new(notification);
        let status = Arc::new(StatusService::new());
        let alert = Arc::new(AlertService::new(
            Arc::clone(&status),
            Arc::clone(&notification),
        ));
        let service = service::Module::new(Arc::clone(&status));
        let password = password::Module::new(password_environment, Arc::clone(&notification));
        let config = config.with_password_service(password.service());
        let downloads = download::DownloadService::new();
        let network = Arc::new(
            network::NetworkService::new(
                config.clone(),
                Arc::new(network::IrohRelayRegistrar::new()),
                Arc::clone(&notification),
                Arc::clone(&alert),
                Arc::clone(&status),
                Duration::from_secs(10),
            )
            .with_downloads(downloads.clone()),
        );
        let base_config = Arc::new(config.clone());
        let emacs = emacs::Module::new(
            Arc::clone(&base_config),
            Arc::clone(&notification),
            Arc::clone(&status),
        );
        let health = health::Module::new(emacs.service());
        let elfeed = elfeed::ElfeedService::new(emacs.service());
        let doc = doc::DocService::new(emacs.service());
        let archive = archive::Module::new(
            config::service::ConfigService::storage_path()
                .ok()
                .map(|path| path.with_file_name("archive")),
        );
        let dy = dy::DyService::new(Arc::clone(&base_config));
        let xbloom = xbloom::XbloomService::new(emacs.service(), brew_log);
        let llm = Arc::new(llm::LlmService::new(
            Arc::clone(&base_config),
            llm_monitor,
            llm_archive,
        ));
        let context = ExtensionContext {
            alert: &alert,
            config: &base_config,
            notification: &notification,
            status: &status,
            password: &password,
            emacs: &emacs,
        };
        let extensions: Vec<_> = EXTENSIONS
            .iter()
            .map(|entry| (entry.build)(&context))
            .collect();
        let config = config::Module::from_service(config);
        let config_notification_router = Arc::new(
            extensions.iter().fold(
                llm::notification_router(llm.clone())
                    .merge(control_center::notification_router())
                    .merge(network::notification_router(network.clone())),
                |router, extension| router.merge(extension.config_notification_router()),
            ),
        );
        config
            .service()
            .attach_notifications(&config_notification_router);

        Self {
            health,
            service,
            discover,
            config,
            notification,
            status,
            alert,
            emacs,
            elfeed,
            doc,
            archive,
            dy,
            downloads,
            xbloom,
            llm,
            network,
            password,
            extensions,
            _config_notification_router: config_notification_router,
        }
    }

    pub fn router(&self, runtime: Arc<RuntimeState>) -> Router {
        let router = Router::new()
            .merge(self.health.router(runtime))
            .merge(self.discover.router())
            .merge(self.config.router())
            .merge(self.notification.router())
            .merge(self.status.router())
            .merge(self.alert.router())
            .merge(self.network.router())
            .merge(self.emacs.router())
            .merge(self.doc.router())
            .merge(self.elfeed.router())
            .merge(crate::modules::reading::router(self.doc.clone()))
            .merge(self.archive.router())
            .merge(self.dy.router(self.downloads.clone()))
            .merge(self.downloads.router())
            .merge(self.xbloom.router())
            .merge(self.llm.router())
            .merge(self.password.router());
        self.extensions
            .iter()
            .fold(router, |router, extension| router.merge(extension.router()))
    }

    pub fn start_extensions(&self, port: u16) -> Vec<tokio::task::JoinHandle<()>> {
        self.extensions
            .iter()
            .map(|extension| tokio::spawn(Arc::clone(extension).run(port)))
            .collect()
    }

    pub async fn stop_extensions(&self, tasks: Vec<tokio::task::JoinHandle<()>>) {
        for extension in &self.extensions {
            extension.stop().await;
        }
        for task in tasks {
            let _ = task.await;
        }
    }

    pub async fn stop_downloads(&self) {
        self.downloads.stop().await;
    }

    pub async fn flush_llm_usage(&self) -> bool {
        self.llm.monitor.flush().await
    }

    pub async fn resume_config_edits(&self) {
        self.config.service().resume_edits().await;
    }

    pub async fn configured_http_port(&self) -> Result<u16, config::service::ConfigServiceError> {
        service::http_port(&self.config.service()).await
    }

    pub fn attach_remote(self: &Arc<Self>, runtime: &Arc<RuntimeState>) {
        let runtime = Arc::downgrade(runtime);
        self.network.set_remote_dispatcher(Arc::new(
            crate::modules::network::remote::HttpDispatcher::new(move || {
                let runtime = runtime.upgrade()?;
                Some(runtime.services().router(runtime))
            }),
        ));
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn http_port_is_registered_and_validated_by_the_config_routes() {
        let services = Arc::new(Services::build());
        let app = services.router(Arc::new(RuntimeState::new(Arc::clone(&services))));
        assert_eq!(
            services.configured_http_port().await.unwrap(),
            crate::runtime::DEFAULT_HTTP_PORT
        );
        let metadata = app
            .clone()
            .oneshot(Request::get("/meta/service").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = to_bytes(metadata.into_body(), usize::MAX).await.unwrap();
        let metadata: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(metadata["items"][0]["key"], "http_port");
        assert_eq!(
            metadata["items"][0]["integer_range"],
            json!({"min": 1, "max": 65535})
        );
        for (value, status) in [
            ("48000", 200),
            ("0", 400),
            ("65536", 400),
            ("-1", 400),
            ("48000.5", 400),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::put("/editing/service/http_port")
                        .header("content-type", "application/json")
                        .body(Body::from(value))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status);
        }
        assert_eq!(services.configured_http_port().await.unwrap(), 48000);
    }

    #[tokio::test]
    async fn publishers_and_http_readers_share_the_services_owned_instance() {
        let services = Arc::new(Services::build());
        // 网络构造和 Emacs 业务发布必须写到组合根持有的同一个实例。
        assert_eq!(
            services.status.value("network", "my").await.unwrap().value["status"],
            "offline"
        );
        assert!(
            services
                .status
                .value("service", "start_at")
                .await
                .unwrap()
                .value
                .as_u64()
                .unwrap()
                > 0
        );
        let runtime = json!({"pid":42,"version":"31.1","started_at":1,"reported_at":2});
        services
            .emacs
            .service()
            .receive_status(
                serde_json::from_value(json!({
                    "emacs": {"runtime": runtime.clone()}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            services
                .status
                .value("emacs", "runtime")
                .await
                .unwrap()
                .value,
            runtime
        );

        let app = services.router(Arc::new(RuntimeState::new(Arc::clone(&services))));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/status/emacs/runtime")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["value"], runtime);
        assert!(
            Services::build()
                .status
                .value("emacs", "runtime")
                .await
                .is_err()
        );
    }
}
