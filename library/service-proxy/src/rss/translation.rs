//! 每篇文章独占翻译流和结果。窗口 actor 依次处理翻译事件和阅读操作。
mod document;
mod store;

use serde::Serialize;
use tokio::time::{Duration, Instant, timeout_at};

use super::RssEntry;
use crate::{
    service_proxy::ServiceProxy,
    translation::{Progress, Stream},
};
use document::Document;
pub(super) use store::Store;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    #[default]
    Original,
    Chinese,
    Bilingual,
}

#[derive(Default, Serialize)]
pub(super) struct View {
    mode: Mode,
    available: bool,
    consent: bool,
    automatic: bool,
    busy: bool,
    completed: usize,
    total: usize,
    revision: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    html: Option<String>,
}

pub(super) struct Translation {
    pub view: View,
    doc: Document,
    texts: Vec<String>,
    consent_key: Vec<u8>,
    feed_key: Vec<u8>,
    cache_key: Vec<u8>,
    request: Option<Stream>,
    started: bool,
    ready: bool,
    render_at: Option<Instant>,
}

impl Translation {
    pub fn new(entry: &RssEntry, endpoint: &str, store: &Store) -> Self {
        let doc = Document::new(entry);
        let consent_key = store::key(&[b"consent", endpoint.as_bytes()]);
        let feed_key = store::key(&[
            b"auto",
            endpoint.as_bytes(),
            entry.summary.feed_id.as_bytes(),
        ]);
        let cache_key = store::key(&[
            b"rss-v1-zh-CN",
            endpoint.as_bytes(),
            entry.summary.id.as_bytes(),
            &serde_json::to_vec(&doc.segments).expect("文本段可序列化"),
        ]);
        let consent = store.enabled(consent_key.clone());
        let automatic = consent && store.enabled(feed_key.clone());
        let view = View {
            available: doc.foreign(),
            consent,
            automatic,
            total: doc.segments.len(),
            ..Default::default()
        };
        Self {
            view,
            doc,
            consent_key,
            feed_key,
            cache_key,
            request: None,
            started: false,
            ready: false,
            texts: vec![],
            render_at: None,
        }
    }

    pub fn automatic(&self) -> bool {
        self.view.automatic && self.view.available
    }

    pub fn set_automatic(&mut self, store: &Store, enabled: bool) {
        if !self.view.consent {
            return;
        }
        if store.set(self.feed_key.clone(), enabled) {
            self.view.automatic = enabled;
        } else {
            self.view.error = Some("无法保存此订阅的翻译设置".into());
        }
    }

    pub fn show(&mut self, mode: Mode, store: &Store, proxy: &ServiceProxy, generation: u64) {
        self.view.error = None;
        self.view.mode = mode;
        if mode == Mode::Original {
            self.request = None;
            self.view.busy = false;
            self.render();
            return;
        }
        // 用户主动确认翻译后才保存授权。切换模式复用本次翻译的结果。
        if !self.view.consent {
            self.view.consent = store.set(self.consent_key.clone(), true);
        }
        if self.ready || self.request.is_some() {
            self.render();
            return;
        }
        let count = self.doc.segments.len();
        if count == 0
            || count > 2048
            || self
                .doc
                .segments
                .iter()
                .map(|s| s.text.len())
                .sum::<usize>()
                > 1024 * 1024
        {
            self.fail("文章为空或超出翻译长度限制".into());
            return;
        }
        if let Some(texts) = store.load(self.cache_key.clone())
            && texts.len() == count
            && texts.iter().all(|s| !s.trim().is_empty())
        {
            self.texts = texts;
            self.view.completed = count;
            self.ready = true;
            self.render();
            return;
        }
        self.texts = vec![String::new(); count];
        self.view.completed = 0;
        self.view.busy = true;
        self.started = false;
        self.request = Some(Stream::open(proxy, generation, &self.doc.segments));
    }

    // 同一批次的段落会连续到达。合并短时间内的更新，让首批译文在下一批返回前显示。
    pub async fn update(active: &mut Option<Self>, store: &Store) {
        let Some(task) = active else {
            return std::future::pending().await;
        };
        while let Some(stream) = task.request.as_mut() {
            let event = if let Some(deadline) = task.render_at {
                match timeout_at(deadline, stream.next()).await {
                    Ok(event) => event,
                    Err(_) => {
                        task.render();
                        return;
                    }
                }
            } else {
                stream.next().await
            };
            if task.receive(event, store) {
                return;
            }
        }
        std::future::pending().await
    }

    fn receive(&mut self, event: Result<Progress, String>, store: &Store) -> bool {
        match event {
            Ok(Progress::Started { total }) if total == self.view.total && !self.started => {
                self.started = true;
                return false;
            }
            Ok(Progress::Segment { id, text }) if self.started => {
                let slot = id
                    .parse::<usize>()
                    .ok()
                    .filter(|i| i.to_string() == id)
                    .and_then(|i| self.texts.get_mut(i));
                if let Some(slot) = slot
                    && slot.is_empty()
                    && !text.trim().is_empty()
                {
                    *slot = text;
                    self.view.completed += 1;
                    self.render_at
                        .get_or_insert_with(|| Instant::now() + Duration::from_millis(150));
                    return false;
                } else {
                    self.fail("翻译段落无效，请重试".into());
                }
            }
            Ok(Progress::Completed) if self.started && self.view.completed == self.view.total => {
                self.request = None;
                self.view.busy = false;
                self.ready = true;
                store.save(self.cache_key.clone(), self.texts.clone());
                self.render();
            }
            Ok(Progress::Failed { message }) | Err(message) => self.fail(message),
            _ => self.fail("译文不完整，请重试".into()),
        }
        true
    }

    fn fail(&mut self, message: String) {
        self.request = None;
        self.view.busy = false;
        self.view.mode = Mode::Original;
        self.view.error = Some(message);
        self.render();
    }

    fn render(&mut self) {
        let view = &mut self.view;
        view.revision += 1;
        self.render_at = None;
        if view.mode == Mode::Original {
            view.title = None;
            view.html = None;
        } else {
            view.title = self.doc.title(&self.texts);
            view.html = Some(self.doc.html(&self.texts, view.mode == Mode::Bilingual));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::Network;
    use std::sync::Arc;

    fn article(body: &str) -> RssEntry {
        serde_json::from_value(serde_json::json!({
            "id":"post", "title":"Hello", "feed_id":"https://example.org/feed?key=test",
            "date":1, "has_enclosures":false, "content":body, "content_type":"text/html"
        }))
        .unwrap()
    }

    #[test]
    fn keeps_markup_and_code_local_and_escapes_the_model_output() {
        let article = article(
            r#"<h2>One &amp; two</h2><script>doStuff()</script><p hidden>hidden</p><p>See <a href="page?id=1&amp;b=2">this</a> <code>let x=42</code></p><img src="/photo.jpg" onerror="bad()"><pre>private code</pre>"#,
        );
        let doc = Document::new(&article);
        let segments: Vec<_> = doc
            .segments
            .iter()
            .map(|s| (s.kind, s.text.as_str()))
            .collect();
        assert_eq!(
            segments,
            [
                ("title", "Hello"),
                ("heading", "One & two"),
                ("paragraph", "See"),
                ("paragraph", "this")
            ]
        );
        let text = ["你好", "一和二", "查看", "<script>"].map(String::from);
        let html = doc.html(&text, false);
        assert!(html.contains("<h2>一和二</h2>"));
        assert!(html.contains(r#"<a href="page?id=1&amp;b=2">&lt;script&gt;</a>"#));
        assert!(html.contains("<code>let x=42</code>"));
        assert!(html.contains(r#"<img src="/photo.jpg"><pre>private code</pre>"#));
        assert!(!html.contains("hidden") && !html.contains("bad()") && !html.contains("<script>"));
        let both = doc.html(&text, true);
        assert_eq!(both.matches("rss-original").count(), 2);
        assert!(both.contains("One &amp; two</span>一和二"));
        assert_eq!(both.matches("<img").count(), 1);
    }

    #[test]
    fn detects_foreign_text_and_splits_plain_text_on_utf8_boundaries() {
        let mut chinese = article("<p>这是一篇中文文章。</p>");
        chinese.summary.title = "Rust 语言".into();
        assert!(!Document::new(&chinese).foreign());
        let mut japanese = article(&"日本語の文章です。".repeat(2200));
        japanese.content_type = Some("text/plain".into());
        let doc = Document::new(&japanese);
        assert!(doc.foreign());
        assert!(doc.segments.len() > 3);
        assert!(
            doc.segments
                .iter()
                .all(|s| s.text.len() <= 16384 && !s.text.is_empty())
        );
        let body: String = doc
            .segments
            .iter()
            .skip(1)
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(Some(body), japanese.content);
    }

    #[tokio::test]
    async fn only_complete_results_survive_reopen_and_cache_is_scoped_to_computer_and_content() {
        let dir = tempfile::tempdir().unwrap();
        let proxy = ServiceProxy::new(Arc::new(Network::new()), tokio::runtime::Handle::current());
        let store = Store::new(Some(dir.path()));
        let entry = article("<p>Welcome!</p>");
        let mut task = Translation::new(&entry, "one", &store);
        assert!(!task.view.consent && !task.automatic());
        task.show(Mode::Chinese, &store, &proxy, 0);
        task.set_automatic(&store, true);
        assert!(task.automatic() && task.view.busy);
        task.receive(Ok(Progress::Started { total: 2 }), &store);
        task.receive(
            Ok(Progress::Segment {
                id: "1".into(),
                text: "欢迎！".into(),
            }),
            &store,
        );
        task.receive(Ok(Progress::Completed), &store);
        assert!(task.view.error.is_some());
        assert!(task.view.html.is_none() && store.load(task.cache_key.clone()).is_none());

        task.show(Mode::Chinese, &store, &proxy, 0);
        task.receive(Ok(Progress::Started { total: 2 }), &store);
        for (id, text) in [("1", "欢迎！"), ("0", "你好")] {
            task.receive(
                Ok(Progress::Segment {
                    id: id.into(),
                    text: text.into(),
                }),
                &store,
            );
        }
        task.receive(Ok(Progress::Completed), &store);
        assert_eq!(task.view.title.as_deref(), Some("你好"));
        assert_eq!(task.view.html.as_deref(), Some("<p>欢迎！</p>"));
        assert!(store.load(task.cache_key.clone()).is_some());
        drop(store);

        let store = Store::new(Some(dir.path()));
        let mut reopened = Translation::new(&entry, "one", &store);
        assert!(reopened.automatic());
        reopened.show(Mode::Bilingual, &store, &proxy, 0);
        assert!(
            reopened.request.is_none() && reopened.view.html.as_ref().unwrap().contains("Welcome!")
        );
        reopened.show(Mode::Original, &store, &proxy, 0);
        assert!(reopened.view.html.is_none() && reopened.view.title.is_none());
        let other = Translation::new(&entry, "two", &store);
        assert!(!other.view.consent && !other.automatic());
        assert!(store.load(other.cache_key).is_none());
        let edited = Translation::new(&article("Changed"), "one", &store);
        assert!(edited.automatic() && store.load(edited.cache_key).is_none());
        let mut another = article("Other feed");
        another.summary.feed_id = "other".into();
        assert!(!Translation::new(&another, "one", &store).automatic());
    }
}
