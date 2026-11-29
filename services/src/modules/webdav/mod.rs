mod config;
mod registration;
mod sync;
#[cfg(test)]
mod tests;

pub(crate) use config::{migrate_credentials, migrate_node_registration};

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use axum::Router;
use futures_util::{StreamExt, stream::FuturesUnordered};
use loki_services_macros::loki_status;
use loki_webdav_protocol::{Client, Directory};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Notify, watch},
    time,
};

use crate::{
    modules::{
        alert::{AlertInput, AlertLevel, AlertService},
        config::service::{ConfigService, ModuleSubscription},
        discover::registry::{MODULE_DESCRIPTORS, ModuleRegistration},
        notification::{NotificationService, protocol::NotificationRequest},
        status::{
            StatusService,
            model::{StatusFieldMetadata, StatusItemMetadata, StatusModuleMetadata, StatusSchema},
        },
    },
    services::{EXTENSIONS, ExtensionFuture, ExtensionRegistration, ServiceExtension},
};

const MODULE_ID: &str = "webdav";
const ALERT_ID: &str = "webdav.sync";
const NODE_ID: &str = "node_id";
const CONNECTION: &str = "connection";
const RETRY_DELAY: Duration = Duration::from_secs(8);

#[linkme::distributed_slice(MODULE_DESCRIPTORS)]
static DESCRIPTOR: ModuleRegistration = ModuleRegistration {
    id: MODULE_ID,
    name: "WebDAV 同步",
    description: "接收 WebDAV 节点的上线声明，管理目录访问并同步文件。",
    version: env!("CARGO_PKG_VERSION"),
};

#[loki_status]
fn webdav_status() -> StatusModuleMetadata {
    StatusModuleMetadata {
        id: MODULE_ID.into(),
        name: "WebDAV 同步".into(),
        description: "已登记的 WebDAV 节点及其最近的连接信息。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            StatusItemMetadata::new(
                NODE_ID,
                "节点 Endpoint ID",
                "已登记节点的公钥。",
                StatusSchema::string(),
            )
            .local_only(),
            StatusItemMetadata::new(
                CONNECTION,
                "节点连接信息",
                "由已认证的 WebDAV 节点报告的公网 IP 和 HTTP 端口。",
                StatusSchema::Object {
                    fields: vec![
                        StatusFieldMetadata::new(
                            "public_ip",
                            "公网 IP",
                            "节点报告的公网 IP，未知时为空。",
                            StatusSchema::string(),
                        )
                        .nullable(),
                        StatusFieldMetadata::new(
                            "port",
                            "WebDAV HTTP 端口",
                            "节点上正在监听的 WebDAV HTTP 端口。",
                            StatusSchema::Integer,
                        ),
                    ],
                },
            )
            .local_only(),
        ],
    }
}

#[linkme::distributed_slice(EXTENSIONS)]
static EXTENSION: ExtensionRegistration = ExtensionRegistration {
    build: |context| {
        Arc::new(WebDav {
            config: Arc::clone(context.config),
            alert: Arc::clone(context.alert),
            notification: Arc::clone(context.notification),
            status: Arc::clone(context.status),
            stopping: Notify::new(),
            directory_rejected: Arc::new(Notify::new()),
            blocked_directories: watch::Sender::new(BTreeSet::new()),
        })
    },
};

#[derive(Debug)]
struct WebDav {
    config: Arc<ConfigService>,
    alert: Arc<AlertService>,
    notification: Arc<NotificationService>,
    status: Arc<StatusService>,
    stopping: Notify,
    directory_rejected: Arc<Notify>,
    blocked_directories: watch::Sender<BTreeSet<String>>,
}

impl ServiceExtension for WebDav {
    fn router(&self) -> Router {
        Router::new()
    }

    fn config_notification_router(&self) -> Router {
        config::notification_router((
            Arc::clone(&self.config),
            Arc::clone(&self.directory_rejected),
        ))
    }

    fn run(self: Arc<Self>, _port: u16) -> ExtensionFuture<'static> {
        Box::pin(async move {
            let mut active = BTreeSet::new();
            self.check_local_directories(&mut active).await;
            tokio::select! {
                _ = self.stopping.notified() => {},
                _ = self.manage_nodes() => {},
                _ = self.monitor_local_directories(active) => {},
            }
        })
    }

    fn stop(&self) -> ExtensionFuture<'_> {
        Box::pin(async { self.stopping.notify_one() })
    }
}

struct Mapping {
    directory: Directory,
    path: String,
}

impl WebDav {
    async fn monitor_local_directories(&self, mut active: BTreeSet<String>) {
        let mut configuration = self.config.subscribe_module(MODULE_ID);
        let mut tick = time::interval(RETRY_DELAY);
        loop {
            tokio::select! {
                _ = tick.tick() => {},
                _ = self.directory_rejected.notified() => {},
                Some(change) = configuration.recv() => {
                    if change.key != config::DIRECTORIES {
                        continue;
                    }
                }
            }
            self.check_local_directories(&mut active).await;
        }
    }

    async fn check_local_directories(&self, active: &mut BTreeSet<String>) {
        if let Err(error) = self.refresh_local_directory_alerts(active).await {
            log::warn!("无法检查 WebDAV 本机同步目录：{error}");
        }
    }

    async fn refresh_local_directory_alerts(&self, active: &mut BTreeSet<String>) -> Result<()> {
        let snapshot = self.config.editing_snapshot(MODULE_ID).await?;
        let accepted = self.config.value(MODULE_ID, config::DIRECTORIES).await?;
        let mut next = BTreeSet::new();
        let mut blocked = BTreeSet::new();
        for record in snapshot["data"][config::DIRECTORIES]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(name) = record["name"].as_str() else {
                continue;
            };
            let prior_path = accepted
                .value
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["name"] == name)
                .and_then(|row| row["local_path"].as_str());
            let editing = record["local_path"]
                .as_str()
                .filter(|path| Some(*path) != prior_path);
            let mut missing = Vec::new();
            for (description, path) in [("已生效配置", prior_path), ("待确认配置", editing)]
            {
                let Some(path) = path else { continue };
                let absolute = config::absolute_path(path)?;
                if tokio::fs::metadata(absolute)
                    .await
                    .is_err_and(|error| config::is_missing_directory(&error))
                {
                    missing.push(format!("{description}中的本机路径 {path} 不存在。"));
                }
            }
            let monitor = snapshot["monitor_states"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|state| state["item"] == config::DIRECTORIES && state["instance"] == name);
            let id = format!("webdav.local-directory.{name}");
            let notice = if !missing.is_empty() {
                Some((
                    "WebDAV 本机同步目录不存在",
                    format!("目录 {name} 的{}", missing.join("\n")),
                ))
            } else {
                monitor
                    .filter(|state| state["status"] == "failed")
                    .and_then(|state| state["error"]["message"].as_str())
                    .map(|message| ("WebDAV 目录配置校验失败", format!("目录 {name}：{message}")))
            };
            if let Some((title, detail)) = notice {
                self.alert
                    .publish(
                        &id,
                        AlertInput {
                            app: Some(MODULE_ID.into()),
                            level: AlertLevel::Warning,
                            title: title.into(),
                            body: Some(detail),
                            callback_url: None,
                        },
                    )
                    .await?;
                blocked.insert(name.to_owned());
                next.insert(id);
            } else if active.contains(&id)
                && monitor.is_some_and(|state| state["status"] == "pending")
            {
                blocked.insert(name.to_owned());
                next.insert(id);
            }
        }
        for id in active.difference(&next) {
            self.alert.clear(id).await?;
        }
        *active = next;
        self.blocked_directories.send_if_modified(|current| {
            if *current == blocked {
                return false;
            }
            *current = blocked;
            true
        });
        Ok(())
    }

    async fn sync_directories(
        &self,
        client: &Client,
        node: iroh::EndpointId,
        mappings: &[Mapping],
    ) -> Result<()> {
        let state_root = config::private_root()
            .await?
            .join("webdav-sync")
            .join(node.to_string());
        tokio::fs::create_dir_all(&state_root)
            .await
            .context("无法建立 WebDAV 同步状态目录")?;
        let state_root = tokio::fs::canonicalize(state_root).await?;
        let private = config::private_root().await?;
        anyhow::ensure!(
            state_root.starts_with(&private),
            "WebDAV 同步状态目录必须位于 services 私有配置目录内"
        );
        let _ = self.alert.clear(ALERT_ID).await;
        let mut tasks = FuturesUnordered::new();
        for (index, mapping) in mappings.iter().enumerate() {
            tasks.push(self.sync_directory(client, mapping, index, mappings, &state_root));
        }
        tasks.next().await;
        std::future::pending().await
    }

    async fn maintain_directories(&self, connection: iroh::endpoint::Connection) {
        let node = connection.remote_id();
        let client = Client::new(connection);
        let mut config = self.config.subscribe_module(MODULE_ID);
        let mut blocked = self.blocked_directories.subscribe();
        let mut alerts = BTreeSet::new();
        loop {
            // 等待下发完成后再提交下一份目录配置，保持密码轮换与撤销的顺序。
            let configured = async {
                let unavailable = blocked.borrow_and_update().clone();
                let mappings = self.mappings(&unavailable).await?;
                client
                    .configure(
                        mappings
                            .iter()
                            .map(|mapping| mapping.directory.clone())
                            .collect(),
                    )
                    .await
                    .context("无法向 WebDAV 节点下发目录配置")?;
                Ok::<_, anyhow::Error>(mappings)
            }
            .await;
            let result = match configured {
                Ok(mappings) => {
                    let next = mappings
                        .iter()
                        .map(|mapping| mapping.directory.name.clone())
                        .collect();
                    for name in alerts.difference(&next) {
                        let _ = self.alert.clear(&directory_alert(name)).await;
                    }
                    alerts = next;
                    tokio::select! {
                        change = directory_change(&mut config, &mut blocked) => if change { continue; } else { break; },
                        result = self.sync_directories(&client, node, &mappings) => result,
                    }
                }
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                self.report_failure(ALERT_ID, error.to_string()).await;
            }
            tokio::select! {
                _ = time::sleep(RETRY_DELAY) => {},
                change = directory_change(&mut config, &mut blocked) => if !change { break; },
            }
        }
    }

    async fn sync_directory(
        &self,
        client: &Client,
        mapping: &Mapping,
        index: usize,
        mappings: &[Mapping],
        state_root: &Path,
    ) {
        let directory = &mapping.directory;
        let alert = directory_alert(&directory.name);
        let alert = alert.as_str();
        retry_directory(
            || async {
                let path = resolve_mapping(index, mappings).await?;
                let state = state_root.join(format!(
                    "{}-{:x}.json",
                    directory.name,
                    Sha256::digest(path.as_os_str().as_encoded_bytes())
                ));
                sync::run(
                    client,
                    &directory.name,
                    &directory.password,
                    &path,
                    &state,
                    |action, path| {
                        let message = format!("{} / {path}", directory.name);
                        log::info!(target: "loki_services::webdav_sync", "{action}成功 {message}");
                        self.notification.trigger(NotificationRequest {
                            title: format!("文件同步完成 · {action}"),
                            body: Some(message),
                            app: Some("sync".into()),
                            callback_url: None,
                        });
                    },
                    async {
                        let _ = self.alert.clear(alert).await;
                    },
                )
                .await
            },
            |error| async move {
                if error.is::<config::LocalDirectoryMissing>() {
                    let _ = self.alert.clear(alert).await;
                } else {
                    self.report_failure(alert, format!("同步目录 {}：{error}", directory.name))
                        .await;
                }
            },
        )
        .await;
    }

    async fn mappings(&self, blocked: &BTreeSet<String>) -> Result<Vec<Mapping>> {
        let directories = self.config.value(MODULE_ID, config::DIRECTORIES).await?;
        let mut mappings = Vec::new();
        for entry in directories
            .value
            .as_array()
            .context("WebDAV 目录列表格式无效")?
        {
            let name = entry["name"].as_str().context("WebDAV 目录名称无效")?;
            if blocked.contains(name) {
                continue;
            }
            let (record, [password]) = self
                .config
                .read_record_with_passwords(
                    MODULE_ID,
                    config::DIRECTORIES,
                    name,
                    [config::PASSWORD],
                )
                .await
                .context("无法读取 WebDAV 目录访问密码")?;
            let password = password.context("WebDAV 目录缺少访问密码")?;
            let path = record["local_path"]
                .as_str()
                .context("本机同步目录格式无效")?;
            mappings.push(Mapping {
                directory: Directory {
                    name: name.to_owned(),
                    password,
                },
                path: path.to_owned(),
            });
        }
        Ok(mappings)
    }

    async fn report_failure(&self, alert: &str, message: String) {
        let _ = self
            .alert
            .publish(
                alert,
                AlertInput {
                    app: Some(MODULE_ID.into()),
                    level: AlertLevel::Warning,
                    title: "WebDAV 同步等待恢复".into(),
                    body: Some(message),
                    callback_url: None,
                },
            )
            .await;
    }
}

async fn directory_change(
    config: &mut ModuleSubscription,
    blocked: &mut watch::Receiver<BTreeSet<String>>,
) -> bool {
    loop {
        tokio::select! {
            changed = blocked.changed() => return changed.is_ok(),
            changed = config.recv() => match changed {
                Some(change) if change.key == self::config::DIRECTORIES => return true,
                Some(_) => {},
                None => return false,
            }
        }
    }
}

async fn retry_directory<Attempt, Report>(
    mut attempt: impl FnMut() -> Attempt,
    mut report: impl FnMut(anyhow::Error) -> Report,
) where
    Attempt: std::future::Future<Output = Result<()>>,
    Report: std::future::Future<Output = ()>,
{
    loop {
        let error = attempt()
            .await
            .err()
            .unwrap_or_else(|| anyhow::anyhow!("同步任务提前结束"));
        report(error).await;
        time::sleep(RETRY_DELAY).await;
    }
}

fn directory_alert(name: &str) -> String {
    format!("webdav.directory.{name}")
}

async fn publish_node(status: &StatusService, node: &str) {
    if status
        .publish(MODULE_ID, NODE_ID, json!(node))
        .await
        .is_err()
    {
        log::warn!("无法发布 WebDAV 节点 Endpoint ID");
    }
}

async fn resolve_mapping(index: usize, mappings: &[Mapping]) -> Result<PathBuf> {
    let path = config::canonical_sync_path(&mappings[index].path).await?;
    for (other_index, other) in mappings.iter().enumerate() {
        if other_index != index
            && let Ok(other) = config::canonical_sync_path(&other.path).await
        {
            anyhow::ensure!(
                !path.starts_with(&other) && !other.starts_with(&path),
                "本机同步目录不能与另一个同步目录重叠"
            );
        }
    }
    Ok(path)
}
