use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use iroh::{
    Endpoint, EndpointId, RelayUrl,
    endpoint::{Connection, Incoming},
};
use loki_webdav_protocol::{
    Announcement, Node, Response, controller_key, endpoint, read_frame, write_frame,
};
use serde_json::json;
use tokio::{
    sync::mpsc,
    task::{JoinHandle, JoinSet},
    time,
};

use crate::modules::{
    alert::{AlertInput, AlertLevel},
    config::service::ConfigServiceError,
    network,
};

use super::config::RegisteredNode;
use super::{
    ALERT_ID, CONNECTION, EXPORTS, MODULE_ID, RETRY_DELAY, WebDav, config::WEB_DAV_SERVER,
    publish_node,
};

const MAX_CONNECTIONS: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

enum SessionEvent {
    Online(Node, Connection),
    Offline(EndpointId, usize),
}

struct Peer {
    node: Node,
    connection: Connection,
    order: u64,
    eligible: bool,
}

struct Presence {
    peers: BTreeMap<EndpointId, Peer>,
    registered: Option<EndpointId>,
    next_order: u64,
}

impl Presence {
    fn new(registered: Option<EndpointId>) -> Self {
        Self {
            peers: BTreeMap::new(),
            registered,
            next_order: 0,
        }
    }

    fn online(&mut self, node: Node, connection: Connection) {
        self.next_order += 1;
        let id = node.node_id;
        if let Some(previous) = self.peers.insert(
            id,
            Peer {
                node,
                connection,
                order: self.next_order,
                eligible: true,
            },
        ) {
            previous.connection.close(0u32.into(), b"reconnected");
        }
    }

    fn offline(&mut self, id: EndpointId, generation: usize) {
        if self
            .peers
            .get(&id)
            .is_some_and(|peer| peer.connection.stable_id() == generation)
        {
            self.peers.remove(&id);
        }
    }

    fn observe_registration(&mut self, registration: Option<EndpointId>) {
        if registration.is_none()
            && let Some(id) = self.registered
            && let Some(peer) = self.peers.get_mut(&id)
        {
            // 删除当前节点时，等待下一次上线声明；优先采用已在线的候选。
            peer.eligible = false;
        }
        self.registered = registration;
    }

    fn candidate(&self) -> Option<&Node> {
        self.peers
            .values()
            .filter(|peer| peer.eligible && peer.connection.close_reason().is_none())
            .min_by_key(|peer| peer.order)
            .map(|peer| &peer.node)
    }

    fn active(&self) -> Option<&Peer> {
        self.registered
            .and_then(|id| self.peers.get(&id))
            .filter(|peer| peer.connection.close_reason().is_none())
    }
}

impl WebDav {
    pub(super) async fn manage_nodes(self: &Arc<Self>) {
        let mut network = self.config.subscribe_module("network");
        loop {
            let mut conflicts = BTreeSet::new();
            let mut sync = ActiveSync::default();
            let online = async {
                let relay = self.config.value("network", "relay_url").await?;
                let relay = relay.value.as_str().unwrap_or_default().trim();
                if relay.is_empty() {
                    return std::future::pending().await;
                }
                let relay: RelayUrl = relay.parse().context("WebDAV 中转地址无效")?;
                let token = network::relay_token(&self.config).await?;
                let endpoint =
                    endpoint(controller_key(&relay, &token), relay, &token, true).await?;
                self.receive_nodes(endpoint, token, &mut conflicts, &mut sync)
                    .await
            };
            let keep_running = tokio::select! {
                change = network.recv() => change.is_some(),
                result = online => {
                    if let Err(error) = result {
                        self.report_failure(ALERT_ID, error.to_string()).await;
                    }
                    tokio::select! {
                        _ = time::sleep(RETRY_DELAY) => true,
                        change = network.recv() => change.is_some(),
                    }
                },
            };
            sync.update(self, None).await;
            for id in conflicts {
                let _ = self.alert.clear(&conflict_alert(id)).await;
            }
            if !keep_running {
                break;
            }
        }
    }

    pub(super) async fn receive_nodes(
        self: &Arc<Self>,
        endpoint: Endpoint,
        token: String,
        alerts: &mut BTreeSet<EndpointId>,
        sync: &mut ActiveSync,
    ) -> Result<()> {
        let mut configuration = self.config.subscribe_module(MODULE_ID);
        let mut presence = Presence::new(self.registered_id().await?);
        if let Some(id) = presence.registered {
            publish_node(&self.status, &id.to_string()).await;
        }
        let (events, mut receiver) = mpsc::channel(MAX_CONNECTIONS);
        let mut sessions = JoinSet::new();
        let mut retry = time::interval(RETRY_DELAY);
        loop {
            let (changed, is_network_event) = tokio::select! {
                next = endpoint.accept(), if sessions.len() < MAX_CONNECTIONS => {
                    let Some(incoming) = next else { break; };
                    let events = events.clone();
                    let token = token.clone();
                    sessions.spawn(async move { observe_session(incoming, &token, events).await });
                    continue;
                }
                _ = sessions.join_next(), if !sessions.is_empty() => continue,
                next = receiver.recv() => {
                    match next {
                        Some(SessionEvent::Online(node, connection)) => presence.online(node, connection),
                        Some(SessionEvent::Offline(id, generation)) => presence.offline(id, generation),
                        None => break,
                    }
                    (true, true)
                }
                change = configuration.recv() => {
                    let Some(change) = change else { break; };
                    (change.key == WEB_DAV_SERVER, false)
                }
                _ = retry.tick() => (true, false),
            };
            if !changed {
                continue;
            }
            let outcome = self.reconcile_presence(&mut presence).await;
            if let Err(error) = outcome {
                self.report_failure(ALERT_ID, format!("登记 WebDAV 节点失败：{error}"))
                    .await;
                continue;
            }
            let active = presence.active();
            if let Some(active) = active
                && (is_network_event || sync.id != Some(active.connection.stable_id()))
            {
                let _ = self.status.publish(MODULE_ID, CONNECTION, json!({ "public_ip": active.node.connection.public_ip, "port": active.node.connection.port })).await;
            }
            sync.update(self, active).await;
            let conflicts: BTreeSet<_> = presence
                .peers
                .values()
                .filter(|peer| peer.eligible && peer.connection.close_reason().is_none())
                .map(|peer| peer.node.node_id)
                .filter(|id| active.is_some_and(|peer| peer.node.node_id != *id))
                .collect();
            for id in alerts.difference(&conflicts) {
                let _ = self.alert.clear(&conflict_alert(*id)).await;
            }
            for id in conflicts.difference(alerts) {
                let _ = self
                    .alert
                    .publish(
                        &conflict_alert(*id),
                        AlertInput {
                            app: Some(MODULE_ID.into()),
                            level: AlertLevel::Warning,
                            title: "多个 WebDAV 节点同时在线".into(),
                            body: Some(format!(
                                "另一个 WebDAV 节点（{id}）已上线。同步继续使用已登记的节点。"
                            )),
                            callback_url: None,
                        },
                    )
                    .await;
            }
            *alerts = conflicts;
        }
        sync.update(self, None).await;
        Ok(())
    }

    async fn registered_id(&self) -> Result<Option<EndpointId>> {
        Ok(self.registered_node().await?.map(|node| node.node_id))
    }

    async fn registered_node(&self) -> Result<Option<RegisteredNode>> {
        match self.config.value(MODULE_ID, WEB_DAV_SERVER).await {
            Ok(value) => Ok(Some(serde_json::from_value(value.value)?)),
            Err(ConfigServiceError::ValueNotSet { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn reconcile_presence(&self, presence: &mut Presence) -> Result<()> {
        let registered = self.registered_node().await?;
        presence.observe_registration(registered.as_ref().map(|node| node.node_id));
        let node = if registered.is_some() {
            presence.active().map(|peer| &peer.node)
        } else {
            presence.candidate()
        };
        let Some(node) = node else {
            return Ok(());
        };
        let settings = RegisteredNode {
            node_id: node.node_id,
            public_ip: node
                .connection
                .public_ip
                .or_else(|| registered.as_ref().and_then(|node| node.public_ip)),
        };
        if registered.as_ref() != Some(&settings)
            && self
                .config
                .notify_write_if_current(
                    MODULE_ID,
                    WEB_DAV_SERVER,
                    registered.as_ref().map(serde_json::to_value).transpose()?,
                    serde_json::to_value(&settings)?,
                )
                .await?
        {
            presence.registered = Some(settings.node_id);
            publish_node(&self.status, &settings.node_id.to_string()).await;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct ActiveSync {
    id: Option<usize>,
    task: Option<JoinHandle<()>>,
}

impl ActiveSync {
    async fn update(&mut self, service: &Arc<WebDav>, active: Option<&Peer>) {
        let id = active.map(|peer| peer.connection.stable_id());
        if self.id == id {
            return;
        }
        if let Some(task) = &mut self.task {
            task.abort();
            let _ = task.await;
            self.task = None;
        }
        if self.id.is_some() {
            let _ = service.status.publish(MODULE_ID, EXPORTS, json!([])).await;
        }
        self.id = id;
        self.task = active.map(|peer| {
            let connection = peer.connection.clone();
            let http_port = peer.node.connection.port;
            let service = service.clone();
            tokio::spawn(async move { service.maintain_directories(connection, http_port).await })
        });
    }
}

impl Drop for ActiveSync {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn conflict_alert(id: EndpointId) -> String {
    format!("webdav.node-conflict.{id}")
}

async fn observe_session(
    incoming: Incoming,
    token: &str,
    events: mpsc::Sender<SessionEvent>,
) -> Result<()> {
    let (node, connection) = time::timeout(HANDSHAKE_TIMEOUT, async {
        let connection = incoming.await?;
        let (mut send, mut recv) = connection.accept_bi().await?;
        let announcement: Announcement = read_frame(&mut recv).await?;
        let node = announcement.verify(&connection, token)?;
        write_frame(&mut send, &Response::Announced).await?;
        send.finish()?;
        Ok::<_, anyhow::Error>((node, connection))
    })
    .await??;
    let id = node.node_id;
    let generation = connection.stable_id();
    events
        .send(SessionEvent::Online(node, connection.clone()))
        .await?;
    connection.closed().await;
    events.send(SessionEvent::Offline(id, generation)).await?;
    Ok(())
}
