use std::{
    collections::HashMap,
    sync::{Arc, Weak},
    time::Duration,
};

use serde::Serialize;
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    task::JoinHandle,
};

use crate::{
    actor::Actor,
    agent_shell::{
        AgentShell, AgentShellBlock, AgentShellConversationEvent, AgentShellConversationUpdate,
        AgentShellSession,
    },
    error::{CancelledReason, InvalidRequestReason, ResponsError},
    network::{DeviceConnection, RequestHandle, SseUpdate},
    service_proxy::{ServiceProxy, StatusSubscription},
};

#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ConversationPhase {
    #[default]
    Loading,
    Ready,
    Reconnecting,
    Closed,
    Error,
}

/// 会话首帧的读取范围。历史会话只读取最近记录，活动会话读取当前请求周期。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConversationRange {
    Last,
    Current,
}

impl ConversationRange {
    pub(crate) fn parse(value: Option<&str>) -> Result<Self, ResponsError> {
        match value.unwrap_or("last") {
            "last" => Ok(Self::Last),
            "current" => Ok(Self::Current),
            _ => Err(InvalidRequestReason::InvalidPath.into()),
        }
    }

    fn recent(self) -> Option<u8> {
        match self {
            Self::Last => Some(1),
            Self::Current => None,
        }
    }
}

#[derive(Default)]
struct ConversationState {
    phase: ConversationPhase,
    blocks: Vec<AgentShellBlock>,
    message: Option<String>,
    display_from: usize,
}

#[derive(Serialize)]
pub(crate) struct ConversationView<'a> {
    phase: &'a ConversationPhase,
    blocks: &'a [AgentShellBlock],
    message: Option<&'a str>,
}

impl ConversationState {
    fn view(&self) -> ConversationView<'_> {
        ConversationView {
            phase: &self.phase,
            blocks: &self.blocks[self.display_from..],
            message: self.message.as_deref(),
        }
    }
}

#[derive(Serialize)]
struct ConversationSplice<'a> {
    index: usize,
    delete_count: usize,
    blocks: &'a [AgentShellBlock],
}

#[derive(Serialize)]
pub(crate) struct ConversationChange<'a> {
    phase: &'a ConversationPhase,
    message: Option<&'a str>,
    splices: Vec<ConversationSplice<'a>>,
}

fn conversation_splices<'a>(
    previous: &[AgentShellBlock],
    current: &'a [AgentShellBlock],
) -> Vec<ConversationSplice<'a>> {
    let mut changes = Vec::new();
    let shared = previous
        .iter()
        .zip(current)
        .take_while(|(before, after)| before.id == after.id)
        .count();
    for index in 0..shared {
        if previous[index] != current[index] {
            changes.push(ConversationSplice {
                index,
                delete_count: 1,
                blocks: &current[index..index + 1],
            });
        }
    }
    if shared != previous.len() || shared != current.len() {
        let suffix = previous[shared..]
            .iter()
            .rev()
            .zip(current[shared..].iter().rev())
            .take_while(|(before, after)| before == after)
            .count();
        changes.push(ConversationSplice {
            index: shared,
            delete_count: previous.len() - shared - suffix,
            blocks: &current[shared..current.len() - suffix],
        });
    }
    changes
}

pub(crate) struct ConversationObserver(JoinHandle<()>);

impl ConversationObserver {
    pub(crate) fn cancel(&self) {
        self.0.abort();
    }
}

impl Drop for ConversationObserver {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct ConversationEntry {
    range: ConversationRange,
    task: JoinHandle<()>,
    view: watch::Receiver<ConversationState>,
}

impl Drop for ConversationEntry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct Conversations {
    generation: u64,
    entries: HashMap<String, ConversationEntry>,
    status: Option<StatusSubscription>,
}

impl Conversations {
    fn select_device(&mut self, generation: u64) {
        if self.generation != generation {
            self.entries.clear();
            self.generation = generation;
        }
    }

    fn retain_sessions(&mut self, ids: &[String]) {
        self.entries.retain(|id, _| ids.contains(id));
        self.stop_watching_if_empty();
    }

    fn stop_watching_if_empty(&mut self) {
        if self.entries.is_empty() {
            self.status.take();
        }
    }
}

type ConversationScope = Actor<Option<Conversations>>;

pub(crate) struct ConversationSubscriptions {
    proxy: Arc<ServiceProxy>,
    executor: Handle,
    conversations: Arc<ConversationScope>,
}

impl ConversationSubscriptions {
    pub(crate) fn new(proxy: Arc<ServiceProxy>, executor: Handle) -> Result<Self, String> {
        Ok(Self {
            proxy,
            executor,
            conversations: Arc::new(
                Actor::start("loki-conversations", Some(Conversations::default()))
                    .map_err(|_| "无法启动会话任务")?,
            ),
        })
    }

    fn watch_device(
        proxy: &Arc<ServiceProxy>,
        scope: Weak<ConversationScope>,
    ) -> StatusSubscription {
        let target = Arc::downgrade(proxy);
        proxy.subscribe(
            |snapshot| {
                (
                    snapshot.generation,
                    AgentShellSession::from_snapshot(snapshot).map(|sessions| {
                        sessions
                            .into_iter()
                            .map(|session| session.id)
                            .collect::<Vec<_>>()
                    }),
                )
            },
            move |(generation, ids)| {
                let (Some(scope), Some(target)) = (scope.upgrade(), target.upgrade()) else {
                    return false;
                };
                scope.post(move |scope| {
                    if let Some(scope) = scope.as_mut()
                        && target.snapshot().generation == generation
                    {
                        scope.select_device(generation);
                        if let Some(ids) = ids {
                            scope.retain_sessions(&ids);
                        }
                        scope.stop_watching_if_empty();
                    }
                })
            },
        )
    }

    #[allow(dead_code)]
    pub(crate) fn observe(
        &self,
        session: String,
        changed: impl FnMut(ConversationChange<'_>) -> bool + Send + 'static,
    ) -> Result<ConversationObserver, ResponsError> {
        self.observe_with_range(session, ConversationRange::Last, changed)
    }

    pub(crate) fn observe_with_range(
        &self,
        session: String,
        range: ConversationRange,
        mut changed: impl FnMut(ConversationChange<'_>) -> bool + Send + 'static,
    ) -> Result<ConversationObserver, ResponsError> {
        if session.is_empty() || session.chars().any(char::is_control) {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        let proxy = self.proxy.clone();
        let executor = self.executor.clone();
        let owner = Arc::downgrade(&self.conversations);
        let mut view = self.conversations.call(move |conversations| {
            let scope = conversations
                .as_mut()
                .ok_or(CancelledReason::UserRequested)?;
            let generation = proxy.snapshot().generation;
            scope.select_device(generation);
            scope
                .status
                .get_or_insert_with(|| Self::watch_device(&proxy, owner.clone()));
            if scope
                .entries
                .get(&session)
                .is_some_and(|entry| entry.range != range)
            {
                scope.entries.remove(&session);
            }
            let entry = scope.entries.entry(session.clone()).or_insert_with(|| {
                let (publish, view) = watch::channel(ConversationState::default());
                let channel = view.clone();
                let task = executor.spawn(async move {
                    if monitor(proxy, generation, &session, range, publish).await
                        && let Some(owner) = owner.upgrade()
                    {
                        owner.post(move |scope| {
                            if let Some(scope) = scope.as_mut()
                                && scope
                                    .entries
                                    .get(&session)
                                    .is_some_and(|entry| entry.view.same_channel(&channel))
                            {
                                scope.entries.remove(&session);
                                scope.stop_watching_if_empty();
                            }
                        });
                    }
                });
                ConversationEntry { range, task, view }
            });
            Ok::<_, CancelledReason>(entry.view.clone())
        })?;
        Ok(ConversationObserver(self.executor.spawn(async move {
            let mut previous = Vec::new();
            let mut phase = None;
            let mut message = None;
            loop {
                {
                    let state = view.borrow_and_update();
                    let current = state.view();
                    let splices = conversation_splices(&previous, current.blocks);
                    if phase.as_ref() != Some(current.phase)
                        || message.as_deref() != current.message
                        || !splices.is_empty()
                    {
                        if !changed(ConversationChange {
                            phase: current.phase,
                            message: current.message,
                            splices,
                        }) {
                            break;
                        }
                        phase = Some(current.phase.clone());
                        message = current.message.map(str::to_owned);
                        previous = current.blocks.to_vec();
                    }
                }
                if view.changed().await.is_err() {
                    break;
                }
            }
        })))
    }

    pub(crate) fn close(&self) {
        self.conversations.call(|scope| {
            scope.take();
        });
    }
}

impl Drop for ConversationSubscriptions {
    fn drop(&mut self) {
        self.close();
    }
}

enum StreamMessage {
    Stream(SseUpdate<AgentShellConversationEvent>),
    End(Result<(), ResponsError>),
}

struct StreamRequest(RequestHandle);

impl Drop for StreamRequest {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[derive(Default)]
struct ConversationHistory {
    revision: Option<u64>,
    cached_revision: Option<u64>,
    replay: Option<(u64, Vec<AgentShellBlock>)>,
    indices: HashMap<String, usize>,
    display_start: Option<String>,
    initialized: bool,
}

impl ConversationHistory {
    fn connect(&mut self, resume: bool) -> Option<u64> {
        self.replay = None;
        self.revision = self.cached_revision.filter(|_| resume);
        self.revision
    }

    fn receive(
        &mut self,
        event: AgentShellConversationEvent,
        view: &watch::Sender<ConversationState>,
    ) -> bool {
        let revision = event.revision;
        match event.update {
            AgentShellConversationUpdate::Snapshot { blocks } => {
                let end = event.snapshot_end_revision.unwrap_or(revision);
                self.replay = Some((end, blocks));
                self.revision = Some(revision);
            }
            AgentShellConversationUpdate::Update { blocks } => {
                if self.revision.and_then(|value| value.checked_add(1)) != Some(revision) {
                    return false;
                }
                self.revision = Some(revision);
                if let Some((_, replay)) = &mut self.replay {
                    replay.extend(blocks);
                } else {
                    self.cached_revision = Some(revision);
                    view.send_modify(|state| {
                        for block in blocks {
                            let position = self
                                .indices
                                .entry(block.id.clone())
                                .or_insert(state.blocks.len());
                            if *position == state.blocks.len() {
                                state.blocks.push(block);
                            } else {
                                state.blocks[*position] = block;
                            }
                        }
                    });
                }
            }
            _ => unreachable!("终止事件由监控处理"),
        }
        if self
            .replay
            .as_ref()
            .is_some_and(|(end, _)| revision >= *end)
            && let Some((_, blocks)) = self.replay.take()
        {
            if !self.initialized {
                self.initialized = true;
                self.display_start = blocks
                    .iter()
                    .rev()
                    .find(|block| block.kind == "user")
                    .map(|block| block.id.clone());
            }
            self.indices = blocks
                .iter()
                .enumerate()
                .map(|(index, block)| (block.id.clone(), index))
                .collect();
            let display_from = self
                .display_start
                .as_ref()
                .and_then(|id| self.indices.get(id))
                .copied()
                .unwrap_or(0);
            self.cached_revision = Some(revision);
            view.send_replace(ConversationState {
                phase: ConversationPhase::Ready,
                blocks,
                message: None,
                display_from,
            });
        }
        true
    }
}

/// 返回 true 时移除已关闭会话的缓存。
async fn monitor(
    proxy: Arc<ServiceProxy>,
    generation: u64,
    session: &str,
    range: ConversationRange,
    view: watch::Sender<ConversationState>,
) -> bool {
    let shell = AgentShell::new(proxy.clone());
    let mut retry_delay = Duration::from_millis(500);
    let mut history = ConversationHistory::default();
    let mut resume_supported = true;
    let mut fresh_snapshot = false;
    'connect: loop {
        if proxy.snapshot().connection != DeviceConnection::Online {
            set_phase(&view, ConversationPhase::Reconnecting, None);
        }
        if let Err(error) = shell.wait_for_connection(generation).await {
            if !matches!(
                error,
                ResponsError::Cancelled(_) | ResponsError::NotConfigured(_)
            ) {
                set_phase(&view, ConversationPhase::Error, Some(error.to_string()));
            }
            return false;
        }
        let after = history.connect(resume_supported && !fresh_snapshot);
        fresh_snapshot = false;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let events = tx.clone();
        let request = match range {
            ConversationRange::Last => shell.watch_conversation_from_range(
                generation,
                session.to_owned(),
                range.recent(),
                after,
                move |update| {
                    let _ = events.send(StreamMessage::Stream(update));
                },
                move |end| {
                    let _ = tx.send(StreamMessage::End(end));
                },
            ),
            ConversationRange::Current => shell.watch_conversation_current(
                generation,
                session.to_owned(),
                after,
                move |update| {
                    let _ = events.send(StreamMessage::Stream(update));
                },
                move |end| {
                    let _ = tx.send(StreamMessage::End(end));
                },
            ),
        };
        let request = match request {
            Ok(request) => StreamRequest(request),
            Err(_) => {
                set_phase(&view, ConversationPhase::Error, Some("无法打开会话".into()));
                return false;
            }
        };

        let mut failure = None;
        while let Some(message) = rx.recv().await {
            match message {
                StreamMessage::Stream(SseUpdate::Opened(_)) => {
                    if after.is_some() {
                        set_phase(&view, ConversationPhase::Ready, None);
                    }
                }
                StreamMessage::Stream(SseUpdate::Event(event)) => match &event.update {
                    AgentShellConversationUpdate::Closed => {
                        view.send_replace(ConversationState {
                            phase: ConversationPhase::Closed,
                            ..Default::default()
                        });
                        return true;
                    }
                    AgentShellConversationUpdate::Error { message } => {
                        failure = message.clone();
                        break;
                    }
                    _ => {
                        if !history.receive(event, &view) {
                            // 连续版本无法衔接时，改用完整快照恢复。
                            fresh_snapshot = after.is_some();
                            break;
                        }
                        if history.replay.is_none() {
                            retry_delay = Duration::from_millis(500);
                        }
                    }
                },
                StreamMessage::End(result) => match result {
                    Err(error) if error.is_connection_lost() => {
                        set_phase(&view, ConversationPhase::Reconnecting, None);
                        continue 'connect;
                    }
                    Err(ResponsError::Services(error))
                        if error.status == 404 && error.code == "agent-shell-session-not-found" =>
                    {
                        view.send_replace(ConversationState {
                            phase: ConversationPhase::Closed,
                            ..Default::default()
                        });
                        return true;
                    }
                    Err(ResponsError::Services(error))
                        if after.is_some()
                            && error.status == 400
                            && error.code == "invalid-request" =>
                    {
                        resume_supported = false;
                        break;
                    }
                    Err(ResponsError::Services(error)) if error.status == 403 => {
                        failure = Some("电脑拒绝读取会话".into());
                        break;
                    }
                    _ => break,
                },
            }
        }
        drop(request);
        if failure.is_some() {
            set_phase(&view, ConversationPhase::Error, failure);
        } else {
            set_phase(&view, ConversationPhase::Reconnecting, None);
        }
        tokio::time::sleep(retry_delay).await;
        retry_delay = (retry_delay * 2).min(Duration::from_secs(5));
    }
}

fn set_phase(
    view: &watch::Sender<ConversationState>,
    phase: ConversationPhase,
    message: Option<String>,
) {
    view.send_if_modified(|snapshot| {
        if snapshot.phase == phase && snapshot.message == message {
            return false;
        }
        snapshot.phase = phase;
        snapshot.message = message;
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::Network;
    use tokio::sync::oneshot;

    fn seed(
        scope: &ConversationSubscriptions,
        id: &str,
    ) -> (watch::Sender<ConversationState>, oneshot::Receiver<()>) {
        let (publish, view) = watch::channel(ConversationState::default());
        let (live, ended) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _live = live;
            std::future::pending::<()>().await;
        });
        let id = id.to_owned();
        scope.conversations.call(move |state| {
            state.as_mut().unwrap().entries.insert(
                id,
                ConversationEntry {
                    range: ConversationRange::Last,
                    task,
                    view,
                },
            );
        });
        (publish, ended)
    }

    #[tokio::test]
    async fn detaching_keeps_the_snapshot_and_removed_sessions_cancel_their_monitor() {
        let network = Arc::new(Network::new());
        let executor = Handle::current();
        let scope =
            ConversationSubscriptions::new(ServiceProxy::new(network, executor.clone()), executor)
                .unwrap();
        let (session_a, cancelled_a) = seed(&scope, "会话 A");
        let (_session_b, cancelled_b) = seed(&scope, "会话 B");
        let observer = scope.observe("会话 A".to_owned(), |_| true).unwrap();
        observer.cancel();
        set_phase(
            &session_a,
            ConversationPhase::Ready,
            Some("后台更新".into()),
        );

        let (observed, received) = oneshot::channel();
        let mut observed = Some(observed);
        let _observer = scope
            .observe("会话 A".to_owned(), move |view| {
                if let Some(observed) = observed.take() {
                    let _ = observed.send(view.message.map(str::to_owned));
                }
                false
            })
            .unwrap();
        let message = tokio::time::timeout(Duration::from_secs(1), received)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(message.as_deref(), Some("后台更新"));

        scope.conversations.call(|state| {
            state.as_mut().unwrap().retain_sessions(&["会话 B".into()]);
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(1), cancelled_a)
                .await
                .unwrap()
                .is_err()
        );
        scope.close();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), cancelled_b)
                .await
                .unwrap()
                .is_err()
        );
        assert!(scope.observe("会话 A".to_owned(), |_| true).is_err());
    }

    fn block(id: &str, kind: &str, text: &str) -> AgentShellBlock {
        AgentShellBlock {
            id: id.into(),
            kind: kind.into(),
            title: None,
            text: text.into(),
            parent_id: None,
            collapsed: None,
            permission: None,
            form: None,
        }
    }

    fn event(
        revision: u64,
        end: Option<u64>,
        update: AgentShellConversationUpdate,
    ) -> AgentShellConversationEvent {
        AgentShellConversationEvent {
            session_id: "会话".into(),
            revision,
            snapshot_end_revision: end,
            update,
        }
    }

    #[test]
    fn conversation_changes_keep_unchanged_blocks_in_place() {
        let question = block("q", "user", "问题");
        let answer = block("a", "assistant", "初稿");
        let older = block("old", "assistant", "删去");
        let last = block("last", "user", "后续问题");
        let previous = [question.clone(), answer, older, last.clone()];
        let current = [question, block("a", "assistant", "修改"), last];
        let changes = conversation_splices(&previous, &current);

        assert_eq!(changes.len(), 2);
        assert_eq!((changes[0].index, changes[0].delete_count), (1, 1));
        assert_eq!(changes[0].blocks[0].text, "修改");
        assert_eq!((changes[1].index, changes[1].delete_count), (2, 1));
        assert!(changes[1].blocks.is_empty());
        assert!(conversation_splices(&current, &current).is_empty());

        let appended = [
            current[0].clone(),
            current[1].clone(),
            current[2].clone(),
            block("new", "assistant", "回复"),
        ];
        let changes = conversation_splices(&current, &appended);
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].index, changes[0].delete_count), (3, 0));
        assert_eq!(changes[0].blocks[0].id, "new");
    }

    #[test]
    fn conversation_range_defaults_to_last_and_accepts_current() {
        assert_eq!(
            ConversationRange::parse(None).unwrap(),
            ConversationRange::Last
        );
        assert_eq!(ConversationRange::Last.recent(), Some(1));
        assert_eq!(ConversationRange::Current.recent(), None);
        assert_eq!(
            ConversationRange::parse(Some("current")).unwrap(),
            ConversationRange::Current
        );
        assert!(ConversationRange::parse(Some("unknown")).is_err());
    }

    #[test]
    fn conversation_changes_report_form_updates() {
        let pending: AgentShellBlock = serde_json::from_value(serde_json::json!({
            "id": "f", "kind": "form", "text": "",
            "form": {"id": "1-elicitation-4", "fields": [
                {"key": "bool", "type": "boolean", "required": true, "value": false},
                {"key": "tags", "type": "multi-select", "required": false,
                 "options": [{"value": "a", "title": "A"}], "value": ["a"]}
            ]}
        }))
        .unwrap();
        let form = pending.form.as_ref().unwrap();
        assert_eq!(form.fields[0].value, Some(serde_json::json!(false)));
        assert!(form.fields[0].options.is_empty());
        assert_eq!(form.fields[1].value, Some(serde_json::json!(["a"])));
        let resolved = [block("f", "form", "")];
        let changes = conversation_splices(&[pending], &resolved);
        assert_eq!(changes.len(), 1);
        assert!(changes[0].blocks[0].form.is_none());
    }

    #[test]
    fn conversation_changes_report_permission_updates() {
        use crate::agent_shell::{AgentShellPermission, AgentShellPermissionOption};
        let resolved = block("p", "permission", "等待确认");
        let mut pending = resolved.clone();
        pending.permission = Some(AgentShellPermission {
            id: "call_demo".into(),
            title: Some("rm -rf /tmp/demo".into()),
            tool_kind: Some("execute".into()),
            options: vec![AgentShellPermissionOption {
                option_id: "allow_once".into(),
                kind: "allow_once".into(),
                label: "Allow".into(),
            }],
        });
        let asking = [pending];
        let answered = [resolved];

        let changes = conversation_splices(&answered, &asking);
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].index, changes[0].delete_count), (0, 1));
        assert_eq!(
            changes[0].blocks[0].permission.as_ref().unwrap().id,
            "call_demo"
        );

        let changes = conversation_splices(&asking, &answered);
        assert_eq!(changes.len(), 1);
        assert!(changes[0].blocks[0].permission.is_none());
    }

    #[test]
    fn replay_chooses_the_latest_question_once_and_updates_accumulate_after_it() {
        use AgentShellConversationUpdate::{Snapshot, Update};
        let (publish, view) = watch::channel(ConversationState::default());
        let mut history = ConversationHistory::default();
        assert!(history.receive(
            event(
                5,
                Some(6),
                Snapshot {
                    blocks: vec![block("old", "user", "旧问题")]
                }
            ),
            &publish
        ));
        assert!(!view.has_changed().unwrap());
        assert!(history.receive(
            event(
                6,
                None,
                Update {
                    blocks: vec![
                        block("question", "user", "最近问题"),
                        block("answer", "assistant", "回")
                    ]
                }
            ),
            &publish
        ));
        assert_eq!(view.borrow().view().blocks[0].id, "question");
        assert!(history.receive(
            event(
                7,
                None,
                Update {
                    blocks: vec![
                        block("answer", "assistant", "回答"),
                        block("followup", "user", "追问")
                    ]
                }
            ),
            &publish
        ));
        let stored = view.borrow();
        assert_eq!(stored.blocks.len(), 4);
        assert_eq!(
            stored
                .view()
                .blocks
                .iter()
                .map(|block| block.text.as_str())
                .collect::<Vec<_>>(),
            ["最近问题", "回答", "追问"]
        );
        drop(stored);
        assert_eq!(history.connect(true), Some(7));
        assert!(history.receive(
            event(
                8,
                None,
                Update {
                    blocks: vec![block("answer", "assistant", "补齐的回答")]
                }
            ),
            &publish
        ));
        assert_eq!(view.borrow().view().blocks[1].text, "补齐的回答");
        assert_eq!(view.borrow().view().blocks.len(), 3);
        assert_eq!(history.connect(true), Some(8));
        assert!(history.receive(
            event(
                10,
                Some(11),
                Snapshot {
                    blocks: vec![block("old", "user", "旧问题")]
                }
            ),
            &publish
        ));
        assert_eq!(view.borrow().view().blocks.len(), 3);
        // 断线时，未加载完的快照批次还没有写进会话缓存。
        assert_eq!(history.connect(true), Some(8));
        assert!(!history.receive(event(11, None, Update { blocks: vec![] }), &publish));
        assert!(history.receive(
            event(
                10,
                Some(11),
                Snapshot {
                    blocks: vec![block("old", "user", "旧问题")]
                }
            ),
            &publish
        ));
        assert!(history.receive(
            event(
                11,
                None,
                Update {
                    blocks: vec![
                        block("question", "user", "最近问题"),
                        block("answer", "assistant", "回答"),
                        block("followup", "user", "追问")
                    ]
                }
            ),
            &publish
        ));
        assert_eq!(view.borrow().view().blocks[0].id, "question");
        assert_eq!(history.connect(true), Some(11));
    }
}
