mod files;

use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use self::files::{
    dates::{candidates, parse_date},
    org::{self, ConfigReader, Heading, Sections},
    query::{self, Expression, Filters, PropertyFilter},
};
use axum::{
    Extension, Json,
    extract::{
        Path as AxumPath, RawQuery, State,
        rejection::{JsonRejection, PathRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::NaiveDate;
use futures_util::stream;
use loki_services_macros::loki_api;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::{
    DocService,
    protocol::{Failure, Request},
    service::DocError,
};
use crate::{
    http::{
        error::{self, ErrorSource},
        sse::{self, RemoteSse, SseEvent},
    },
    modules::emacs::service::EmacsError,
};

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Block {
    title: String,
    tags: Vec<String>,
    properties: BTreeMap<String, String>,
    content: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DailyUpdate {
    blocks: Vec<Block>,
    #[serde(default)]
    previous_blocks: Vec<Block>,
}

#[derive(Deserialize)]
struct DailyDirectory {
    directory: PathBuf,
}

#[derive(Deserialize)]
struct SavedBlocks {
    blocks: Vec<Block>,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
enum DailyEvent {
    Blocks {
        date: String,
        blocks: Vec<Block>,
    },
    BlockFragment {
        date: String,
        part: usize,
        last: bool,
        content: String,
    },
    Done,
    Failed {
        status: u16,
        code: &'static str,
        message: &'static str,
    },
}

impl SseEvent for DailyEvent {
    const EVENT: &'static str = "daily";
}

#[derive(Clone, Copy)]
struct DailyError {
    status: StatusCode,
    source: ErrorSource,
    code: &'static str,
    message: &'static str,
}

const INVALID: DailyError = DailyError {
    status: StatusCode::BAD_REQUEST,
    source: ErrorSource::Services,
    code: "invalid-request",
    message: "日记查询参数、日期或更新内容无效。",
};

const READ_FAILED: DailyError = DailyError {
    status: StatusCode::BAD_GATEWAY,
    source: ErrorSource::Services,
    code: "document-read-failed",
    message: "无法读取日记，请检查日记目录和文件。",
};

const CONFLICT: DailyError = DailyError {
    status: StatusCode::CONFLICT,
    source: ErrorSource::Business,
    code: "daily-block-conflict",
    message: "日记文件或块有冲突，请读取最新内容后重试。",
};

const UNAVAILABLE: DailyError = DailyError {
    status: StatusCode::SERVICE_UNAVAILABLE,
    source: ErrorSource::Emacs,
    code: "doc-unavailable",
    message: "请在目标 Emacs 中加载文档模块和 Org-roam Dailies。",
};

const TEMPLATE_UNAVAILABLE: DailyError = DailyError {
    status: StatusCode::SERVICE_UNAVAILABLE,
    source: ErrorSource::Emacs,
    code: "daily-template-unavailable",
    message: "请在 Emacs 中配置指向日记目录的捕获模板。",
};

const SAVE_FAILED: DailyError = DailyError {
    status: StatusCode::BAD_GATEWAY,
    source: ErrorSource::Emacs,
    code: "daily-save-failed",
    message: "Emacs 无法保存日记，请检查日记模板和文件。",
};

impl IntoResponse for DailyError {
    fn into_response(self) -> Response {
        error::response(self.status, self.source, self.code, self.message)
    }
}

impl DailyError {
    fn event(self) -> DailyEvent {
        DailyEvent::Failed {
            status: self.status.as_u16(),
            code: self.code,
            message: self.message,
        }
    }
}

fn backend_error(error: DocError, fallback: DailyError) -> DailyError {
    match error {
        DocError::Business(Failure::InvalidRequest) => INVALID,
        DocError::Business(Failure::DailyBlockConflict) => CONFLICT,
        DocError::Business(Failure::DailyTemplateUnavailable) => TEMPLATE_UNAVAILABLE,
        DocError::Business(Failure::DocUnavailable)
        | DocError::Gateway(EmacsError::ConnectionFailed(_) | EmacsError::Process(_)) => {
            UNAVAILABLE
        }
        DocError::Gateway(EmacsError::Timeout) => DailyError {
            status: StatusCode::GATEWAY_TIMEOUT,
            source: ErrorSource::Emacs,
            code: "emacs-timeout",
            message: "Emacs 日记操作超时。",
        },
        _ => fallback,
    }
}

struct DailyQuery {
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    filters: Filters,
}

impl DailyQuery {
    fn parse(query: &str) -> Result<Self, DailyError> {
        let mut single = BTreeMap::new();
        let mut filters = Filters::default();

        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "tag" if !value.is_empty() => filters.tags.push(value.into_owned()),
                "local_tag" if !value.is_empty() => filters.local_tags.push(value.into_owned()),
                "state" if !value.is_empty() => filters.states.push(value.into_owned()),
                "property" => filters
                    .properties
                    .push(PropertyFilter::parse(&value).map_err(|_| INVALID)?),
                "from" | "to" | "where" | "title" | "body" | "fixed_strings" | "ignore_case"
                | "tasks" => {
                    if single
                        .insert(key.into_owned(), value.into_owned())
                        .is_some()
                    {
                        return Err(INVALID);
                    }
                }
                _ => return Err(INVALID),
            }
        }

        let date = |key| {
            single
                .get(key)
                .map(|s| parse_date(s).map_err(|_| INVALID))
                .transpose()
        };
        let flag = |key| match single.get(key).map(String::as_str) {
            None | Some("false") => Ok(false),
            Some("true") => Ok(true),
            _ => Err(INVALID),
        };

        let from = date("from")?;
        let to = date("to")?;
        if from.zip(to).is_some_and(|(from, to)| from > to) {
            return Err(INVALID);
        }
        let fixed_strings = flag("fixed_strings")?;
        let ignore_case = flag("ignore_case")?;
        let pattern = |key| {
            single
                .get(key)
                .map(|s| query::pattern(s, fixed_strings, ignore_case).map_err(|_| INVALID))
                .transpose()
        };
        filters.title = pattern("title")?;
        filters.body = pattern("body")?;
        filters.tasks = flag("tasks")?;
        filters.expression = single
            .get("where")
            .map(|s| Expression::parse(s).map_err(|_| INVALID))
            .transpose()?;

        Ok(Self { from, to, filters })
    }
}

fn require_sse(
    headers: &HeaderMap,
    remote: Option<Extension<RemoteSse>>,
) -> Result<Option<RemoteSse>, DailyError> {
    if let Some(Extension(remote)) = remote {
        return Ok(Some(remote));
    }
    if sse::accepts_event_stream(headers) {
        return Ok(None);
    }
    Err(DailyError {
        status: StatusCode::NOT_ACCEPTABLE,
        source: ErrorSource::Services,
        code: "sse-required",
        message: "日记块接口使用 SSE，请请求 text/event-stream。",
    })
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "query-daily-blocks",
    method = "GET",
    path = "/doc/daily/blocks",
    access = "paired",
    sse_event = DailyEvent,
    summary = "按条件查询 Org 日记块",
    description = "按日期与标题条件过滤，通过有限 SSE 流分批返回匹配块。"
)]
async fn query_daily_blocks(
    State(service): State<DocService>,
    remote: Option<Extension<RemoteSse>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Result<Response, DailyError> {
    let remote = require_sse(&headers, remote)?;
    let query = DailyQuery::parse(query.as_deref().unwrap_or_default())?;
    Ok(start_stream(remote, |sender| async move {
        query_days(service, query, sender).await
    }))
}

#[loki_api(
    module = "doc",
    mount = "DocService",
    id = "update-daily-blocks",
    method = "PATCH",
    path = "/doc/daily/{date}/blocks",
    access = "paired",
    sse_event = DailyEvent,
    summary = "合并指定日期的 Org 日记块",
    description = "将指定日期的修改交给 Emacs，保存后通过有限 SSE 流返回目标块。"
)]
async fn patch_daily_blocks(
    State(service): State<DocService>,
    remote: Option<Extension<RemoteSse>>,
    headers: HeaderMap,
    date: Result<AxumPath<String>, PathRejection>,
    update: Result<Json<DailyUpdate>, JsonRejection>,
) -> Result<Response, DailyError> {
    let remote = require_sse(&headers, remote)?;
    let AxumPath(date) = date.map_err(|_| INVALID)?;
    parse_date(&date).map_err(|_| INVALID)?;
    let Json(update) = update.map_err(|_| INVALID)?;
    if update.blocks.is_empty() {
        return Err(INVALID);
    }

    Ok(start_stream(remote, |sender| async move {
        let expected = update.blocks.len();
        let saved: SavedBlocks = service
            .call(Request::PatchDailyBlocks {
                date: date.clone(),
                update,
            })
            .await
            .map_err(|error| backend_error(error, SAVE_FAILED))?;
        if saved.blocks.len() != expected {
            return Err(SAVE_FAILED);
        }
        push_blocks(&sender, &date, saved.blocks).await;
        Ok(())
    }))
}

fn start_stream<F, Fut>(remote: Option<RemoteSse>, run: F) -> Response
where
    F: FnOnce(mpsc::Sender<DailyEvent>) -> Fut,
    Fut: Future<Output = Result<(), DailyError>> + Send + 'static,
{
    let (sender, receiver) = mpsc::channel(2);
    let task = run(sender.clone());
    tokio::spawn(async move {
        let event = match task.await {
            Ok(()) => DailyEvent::Done,
            Err(error) => error.event(),
        };
        let _ = sender.send(event).await;
    });
    let events = stream::unfold(receiver, |mut receiver| async {
        receiver.recv().await.map(|event| (event, receiver))
    });
    sse::response(events, remote)
}

async fn query_days(
    service: DocService,
    query: DailyQuery,
    sender: mpsc::Sender<DailyEvent>,
) -> Result<(), DailyError> {
    let DailyDirectory { directory } = service
        .call(Request::DailyDirectory)
        .await
        .map_err(|error| backend_error(error, READ_FAILED))?;
    let (from, to) = (query.from, query.to);
    let days = tokio::task::spawn_blocking(move || {
        if matches!(directory.metadata(), Err(error) if error.kind() == ErrorKind::NotFound) {
            return Ok(Vec::new());
        }
        candidates(&directory, from, to, false)
    })
    .await
    .map_err(|_| READ_FAILED)?
    .map_err(|_| READ_FAILED)?;
    let mut days = days.into_iter().rev().peekable();
    let mut filters = query.filters;
    let mut configs = ConfigReader::new();
    while let Some((Some(date), path)) = days.next() {
        if sender.is_closed() {
            return Ok(());
        }
        if days
            .peek()
            .is_some_and(|(next_date, _)| *next_date == Some(date))
        {
            return Err(CONFLICT);
        }
        let (next_filters, next_configs, blocks) = tokio::task::spawn_blocking(move || {
            let blocks = read_blocks(&path, &filters, &mut configs);
            (filters, configs, blocks)
        })
        .await
        .map_err(|_| READ_FAILED)?;
        filters = next_filters;
        configs = next_configs;
        push_blocks(&sender, &date.to_string(), blocks.map_err(|_| READ_FAILED)?).await;
    }
    Ok(())
}

fn read_blocks(
    path: &Path,
    filters: &Filters,
    configs: &mut ConfigReader,
) -> anyhow::Result<Vec<Block>> {
    let source = org::read_source(path)?;
    // Emacs 将 CRLF 日记解码为 LF，查询使用相同的正文以便核对原值。
    let source = if source.contains("\r\n") {
        source.replace("\r\n", "\n")
    } else {
        source
    };
    let mut sections = Sections::new(&source);
    let config = configs.read(path, sections.preamble())?;
    let mut parents: Vec<Heading<'_>> = Vec::new();
    let mut blocks = Vec::new();
    while let Some((_, level, raw, section)) = sections.next(filters.body.is_some(), true) {
        let heading = Heading::parse(level, raw, &config);
        while parents.last().is_some_and(|parent| parent.level >= level) {
            parents.pop();
        }
        let matches = filters
            .matching_tags(&heading, &parents, &config.tags, &section.properties)
            .is_some()
            && filters
                .body
                .as_ref()
                .is_none_or(|pattern| pattern.is_match(section.body.join("\n").trim_matches('\n')));
        if matches {
            blocks.push(Block {
                title: heading.raw_title.to_owned(),
                tags: heading.tags.iter().map(|tag| (*tag).to_owned()).collect(),
                properties: section.properties,
                content: section.content.into_owned(),
            });
        }
        parents.push(heading);
    }
    Ok(blocks)
}

// 日期、外层事件及批次数组的 JSON 封装预留固定余量。
const BATCH_LIMIT: usize = sse::EVENT_LIMIT - 128;
// 作为 JSON 字符串写入时，一个输入字节最多展开为六个字节。
const FRAGMENT_SIZE: usize = BATCH_LIMIT / 6;

async fn push_blocks(sender: &mpsc::Sender<DailyEvent>, date: &str, blocks: Vec<Block>) {
    let mut pending = Vec::new();
    let mut size = 0;
    for block in blocks {
        let json = serde_json::to_string(&block).expect("日记块可序列化为 JSON");
        if size + json.len() + 1 > BATCH_LIMIT && !pending.is_empty() {
            if sender
                .send(DailyEvent::Blocks {
                    date: date.to_owned(),
                    blocks: std::mem::take(&mut pending),
                })
                .await
                .is_err()
            {
                return;
            }
            size = 0;
        }
        if json.len() + 1 <= BATCH_LIMIT {
            size += json.len() + 1;
            pending.push(block);
            continue;
        }

        let mut start = 0;
        let mut part = 0;
        while start < json.len() {
            let mut end = json.len().min(start + FRAGMENT_SIZE);
            while !json.is_char_boundary(end) {
                end -= 1;
            }
            if sender
                .send(DailyEvent::BlockFragment {
                    date: date.to_owned(),
                    part,
                    last: end == json.len(),
                    content: json[start..end].to_owned(),
                })
                .await
                .is_err()
            {
                return;
            }
            start = end;
            part += 1;
        }
    }
    if !pending.is_empty() {
        let _ = sender
            .send(DailyEvent::Blocks {
                date: date.to_owned(),
                blocks: pending,
            })
            .await;
    }
}
