use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, RawQuery, State,
        rejection::{JsonRejection, PathRejection},
    },
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::Response,
};
use loki_services_macros::loki_api;
use serde::Deserialize;

use super::{
    ElfeedService,
    protocol::{
        Entry, EntryFilter, EntryInclude, EntryList, EntryResponse, Failure, FeedList, ReadResult,
        Request, UpdateResult, UpdatedResult,
    },
    service::{ElfeedError, invalid_reply},
};
use crate::http::error::{ErrorSource, response};

impl ElfeedService {
    pub fn router(&self) -> Router {
        crate::http::mount_routes(Router::new(), "elfeed")
            .method_not_allowed_fallback(method_not_allowed)
            .layer(DefaultBodyLimit::max(16 * 1024 * 1024 + 4096))
            .layer(middleware::map_response(no_store))
            .with_state(self.clone())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryQuery {
    feed_id: Option<String>,
    #[serde(default)]
    tag: Vec<String>,
    unread: Option<bool>,
    q: Option<String>,
    since: Option<i64>,
    until: Option<i64>,
    limit: Option<u16>,
    cursor: Option<String>,
    #[serde(default)]
    include: Vec<EntryInclude>,
}

impl EntryQuery {
    fn filter(self) -> Result<(EntryFilter, u16, Option<String>, Vec<EntryInclude>), Response> {
        let limit = self.limit.unwrap_or(50);
        if !(1..=200).contains(&limit) {
            return Err(invalid_request("limit 必须在 1 至 200 之间。"));
        }
        let q = self.q.map(|value| value.trim().to_owned());
        if q.as_ref()
            .is_some_and(|value| value.is_empty() || value.chars().any(char::is_control))
        {
            return Err(invalid_request(
                "q 去除首尾空白后不能为空，且不能包含控制字符。",
            ));
        }
        validate_filter(&self.feed_id, &self.tag, &q)?;
        Ok((
            EntryFilter {
                feed_id: self.feed_id,
                tag: self.tag,
                unread: self.unread,
                q,
                since: self.since,
                until: self.until,
            },
            limit,
            self.cursor,
            self.include,
        ))
    }
}

fn parse_entry_query(raw: Option<String>) -> Result<EntryQuery, Response> {
    let mut query = EntryQuery {
        feed_id: None,
        tag: Vec::new(),
        unread: None,
        q: None,
        since: None,
        until: None,
        limit: None,
        cursor: None,
        include: Vec::new(),
    };
    let Some(raw) = raw else {
        return Ok(query);
    };
    for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        let value = value.into_owned();
        match key.as_ref() {
            "feed_id" => query.feed_id = Some(value),
            "tag" => query.tag.push(value),
            "unread" => {
                query.unread = Some(
                    value
                        .parse()
                        .map_err(|_| invalid_request("查询参数无效。"))?,
                )
            }
            "q" => query.q = Some(value),
            "since" => {
                query.since = Some(
                    value
                        .parse()
                        .map_err(|_| invalid_request("查询参数无效。"))?,
                )
            }
            "until" => {
                query.until = Some(
                    value
                        .parse()
                        .map_err(|_| invalid_request("查询参数无效。"))?,
                )
            }
            "limit" => {
                query.limit = Some(
                    value
                        .parse()
                        .map_err(|_| invalid_request("查询参数无效。"))?,
                )
            }
            "cursor" => query.cursor = Some(value),
            "include" => {
                let include = match value.as_str() {
                    "summary" => EntryInclude::Summary,
                    "thumbnail" => EntryInclude::Thumbnail,
                    _ => return Err(invalid_request("include 仅支持 summary 或 thumbnail。")),
                };
                if !query.include.contains(&include) {
                    query.include.push(include);
                }
            }
            _ => return Err(invalid_request("查询参数无效。")),
        }
    }
    Ok(query)
}

#[loki_api(
    module = "elfeed",
    mount = "ElfeedService",
    id = "list-feeds",
    method = "GET",
    path = "/elfeed/feeds",
    access = "paired",
    summary = "查询 Elfeed 订阅",
    description = "返回 Emacs elfeed 的订阅列表及条目统计。"
)]
async fn list_feeds(State(service): State<ElfeedService>) -> Result<Json<FeedList>, Response> {
    let result: FeedList = service
        .call(Request::ListFeeds)
        .await
        .map_err(error_response)?;
    if result
        .feeds
        .iter()
        .any(|feed| !valid_text(&feed.id) || feed.unread_count < 0 || feed.entry_count < 0)
    {
        return Err(error_response(invalid_reply()));
    }
    Ok(Json(result))
}

#[loki_api(
    module = "elfeed",
    mount = "ElfeedService",
    id = "list-entries",
    method = "GET",
    path = "/elfeed/entries",
    access = "paired",
    summary = "查询 Elfeed 条目",
    description = "按筛选条件分页返回 Elfeed 条目摘要。"
)]
async fn list_entries(
    State(service): State<ElfeedService>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<EntryList>, Response> {
    let query = parse_entry_query(raw_query)?;
    let (filter, limit, cursor, include) = query.filter()?;
    let result: EntryList = service
        .call(Request::ListEntries {
            filter,
            limit,
            cursor,
            include,
        })
        .await
        .map_err(error_response)?;
    validate_entry_list(&result)?;
    Ok(Json(result))
}

#[loki_api(
    module = "elfeed",
    mount = "ElfeedService",
    id = "get-entry",
    method = "GET",
    path = "/elfeed/entries/{id}",
    access = "paired",
    summary = "读取 Elfeed 条目",
    description = "返回单条 Elfeed 条目摘要和正文。"
)]
async fn get_entry(
    State(service): State<ElfeedService>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<EntryResponse>, Response> {
    let id = path_segment(id)?;
    let result: EntryResponse = service
        .call(Request::GetEntry { id: id.clone() })
        .await
        .map_err(error_response)?;
    if result.entry.summary.id != id || !valid_entry(&result.entry) {
        return Err(error_response(invalid_reply()));
    }
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadRequest {
    read: bool,
}

#[loki_api(
    module = "elfeed",
    mount = "ElfeedService",
    id = "set-entry-read",
    method = "PATCH",
    path = "/elfeed/entries/{id}",
    access = "paired",
    summary = "标记 Elfeed 条目阅读状态",
    description = "设置单条条目的已读或未读状态。"
)]
async fn set_read(
    State(service): State<ElfeedService>,
    id: Result<Path<String>, PathRejection>,
    body: Result<Json<ReadRequest>, JsonRejection>,
) -> Result<Json<ReadResult>, Response> {
    let id = path_segment(id)?;
    let Json(body) =
        body.map_err(|_| invalid_request("请求体必须是 {\"read\":true} 或 {\"read\":false}。"))?;
    let result: ReadResult = service
        .call(Request::SetRead {
            id: id.clone(),
            read: body.read,
        })
        .await
        .map_err(error_response)?;
    if result.id != id {
        return Err(error_response(invalid_reply()));
    }
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchTagsRequest {
    ids: Option<Vec<String>>,
    filter: Option<EntryFilter>,
    #[serde(default)]
    add_tags: Vec<String>,
    #[serde(default)]
    remove_tags: Vec<String>,
}

#[loki_api(
    module = "elfeed",
    mount = "ElfeedService",
    id = "patch-entry-tags",
    method = "PATCH",
    path = "/elfeed/entries",
    access = "paired",
    summary = "批量修改 Elfeed 标签",
    description = "按 ID 或筛选条件添加或移除条目标签。"
)]
async fn patch_tags(
    State(service): State<ElfeedService>,
    body: Result<Json<PatchTagsRequest>, JsonRejection>,
) -> Result<Json<UpdatedResult>, Response> {
    let Json(body) = body.map_err(|_| invalid_request("请求体无效。"))?;
    if body.ids.is_some() == body.filter.is_some() {
        return Err(invalid_request("ids 与 filter 必须恰选其一。"));
    }
    if body
        .ids
        .as_ref()
        .is_some_and(|ids| ids.len() > 500 || ids.iter().any(|id| !valid_text(id)))
    {
        return Err(invalid_request("ids 必须包含 1 至 500 个有效 ID。"));
    }
    let mut filter = body.filter;
    if let Some(filter) = filter.as_mut() {
        filter.q = filter.q.take().map(|value| value.trim().to_owned());
        if filter.q.as_ref().is_some_and(String::is_empty) {
            return Err(invalid_request(
                "q 去除首尾空白后不能为空，且不能包含控制字符。",
            ));
        }
        validate_filter(&filter.feed_id, &filter.tag, &filter.q)?;
    }
    validate_tags(&body.add_tags, &body.remove_tags)?;
    let result: UpdatedResult = service
        .call(Request::PatchTags {
            ids: body.ids,
            filter,
            add_tags: body.add_tags,
            remove_tags: body.remove_tags,
        })
        .await
        .map_err(error_response)?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRequest {
    feed_id: Option<String>,
}

#[loki_api(
    module = "elfeed",
    mount = "ElfeedService",
    id = "trigger-update",
    method = "POST",
    path = "/elfeed/updates",
    access = "paired",
    summary = "触发 Elfeed 更新",
    description = "异步入队更新全部订阅或指定订阅。"
)]
async fn update(
    State(service): State<ElfeedService>,
    body: Result<Json<UpdateRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<UpdateResult>), Response> {
    let Json(body) =
        body.map_err(|_| invalid_request("请求体必须是空对象或包含 feed_id 的对象。"))?;
    if body.feed_id.as_ref().is_some_and(|id| !valid_text(id)) {
        return Err(invalid_request("feed_id 无效。"));
    }
    let result: UpdateResult = service
        .call(Request::Update {
            feed_id: body.feed_id,
        })
        .await
        .map_err(error_response)?;
    Ok((StatusCode::ACCEPTED, Json(result)))
}

fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}
fn valid_segment(path: &str) -> bool {
    valid_text(path)
}
fn path_segment(path: Result<Path<String>, PathRejection>) -> Result<String, Response> {
    match path {
        Ok(Path(value)) if valid_segment(&value) => Ok(value),
        _ => Err(invalid_request("请提供有效的 Elfeed 条目 ID。")),
    }
}
fn validate_filter(
    feed_id: &Option<String>,
    tags: &[String],
    q: &Option<String>,
) -> Result<(), Response> {
    if feed_id.as_ref().is_some_and(|id| !valid_text(id))
        || tags.iter().any(|tag| !valid_tag(tag))
        || q.as_ref()
            .is_some_and(|value| value.chars().any(char::is_control))
    {
        return Err(invalid_request("筛选条件无效。"));
    }
    Ok(())
}
fn valid_tag(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}
fn validate_tags(add: &[String], remove: &[String]) -> Result<(), Response> {
    if add.is_empty() && remove.is_empty()
        || add.iter().chain(remove).any(|tag| !valid_tag(tag))
        || add.iter().any(|tag| remove.contains(tag))
    {
        return Err(invalid_request(
            "标签必须非空、合法且不能同时添加和移除同一标签。",
        ));
    }
    Ok(())
}
fn valid_entry(entry: &Entry) -> bool {
    valid_text(&entry.summary.id) && valid_text(&entry.summary.feed_id)
}
fn validate_entry_list(list: &EntryList) -> Result<(), Response> {
    if list.entries.iter().any(|e| {
        !valid_text(&e.id)
            || !valid_text(&e.feed_id)
            || e.summary.as_ref().is_some_and(|summary| {
                summary.chars().count() > 1024 || summary.chars().any(char::is_control)
            })
            || e.thumbnail
                .as_ref()
                .is_some_and(|thumbnail| !valid_text(thumbnail))
    }) {
        return Err(error_response(invalid_reply()));
    }
    Ok(())
}
fn invalid_request(message: &str) -> Response {
    response(
        StatusCode::BAD_REQUEST,
        ErrorSource::Business,
        "invalid-request",
        message,
    )
}
async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
async fn method_not_allowed() -> Response {
    response(
        StatusCode::METHOD_NOT_ALLOWED,
        ErrorSource::Services,
        "method-not-allowed",
        "此 Elfeed 接口不支持当前 HTTP 方法。",
    )
}

fn error_response(error: ElfeedError) -> Response {
    use ErrorSource::{Business, Emacs, Services};
    use Failure::*;
    let (status, source, code, message) = match error {
        ElfeedError::Gateway(error) => return crate::modules::emacs::error_response(error),
        ElfeedError::Transport => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Services,
            "elfeed-transport-failed",
            "无法将 Elfeed 请求交给 Emacs。",
        ),
        ElfeedError::Business(failure) => match failure {
            InvalidRequest => (
                StatusCode::BAD_REQUEST,
                Business,
                "invalid-request",
                "Elfeed 请求参数无效。",
            ),
            ElfeedEntryNotFound => (
                StatusCode::NOT_FOUND,
                Business,
                "elfeed-entry-not-found",
                "未找到该 Elfeed 条目。",
            ),
            ElfeedFeedNotFound => (
                StatusCode::NOT_FOUND,
                Business,
                "elfeed-feed-not-found",
                "未找到该 Elfeed 订阅。",
            ),
            ElfeedUpdateInProgress => (
                StatusCode::CONFLICT,
                Business,
                "elfeed-update-in-progress",
                "已有 Elfeed 更新任务在执行，请稍后再试。",
            ),
            ElfeedContentTooLarge => (
                StatusCode::BAD_GATEWAY,
                Emacs,
                "elfeed-content-too-large",
                "Elfeed 条目正文超过传输上限。",
            ),
            ElfeedUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                Emacs,
                "elfeed-unavailable",
                "请在目标 Emacs 中加载 loki-assistant-elfeed 模块和 elfeed。",
            ),
        },
    };
    response(status, source, code, message)
}
