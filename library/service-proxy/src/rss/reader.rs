//! 每个阅读窗口使用独立的任务串行处理意图、服务状态和请求结果。
//! 切换电脑时丢弃旧会话的请求和图片，切换筛选或文章时只替换对应的读请求。
use std::collections::HashSet;

use futures_util::{
    FutureExt, StreamExt,
    future::{BoxFuture, Fuse, FusedFuture},
    stream::FuturesUnordered,
};
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};

use super::translation::{self, Mode, Store, Translation};
use super::{
    ResponsError, Rss, RssEntry, RssEntryFilter, RssEntryInclude, RssEntryList, RssEntryQuery,
    RssEntrySummary, RssReadBatch, RssReadResult, RssStatusChanged, images,
};

pub struct RssReader(mpsc::UnboundedSender<Action>);

enum Action {
    Status(RssStatusChanged),
    Search(String),
    ToggleFilter,
    More,
    Open(String),
    CloseArticle,
    Next,
    ToggleRead,
    MarkAll,
    Translate(Mode),
    Automatic(bool),
    Refresh,
    Dismiss,
    Image(String, bool, images::Reply),
    Close,
}

#[derive(Serialize)]
pub struct RssReaderSnapshot<'a> {
    entries: Vec<Row<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    article: Option<Article<'a>>,
    opening: bool,
    unread_only: bool,
    query: &'a str,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    unread_count: Option<i64>,
    updating: bool,
    pending_feeds: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<&'a Failure>,
}

#[derive(Serialize)]
struct Row<'a> {
    id: &'a str,
    title: &'a str,
    feed_title: &'a str,
    date: i64,
    unread: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<&'a str>,
    has_thumbnail: bool,
}

#[derive(Serialize)]
struct Article<'a> {
    #[serde(flatten)]
    row: Row<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_type: Option<&'a str>,
    translation: Option<&'a translation::View>,
}

#[derive(Serialize)]
struct Failure {
    operation: &'static str,
    error: ResponsError,
}

fn unread(entry: &RssEntrySummary) -> bool {
    entry.tags.iter().any(|tag| tag == "unread")
}

fn row(entry: &RssEntrySummary) -> Row<'_> {
    Row {
        id: &entry.id,
        title: &entry.title,
        feed_title: entry
            .feed_title
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&entry.feed_id),
        date: entry.date,
        unread: unread(entry),
        summary: entry.summary.as_deref(),
        has_thumbnail: entry.thumbnail.is_some(),
    }
}

#[derive(Default)]
struct State {
    entries: Vec<RssEntrySummary>,
    article: Option<RssEntry>,
    all: bool,
    query: String,
    cursor: Option<String>,
    pending_reads: HashSet<String>,
    marking_all: bool,
    failure: Option<Failure>,
}

impl State {
    fn search(&self) -> Option<String> {
        (!self.query.is_empty()).then(|| self.query.clone())
    }

    fn page(&self) -> RssEntryQuery {
        RssEntryQuery {
            unread: (!self.all).then_some(true),
            q: self.search(),
            limit: Some(50),
            include: vec![RssEntryInclude::Summary, RssEntryInclude::Thumbnail],
            cursor: self.cursor.clone(),
            ..Default::default()
        }
    }

    fn batch(&self) -> RssReadBatch {
        RssReadBatch {
            filter: Some(RssEntryFilter {
                unread: Some(true),
                q: self.search(),
                ..Default::default()
            }),
            read: true,
            ids: None,
        }
    }

    fn append(&mut self, page: RssEntryList) {
        let mut seen: HashSet<_> = self.entries.iter().map(|entry| entry.id.clone()).collect();
        self.entries.extend(
            page.entries
                .into_iter()
                .filter(|entry| seen.insert(entry.id.clone()) && (self.all || unread(entry))),
        );
        self.cursor = page
            .next_cursor
            .filter(|next| page.has_more && !next.is_empty() && Some(next) != self.cursor.as_ref());
    }

    fn next(&self) -> Option<String> {
        let current = self.article.as_ref().map(|article| &article.summary.id);
        self.entries
            .iter()
            .find(|entry| {
                Some(&entry.id) != current
                    && unread(entry)
                    && !self.pending_reads.contains(&entry.id)
            })
            .map(|entry| entry.id.clone())
    }

    fn apply_read(&mut self, update: &RssReadResult) {
        let apply = |entry: &mut RssEntrySummary| {
            if entry.id == update.id {
                entry.tags.retain(|tag| tag != "unread");
                if !update.read {
                    entry.tags.push("unread".into());
                }
            }
        };
        if let Some(article) = &mut self.article {
            apply(&mut article.summary);
        }
        if !self.all && update.read {
            self.entries.retain(|entry| entry.id != update.id);
        } else if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == update.id) {
            apply(entry);
        }
    }
}

impl Rss {
    pub fn open_reader(
        &self,
        mut changed: impl FnMut(RssReaderSnapshot<'_>) -> bool + Send + 'static,
    ) -> RssReader {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let weak = tx.downgrade();
        let subscription = self.watch_status(move |status| {
            weak.upgrade()
                .is_some_and(|sender| sender.send(Action::Status(status)).is_ok())
        });
        let client = self.clone();
        self.proxy.spawn(async move {
            let _subscription = subscription;
            let mut session = Session::new(client);
            loop {
                tokio::select! {
                    action = rx.recv() => match action {
                        None | Some(Action::Close) => break,
                        Some(Action::More) => {
                            if session.state.cursor.is_some() && session.page.is_terminated() {
                                session.load();
                            }
                            continue;
                        }
                        Some(Action::Image(id, icon, reply)) => {
                            session.image(id, icon, reply);
                            continue;
                        }
                        Some(action) => session.act(action),
                    },
                    result = &mut session.page => {
                        session.list_result(result);
                    },
                    result = &mut session.article => {
                        session.article_result(result);
                    },
                    Some(result) = session.writes.next(), if !session.writes.is_empty() => {
                        session.written(result);
                    },
                    () = Translation::update(&mut session.translation, &session.store) => {}
                    Some(result) = session.images.jobs.next(), if !session.images.jobs.is_empty() => {
                        session.images.finish(result);
                        continue;
                    }
                }
                if !changed(session.snapshot()) { break; }
            }
        });
        RssReader(tx)
    }
}

impl RssReader {
    fn send(&self, action: Action) {
        let _ = self.0.send(action);
    }

    pub fn search(&self, text: String) {
        self.send(Action::Search(text));
    }
    pub fn toggle_filter(&self) {
        self.send(Action::ToggleFilter);
    }
    pub fn load_more(&self) {
        self.send(Action::More);
    }
    pub fn open_article(&self, id: String) {
        self.send(Action::Open(id));
    }
    pub fn close_article(&self) {
        self.send(Action::CloseArticle);
    }
    pub fn next_unread(&self) {
        self.send(Action::Next);
    }
    pub fn toggle_read(&self) {
        self.send(Action::ToggleRead);
    }
    pub fn translate(&self) {
        self.send(Action::Translate(Mode::Chinese));
    }
    pub fn show_original(&self) {
        self.send(Action::Translate(Mode::Original));
    }
    pub fn show_bilingual(&self) {
        self.send(Action::Translate(Mode::Bilingual));
    }
    pub fn set_automatic_translation(&self, enabled: bool) {
        self.send(Action::Automatic(enabled));
    }
    pub fn mark_all_read(&self) {
        self.send(Action::MarkAll);
    }
    pub fn refresh(&self) {
        self.send(Action::Refresh);
    }
    pub fn dismiss_failure(&self) {
        self.send(Action::Dismiss);
    }
    pub fn close(&self) {
        self.send(Action::Close);
    }

    pub async fn image(&self, id: String, icon: bool) -> Option<String> {
        let (reply, result) = oneshot::channel();
        self.send(Action::Image(id, icon, reply));
        result.await.ok().flatten()
    }
}

enum Write {
    Read(String, Result<RssReadResult, ResponsError>),
    Batch(Result<(), ResponsError>),
}

struct Session {
    client: Rss,
    target: Option<RssStatusChanged>,
    state: State,
    page: Fuse<BoxFuture<'static, Result<RssEntryList, ResponsError>>>,
    article: Fuse<BoxFuture<'static, Result<RssEntry, ResponsError>>>,
    writes: FuturesUnordered<BoxFuture<'static, Write>>,
    images: images::Images,
    store: Store,
    translation: Option<Translation>,
}

impl Session {
    fn new(client: Rss) -> Self {
        Self {
            store: Store::new(client.data_directory.as_deref()),
            translation: None,
            images: images::Images::new(client.data_directory.as_deref()),
            client,
            state: State::default(),
            target: None,
            page: Fuse::terminated(),
            article: Fuse::terminated(),
            writes: FuturesUnordered::new(),
        }
    }

    fn snapshot(&self) -> RssReaderSnapshot<'_> {
        let status = self.target.as_ref().and_then(|s| s.status.as_ref());
        let progress = status.and_then(|s| s.update.as_ref());
        RssReaderSnapshot {
            entries: self.state.entries.iter().map(row).collect(),
            article: self.state.article.as_ref().map(|a| Article {
                row: row(&a.summary),
                link: a.summary.link.as_deref(),
                content: a.content.as_deref(),
                content_type: a.content_type.as_deref(),
                translation: self.translation.as_ref().map(|t| &t.view),
            }),
            opening: !self.article.is_terminated(),
            unread_only: !self.state.all,
            query: &self.state.query,
            has_more: self.state.cursor.is_some(),
            unread_count: status.and_then(|s| s.unread_count),
            updating: progress.is_some_and(|p| p.updating),
            pending_feeds: progress.map_or(0, |p| p.pending_feeds),
            failure: self.state.failure.as_ref(),
        }
    }

    fn endpoint(&self) -> Option<String> {
        self.target.as_ref()?.endpoint_id.clone()
    }

    fn status(&mut self, status: RssStatusChanged) {
        let previous = self.target.as_ref();
        let switched = previous.is_some_and(|p| {
            p.generation != status.generation || p.endpoint_id != status.endpoint_id
        });
        let previous_update = previous
            .and_then(|p| p.status.as_ref())
            .and_then(|p| p.update.as_ref());
        // 快速更新可能在相邻两帧状态之间完成，此时只能从数据库更新时间识别。
        let finished = status
            .status
            .as_ref()
            .and_then(|s| s.update.as_ref())
            .zip(previous_update)
            .is_some_and(|(now, old)| {
                !now.updating && (old.updating || now.last_update > old.last_update)
            });
        let failed = status
            .activity
            .as_ref()
            .and_then(|a| a.error.clone())
            .filter(|_| previous.is_none_or(|p| p.activity != status.activity));
        let first = previous.is_none();
        let retry = previous.is_some_and(|p| p.status.is_none())
            && status.status.is_some()
            && self.state.entries.is_empty()
            && self.page.is_terminated();
        if switched {
            *self = Self::new(self.client.clone());
        }
        self.target = Some(status);
        if first || switched || finished || retry {
            self.reload();
        }
        if let Some(error) = failed {
            self.fail("refresh", error);
        }
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::Status(status) => self.status(status),
            Action::Search(text) => {
                self.state.query = text.trim().to_owned();
                self.reload();
            }
            Action::ToggleFilter => {
                self.state.all = !self.state.all;
                self.reload();
            }
            Action::Open(id) => self.open(id),
            Action::CloseArticle => self.close_article(),
            Action::Next => {
                if let Some(id) = self.state.next() {
                    self.open(id);
                } else {
                    self.close_article();
                }
            }
            Action::ToggleRead => {
                if let Some(article) = &self.state.article {
                    self.set_read(article.summary.id.clone(), unread(&article.summary));
                }
            }
            Action::Translate(mode) => {
                if let (Some(t), Some(target)) = (&mut self.translation, &self.target) {
                    t.show(mode, &self.store, &self.client.proxy, target.generation);
                }
            }
            Action::Automatic(enabled) => {
                if let Some(t) = &mut self.translation {
                    t.set_automatic(&self.store, enabled);
                }
            }
            Action::MarkAll if !self.state.marking_all => {
                let Some(endpoint) = self.endpoint() else {
                    return;
                };
                self.state.marking_all = true;
                let client = self.client.clone();
                let batch = self.state.batch();
                self.writes.push(async move {
                    Write::Batch(client.mark_read(&endpoint, &batch).await.map(|_| ()))
                }.boxed());
            }
            Action::Refresh => {
                if let Some(endpoint) = self.endpoint()
                    && let Err(error) = self.client.start_update(&endpoint, None)
                {
                    self.fail("refresh", error);
                }
            }
            Action::Dismiss => self.state.failure = None,
            _ => {}
        }
    }

    fn fail(&mut self, operation: &'static str, error: ResponsError) {
        self.state.failure = Some(Failure { operation, error });
    }

    fn reload(&mut self) {
        self.page = Fuse::terminated();
        self.state.failure = None;
        self.state.entries.clear();
        self.state.cursor = None;
        self.load();
    }

    fn load(&mut self) {
        let Some(endpoint) = self.endpoint() else {
            return;
        };
        let query = self.state.page();
        let client = self.client.clone();
        self.page = async move { client.entries(&endpoint, &query).await }
            .boxed()
            .fuse();
    }

    fn list_result(&mut self, result: Result<RssEntryList, ResponsError>) {
        match result {
            Ok(page) => {
                if self
                    .state
                    .failure
                    .as_ref()
                    .is_some_and(|f| f.operation == "list")
                {
                    self.state.failure = None;
                }
                self.state.append(page);
            }
            Err(error) => self.fail("list", error),
        }
    }

    fn close_article(&mut self) {
        self.article = Fuse::terminated();
        self.state.article = None;
        self.translation = None;
    }

    fn open(&mut self, id: String) {
        let Some(endpoint) = self.endpoint() else {
            return;
        };
        self.close_article();
        self.state.failure = None;
        let client = self.client.clone();
        self.article = async move { client.entry(&endpoint, &id).await.map(|r| r.entry) }
            .boxed()
            .fuse();
    }

    fn article_result(&mut self, result: Result<RssEntry, ResponsError>) {
        match result {
            Ok(article) => {
                if unread(&article.summary) {
                    self.set_read(article.summary.id.clone(), true);
                }
                self.translation = self
                    .endpoint()
                    .map(|endpoint| Translation::new(&article, &endpoint, &self.store));
                self.state.article = Some(article);
                if self
                    .translation
                    .as_ref()
                    .is_some_and(Translation::automatic)
                {
                    self.act(Action::Translate(Mode::Chinese));
                }
            }
            Err(error) => self.fail("article", error),
        }
    }

    fn set_read(&mut self, id: String, read: bool) {
        let Some(endpoint) = self.endpoint() else {
            return;
        };
        if !self.state.pending_reads.insert(id.clone()) {
            return;
        }
        let client = self.client.clone();
        self.writes.push(
            async move {
                let result = client.set_read(&endpoint, &id, read).await;
                Write::Read(id, result)
            }
            .boxed(),
        );
    }

    fn written(&mut self, result: Write) {
        match result {
            Write::Read(id, result) => {
                self.state.pending_reads.remove(&id);
                match result {
                    Ok(update) => {
                        self.state.apply_read(&update);
                        if (!update.read && !self.state.all) || !self.page.is_terminated() {
                            self.reload();
                        }
                    }
                    Err(error) => self.fail("read", error),
                }
            }
            Write::Batch(result) => {
                self.state.marking_all = false;
                match result {
                    Ok(()) => self.reload(),
                    Err(error) => self.fail("batch", error),
                }
            }
        }
    }

    fn image(&mut self, id: String, icon: bool, reply: images::Reply) {
        if let Some(entry) = self.state.entries.iter().find(|e| e.id == id)
            && let Some(url) = if icon {
                images::icon(entry)
            } else {
                images::thumbnail(entry)
            }
        {
            self.images.request(url, icon, reply);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{network::Network, service_proxy::ServiceProxy};
    use std::{sync::Arc, time::Duration};
    use tokio::time::timeout;

    fn entry(id: &str, unread: bool) -> RssEntrySummary {
        RssEntrySummary {
            id: id.into(),
            title: format!("文章 {id}"),
            feed_id: "https://example.org/feed".into(),
            feed_title: Some("订阅".into()),
            link: Some(format!("https://example.org/{id}")),
            date: 1,
            tags: if unread {
                vec!["unread".into()]
            } else {
                vec![]
            },
            has_enclosures: false,
            summary: None,
            thumbnail: None,
        }
    }

    fn article(id: &str) -> RssEntry {
        RssEntry {
            summary: entry(id, true),
            content_type: Some("text/plain".into()),
            content: Some("正文".into()),
            enclosures: vec![],
        }
    }

    fn status(generation: u64) -> RssStatusChanged {
        RssStatusChanged {
            generation,
            endpoint_id: Some(format!("电脑{generation}")),
            status: None,
            activity: None,
        }
    }

    fn client() -> Rss {
        Rss::new(ServiceProxy::new(
            Arc::new(Network::new()),
            tokio::runtime::Handle::current(),
        ))
    }

    #[test]
    fn pagination_and_mark_all_share_filter_and_reject_repeated_cursor() {
        let mut state = State {
            query: "搜索".into(),
            ..Default::default()
        };
        let page = state.page();
        assert_eq!(page.unread, Some(true));
        assert_eq!(page.q, state.batch().filter.unwrap().q);
        assert_eq!(page.limit, Some(50));
        assert_eq!(
            page.include,
            [RssEntryInclude::Summary, RssEntryInclude::Thumbnail]
        );
        state.append(RssEntryList {
            entries: vec![entry("a", true), entry("b", false)],
            has_more: true,
            next_cursor: Some("第二页".into()),
        });
        assert_eq!(state.page().cursor.as_deref(), Some("第二页"));
        state.append(RssEntryList {
            entries: vec![entry("a", true), entry("c", true)],
            has_more: true,
            next_cursor: Some("第二页".into()),
        });
        assert_eq!(state.entries, [entry("a", true), entry("c", true)]);
        assert!(state.cursor.is_none());
        state.all = true;
        assert_eq!(state.page().unread, None);
        assert_eq!(state.batch().filter.unwrap().unread, Some(true));
    }

    #[tokio::test]
    async fn opening_unread_marks_once_and_updates_only_the_matching_article() {
        let mut session = Session::new(client());
        session.target = Some(status(1));
        session.state.entries = vec![entry("a", true), entry("b", true), entry("c", true)];
        session.article_result(Ok(article("a")));
        session.act(Action::ToggleRead);
        assert_eq!(session.writes.len(), 1);
        assert_eq!(session.state.next().as_deref(), Some("b"));
        session.article_result(Ok(article("b")));
        assert_eq!(session.state.next().as_deref(), Some("c"));
        session.written(Write::Read(
            "a".into(),
            Ok(RssReadResult {
                id: "a".into(),
                read: true,
            }),
        ));
        assert_eq!(session.state.entries.len(), 2);
        let view = serde_json::to_value(session.snapshot()).unwrap();
        assert_eq!(view["article"]["id"], "b");
        assert_eq!(view["article"]["content"], "正文");
        assert_eq!(view["article"]["unread"], true);
        assert!(view["entries"][0].get("tags").is_none());
        session.state.all = true;
        session.written(Write::Read(
            "b".into(),
            Ok(RssReadResult {
                id: "b".into(),
                read: true,
            }),
        ));
        let view = session.snapshot();
        assert!(!view.article.unwrap().row.unread);
        assert_eq!(view.entries.len(), 2);
        assert!(!view.entries[0].unread);
    }

    #[tokio::test]
    async fn refresh_handles_updates_completed_between_status_events() {
        use super::super::{RssStatus, RssUpdateProgress};
        let progress = |updating, last_update| RssStatusChanged {
            status: Some(RssStatus {
                update: Some(RssUpdateProgress {
                    updating,
                    last_update,
                    pending_feeds: i64::from(updating),
                }),
                ..Default::default()
            }),
            ..status(1)
        };
        let mut session = Session::new(client());
        session.target = Some(progress(false, 10));
        session.status(progress(false, 10));
        assert!(session.page.is_terminated());
        session.status(progress(false, 11));
        assert!(!session.page.is_terminated());
        session.page = Fuse::terminated();
        session.status(progress(true, 12));
        assert!(session.page.is_terminated());
        session.status(progress(false, 12));
        assert!(!session.page.is_terminated());
    }

    #[tokio::test]
    async fn changing_target_cancels_previous_reads_and_discards_old_content() {
        let mut session = Session::new(client());
        session.status(status(1));
        session.act(Action::Search("   旧设备  ".into()));
        assert_eq!(session.state.page().q.as_deref(), Some("旧设备"));
        session.state.entries.push(entry("a", true));
        session.article_result(Ok(article("a")));
        session.act(Action::Open("b".into()));
        assert!(session.snapshot().opening);
        assert!(session.snapshot().article.is_none());
        session.act(Action::CloseArticle);
        assert!(!session.snapshot().opening);
        session.act(Action::Open("b".into()));
        session.status(status(2));
        assert!(session.writes.is_empty());
        assert!(session.state.pending_reads.is_empty());
        assert!(!session.snapshot().opening);
        assert!(session.snapshot().entries.is_empty());
        assert!(session.snapshot().query.is_empty());
        assert_eq!(session.endpoint().as_deref(), Some("电脑2"));
        assert!(!session.page.is_terminated());
    }

    #[tokio::test]
    async fn actor_delivers_view_intents_and_releases_callback_on_close() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let reader = client().open_reader(move |snapshot| {
            tx.send((snapshot.query.to_owned(), snapshot.unread_only))
                .is_ok()
        });
        timeout(Duration::from_secs(3), async {
            assert_eq!(rx.recv().await, Some(("".into(), true)));
            reader.search(" 搜索 ".into());
            assert_eq!(rx.recv().await, Some(("搜索".into(), true)));
            reader.toggle_filter();
            assert_eq!(rx.recv().await, Some(("搜索".into(), false)));
            assert_eq!(reader.image("缺失".into(), false).await, None);
            reader.close();
            assert!(rx.recv().await.is_none());
            assert!(reader.image("关闭后".into(), true).await.is_none());
        })
        .await
        .unwrap();
    }
}
