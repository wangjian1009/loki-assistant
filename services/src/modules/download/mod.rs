mod routes;

use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    io,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{body::Bytes, http::Extensions};
use iroh::EndpointId;
use tokio::{
    io::{AsyncReadExt, DuplexStream, duplex},
    sync::Notify,
    task::AbortHandle,
    time::{Instant, sleep_until},
};
use uuid::Uuid;

use crate::{
    modules::network::remote::AuthenticatedPeer,
    process::{Process, WeakProcess},
};

const BLOCK_SIZE: usize = 512 * 1024;
const BUFFER_BLOCKS: usize = 4;
const MAX_ACTIVE: usize = 2;
const MAX_TERMINAL: usize = 128;
const IDLE: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadOwner {
    Local,
    Peer(EndpointId),
}

impl DownloadOwner {
    pub(crate) fn from_extensions(extensions: &Extensions) -> Self {
        extensions
            .get::<AuthenticatedPeer>()
            .map(|peer| Self::Peer(peer.endpoint_id()))
            .unwrap_or(Self::Local)
    }
}

#[derive(Debug)]
pub(crate) struct DownloadSource {
    pub(crate) key: String,
    pub(crate) filename: String,
    pub(crate) content_type: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadError {
    InvalidRequest,
    NotFound,
    BlockConflict,
    ConcurrencyLimit,
    SourceFailed,
    Unavailable,
}

#[derive(Clone, Debug)]
pub(crate) struct DownloadService {
    registry: Process<Registry>,
}

#[derive(Debug, Default)]
struct Registry {
    entries: HashMap<Uuid, Entry>,
    terminal_order: VecDeque<Uuid>,
    stopped: bool,
}

impl Drop for Registry {
    fn drop(&mut self) {
        for entry in self.entries.values() {
            entry.producer.abort();
        }
    }
}

#[derive(Debug)]
struct Entry {
    owner: DownloadOwner,
    source: DownloadSource,
    ack_through: Option<u64>,
    phase: Phase,
    producer: AbortHandle,
}

#[derive(Debug)]
enum Phase {
    Active(Active),
    Terminal(Terminal),
}

#[derive(Debug)]
struct Terminal {
    expires: Instant,
    outcome: Outcome,
}

#[derive(Debug)]
enum Outcome {
    Completed { total_bytes: u64 },
    Failed,
}

#[derive(Debug)]
struct Active {
    blocks: VecDeque<Bytes>,
    sent_through: Option<u64>,
    total_bytes: Option<u64>,
    idle_until: Instant,
    signals: Arc<Signals>,
}

#[derive(Debug, Default)]
struct Signals {
    capacity: Notify,
    deadline: Notify,
}

pub(super) struct Snapshot {
    filename: String,
    content_type: String,
    ack_through: Option<u64>,
    state: &'static str,
    total_bytes: Option<u64>,
    idle_expires_at: Option<u64>,
}

pub(super) enum Block {
    Data { bytes: Bytes },
    Pending,
    Completed { total_bytes: u64 },
}

impl DownloadService {
    pub(crate) fn new() -> Self {
        Self {
            registry: Process::start(Registry::default()),
        }
    }

    pub(crate) async fn start<F, Fut>(
        &self,
        owner: DownloadOwner,
        source: DownloadSource,
        producer: F,
    ) -> Result<Uuid, DownloadError>
    where
        F: FnOnce(DuplexStream) -> Fut + Send + 'static,
        Fut: Future<Output = io::Result<()>> + Send + 'static,
    {
        validate_source(&source)?;
        let process = self.registry.downgrade();
        self.registry
            .call(move |registry| {
                if registry.stopped {
                    return Err(DownloadError::Unavailable);
                }
                registry.remove_expired(Instant::now());
                let mut active_count = 0;
                for (id, entry) in &registry.entries {
                    if matches!(entry.phase, Phase::Active(_)) {
                        if entry.owner == owner && entry.source.key == source.key {
                            return Ok(*id);
                        }
                        active_count += 1;
                    }
                }
                if active_count >= MAX_ACTIVE {
                    return Err(DownloadError::ConcurrencyLimit);
                }

                let id = Uuid::new_v4();
                let signals = Arc::new(Signals::default());
                let task = tokio::spawn(produce(process, id, Arc::clone(&signals), producer));
                registry.entries.insert(
                    id,
                    Entry {
                        owner,
                        source,
                        ack_through: None,
                        phase: Phase::Active(Active {
                            blocks: VecDeque::new(),
                            sent_through: None,
                            total_bytes: None,
                            idle_until: Instant::now() + IDLE,
                            signals,
                        }),
                        producer: task.abort_handle(),
                    },
                );
                Ok(id)
            })
            .await
    }

    pub(crate) async fn cancel_peer(&self, peer: EndpointId) {
        self.registry
            .call(move |registry| registry.remove_owner(DownloadOwner::Peer(peer)))
            .await;
    }

    pub(crate) async fn stop(&self) {
        self.registry
            .call(|registry| {
                registry.stopped = true;
                for (_, entry) in registry.entries.drain() {
                    entry.producer.abort();
                }
                registry.terminal_order.clear();
            })
            .await;
    }

    pub(super) async fn status(
        &self,
        owner: DownloadOwner,
        id: Uuid,
    ) -> Result<Snapshot, DownloadError> {
        self.registry
            .call(move |registry| registry.snapshot(owner, id))
            .await
    }

    pub(super) async fn block(
        &self,
        owner: DownloadOwner,
        id: Uuid,
        index: u64,
    ) -> Result<Block, DownloadError> {
        self.registry
            .call(move |registry| registry.block(owner, id, index))
            .await
    }

    pub(super) async fn ack(
        &self,
        owner: DownloadOwner,
        id: Uuid,
        index: u64,
    ) -> Result<(), DownloadError> {
        self.registry
            .call(move |registry| registry.ack(owner, id, index))
            .await
    }
}

async fn produce<F, Fut>(
    process: WeakProcess<Registry>,
    id: Uuid,
    signals: Arc<Signals>,
    producer: F,
) where
    F: FnOnce(DuplexStream) -> Fut + Send + 'static,
    Fut: Future<Output = io::Result<()>> + Send + 'static,
{
    let (writer, reader) = duplex(8 * 1024);
    let stream = async {
        tokio::try_join!(
            async { producer(writer).await },
            pump(&process, id, reader, &signals)
        )
    };
    let result = tokio::select! {
        result = stream => result,
        () = reap(&process, id, &signals) => return,
    };
    let Some(registry) = process.upgrade() else {
        return;
    };
    registry
        .call(move |registry| match result {
            Ok(((), bytes)) => {
                if let Ok(active) = registry.active(id) {
                    active.total_bytes = Some(bytes);
                }
            }
            Err(_) => registry.terminate(id, Outcome::Failed),
        })
        .await;
    drop(registry);
    reap(&process, id, &signals).await;
}

async fn pump(
    process: &WeakProcess<Registry>,
    id: Uuid,
    mut reader: DuplexStream,
    signals: &Signals,
) -> io::Result<u64> {
    let mut total: u64 = 0;
    loop {
        loop {
            let has_capacity = process
                .upgrade()
                .ok_or_else(source_gone)?
                .call(move |registry| {
                    Ok::<_, io::Error>(registry.active(id)?.blocks.len() < BUFFER_BLOCKS)
                })
                .await?;
            if has_capacity {
                break;
            }
            signals.capacity.notified().await;
        }

        let mut bytes = vec![0; BLOCK_SIZE];
        let mut length = 0;
        while length < BLOCK_SIZE {
            let count = reader.read(&mut bytes[length..]).await?;
            if count == 0 {
                break;
            }
            length += count;
        }
        if length == 0 {
            return Ok(total);
        }
        total = total
            .checked_add(length as u64)
            .ok_or_else(|| io::Error::other("下载数据过大"))?;
        bytes.truncate(length);
        process
            .upgrade()
            .ok_or_else(source_gone)?
            .call(move |registry| {
                registry.active(id)?.blocks.push_back(Bytes::from(bytes));
                Ok::<_, io::Error>(())
            })
            .await?;
        if length < BLOCK_SIZE {
            return Ok(total);
        }
    }
}

async fn reap(process: &WeakProcess<Registry>, id: Uuid, signals: &Signals) {
    loop {
        let Some(registry) = process.upgrade() else {
            return;
        };
        let until = registry
            .call(move |registry| {
                let until = match &registry.entries.get(&id)?.phase {
                    Phase::Active(active) => active.idle_until,
                    Phase::Terminal(terminal) => terminal.expires,
                };
                if until <= Instant::now() {
                    registry.remove(id);
                    return None;
                }
                Some(until)
            })
            .await;
        drop(registry);
        let Some(until) = until else {
            return;
        };
        tokio::select! {
            () = sleep_until(until) => {}
            () = signals.deadline.notified() => {}
        }
    }
}

fn source_gone() -> io::Error {
    io::Error::other("下载已经结束")
}

impl Registry {
    fn snapshot(&mut self, owner: DownloadOwner, id: Uuid) -> Result<Snapshot, DownloadError> {
        self.remove_expired(Instant::now());
        let entry = self.entry(owner, id)?;
        let (state, total_bytes, idle_expires_at) = match &entry.phase {
            Phase::Active(active) => {
                let seconds = unix_seconds().saturating_add(
                    active
                        .idle_until
                        .saturating_duration_since(Instant::now())
                        .as_secs(),
                );
                ("transferring", active.total_bytes, Some(seconds))
            }
            Phase::Terminal(Terminal {
                outcome: Outcome::Completed { total_bytes },
                ..
            }) => ("completed", Some(*total_bytes), None),
            Phase::Terminal(_) => ("failed", None, None),
        };
        Ok(Snapshot {
            filename: entry.source.filename.clone(),
            content_type: entry.source.content_type.clone(),
            ack_through: entry.ack_through,
            state,
            total_bytes,
            idle_expires_at,
        })
    }

    fn block(
        &mut self,
        owner: DownloadOwner,
        id: Uuid,
        index: u64,
    ) -> Result<Block, DownloadError> {
        let now = Instant::now();
        self.remove_expired(now);
        let entry = self.entry(owner, id)?;
        let active = match &mut entry.phase {
            Phase::Active(active) => active,
            Phase::Terminal(terminal) => {
                return match terminal.outcome {
                    Outcome::Failed => Err(DownloadError::SourceFailed),
                    Outcome::Completed { total_bytes }
                        if next_index(entry.ack_through)? == index =>
                    {
                        Ok(Block::Completed { total_bytes })
                    }
                    Outcome::Completed { .. } => Err(DownloadError::BlockConflict),
                };
            }
        };
        if index != next_index(entry.ack_through)? {
            return Err(DownloadError::BlockConflict);
        }

        active.idle_until = now + IDLE;
        active.signals.deadline.notify_one();
        if let Some(bytes) = active.blocks.front() {
            active.sent_through = Some(index);
            return Ok(Block::Data {
                bytes: bytes.clone(),
            });
        }
        let Some(total_bytes) = active.total_bytes else {
            return Ok(Block::Pending);
        };
        self.terminate(id, Outcome::Completed { total_bytes });
        Ok(Block::Completed { total_bytes })
    }

    fn ack(&mut self, owner: DownloadOwner, id: Uuid, index: u64) -> Result<(), DownloadError> {
        self.remove_expired(Instant::now());
        let entry = self.entry(owner, id)?;
        let acknowledgment = Some(index);
        match &mut entry.phase {
            Phase::Terminal(terminal) => match terminal.outcome {
                Outcome::Failed => Err(DownloadError::SourceFailed),
                // 完成终态不回退已记录的确认，未超过时幂等受理。
                Outcome::Completed { .. } if acknowledgment <= entry.ack_through => Ok(()),
                Outcome::Completed { .. } => Err(DownloadError::BlockConflict),
            },
            Phase::Active(active) => {
                // 重复或不早于当前进度的确认幂等返回，不回退状态。
                if acknowledgment <= entry.ack_through {
                    return Ok(());
                }
                if acknowledgment > active.sent_through {
                    return Err(DownloadError::BlockConflict);
                }
                let previous_index = next_index(entry.ack_through)?;
                let release = usize::try_from(index - previous_index + 1)
                    .map_err(|_| DownloadError::BlockConflict)?;
                if release > active.blocks.len() {
                    return Err(DownloadError::BlockConflict);
                }
                active.blocks.drain(..release);
                active.signals.capacity.notify_one();
                entry.ack_through = acknowledgment;
                Ok(())
            }
        }
    }

    fn entry(&mut self, owner: DownloadOwner, id: Uuid) -> Result<&mut Entry, DownloadError> {
        self.entries
            .get_mut(&id)
            .filter(|entry| entry.owner == owner)
            .ok_or(DownloadError::NotFound)
    }

    fn active(&mut self, id: Uuid) -> io::Result<&mut Active> {
        if let Some(Entry {
            phase: Phase::Active(active),
            ..
        }) = self.entries.get_mut(&id)
        {
            return Ok(active);
        }
        Err(source_gone())
    }

    fn terminate(&mut self, id: Uuid, outcome: Outcome) {
        if let Some(entry) = self.entries.get_mut(&id)
            && let Phase::Active(active) = &entry.phase
        {
            active.signals.deadline.notify_one();
            entry.phase = Phase::Terminal(Terminal {
                expires: Instant::now() + IDLE,
                outcome,
            });
            self.terminal_order.push_back(id);
            if self.terminal_order.len() > MAX_TERMINAL
                && let Some(oldest) = self.terminal_order.pop_front()
            {
                self.remove(oldest);
            }
        }
    }

    fn remove(&mut self, id: Uuid) {
        if let Some(entry) = self.entries.remove(&id) {
            entry.producer.abort();
        }
        self.terminal_order.retain(|terminal_id| *terminal_id != id);
    }

    fn remove_expired(&mut self, now: Instant) {
        self.entries.retain(|_, entry| match &entry.phase {
            Phase::Active(active) if active.idle_until <= now => {
                entry.producer.abort();
                false
            }
            Phase::Terminal(terminal) if terminal.expires <= now => {
                entry.producer.abort();
                false
            }
            Phase::Terminal(_) => true,
            Phase::Active(_) => true,
        });
        self.terminal_order
            .retain(|id| self.entries.contains_key(id));
    }

    fn remove_owner(&mut self, owner: DownloadOwner) {
        self.entries.retain(|_, entry| {
            if entry.owner == owner {
                entry.producer.abort();
                return false;
            }
            true
        });
        self.terminal_order
            .retain(|id| self.entries.contains_key(id));
    }
}

fn validate_source(source: &DownloadSource) -> Result<(), DownloadError> {
    if source.key.is_empty()
        || source.key.len() > 256
        || source.filename.trim().is_empty()
        || source.filename.len() > 255
        || matches!(source.filename.as_str(), "." | "..")
        || source.filename.contains(['/', '\\'])
        || source.filename.chars().any(char::is_control)
        || source.content_type.is_empty()
        || source.content_type.len() > 120
        || !source.content_type.contains('/')
        || source.content_type.chars().any(char::is_whitespace)
    {
        return Err(DownloadError::InvalidRequest);
    }
    Ok(())
}

fn next_index(ack: Option<u64>) -> Result<u64, DownloadError> {
    match ack {
        None => Ok(0),
        Some(index) => index.checked_add(1).ok_or(DownloadError::BlockConflict),
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests;
