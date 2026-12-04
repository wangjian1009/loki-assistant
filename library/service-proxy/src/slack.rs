use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    network::{InvalidRequestReason, ResponsError, ServiceRequest},
    service_proxy::{ServiceProxy, ServiceSnapshot, StatusSubscription},
};
use std::sync::Arc;

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct SlackPreview {
    pub id: String,
    pub title: String,
    pub team_name: String,
    pub unread_count: u64,
    pub preview: String,
    pub through_ts: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct SlackStatus {
    #[serde(default)]
    pub unread_previews: Vec<SlackPreview>,
}

impl SlackStatus {
    pub fn from_snapshot(snapshot: &ServiceSnapshot) -> Option<Self> {
        snapshot.status("slack")
    }
}

#[derive(Clone, PartialEq, Serialize)]
pub struct SlackStatusChanged {
    pub generation: u64,
    pub status: Option<SlackStatus>,
}

#[derive(Clone)]
pub struct Slack {
    proxy: Arc<ServiceProxy>,
}

impl Slack {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    pub async fn mark_read(
        &self,
        endpoint: &str,
        conversation_id: &str,
        through_ts: &str,
    ) -> Result<(), ResponsError> {
        let valid_segment = |segment: &str| {
            !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_alphanumeric())
        };
        if !conversation_id
            .split_once('.')
            .is_some_and(|(team, conversation)| valid_segment(team) && valid_segment(conversation))
        {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        let generation = self.proxy.bound_generation(endpoint)?;
        let request = ServiceRequest {
            method: Method::PUT,
            path: format!("/slack/conversations/{conversation_id}/unread/read-position"),
            query: vec![],
            headers: vec![],
            body: Some(json!({ "through_ts": through_ts })),
        };
        self.proxy
            .request::<()>(generation, request)
            .await
            .map(|_| ())
    }

    pub fn watch_status(
        &self,
        changed: impl FnMut(SlackStatusChanged) -> bool + Send + 'static,
    ) -> StatusSubscription {
        self.proxy.subscribe(
            |snapshot| SlackStatusChanged {
                generation: snapshot.generation,
                status: SlackStatus::from_snapshot(snapshot),
            },
            changed,
        )
    }
}
