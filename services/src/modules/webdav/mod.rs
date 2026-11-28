mod config;
mod deployment;
mod sync;
#[cfg(test)]
mod tests;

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
use loki_webdav_protocol::{Client, Directory, Request, Response, read_frame, write_frame};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{sync::Notify, task::JoinSet, time};

use crate::{
    modules::{
        alert::{AlertInput, AlertLevel, AlertService},
        config::service::ConfigService,
        discover::registry::{MODULE_DESCRIPTORS, ModuleRegistration},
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
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

#[linkme::distributed_slice(MODULE_DESCRIPTORS)]
static DESCRIPTOR: ModuleRegistration = ModuleRegistration {
    id: MODULE_ID,
    name: "WebDAV 同步",
    description: "生成独立 WebDAV 节点身份，管理目录访问并同步文件。",
    version: env!("CARGO_PKG_VERSION"),
};

#[loki_status]
fn webdav_status() -> StatusModuleMetadata {
    StatusModuleMetadata {
        id: MODULE_ID.into(),
        name: "WebDAV 同步".into(),
        description: "已生成的 WebDAV 节点身份。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            StatusItemMetadata::new(
                NODE_ID,
                "节点 Endpoint ID",
                "生成部署文件时绑定的节点公钥。",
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
            status: Arc::clone(context.status),
            stopping: Notify::new(),
        })
    },
};

#[derive(Debug)]
struct WebDav {
    config: Arc<ConfigService>,
    alert: Arc<AlertService>,
    status: Arc<StatusService>,
    stopping: Notify,
}

impl ServiceExtension for WebDav {
    fn router(&self) -> Router {
        Router::new()
    }

    fn config_notification_router(&self) -> Router {
        config::notification_router((Arc::clone(&self.config), Arc::clone(&self.status)))
    }

    fn run(self: Arc<Self>, _port: u16) -> ExtensionFuture<'static> {
        Box::pin(async move {
            tokio::select! {
                _ = self.stopping.notified() => {},
                _ = self.reconcile_configuration() => {},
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

struct Configured {
    client: Client,
    mappings: Vec<Mapping>,
    pushed: Result<()>,
    _reports: JoinSet<()>,
}

impl WebDav {
    async fn reconcile_configuration(self: &Arc<Self>) {
        let mut webdav = self.config.subscribe_module(MODULE_ID);
        let mut network = self.config.subscribe_module("network");
        let mut prior_directories = BTreeSet::new();
        loop {
            // 当前远端配置的结果返回后再发送下一份配置，保持下发顺序。
            let mut configured = self.apply_configuration().await;
            if let Ok(Some(configured)) = &configured
                && configured.pushed.is_ok()
            {
                let next: BTreeSet<_> = configured
                    .mappings
                    .iter()
                    .map(|mapping| mapping.directory.name.clone())
                    .collect();
                for name in prior_directories.difference(&next) {
                    let _ = self.alert.clear(&directory_alert(name)).await;
                }
                prior_directories = next;
            }
            let mut changes = async || {
                tokio::select! {
                    change = webdav.recv() => change.is_some(),
                    change = network.recv() => change.is_some(),
                }
            };
            tokio::select! {
                biased;
                changed = changes() => if !changed { break; },
                result = self.synchronize(&mut configured) => {
                    if let Err(error) = result {
                        self.report_failure(ALERT_ID, error.to_string()).await;
                    }
                    // 连接或本地 I/O 短暂失败时重试，配置变更可提前唤醒。
                    tokio::select! {
                        _ = time::sleep(RETRY_DELAY) => {},
                        changed = changes() => if !changed { break; },
                    }
                },
            }
        }
    }

    async fn apply_configuration(self: &Arc<Self>) -> Result<Option<Configured>> {
        let Some((identity, target)) = deployment::active(&self.config).await? else {
            if self
                .config
                .value(MODULE_ID, config::DIRECTORIES)
                .await?
                .value
                .as_array()
                .is_some_and(|directories| !directories.is_empty())
            {
                anyhow::bail!("请先保存 WebDAV 部署文件，生成并部署节点身份");
            }
            let _ = self.alert.clear(ALERT_ID).await;
            return Ok(None);
        };
        publish_node(&self.status, &target.to_string()).await;
        let mappings = self.mappings().await?;
        let (relay_url, relay_token) = deployment::relay(&self.config).await?;
        let client = time::timeout(
            CONNECT_TIMEOUT,
            Client::connect(
                identity,
                target,
                relay_url.as_deref(),
                relay_token.as_deref(),
            ),
        )
        .await
        .context("WebDAV 节点连接超时")?
        .context("无法初始化 WebDAV 节点连接")?;
        let mut reports = JoinSet::new();
        reports.spawn(Arc::clone(self).receive_reports(client.endpoint().clone(), target));
        let pushed = client
            .configure(
                mappings
                    .iter()
                    .map(|mapping| mapping.directory.clone())
                    .collect(),
            )
            .await
            .context("无法向 WebDAV 节点下发目录配置");
        Ok(Some(Configured {
            client,
            mappings,
            pushed,
            _reports: reports,
        }))
    }

    async fn synchronize(&self, configured: &mut Result<Option<Configured>>) -> Result<()> {
        match configured {
            Ok(Some(configured)) => {
                std::mem::replace(&mut configured.pushed, Ok(()))?;
                self.sync_directories(&configured.client, std::mem::take(&mut configured.mappings))
                    .await
            }
            Ok(None) => std::future::pending().await,
            Err(error) => Err(anyhow::anyhow!("{error}")),
        }
    }

    async fn receive_reports(self: Arc<Self>, endpoint: iroh::Endpoint, target: iroh::EndpointId) {
        let mut peers = JoinSet::new();
        loop {
            tokio::select! {
                next = endpoint.accept(), if peers.len() < 16 => match next {
                    Some(incoming) => {
                        let service = Arc::clone(&self);
                        peers.spawn(async move {
                            if let Ok(Ok(connection)) = time::timeout(CONNECT_TIMEOUT, incoming).await
                                && connection.remote_id() == target
                            {
                                service.report_connection(connection).await;
                            }
                        });
                    }
                    None => break,
                },
                _ = peers.join_next(), if !peers.is_empty() => {},
            }
        }
    }

    async fn report_connection(&self, connection: iroh::endpoint::Connection) {
        while let Ok(Ok((mut send, mut recv))) =
            time::timeout(Duration::from_secs(90), connection.accept_bi()).await
        {
            let request = time::timeout(CONNECT_TIMEOUT, read_frame(&mut recv)).await;
            let response = match request {
                Ok(Ok(Request::Report(info))) if info.port > 0 => {
                    let _ = self
                        .status
                        .publish(MODULE_ID, CONNECTION, json!(info))
                        .await;
                    match self.mappings().await {
                        Ok(mappings) => Response::Configuration(
                            mappings
                                .into_iter()
                                .map(|mapping| mapping.directory)
                                .collect(),
                        ),
                        Err(_) => Response::Rejected {
                            reason: "无法读取 WebDAV 目录配置".into(),
                        },
                    }
                }
                _ => Response::Rejected {
                    reason: "WebDAV 连接上报无效".into(),
                },
            };
            if let Ok(Ok(())) =
                time::timeout(CONNECT_TIMEOUT, write_frame(&mut send, &response)).await
            {
                let _ = send.finish();
            }
        }
    }

    async fn sync_directories(&self, client: &Client, mappings: Vec<Mapping>) -> Result<()> {
        let state_root = deployment::private_root().await?.join("webdav-sync");
        tokio::fs::create_dir_all(&state_root)
            .await
            .context("无法建立 WebDAV 同步状态目录")?;
        let state_root = tokio::fs::canonicalize(state_root).await?;
        let private = deployment::private_root().await?;
        anyhow::ensure!(
            state_root.starts_with(&private),
            "WebDAV 同步状态目录必须位于 services 私有配置目录内"
        );
        let _ = self.alert.clear(ALERT_ID).await;
        let mut tasks = FuturesUnordered::new();
        for (index, mapping) in mappings.iter().enumerate() {
            tasks.push(self.sync_directory(client, mapping, index, &mappings, &state_root));
        }
        tasks.next().await;
        std::future::pending().await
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
                    async {
                        let _ = self.alert.clear(alert).await;
                    },
                )
                .await
            },
            |error| async move {
                self.report_failure(alert, format!("同步目录 {}：{error}", directory.name))
                    .await;
            },
        )
        .await;
    }

    async fn mappings(&self) -> Result<Vec<Mapping>> {
        let directories = self.config.value(MODULE_ID, config::DIRECTORIES).await?;
        let mut mappings = Vec::new();
        for entry in directories
            .value
            .as_array()
            .context("WebDAV 目录列表格式无效")?
        {
            let name = entry["name"].as_str().context("WebDAV 目录名称无效")?;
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
