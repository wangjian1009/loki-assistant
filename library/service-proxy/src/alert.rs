use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::service_proxy::{ServiceProxy, StatusSubscription};

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertLevel {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct AlertSummary {
    pub id: String,
    pub app: Option<String>,
    pub title: String,
    pub body: Option<String>,
    pub level: AlertLevel,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Deserialize)]
struct AlertStatus {
    active_summaries: Vec<AlertSummary>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct AlertStatusChanged {
    pub generation: u64,
    pub alerts: Option<Vec<AlertSummary>>,
}

pub struct Alert {
    proxy: Arc<ServiceProxy>,
}

impl Alert {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    pub fn watch_status(
        &self,
        changed: impl FnMut(AlertStatusChanged) -> bool + Send + 'static,
    ) -> StatusSubscription {
        self.proxy.subscribe(
            |snapshot| AlertStatusChanged {
                generation: snapshot.generation,
                alerts: snapshot
                    .status::<AlertStatus>("alert")
                    .map(|status| status.active_summaries),
            },
            changed,
        )
    }
}
