use std::{collections::HashSet, sync::LazyLock};

use axum::{
    http::{HeaderValue, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::http::error::{ErrorSource, response};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Error {
    Invalid,
    Cursor,
    Permission,
    Conversation,
    Attachment,
    Download,
    DownloadCancelled,
    UserNotFound,
    Project,
    TeamMismatch,
    Thread,
    SendRecord,
    Authorization,
    CredentialsCurrent,
    CredentialReset,
    Configuration,
    Session,
    Conflict,
    ReadPosition,
    ReadPositionStorage,
    WatchUnsupported,
    WatchStorage,
    NicknameStorage,
    UserToken,
    WebUserToken,
    WebCookie,
    WebSessionIncomplete,
    RateLimited(u64),
    Upstream,
    Unavailable,
    PasswordRead,
    DeliveryUnknown,
    DeliveryTargetMismatch,
    Method,
}

impl Error {
    fn info(self) -> (u16, &'static str, &'static str) {
        match self {
            Self::Invalid => (400, "invalid-request", "Slack 请求参数无效。"),
            Self::Cursor => (
                400,
                "slack-invalid-cursor",
                "分页游标已失效，请刷新第一页。",
            ),
            Self::Permission => (403, "slack-permission-denied", "Slack 应用缺少所需权限。"),
            Self::Conversation => (404, "slack-conversation-not-found", "找不到 Slack 会话。"),
            Self::Attachment => (
                404,
                "slack-attachment-not-found",
                "找不到可读取的 Slack 附件。",
            ),
            Self::Download => (404, "slack-download-not-found", "找不到 Slack 下载任务。"),
            Self::DownloadCancelled => (409, "slack-download-cancelled", "Slack 下载任务已取消。"),
            Self::UserNotFound => (404, "slack-user-not-found", "找不到 Slack 用户。"),
            Self::Project => (404, "slack-project-not-found", "请选择有效的 Slack 项目。"),
            Self::TeamMismatch => (
                409,
                "slack-team-mismatch",
                "实际授权的 Slack Team 与项目配置不匹配。",
            ),
            Self::Thread => (404, "slack-thread-not-found", "找不到 Slack 线程。"),
            Self::SendRecord => (
                404,
                "slack-send-request-not-found",
                "找不到 Slack 发送记录。",
            ),
            Self::Method => (405, "method-not-allowed", "此 Slack 接口不支持该方法。"),
            Self::Authorization => (
                409,
                "slack-authorization-required",
                "Slack 拒绝了当前凭据，请检查或更新。",
            ),
            Self::CredentialsCurrent => (
                409,
                "slack-credentials-current",
                "Slack 工作区凭据有效或已变更，请刷新状态。",
            ),
            Self::CredentialReset => (
                503,
                "slack-credential-reset-failed",
                "暂时无法重置 Slack 凭据，请稍后重试。",
            ),
            Self::Configuration => (
                409,
                "slack-not-configured",
                "请配置 Slack 工作区及其用户凭据。",
            ),
            Self::Session => (
                409,
                "slack-session-changed",
                "Slack 会话已变更，请刷新状态。",
            ),
            Self::Conflict => (
                409,
                "slack-request-id-conflict",
                "此发送标识已用于另一条消息。",
            ),
            Self::ReadPosition => (
                422,
                "slack-invalid-read-position",
                "此消息不属于指定的时间线。",
            ),
            Self::ReadPositionStorage => (
                503,
                "slack-read-position-storage-error",
                "无法将 Slack 已读位置保存到本地缓存。",
            ),
            Self::WatchUnsupported => (
                422,
                "slack-watch-unsupported-conversation",
                "只有主题聊天可以关注。",
            ),
            Self::WatchStorage => (
                503,
                "slack-watch-storage-error",
                "无法读取或保存 Slack 关注配置。",
            ),
            Self::NicknameStorage => (
                503,
                "slack-nickname-storage-error",
                "无法保存 Slack 用户昵称。",
            ),
            Self::UserToken => (
                422,
                "slack-invalid-user-token",
                "请输入 Slack 用户令牌（xoxp- 开头）。",
            ),
            Self::WebUserToken => (
                422,
                "slack-invalid-web-user-token",
                "请在「Slack 用户令牌」填写以 xoxc- 开头的完整网页会话令牌。",
            ),
            Self::WebCookie => (
                422,
                "slack-invalid-web-cookie",
                "Cookie d 格式无效。请只复制名称为 d 的条目在「值」列中的原始编码值。",
            ),
            Self::WebSessionIncomplete => (
                422,
                "slack-web-session-incomplete",
                "请补齐 Slack 网页会话的用户令牌和 Cookie d。",
            ),
            Self::RateLimited(_) => (429, "slack-rate-limited", "Slack 暂时限制请求频率。"),
            Self::Upstream => (502, "slack-upstream-error", "Slack 未能完成请求。"),
            Self::Unavailable => (503, "slack-data-unavailable", "暂时无法读取 Slack 数据。"),
            Self::PasswordRead => (
                503,
                "slack-password-unavailable",
                "无法读取项目的 密码库条目，请检查密码库设置。",
            ),
            Self::DeliveryUnknown => (
                503,
                "slack-delivery-unknown",
                "发送结果未知，请刷新会话核对。",
            ),
            Self::DeliveryTargetMismatch => (
                503,
                "slack-delivery-target-mismatch",
                "Slack 返回的消息不属于所选线程，请刷新会话核对。",
            ),
        }
    }

    fn source(self) -> ErrorSource {
        match self {
            Self::Invalid | Self::Method => ErrorSource::Services,
            _ => ErrorSource::Business,
        }
    }

    pub fn object(self) -> Value {
        let (_, code, message) = self.info();
        json!({"source":self.source(), "code":code, "message":message})
    }

    pub fn retry_after(self) -> Option<u64> {
        match self {
            Self::RateLimited(seconds) => Some(seconds),
            _ => None,
        }
    }

    pub fn requires_reauthorization(self) -> bool {
        matches!(self, Self::Authorization | Self::WebSessionIncomplete)
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code, message) = self.info();
        let mut result = response(
            StatusCode::from_u16(status).unwrap(),
            self.source(),
            code,
            message,
        );
        if let Some(seconds) = self.retry_after() {
            result
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(seconds));
        }
        result
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Identity {
    pub session_id: Uuid,
    pub team_id: String,
    pub user_id: String,
    pub team_name: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Author {
    pub id: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Message {
    pub ts: String,
    pub thread_ts: Option<String>,
    pub author: Option<Author>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<MessageBlock>,
    pub reply_count: u64,
    pub edited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
    #[serde(default, skip_serializing)]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<Vec<Vec<String>>>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum MessageBlock {
    Section {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<BlockText>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<BlockText>,
    },
    Table {
        rows: Vec<Vec<String>>,
    },
    RichTextPreformatted {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    Markdown {
        text: String,
    },
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum BlockText {
    Mrkdwn { text: String },
    PlainText { text: String },
}

impl BlockText {
    fn from_slack(value: &Value) -> Option<Self> {
        let text = value["text"]
            .as_str()
            .filter(|text| !text.trim().is_empty())?;
        match value["type"].as_str()? {
            "mrkdwn" => Some(Self::Mrkdwn { text: text.into() }),
            "plain_text" => Some(Self::PlainText { text: text.into() }),
            _ => None,
        }
    }
}

impl MessageBlock {
    fn from_slack(value: &Value) -> Option<Self> {
        match value["type"].as_str()? {
            "section" => {
                let text = BlockText::from_slack(&value["text"]);
                let fields: Vec<_> = array_items(&value["fields"])
                    .filter_map(BlockText::from_slack)
                    .collect();
                (text.is_some() || !fields.is_empty()).then_some(Self::Section { text, fields })
            }
            "table" => Self::table_from_slack(value),
            "markdown" => {
                let text = value["text"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())?;
                Some(Self::Markdown { text: text.into() })
            }
            _ => None,
        }
    }

    fn preformatted_from_slack(value: &Value) -> Option<Self> {
        if value["type"] != "rich_text_preformatted" {
            return None;
        }
        let text: String = array_items(&value["elements"])
            .filter_map(|element| match element["type"].as_str()? {
                "text" => element["text"].as_str(),
                "link" => element["text"].as_str().or_else(|| element["url"].as_str()),
                _ => None,
            })
            .collect();
        (!text.is_empty()).then(|| Self::RichTextPreformatted {
            text,
            language: value["language"]
                .as_str()
                .filter(|language| !language.trim().is_empty())
                .map(str::to_owned),
        })
    }

    fn table_from_slack(value: &Value) -> Option<Self> {
        let rows = table_rows(value)?;
        (!rows.is_empty()).then_some(Self::Table { rows })
    }
}

fn array_items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

// Block Kit `image` 区块解析为附件，跳过已在 `files` 中出现的同一 Slack 文件。
fn image_block_attachments(blocks: &Value, files: &Value) -> impl Iterator<Item = Attachment> {
    let known: HashSet<&str> = array_items(files)
        .filter_map(|file| file["id"].as_str())
        .filter(|id| valid_id(id))
        .collect();
    array_items(blocks)
        .filter(|block| block["type"] == "image")
        .filter_map(Attachment::image_from_block)
        .filter(move |item| item.file_id.as_deref().is_none_or(|id| !known.contains(id)))
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Attachment {
    pub title: String,
    pub mimetype: Option<String>,
    pub size: Option<u64>,
    pub url: Option<String>,
    pub text: Option<String>,
    pub image: bool,
    #[serde(skip)]
    pub image_url: Option<String>,
    #[serde(skip)]
    pub file_id: Option<String>,
    #[serde(skip)]
    pub filename: Option<String>,
    #[serde(skip)]
    pub download_url: Option<String>,
}

impl Attachment {
    fn from_slack(value: &Value, file: bool) -> Option<Self> {
        if !value.is_object() {
            return None;
        }
        let field = |keys: &[&str]| {
            keys.iter()
                .filter_map(|key| value[*key].as_str())
                .find(|value| !value.trim().is_empty())
                .map(str::to_owned)
        };
        let mimetype = field(&["mimetype"]);
        let image_url = if file
            && mimetype
                .as_deref()
                .is_some_and(|mime| mime.starts_with("image/"))
        {
            field(&["thumb_480", "thumb_360", "thumb_720", "url_private"])
        } else if !file {
            field(&["image_url", "thumb_url"])
        } else {
            None
        };
        Some(Self {
            title: field(&["title", "name", "fallback", "filetype"])
                .unwrap_or_else(|| "附件".into()),
            mimetype,
            size: value["size"].as_u64(),
            url: field(&["permalink", "title_link", "from_url"]),
            text: (!file).then(|| field(&["text", "pretext"])).flatten(),
            // unfurl 链接卡片的预览图放宽到外部域名；用户上传文件仍只认 Slack 域名。
            image: image_url.as_deref().is_some_and(|url| {
                super::client::slack_image_url(url)
                    || (!file && super::client::external_image_url(url))
            }),
            image_url,
            file_id: file
                .then(|| field(&["id"]).filter(|id| valid_id(id)))
                .flatten(),
            filename: field(&["name"]),
            download_url: if file {
                field(&["url_private_download", "url_private"])
            } else {
                field(&["image_url", "thumb_url"])
            }
            .filter(|url| super::client::slack_image_url(url)),
        })
    }

    // `image` 区块只提供图片地址，没有原件文件名和可靠的 MIME 类型。
    fn image_from_block(value: &Value) -> Option<Self> {
        if value["type"] != "image" {
            return None;
        }
        let source = value["slack_file"]["url"]
            .as_str()
            .or_else(|| value["image_url"].as_str())
            .filter(|url| !url.trim().is_empty())?;
        let slack = super::client::slack_image_url(source);
        // 外部域名图片只缓存预览，不提供原件下载。
        let previewable = slack || super::client::external_image_url(source);
        let image_url = previewable.then(|| source.to_owned());
        let title = [
            value["title"]["text"].as_str(),
            value["alt_text"].as_str(),
            value["fallback"].as_str(),
        ]
        .into_iter()
        .flatten()
        .find(|text| !text.trim().is_empty())
        .unwrap_or("附件");
        Some(Self {
            title: title.to_owned(),
            mimetype: None,
            size: value["image_bytes"].as_u64(),
            url: Some(source.to_owned()),
            text: None,
            image: previewable,
            image_url,
            file_id: value["slack_file"]["id"]
                .as_str()
                .filter(|id| valid_id(id))
                .map(str::to_owned),
            filename: None,
            download_url: slack.then(|| source.to_owned()),
        })
    }
}

fn table_text(cell: &Value, output: &mut String) {
    if let Some(text) = cell["text"].as_str() {
        output.push_str(text);
    } else if let Some(elements) = cell["elements"].as_array() {
        for element in elements {
            table_text(element, output);
        }
    } else if let Some(url) = cell["url"].as_str() {
        output.push_str(url);
    } else if let Some(id) = cell["user_id"].as_str() {
        output.push_str(&format!("@{id}"));
    }
}

fn table_rows(block: &Value) -> Option<Vec<Vec<String>>> {
    if block["type"] != "table" {
        return None;
    }
    Some(
        block["rows"]
            .as_array()?
            .iter()
            .filter_map(Value::as_array)
            .map(|row| {
                row.iter()
                    .map(|cell| {
                        let mut text = String::new();
                        table_text(cell, &mut text);
                        text
                    })
                    .collect()
            })
            .collect(),
    )
}

pub(super) fn user_reference(reference: &str) -> Option<(&str, Option<&str>)> {
    let reference = reference.strip_prefix('@')?;
    let (id, label) = reference
        .split_once('|')
        .map_or((reference, None), |(id, label)| (id, Some(label)));
    (id.starts_with(['U', 'W']) && valid_id(id)).then_some((id, label))
}

static SLACK_MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)(?:\x60{3,}(?:.*?\x60{3,}|$)|'{3}(?:.*?'{3}|$))|(?:\x60{1,2}[^\x60\n]*\x60{1,2})|<([^<>\n]+)>").unwrap()
});

fn text_user_references(text: &str) -> impl Iterator<Item = (&str, Option<&str>)> {
    SLACK_MARKUP
        .captures_iter(text)
        .filter_map(|capture| user_reference(capture.get(1)?.as_str()))
}

impl Message {
    pub fn user_references(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        let sections = self
            .blocks
            .iter()
            .filter_map(|block| match block {
                MessageBlock::Section { text, fields } => Some(text.iter().chain(fields)),
                _ => None,
            })
            .flatten();
        let sections = sections.filter_map(|part| match part {
            BlockText::Mrkdwn { text } => Some(text.as_str()),
            BlockText::PlainText { .. } => None,
        });
        let attachments = self
            .attachments
            .iter()
            .filter_map(|attachment| attachment.text.as_deref());
        std::iter::once(self.text.as_str())
            .chain(sections)
            .chain(attachments)
            .flat_map(text_user_references)
    }
}

impl Message {
    pub fn mentions(&self, user: &str) -> bool {
        self.text.match_indices("<@").any(|(start, _)| {
            self.text[start + 2..]
                .strip_prefix(user)
                .is_some_and(|tail| {
                    tail.starts_with('>')
                        || tail
                            .strip_prefix('|')
                            .is_some_and(|label| label.contains('>'))
                })
        })
    }

    pub fn preview(&self, mut nickname: impl FnMut(&str) -> Option<String>) -> String {
        let text = self.text.trim();
        if text.is_empty() {
            return self
                .attachment
                .clone()
                .or_else(|| (!self.tables.is_empty()).then(|| "表格".into()))
                .unwrap_or_default();
        }
        SLACK_MARKUP
            .replace_all(text, |capture: &regex::Captures<'_>| {
                capture
                    .get(1)
                    .and_then(|tag| user_reference(tag.as_str()))
                    .and_then(|(id, _)| nickname(id))
                    .map_or_else(|| capture[0].to_owned(), |nickname| format!("@{nickname}"))
            })
            .chars()
            .take(120)
            .collect()
    }

    pub fn from_slack(value: &Value, root: Option<&str>) -> Option<Self> {
        let ts = value.get("ts")?.as_str()?;
        timestamp(ts)?;
        let thread = value["thread_ts"]
            .as_str()
            .or(root)
            .filter(|thread| *thread != ts && timestamp(thread).is_some());
        let author = value["user"]
            .as_str()
            .or(value["bot_id"].as_str())
            .filter(|id| valid_id(id))
            .map(|id| Author { id: id.into() });
        let files = value["files"].as_array().into_iter().flatten();
        let unfurls = value["attachments"].as_array().into_iter().flatten();
        let attachments: Vec<_> = files
            .filter_map(|file| Attachment::from_slack(file, true))
            .chain(
                unfurls
                    .clone()
                    .filter_map(|card| Attachment::from_slack(card, false)),
            )
            .chain(image_block_attachments(&value["blocks"], &value["files"]))
            .collect();
        let attachment = attachments.first().map(|file| {
            format!(
                "附件 · {}",
                file.title.chars().take(100).collect::<String>()
            )
        });
        let mut blocks = Vec::new();
        for block in array_items(&value["blocks"]) {
            if block["type"] == "rich_text" {
                blocks.extend(
                    array_items(&block["elements"])
                        .filter_map(MessageBlock::preformatted_from_slack),
                );
            } else {
                blocks.extend(MessageBlock::from_slack(block));
            }
        }
        blocks.extend(
            unfurls
                .flat_map(|card| array_items(&card["blocks"]))
                .filter_map(MessageBlock::table_from_slack),
        );
        let tables = blocks
            .iter()
            .filter_map(|block| match block {
                MessageBlock::Table { rows } => Some(rows.clone()),
                _ => None,
            })
            .collect();
        Some(Self {
            ts: ts.into(),
            thread_ts: thread.map(str::to_owned),
            author,
            text: value["text"].as_str().unwrap_or_default().to_owned(),
            blocks,
            reply_count: value["reply_count"].as_u64().unwrap_or_default(),
            edited: value.get("edited").is_some(),
            icon_emoji: value["icons"]["emoji"]
                .as_str()
                .filter(|emoji| {
                    emoji
                        .strip_prefix(':')
                        .and_then(|name| name.strip_suffix(':'))
                        .is_some_and(|name| {
                            !name.is_empty()
                                && name.len() <= 64
                                && name.bytes().all(|byte| {
                                    byte.is_ascii_alphanumeric()
                                        || matches!(byte, b'_' | b'-' | b'+')
                                })
                        })
                })
                .map(str::to_owned),
            icon_url: ["image_48", "image_72", "image_36"]
                .into_iter()
                .filter_map(|size| value["icons"][size].as_str())
                .find(|url| super::client::message_icon_url(url))
                .map(str::to_owned),
            attachment,
            attachments,
            tables,
        })
    }
}

pub(super) fn timestamp(value: &str) -> Option<(u64, u32)> {
    let (seconds, fraction) = value.split_once('.')?;
    if seconds.is_empty()
        || fraction.is_empty()
        || fraction.len() > 9
        || !seconds
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((
        seconds.parse().ok()?,
        fraction.parse::<u32>().ok()? * 10_u32.pow(9 - fraction.len() as u32),
    ))
}

pub(super) fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 80 && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub unread: Option<bool>,
    pub kind: Option<String>,
}

impl Page {
    pub fn limit(&self) -> Result<usize, Error> {
        let limit = self.limit.unwrap_or(50);
        if (1..=100).contains(&limit) {
            Ok(limit)
        } else {
            Err(Error::Invalid)
        }
    }
}
