use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(super) enum Request {
    ListFeeds,
    ListEntries {
        filter: EntryFilter,
        limit: u16,
        #[serde(skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        include: Vec<EntryInclude>,
    },
    GetEntry {
        id: String,
    },
    SetRead {
        id: String,
        read: bool,
    },
    PatchTags {
        #[serde(skip_serializing_if = "Option::is_none")]
        ids: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        filter: Option<EntryFilter>,
        add_tags: Vec<String>,
        remove_tags: Vec<String>,
    },
    Update {
        #[serde(skip_serializing_if = "Option::is_none")]
        feed_id: Option<String>,
    },
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EntryFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tag: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
}

/// 条目列表的附加返回字段，Emacs 侧按 `:include` 键读取。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum EntryInclude {
    Summary,
    Thumbnail,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct FeedList {
    pub feeds: Vec<Feed>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Feed {
    pub id: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub tags: Vec<String>,
    pub unread_count: i64,
    pub entry_count: i64,
    pub last_entry_date: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct EntryList {
    pub entries: Vec<EntrySummary>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub(super) struct EntrySummary {
    pub id: String,
    pub title: String,
    pub link: Option<String>,
    pub date: i64,
    pub feed_id: String,
    pub feed_title: Option<String>,
    pub tags: Vec<String>,
    pub has_enclosures: bool,
    /// 正文纯文本摘要，仅在请求 include=summary 且 Emacs 生成成功时返回。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// 正文首图 URL，仅在请求 include=thumbnail 且 Emacs 生成成功时返回。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Entry {
    #[serde(flatten)]
    pub summary: EntrySummary,
    pub content_type: Option<String>,
    pub content: Option<String>,
    pub enclosures: Vec<Enclosure>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Enclosure {
    pub url: String,
    #[serde(rename = "type")]
    pub content_type: Option<String>,
    pub length: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct EntryResponse {
    pub entry: Entry,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ReadResult {
    pub id: String,
    pub read: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct UpdatedResult {
    pub updated: i64,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct UpdateResult {
    pub updating: bool,
    pub pending_feeds: i64,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum Reply<T> {
    Success { result: T },
    Failure { error: Failure },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Failure {
    InvalidRequest,
    ElfeedEntryNotFound,
    ElfeedFeedNotFound,
    ElfeedUpdateInProgress,
    ElfeedContentTooLarge,
    ElfeedUnavailable,
}
