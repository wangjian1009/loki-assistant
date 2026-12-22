//! Elfeed RSS 阅读业务类型与交互。
//!
//! 电脑 services 的 elfeed 模块提供订阅、条目、正文、打标与更新接口；
//! 未读数与更新进度随 `/status` 聚合下发，本模块只做投影与请求编排。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{
    actor::Actor,
    network::{NetworkReason, QueryParameter, ResponsError, ServiceRequest, encode_path},
    service_proxy::{ServiceProxy, ServiceSnapshot, StatusSubscription},
};

const MODULE: &str = "elfeed";
const ACTIVITY: &str = "update_activity";

/// 条目列表的附加字段。
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RssEntryInclude {
    Summary,
    Thumbnail,
}

impl RssEntryInclude {
    fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Thumbnail => "thumbnail",
        }
    }
}

/// 条目列表查询条件；查询串由 Rust 拼装，界面不拼字符串。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RssEntryQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tag: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<RssEntryInclude>,
}

impl RssEntryQuery {
    fn parameters(&self) -> Vec<QueryParameter> {
        let mut query = Vec::new();
        if let Some(feed_id) = &self.feed_id {
            query.push(QueryParameter {
                name: "feed_id".into(),
                value: feed_id.clone(),
            });
        }
        for tag in &self.tag {
            query.push(QueryParameter {
                name: "tag".into(),
                value: tag.clone(),
            });
        }
        if let Some(unread) = self.unread {
            query.push(QueryParameter {
                name: "unread".into(),
                value: unread.to_string(),
            });
        }
        if let Some(q) = &self.q {
            query.push(QueryParameter {
                name: "q".into(),
                value: q.clone(),
            });
        }
        for (name, value) in [("since", self.since), ("until", self.until)] {
            if let Some(value) = value {
                query.push(QueryParameter {
                    name: name.into(),
                    value: value.to_string(),
                });
            }
        }
        if let Some(limit) = self.limit {
            query.push(QueryParameter {
                name: "limit".into(),
                value: limit.to_string(),
            });
        }
        if let Some(cursor) = &self.cursor {
            query.push(QueryParameter {
                name: "cursor".into(),
                value: cursor.clone(),
            });
        }
        for include in &self.include {
            query.push(QueryParameter {
                name: "include".into(),
                value: include.as_str().into(),
            });
        }
        query
    }

    fn without_include(&self) -> Self {
        let mut query = self.clone();
        query.include.clear();
        query
    }
}

/// 批量打标的筛选条件，字段语义与列表查询一致。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RssEntryFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tag: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssFeed {
    pub id: String,
    pub title: Option<String>,
    pub author: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub unread_count: i64,
    pub entry_count: i64,
    pub last_entry_date: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssFeedList {
    #[serde(default)]
    pub feeds: Vec<RssFeed>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssEntrySummary {
    pub id: String,
    pub title: String,
    pub link: Option<String>,
    pub date: i64,
    pub feed_id: String,
    pub feed_title: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub has_enclosures: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssEntryList {
    #[serde(default)]
    pub entries: Vec<RssEntrySummary>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssEnclosure {
    pub url: String,
    #[serde(rename = "type")]
    pub content_type: Option<String>,
    pub length: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssEntry {
    #[serde(flatten)]
    pub summary: RssEntrySummary,
    pub content_type: Option<String>,
    pub content: Option<String>,
    #[serde(default)]
    pub enclosures: Vec<RssEnclosure>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssEntryResponse {
    pub entry: RssEntry,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssReadResult {
    pub id: String,
    pub read: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RssTagRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<RssEntryFilter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_tags: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssUpdatedResult {
    pub updated: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssUpdateResult {
    pub updating: bool,
    pub pending_feeds: i64,
}

/// 电脑状态中心 `elfeed` 模块投影：未读数与更新进度。
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct RssUpdateProgress {
    pub updating: bool,
    pub pending_feeds: i64,
    pub last_update: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct RssStatus {
    pub unread_count: Option<i64>,
    pub update: Option<RssUpdateProgress>,
}

impl RssStatus {
    pub fn from_snapshot(snapshot: &ServiceSnapshot) -> Option<Self> {
        snapshot.status(MODULE)
    }
}

/// 手机侧更新触发的本地活动快照。
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RssUpdateActivity {
    pub update: Option<RssUpdateResult>,
    pub sending: bool,
    pub error: Option<ResponsError>,
}

impl RssUpdateActivity {
    pub fn from_snapshot(snapshot: &ServiceSnapshot) -> Option<Self> {
        snapshot.local(MODULE, ACTIVITY)
    }
}

#[derive(Clone, PartialEq, Serialize)]
pub struct RssStatusChanged {
    pub endpoint_id: Option<String>,
    pub generation: u64,
    pub status: Option<RssStatus>,
    pub activity: Option<RssUpdateActivity>,
}

#[derive(Clone)]
pub struct Rss {
    proxy: Arc<ServiceProxy>,
    update_state: Actor<UpdateState>,
}

#[derive(Default)]
struct UpdateState {
    generation: u64,
    active: bool,
}

impl Rss {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self {
            proxy,
            update_state: Actor::start(UpdateState::default(), "loki-rss-update"),
        }
    }

    /// 订阅列表及每源统计。
    pub async fn feeds(&self, endpoint: &str) -> Result<RssFeedList, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let response = self
            .proxy
            .request::<RssFeedList>(generation, ServiceRequest::get("/elfeed/feeds"))
            .await?;
        Ok(response.data)
    }

    /// 条目分页列表；旧服务不认识 include 时去掉附加字段重试一次。
    pub async fn entries(
        &self,
        endpoint: &str,
        query: &RssEntryQuery,
    ) -> Result<RssEntryList, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let request = |query: &RssEntryQuery| -> ServiceRequest {
            ServiceRequest {
                method: http::Method::GET,
                path: "/elfeed/entries".into(),
                query: query.parameters(),
                headers: vec![],
                body: None,
            }
        };
        match self
            .proxy
            .request::<RssEntryList>(generation, request(query))
            .await
        {
            Ok(response) => Ok(response.data),
            Err(ResponsError::Services(failure))
                if failure.status == 400
                    && failure.code == "invalid-request"
                    && !query.include.is_empty() =>
            {
                let response = self
                    .proxy
                    .request::<RssEntryList>(generation, request(&query.without_include()))
                    .await?;
                Ok(response.data)
            }
            Err(error) => Err(error),
        }
    }

    /// 单条详情与正文；回核 id 防止服务端错位。
    pub async fn entry(&self, endpoint: &str, id: &str) -> Result<RssEntryResponse, ResponsError> {
        if id.is_empty() {
            return Err(crate::network::InvalidRequestReason::InvalidPath.into());
        }
        let generation = self.proxy.bound_generation(endpoint)?;
        let response = self
            .proxy
            .request::<RssEntryResponse>(
                generation,
                ServiceRequest::get(format!("/elfeed/entries/{}", encode_path(id))),
            )
            .await?;
        if response.data.entry.summary.id != id {
            return Err(NetworkReason::InvalidResponse.into());
        }
        Ok(response.data)
    }

    /// 标记单条阅读状态。
    pub async fn set_read(
        &self,
        endpoint: &str,
        id: &str,
        read: bool,
    ) -> Result<RssReadResult, ResponsError> {
        if id.is_empty() {
            return Err(crate::network::InvalidRequestReason::InvalidPath.into());
        }
        let generation = self.proxy.bound_generation(endpoint)?;
        let request = ServiceRequest {
            method: http::Method::PATCH,
            path: format!("/elfeed/entries/{}", encode_path(id)),
            query: vec![],
            headers: vec![],
            body: Some(serde_json::json!({ "read": read })),
        };
        let response = self
            .proxy
            .request::<RssReadResult>(generation, request)
            .await?;
        if response.data.id != id {
            return Err(NetworkReason::InvalidResponse.into());
        }
        Ok(response.data)
    }

    /// 批量增删标签；ids 与 filter 恰选其一由服务端校验。
    pub async fn patch_tags(
        &self,
        endpoint: &str,
        tags: &RssTagRequest,
    ) -> Result<RssUpdatedResult, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let request = ServiceRequest {
            method: http::Method::PATCH,
            path: "/elfeed/entries".into(),
            query: vec![],
            headers: vec![],
            body: Some(serde_json::to_value(tags).unwrap_or_default()),
        };
        let response = self
            .proxy
            .request::<RssUpdatedResult>(generation, request)
            .await?;
        Ok(response.data)
    }

    /// 触发更新；同一电脑的重复触发在本地单飞，服务端 409 经活动错误呈现。
    pub fn start_update(
        &self,
        endpoint: &str,
        feed_id: Option<String>,
    ) -> Result<(), ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let started = self.update_state.call(move |state| {
            if state.generation > generation || (state.generation == generation && state.active) {
                return false;
            }
            *state = UpdateState {
                generation,
                active: true,
            };
            true
        });
        if !started {
            return Ok(());
        }
        self.publish(generation, None, true, None);
        let rss = self.clone();
        self.proxy.spawn(async move {
            let request = ServiceRequest {
                method: http::Method::POST,
                path: "/elfeed/updates".into(),
                query: vec![],
                headers: vec![],
                body: Some(serde_json::json!({ "feed_id": feed_id })),
            };
            let result = rss
                .proxy
                .request::<RssUpdateResult>(generation, request)
                .await
                .and_then(|response| {
                    if response.status == http::StatusCode::ACCEPTED {
                        Ok(response.data)
                    } else {
                        Err(NetworkReason::InvalidResponse.into())
                    }
                });
            match result {
                Ok(update) => rss.publish(generation, Some(update), false, None),
                Err(error) => rss.publish(generation, None, false, Some(error)),
            }
            rss.update_state.post(move |state| {
                if state.generation == generation {
                    state.active = false;
                }
            });
        });
        Ok(())
    }

    /// 订阅未读数、更新进度与本地更新活动的合并变化。
    pub fn watch_status(
        &self,
        changed: impl FnMut(RssStatusChanged) -> bool + Send + 'static,
    ) -> StatusSubscription {
        self.proxy.subscribe(
            |snapshot| RssStatusChanged {
                endpoint_id: snapshot.endpoint_id.clone(),
                generation: snapshot.generation,
                status: RssStatus::from_snapshot(snapshot),
                activity: RssUpdateActivity::from_snapshot(snapshot),
            },
            changed,
        )
    }

    fn publish(
        &self,
        generation: u64,
        update: Option<RssUpdateResult>,
        sending: bool,
        error: Option<ResponsError>,
    ) {
        self.proxy.publish_local(
            generation,
            MODULE,
            ACTIVITY,
            &serde_json::to_value(RssUpdateActivity {
                update,
                sending,
                error,
            })
            .expect("更新活动可序列化"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_summary_accepts_unknown_fields_and_missing_extras() {
        let json = serde_json::json!({
            "id": "https://example.org/post",
            "title": "文章",
            "link": null,
            "date": 1734800000i64,
            "feed_id": "https://example.org/feed",
            "feed_title": "示例",
            "tags": ["unread"],
            "has_enclosures": false,
            "future_field": 1
        });
        let summary: RssEntrySummary = serde_json::from_value(json).unwrap();
        assert_eq!(summary.summary, None);
        assert_eq!(summary.thumbnail, None);
    }

    #[test]
    fn entry_summary_keeps_extras_when_present() {
        let json = serde_json::json!({
            "id": "i",
            "title": "t",
            "date": 1,
            "feed_id": "f",
            "tags": [],
            "has_enclosures": false,
            "summary": "摘要",
            "thumbnail": "https://img.example/a.jpg"
        });
        let summary: RssEntrySummary = serde_json::from_value(json).unwrap();
        assert_eq!(summary.summary.as_deref(), Some("摘要"));
        assert_eq!(
            summary.thumbnail.as_deref(),
            Some("https://img.example/a.jpg")
        );
    }

    #[test]
    fn status_deserializes_elfeed_module_value() {
        let json = serde_json::json!({
            "unread_count": 42,
            "update": {"updating": true, "pending_feeds": 5, "last_update": 99}
        });
        let status: RssStatus = serde_json::from_value(json).unwrap();
        assert_eq!(status.unread_count, Some(42));
        let update = status.update.unwrap();
        assert!(update.updating);
        assert_eq!(update.pending_feeds, 5);
        assert_eq!(update.last_update, 99);
        // 状态缺席时投影为缺省值，界面不得把缺席显示为 0。
        let empty: RssStatus = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(empty.unread_count, None);
        assert_eq!(empty.update, None);
    }

    #[test]
    fn query_parameters_repeat_tag_and_include() {
        let query = RssEntryQuery {
            tag: vec!["unread".into(), "Emacs".into()],
            unread: Some(true),
            limit: Some(20),
            include: vec![RssEntryInclude::Summary, RssEntryInclude::Thumbnail],
            ..Default::default()
        };
        let pairs: Vec<(String, String)> = query
            .parameters()
            .into_iter()
            .map(|p| (p.name, p.value))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("tag".into(), "unread".into()),
                ("tag".into(), "Emacs".into()),
                ("unread".into(), "true".into()),
                ("limit".into(), "20".into()),
                ("include".into(), "summary".into()),
                ("include".into(), "thumbnail".into()),
            ]
        );
        assert!(query.without_include().include.is_empty());
    }
}
