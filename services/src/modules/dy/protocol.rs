use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize)]
pub(super) struct SearchQuery {
    pub q: String,
    #[serde(default)]
    pub page: Option<u32>,
}

#[derive(Deserialize)]
pub(super) struct PageQuery {
    pub page: Option<u32>,
}

#[derive(Serialize)]
pub(super) struct SearchPage {
    pub page: u32,
    pub next_page: Option<u32>,
    pub items: Vec<Video>,
}

#[derive(Serialize)]
pub(super) struct Video {
    pub id: String,
    pub title: String,
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    pub duration_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<VideoCategory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_count: Option<u64>,
    #[serde(skip)]
    pub thumbnail_sources: Vec<reqwest::Url>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum VideoCategory {
    Vip,
    Coins,
    Exclusive,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateDownload {
    pub video_id: String,
}

#[derive(Serialize)]
pub(super) struct Accepted {
    pub download_id: Uuid,
}

#[derive(Serialize)]
pub(super) struct SessionCreated {
    pub session_id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Error {
    ConfigRequired,
    AuthRequired,
    LoginRejected,
    DownloadForbidden,
    Timeout,
    Upstream,
    ThumbnailMissing,
    ThumbnailUpstream,
    PlaybackMissing,
    PlaybackBusy,
    PlaybackUnsupported,
}

pub(super) fn valid_id(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u64>().is_ok_and(|number| number > 0)
}
