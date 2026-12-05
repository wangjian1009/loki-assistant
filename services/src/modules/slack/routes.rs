use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        Path, Query, State,
        rejection::{BytesRejection, JsonRejection, PathRejection, QueryRejection},
    },
    http::{
        HeaderMap, HeaderValue, StatusCode, Uri,
        header::{CACHE_CONTROL, CONTENT_TYPE, LOCATION, X_CONTENT_TYPE_OPTIONS},
    },
    middleware,
    response::{Html, IntoResponse, Response},
};
use loki_services_macros::loki_api;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::modules::config::service::{NotificationConfirmedFields, NotificationValidationError};

use super::{
    projects::{Projects, RegistrationStatus},
    protocol::{Error, Page},
    team::Team,
};

type Service = State<Arc<Projects>>;
type JsonInput<T> = Result<Json<T>, JsonRejection>;
type Params<T> = Result<Query<T>, QueryRejection>;
type Segment<T> = Result<Path<T>, PathRejection>;

pub(super) fn router(service: Arc<Projects>) -> Router {
    crate::http::mount_routes(Router::new(), "slack-local")
        .method_not_allowed_fallback(|| async { Error::Method })
        .layer(middleware::map_response(
            |mut response: Response| async move {
                response
                    .headers_mut()
                    .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
                response
            },
        ))
        .with_state(service)
}

pub(super) fn config_notification_router(projects: Arc<Projects>) -> Router {
    use axum::routing::post;
    Router::new()
        .route(
            "/slack/config/teams/{team_id}",
            post(team_config_changed).delete(team_config_changed),
        )
        .route(
            &format!("{}/{{value}}", super::RETENTION_NOTIFICATION),
            post(retention_config_changed).delete(retention_after_commit),
        )
        .route(
            &format!("{}/{{id}}", super::NICKNAME_NOTIFICATION),
            post(nickname_config_changed).delete(nickname_after_commit),
        )
        .with_state(projects)
}

async fn retention_config_changed(
    State(projects): Service,
    change: axum::Extension<crate::modules::config::service::NotificationRequest>,
    Json(value): Json<serde_json::Value>,
) -> Response {
    if super::projects::retention(&value).is_none() {
        return config_rejected("缓存保留天数必须为可表示的正整数。".into());
    }
    retention_after_commit(State(projects), change).await
}

async fn retention_after_commit(
    State(projects): Service,
    axum::Extension(change): axum::Extension<crate::modules::config::service::NotificationRequest>,
) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    change.settle_with(&mut response, move |confirmed| async move {
        if confirmed {
            projects.retention_changed();
        }
    });
    response
}

async fn nickname_config_changed(
    State(projects): Service,
    change: axum::Extension<crate::modules::config::service::NotificationRequest>,
    Json(value): Json<serde_json::Value>,
) -> Response {
    if let Err(message) = super::projects::parse_nicknames(serde_json::json!([value])) {
        return config_rejected(message);
    }
    nickname_after_commit(State(projects), change).await
}

async fn nickname_after_commit(
    State(projects): Service,
    axum::Extension(change): axum::Extension<crate::modules::config::service::NotificationRequest>,
) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    change.settle_with(&mut response, move |confirmed| async move {
        if confirmed {
            projects.reload_nicknames().await;
        }
    });
    response
}

fn config_rejected(message: String) -> Response {
    let mut response = StatusCode::UNPROCESSABLE_ENTITY.into_response();
    response
        .extensions_mut()
        .insert(NotificationValidationError {
            code: "slack-invalid-config".into(),
            message,
            clear_password_fields: Vec::new(),
        });
    response
}

async fn team_config_changed(
    State(projects): Service,
    axum::Extension(request): axum::Extension<crate::modules::config::service::NotificationRequest>,
    Path(team_id): Path<String>,
) -> Result<Response, Error> {
    validate_team_id(&team_id)?;
    if request.deleted || request.password_entry_removed {
        let setup_team = if request.password_entry_removed
            && let Ok(service) = projects.service(&team_id).await
            && service.needs_reauthorization().await
        {
            Some(team_id)
        } else {
            None
        };
        sync_after_confirmation(projects, request, None, setup_team);
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    match projects.registration_status(request.id, &team_id).await {
        RegistrationStatus::Confirmed(identity) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            let reload_team = identity.is_some().then_some(team_id);
            if let Some(identity) = identity {
                let fields = [
                    ("team_name".into(), json!(identity.team_name)),
                    ("user_id".into(), json!(identity.user_id)),
                ]
                .into_iter()
                .collect();
                response
                    .extensions_mut()
                    .insert(NotificationConfirmedFields(fields));
            }
            sync_after_confirmation(projects, request, reload_team, None);
            Ok(response)
        }
        RegistrationStatus::Invalid(error) => {
            let error = error.object();
            let mut response = StatusCode::UNPROCESSABLE_ENTITY.into_response();
            response
                .extensions_mut()
                .insert(NotificationValidationError {
                    code: error["code"]
                        .as_str()
                        .unwrap_or("slack-validation-failed")
                        .into(),
                    message: error["message"]
                        .as_str()
                        .unwrap_or("Slack 凭据校验失败。")
                        .into(),
                    clear_password_fields: super::projects::SlackTeam::PASSWORD_FIELDS
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                });
            Ok(response)
        }
        RegistrationStatus::NeedsCredentials => {
            open_team_setup(&projects, &team_id).await;
            Ok(StatusCode::ACCEPTED.into_response())
        }
        RegistrationStatus::Pending => Ok(StatusCode::ACCEPTED.into_response()),
    }
}

fn sync_after_confirmation(
    projects: Arc<Projects>,
    request: crate::modules::config::service::NotificationRequest,
    reload_team: Option<String>,
    setup_team: Option<String>,
) {
    tokio::spawn(async move {
        if !request.confirmed().await {
            return;
        }
        if let Err(error) = projects.sync_projects(reload_team.as_deref()).await {
            log::warn!("同步 Slack 工作区失败：{error}");
        }
        if let Some(team) = setup_team {
            open_team_setup(&projects, &team).await;
        }
    });
}

async fn open_team_setup(projects: &Projects, team: &str) {
    if let Err(error) = projects.open_team(team).await {
        log::warn!("打开 Slack 工作区配置页失败：{error}");
    }
}

fn header_uuid(headers: &HeaderMap, name: &'static str) -> Result<Uuid, Error> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or(Error::Invalid)
}

fn session_header(headers: &HeaderMap) -> Result<Option<Uuid>, Error> {
    const SESSION_HEADER: &str = "x-loki-slack-session";
    headers
        .contains_key(SESSION_HEADER)
        .then(|| header_uuid(headers, SESSION_HEADER))
        .transpose()
}

async fn session(headers: &HeaderMap, service: &Team) -> Result<Uuid, Error> {
    match session_header(headers)? {
        Some(session) => Ok(session),
        None => service.session_id().await.ok_or(Error::Session),
    }
}

fn location(status: StatusCode, path: String, value: Value) -> Response {
    (status, [(LOCATION, path)], Json(value)).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    team_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    team_id: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
    unread: Option<bool>,
    kind: Option<String>,
}

impl PageQuery {
    fn parse(query: Params<Self>) -> Result<(Option<String>, Page), Error> {
        let Self {
            team_id,
            limit,
            cursor,
            unread,
            kind,
        } = query.map_err(|_| Error::Invalid)?.0;
        if let Some(id) = &team_id {
            validate_team_id(id)?;
        }
        Ok((
            team_id,
            Page {
                limit,
                cursor,
                unread,
                kind,
            },
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessagePage {
    limit: Option<usize>,
    cursor: Option<String>,
}

impl From<MessagePage> for Page {
    fn from(query: MessagePage) -> Self {
        Self {
            limit: query.limit,
            cursor: query.cursor,
            ..Self::default()
        }
    }
}

fn validate_team_id(team_id: &str) -> Result<(), Error> {
    if super::projects::valid_team_id(team_id) {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

fn split_id(id: &str) -> Result<(&str, &str), Error> {
    let (team_id, id) = id.split_once('.').ok_or(Error::Invalid)?;
    validate_team_id(team_id)?;
    if !super::protocol::valid_id(id) {
        return Err(Error::Invalid);
    }
    Ok((team_id, id))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "watches",
    method = "GET",
    path = "/slack/watches",
    summary = "列出所有关注的 Slack 主题聊天",
    description = "一次返回本机关注的全部主题聊天。"
)]
async fn watches(State(projects): Service, uri: Uri) -> Result<Json<Value>, Error> {
    if uri.query().is_some_and(|query| !query.is_empty()) {
        return Err(Error::Invalid);
    }
    let mut watches = projects.watches().await?;
    watches.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    let items: Vec<_> = watches
        .into_iter()
        .map(|watch| json!({"conversation_id": watch.id}))
        .collect();
    Ok(Json(json!({"api_version": "1", "items": items})))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "get-watch",
    method = "GET",
    path = "/slack/conversations/{id}/watch",
    summary = "查看 Slack 主题聊天的关注状态",
    description = "从本机配置读取指定会话的关注状态。"
)]
async fn get_watch(State(projects): Service, id: Segment<String>) -> Result<Json<Value>, Error> {
    let Path(id) = id.map_err(|_| Error::Invalid)?;
    split_id(&id)?;
    let watching = projects.watches().await?.iter().any(|watch| watch.id == id);
    Ok(Json(
        json!({"api_version": "1", "conversation_id": id, "watching": watching}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchInput {
    watching: bool,
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "set-watch",
    method = "PUT",
    path = "/slack/conversations/{id}/watch",
    summary = "设置 Slack 主题聊天的关注状态",
    description = "在本机配置中开启或取消指定主题聊天的关注。"
)]
async fn set_watch(
    State(projects): Service,
    id: Segment<String>,
    input: JsonInput<WatchInput>,
) -> Result<Json<Value>, Error> {
    let Path(id) = id.map_err(|_| Error::Invalid)?;
    let Json(WatchInput { watching }) = input.map_err(|_| Error::Invalid)?;
    // 已收到的设置请求独立完成提交与通知队列清理。
    tokio::spawn(async move {
        let (team, conversation) = split_id(&id)?;
        projects
            .set_watch(id.clone(), team, conversation, watching)
            .await?;
        Ok(Json(
            json!({"api_version": "1", "conversation_id": id, "watching": watching}),
        ))
    })
    .await
    .map_err(|_| Error::WatchStorage)?
}

async fn scoped(projects: &Projects, scope: Params<Scope>) -> Result<(String, Arc<Team>), Error> {
    let Scope { team_id } = scope.map_err(|_| Error::Invalid)?.0;
    validate_team_id(&team_id)?;
    let service = projects.service(&team_id).await?;
    Ok((team_id, service))
}

async fn conversation(
    projects: &Projects,
    composite_id: String,
) -> Result<(String, String, Arc<Team>), Error> {
    let (team_id, id) = split_id(&composite_id)?;
    let service = projects.service(team_id).await?;
    Ok((team_id.to_owned(), id.to_owned(), service))
}

fn conversation_result(mut value: Value, team_id: &str) -> Value {
    if let Some(id) = value["conversation_id"].as_str() {
        value["conversation_id"] = json!(format!("{team_id}.{id}"));
    }
    identified(value, team_id)
}

fn identified(mut value: Value, team_id: &str) -> Value {
    value["team_id"] = json!(team_id);
    value
}

pub(super) fn add_message_nicknames(
    message: &mut Value,
    nicknames: &std::collections::BTreeMap<String, String>,
    team: &str,
) {
    if let Some(author) = message
        .get_mut("author")
        .filter(|author| author.is_object())
        && let Some(id) = author["id"].as_str()
    {
        let qualified = format!("{team}.{id}");
        author["nickname"] = json!(nicknames.get(&qualified));
    }
    if let Some(mentions) = message.get_mut("mentions").and_then(Value::as_array_mut) {
        for mention in mentions {
            mention["nickname"] = json!(mention["id"].as_str().and_then(|id| nicknames.get(id)));
        }
    }
}

pub(super) fn messages_result(
    mut value: Value,
    team_id: &str,
    nicknames: &std::collections::BTreeMap<String, String>,
) -> Value {
    let decorate = |message: &mut Value| {
        add_message_nicknames(message, nicknames, team_id);
        if let Some(id) = message["author"]["id"].as_str() {
            message["author"]["id"] = json!(format!("{team_id}.{id}"));
        }
    };

    for key in ["items", "thread_items"] {
        for message in value
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            decorate(message);
        }
    }
    if let Some(root) = value.get_mut("root") {
        decorate(root);
    }
    conversation_result(value, team_id)
}

async fn http_messages_result(
    projects: &Projects,
    value: Value,
    team: &str,
) -> Result<Value, Error> {
    let nicknames = projects.team_nicknames(team).await?;
    let mut result = messages_result(value, team, &nicknames);
    result["nicknames"] = json!(nicknames);
    Ok(result)
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "subscribe-messages",
    method = "PUT",
    path = "/slack/conversations/{id}/subscriptions/{subscription_id}",
    summary = "订阅 Slack 会话消息",
    description = "登记 Emacs 聊天 buffer，向现有 Emacs server 推送快照和消息变更。"
)]
async fn subscribe_messages(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<(String, Uuid)>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let (id, subscription) = path.map_err(|_| Error::Invalid)?.0;
    let session = session_header(&headers)?.ok_or(Error::Invalid)?;
    if !body.map_err(|_| Error::Invalid)?.is_empty() {
        return Err(Error::Invalid);
    }
    let (_, room, service) = conversation(&projects, id.clone()).await?;
    let created = service
        .subscribe_messages(session, room, subscription)
        .await?;
    Ok((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(json!({"api_version":"1", "subscription_id":subscription,
            "conversation_id":id, "session_id":session})),
    ))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "unsubscribe-messages",
    method = "DELETE",
    path = "/slack/conversations/{id}/subscriptions/{subscription_id}",
    summary = "取消 Slack 会话消息订阅",
    description = "按聊天和订阅标识停止 Emacs 消息投递。"
)]
async fn unsubscribe_messages(
    State(projects): Service,
    path: Segment<(String, Uuid)>,
    body: Result<Bytes, BytesRejection>,
) -> Result<StatusCode, Error> {
    let (id, subscription) = path.map_err(|_| Error::Invalid)?.0;
    let (team, room) = split_id(&id)?;
    if !body.map_err(|_| Error::Invalid)?.is_empty() {
        return Err(Error::Invalid);
    }
    match projects.service(team).await {
        Ok(service) => {
            service
                .unsubscribe_messages(room.to_owned(), subscription)
                .await
        }
        Err(Error::Project) => {}
        Err(error) => return Err(error),
    }
    Ok(StatusCode::NO_CONTENT)
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "team-setup",
    method = "GET",
    path = "/slack/team-setup/{team_id}",
    summary = "打开 Slack 工作区配置",
    description = "填写网页会话凭据并提交到配置模块。"
)]
async fn team_setup(team: Segment<String>) -> Result<Response, Error> {
    let Path(team) = team.map_err(|_| Error::Invalid)?;
    validate_team_id(&team)?;
    let nonce = Uuid::new_v4().simple().to_string();
    let page = include_str!("team-setup.html")
        .replace("{{team_id}}", &team)
        .replace("{{nonce}}", &nonce);
    Ok((
        [
            (axum::http::header::REFERRER_POLICY, "no-referrer".to_owned()),
            (
                axum::http::header::CONTENT_SECURITY_POLICY,
                format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'"),
            ),
        ],
        Html(page),
    ).into_response())
}

pub(super) fn credential_reset_path(team: &str) -> String {
    format!("/slack/teams/{team}/credential-resets")
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "create-credential-reset",
    method = "POST",
    path = "/slack/teams/{team_id}/credential-resets",
    summary = "重置 Slack 工作区凭据",
    description = "清除后台已判定缺失或失效的工作区凭据配置。请求体为空。"
)]
async fn reset_team_credentials(
    State(projects): Service,
    team: Segment<String>,
) -> Result<Json<Value>, Error> {
    let Path(team) = team.map_err(|_| Error::Invalid)?;
    validate_team_id(&team)?;
    projects.reset_credentials(&team).await?;
    Ok(Json(json!({"api_version":"1","team_id":team})))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "disconnect",
    method = "DELETE",
    path = "/slack/session",
    summary = "断开本机 Slack 会话",
    description = "断开本机 Slack 会话"
)]
async fn disconnect(
    State(projects): Service,
    headers: HeaderMap,
    scope: Params<Scope>,
) -> Result<StatusCode, Error> {
    let (_, service) = scoped(&projects, scope).await?;
    service.disconnect(session_header(&headers)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "conversations",
    method = "GET",
    path = "/slack/conversations",
    summary = "分页读取 Slack 聊天",
    description = "分页读取 Slack 聊天"
)]
async fn conversations(
    State(projects): Service,
    query: Params<PageQuery>,
) -> Result<Json<Value>, Error> {
    let (team_id, page) = PageQuery::parse(query)?;
    projects
        .conversations(team_id.as_deref(), page)
        .await
        .map(Json)
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "users",
    method = "GET",
    path = "/slack/users",
    summary = "查询 Slack 用户",
    description = "一次读取已授权工作区的用户目录，支持使用重复的 id 参数筛选用户。"
)]
async fn users(State(projects): Service, uri: Uri) -> Result<Json<Value>, Error> {
    let query = uri.query().unwrap_or_default();
    let mut ids = Vec::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key != "id" || ids.len() == 100 {
            return Err(Error::Invalid);
        }
        ids.push(value);
    }
    let mut result = if ids.is_empty() {
        projects.users().await?
    } else {
        let mut seen = BTreeSet::new();
        let users = ids
            .iter()
            .map(|id| id.as_ref())
            .filter(|id| seen.insert(*id))
            .map(|id| split_id(id).map(|(team, user)| (team.to_owned(), user.to_owned())))
            .collect::<Result<Vec<_>, _>>()?;
        projects.lookup_users(users).await
    };
    let nicknames = projects.nicknames().await?;
    if let Some(items) = result["items"].as_array_mut() {
        for item in items {
            add_user_nickname(item, &nicknames);
        }
    }
    Ok(Json(result))
}

fn add_user_nickname(profile: &mut Value, nicknames: &BTreeMap<String, String>) {
    profile["nickname"] = json!(profile["id"].as_str().and_then(|id| nicknames.get(id)));
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "user",
    method = "GET",
    path = "/slack/users/{id}",
    summary = "读取单个 Slack 用户的完整资料",
    description = "按复合用户 ID 查询资料，并合并本机配置中的昵称。"
)]
async fn user(State(projects): Service, id: Segment<String>) -> Result<Json<Value>, Error> {
    let Path(id) = id.map_err(|_| Error::Invalid)?;
    let (team, id) = split_id(&id)?;
    let mut profile = projects.lookup_user(team, id).await?;
    add_user_nickname(&mut profile, &projects.nicknames().await?);
    Ok(Json(json!({"api_version":"1", "user":profile})))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "user-nickname",
    method = "GET",
    path = "/slack/users/{id}/nickname",
    summary = "查询本机 Slack 用户昵称",
    description = "通过复合用户 ID 查询配置中的昵称。未设置时返回 null。"
)]
async fn user_nickname(
    State(projects): Service,
    id: Segment<String>,
) -> Result<Json<Value>, Error> {
    let Path(id) = id.map_err(|_| Error::Invalid)?;
    split_id(&id)?;
    let nicknames = projects.nicknames().await?;
    Ok(Json(
        json!({"api_version":"1", "id":id, "nickname":nicknames.get(&id)}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NicknameInput {
    nickname: Value,
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "set-user-nickname",
    method = "PUT",
    path = "/slack/users/{id}/nickname",
    summary = "设置本机 Slack 用户昵称",
    description = "传入 nickname 字符串或 null，返回包含 nickname 的用户资料。"
)]
async fn set_user_nickname(
    State(projects): Service,
    headers: HeaderMap,
    id: Segment<String>,
    input: Result<Json<NicknameInput>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let Path(id) = id.map_err(|_| Error::Invalid)?;
    let Json(input) = input.map_err(|_| Error::Invalid)?;
    let nickname = match input.nickname {
        Value::Null => None,
        Value::String(value) => Some(value),
        _ => return Err(Error::Invalid),
    };
    let (team, _) = split_id(&id)?;
    let service = projects.service(team).await?;
    let session = session(&headers, &service).await?;
    // 配置落盘后仍须刷新本机显示，即使请求方提前断开。
    tokio::spawn(async move {
        let (team, user) = split_id(&id)?;
        let profile = projects
            .set_nickname(team, user, nickname.as_deref(), session)
            .await?;
        Ok(Json(json!({"api_version":"1","user":profile})))
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PickerQuery {}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "conversation-picker",
    method = "GET",
    path = "/slack/conversations/picker",
    summary = "读取 Slack 会话候选",
    description = "一次读取全部工作区的会话候选内存快照。"
)]
async fn picker(
    State(projects): Service,
    query: Params<PickerQuery>,
) -> Result<Json<Value>, Error> {
    query.map_err(|_| Error::Invalid)?;
    Ok(Json(projects.picker().await))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "open-dm",
    method = "PUT",
    path = "/slack/users/{id}/dm",
    summary = "打开用户私聊",
    description = "打开或复用指定工作区用户的 Slack 私聊并返回会话资料。"
)]
async fn open_dm(
    State(projects): Service,
    headers: HeaderMap,
    id: Segment<String>,
    uri: Uri,
) -> Result<Json<Value>, Error> {
    if uri.query().is_some_and(|query| !query.is_empty()) {
        return Err(Error::Invalid);
    }
    let Path(id) = id.map_err(|_| Error::Invalid)?;
    let (team, user) = split_id(&id)?;
    let service = projects.service(team).await?;
    let session = session(&headers, &service).await?;
    let conversation = service.open_dm(session, user).await?;
    Ok(Json(
        json!({"api_version":"1", "conversation":conversation}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenQuery {
    thread_ts: Option<String>,
    message_ts: Option<String>,
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "open-conversation",
    method = "POST",
    path = "/slack/conversations/{id}/open",
    summary = "打开 Slack 会话",
    description = "在 Emacs 中打开会话，可定位线程或消息。"
)]
async fn open_conversation(
    State(projects): Service,
    headers: HeaderMap,
    id: Segment<String>,
    query: Params<OpenQuery>,
) -> Result<Json<Value>, Response> {
    let Query(query) = query.map_err(|_| Error::Invalid.into_response())?;
    if [query.thread_ts.as_deref(), query.message_ts.as_deref()]
        .into_iter()
        .flatten()
        .any(|ts| super::protocol::timestamp(ts).is_none())
    {
        return Err(Error::Invalid.into_response());
    }
    let Path(id) = id.map_err(|_| Error::Invalid.into_response())?;
    let (team, raw_id, service) = conversation(&projects, id.clone())
        .await
        .map_err(IntoResponse::into_response)?;
    let session = session(&headers, &service)
        .await
        .map_err(IntoResponse::into_response)?;
    let mut target = service
        .open_target(
            session,
            &raw_id,
            query.thread_ts.as_deref(),
            query.message_ts.as_deref(),
        )
        .await
        .map_err(IntoResponse::into_response)?;
    let nicknames = projects
        .team_nicknames(&team)
        .await
        .map_err(IntoResponse::into_response)?;
    for key in ["root", "reply"] {
        if let Some(message) = target.get_mut(key) {
            add_message_nicknames(message, &nicknames, &team);
        }
    }
    let target = projects
        .emacs
        .open_slack_conversation(&target)
        .await
        .map_err(crate::modules::emacs::error_response)?;
    Ok(Json(
        json!({"api_version":"1", "conversation_id":id, "target":target}),
    ))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "timeline",
    method = "GET",
    path = "/slack/conversations/{id}/messages",
    summary = "分页读取 Slack 顶层消息",
    description = "分页读取 Slack 顶层消息"
)]
async fn timeline(
    State(projects): Service,
    headers: HeaderMap,
    id: Segment<String>,
    query: Params<MessagePage>,
) -> Result<Json<Value>, Error> {
    let page = query.map_err(|_| Error::Invalid)?.0.into();
    let (team_id, id, service) = conversation(&projects, id.map_err(|_| Error::Invalid)?.0).await?;
    let session = session(&headers, &service).await?;
    let value = service.messages(session, id.clone(), None, page).await?;
    let roots = super::subscriptions::thread_roots(&value);
    service.refresh_subscribed_threads(session, id, roots).await;
    Ok(Json(
        http_messages_result(&projects, value, &team_id).await?,
    ))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentQuery {
    #[serde(default)]
    local_path: bool,
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "user-avatar",
    method = "GET",
    path = "/slack/users/{id}/avatar",
    summary = "读取 Slack 用户头像路径",
    description = "按需缓存头像并返回本机文件路径。"
)]
async fn user_avatar(
    State(projects): Service,
    headers: HeaderMap,
    id: Segment<String>,
) -> Result<Json<Value>, Error> {
    let Path(id) = id.map_err(|_| Error::Invalid)?;
    let (team, user) = split_id(&id)?;
    let service = projects.service(team).await?;
    let path = service
        .avatar(session(&headers, &service).await?, user)
        .await?;
    Ok(Json(json!({"cache_path":path})))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "attachment-original",
    method = "GET",
    path = "/slack/conversations/{id}/messages/{ts}/attachments/{index}/original",
    summary = "读取 Slack 附件原件路径",
    description = "按需缓存附件原件并返回本机文件路径。"
)]
async fn attachment_original(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<(String, String, usize)>,
) -> Result<Json<Value>, Error> {
    let Path((id, ts, index)) = path.map_err(|_| Error::Invalid)?;
    if super::protocol::timestamp(&ts).is_none() {
        return Err(Error::Invalid);
    }
    let (_, id, service) = conversation(&projects, id).await?;
    let session = session(&headers, &service).await?;
    let (task, _) = projects
        .start_download(service, session, &id, &ts, index)
        .await?;
    Ok(Json(
        json!({"cache_path":projects.original_path(task).await?}),
    ))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "download-attachment-original",
    method = "POST",
    path = "/slack/conversations/{id}/messages/{ts}/attachments/{index}/original",
    summary = "提交 Slack 附件原件下载",
    description = "返回下载任务 ID。"
)]
async fn download_attachment_original(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<(String, String, usize)>,
) -> Result<Response, Error> {
    let Path((id, ts, index)) = path.map_err(|_| Error::Invalid)?;
    if super::protocol::timestamp(&ts).is_none() {
        return Err(Error::Invalid);
    }
    let (_, id, service) = conversation(&projects, id).await?;
    let session = session(&headers, &service).await?;
    let (download_id, cached) = projects
        .start_download(service, session, &id, &ts, index)
        .await?;
    let status = if cached {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, Json(json!({"download_id":download_id}))).into_response())
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "download-status",
    method = "GET",
    path = "/slack/downloads/{download_id}",
    summary = "查询 Slack 附件下载进度",
    description = "返回任务状态、字节进度和已完成原件的本机路径。"
)]
async fn download_status(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<Uuid>,
) -> Result<Json<Value>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid)?;
    Ok(Json(
        projects
            .download_status(id, session_header(&headers)?)
            .await?,
    ))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "cancel-cache-tasks",
    method = "DELETE",
    path = "/slack/teams/{team_id}/cache/tasks",
    summary = "按工作区取消 Slack 缓存任务",
    description = "取消当前工作区排队和运行中的附件下载与缓存清理。"
)]
async fn cancel_cache_tasks(
    State(projects): Service,
    team: Segment<String>,
) -> Result<StatusCode, Error> {
    let Path(team) = team.map_err(|_| Error::Invalid)?;
    validate_team_id(&team)?;
    projects.downloads.cancel_team(&team).await;
    Ok(StatusCode::NO_CONTENT)
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "attachment-preview",
    method = "GET",
    path = "/slack/conversations/{id}/messages/{ts}/attachments/{index}/preview",
    summary = "读取 Slack 图片附件预览",
    description = "从当前工作区会话的消息读取指定图片附件。"
)]
async fn attachment_preview(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<(String, String, usize)>,
    query: Params<AttachmentQuery>,
) -> Result<Response, Error> {
    let Query(query) = query.map_err(|_| Error::Invalid)?;
    let Path((id, ts, index)) = path.map_err(|_| Error::Invalid)?;
    if super::protocol::timestamp(&ts).is_none() {
        return Err(Error::Invalid);
    }
    let (_, id, service) = conversation(&projects, id).await?;
    let (mime, image, path) = service
        .attachment(
            session(&headers, &service).await?,
            &id,
            &ts,
            index,
            query.local_path,
        )
        .await?;
    if query.local_path {
        return Ok(Json(json!({"cache_path":path.ok_or(Error::Unavailable)?})).into_response());
    }
    Ok((
        [
            (CONTENT_TYPE, mime.as_str()),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        image,
    )
        .into_response())
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "thread",
    method = "GET",
    path = "/slack/conversations/{id}/threads/{thread_ts}/messages",
    summary = "分页读取 Slack 线程",
    description = "分页读取 Slack 线程"
)]
async fn thread(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<(String, String)>,
    query: Params<MessagePage>,
) -> Result<Json<Value>, Error> {
    let (id, thread) = path.map_err(|_| Error::Invalid)?.0;
    let (team_id, id, service) = conversation(&projects, id).await?;
    let page = query.map_err(|_| Error::Invalid)?.0.into();
    let value = service
        .messages(session(&headers, &service).await?, id, Some(thread), page)
        .await?;
    Ok(Json(
        http_messages_result(&projects, value, &team_id).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadPosition {
    through_ts: String,
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "mark-preview-read",
    method = "PUT",
    path = "/slack/conversations/{id}/unread/read-position",
    access = "paired",
    summary = "标记 Slack 未读摘要为已读",
    description = "推进指定会话及其线程的本机已读位置至摘要消息时间戳。"
)]
async fn read_unread_preview(
    State(projects): Service,
    headers: HeaderMap,
    id: Segment<String>,
    input: JsonInput<ReadPosition>,
) -> Result<StatusCode, Error> {
    let target = input.map_err(|_| Error::Invalid)?.0.through_ts;
    let (_, id, service) = conversation(&projects, id.map_err(|_| Error::Invalid)?.0).await?;
    let session = session(&headers, &service).await?;
    service
        .request(move |service| {
            Box::pin(async move { service.mark_preview_read(session, id, target).await })
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "read-timeline",
    method = "PUT",
    path = "/slack/conversations/{id}/read-position",
    summary = "更新 Slack 会话已读位置",
    description = "更新 Slack 会话已读位置"
)]
async fn read_timeline(
    State(projects): Service,
    headers: HeaderMap,
    id: Segment<String>,
    input: JsonInput<ReadPosition>,
) -> Result<Json<Value>, Error> {
    let (team_id, id, service) = conversation(&projects, id.map_err(|_| Error::Invalid)?.0).await?;
    service
        .mark_read(
            session(&headers, &service).await?,
            id,
            None,
            input.map_err(|_| Error::Invalid)?.0.through_ts,
        )
        .await
        .map(|value| Json(conversation_result(value, &team_id)))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "read-thread",
    method = "PUT",
    path = "/slack/conversations/{id}/threads/{thread_ts}/read-position",
    summary = "更新 Slack 线程已读位置",
    description = "更新 Slack 线程已读位置"
)]
async fn read_thread(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<(String, String)>,
    input: JsonInput<ReadPosition>,
) -> Result<Json<Value>, Error> {
    let (id, thread) = path.map_err(|_| Error::Invalid)?.0;
    let (team_id, id, service) = conversation(&projects, id).await?;
    service
        .mark_read(
            session(&headers, &service).await?,
            id,
            Some(thread),
            input.map_err(|_| Error::Invalid)?.0.through_ts,
        )
        .await
        .map(|value| Json(conversation_result(value, &team_id)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Text {
    text: String,
}

async fn submit(
    service: Arc<Team>,
    team_id: &str,
    headers: HeaderMap,
    id: String,
    thread: Option<String>,
    text: JsonInput<Text>,
) -> Result<Response, Error> {
    let key = header_uuid(&headers, "idempotency-key")?;
    let (pending, value) = service
        .enqueue(
            session(&headers, &service).await?,
            id,
            thread,
            key,
            text.map_err(|_| Error::Invalid)?.0.text,
        )
        .await?;
    let status = if pending {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok(location(
        status,
        format!("/slack/teams/{team_id}/send-requests/{key}"),
        conversation_result(value, team_id),
    ))
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "send-message",
    method = "POST",
    path = "/slack/conversations/{id}/messages",
    summary = "提交 Slack 顶层消息",
    description = "提交 Slack 顶层消息"
)]
async fn send_message(
    State(projects): Service,
    headers: HeaderMap,
    id: Segment<String>,
    text: JsonInput<Text>,
) -> Result<Response, Error> {
    let (team_id, id, service) = conversation(&projects, id.map_err(|_| Error::Invalid)?.0).await?;
    submit(service, &team_id, headers, id, None, text).await
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "send-reply",
    method = "POST",
    path = "/slack/conversations/{id}/threads/{thread_ts}/messages",
    summary = "提交 Slack 线程回复",
    description = "提交 Slack 线程回复"
)]
async fn send_reply(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<(String, String)>,
    text: JsonInput<Text>,
) -> Result<Response, Error> {
    let (id, thread) = path.map_err(|_| Error::Invalid)?.0;
    let (team_id, id, service) = conversation(&projects, id).await?;
    submit(service, &team_id, headers, id, Some(thread), text).await
}

#[loki_api(
    module = "slack",
    mount = "Arc<Projects>",
    mount_group = "slack-local",
    id = "send-request",
    method = "GET",
    path = "/slack/teams/{team_id}/send-requests/{request_id}",
    summary = "查询 Slack 发送记录",
    description = "查询 Slack 发送记录"
)]
async fn send_record(
    State(projects): Service,
    headers: HeaderMap,
    path: Segment<(String, Uuid)>,
) -> Result<Json<Value>, Error> {
    let (team_id, request_id) = path.map_err(|_| Error::Invalid)?.0;
    validate_team_id(&team_id)?;
    let service = projects.service(&team_id).await?;
    service
        .send_record(session(&headers, &service).await?, request_id)
        .await
        .map(|value| Json(conversation_result(value, &team_id)))
}
