use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::http::error::API_VERSION;

#[derive(Serialize)]
pub(super) struct Reply<T> {
    api_version: &'static str,
    #[serde(flatten)]
    value: T,
}

impl<T> From<T> for Reply<T> {
    fn from(value: T) -> Self {
        Self {
            api_version: API_VERSION,
            value,
        }
    }
}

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
    pub download_path: &'static str,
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
pub(super) struct Download {
    pub id: String,
}

#[derive(Serialize)]
pub(super) struct Accepted {
    pub download_id: Uuid,
}

#[derive(Serialize)]
pub(super) struct EncodedImage {
    pub content_type: &'static str,
    pub data_base64: String,
}

#[derive(Serialize)]
pub(super) struct PlaylistReply {
    pub playlist: String,
}

#[derive(Deserialize)]
pub(super) struct SegmentQuery {
    pub offset: Option<usize>,
    pub length: Option<usize>,
}

#[derive(Serialize)]
pub(super) struct SegmentReply {
    pub data_base64: String,
    pub total_bytes: usize,
    pub offset: usize,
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
