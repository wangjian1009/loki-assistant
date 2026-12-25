use std::{path::Path as FsPath, sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    body::Bytes,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{
        HeaderMap, HeaderName, HeaderValue, StatusCode,
        header::{self, CACHE_CONTROL},
    },
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{StreamExt, stream};
use loki_services_macros::loki_api;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::{
    fs::OpenOptions,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

use crate::{
    http::{
        error::{ErrorSource, response as error_response},
        sse::{self, SseEvent},
    },
    modules::network::remote::AuthenticatedPeer,
};

use super::service::{EmacsError, EmacsService};

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const PUSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PUSH_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(30);
const MODEL_CHANGE_TIMEOUT: Duration = Duration::from_secs(8);
const MODEL_CHANGE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_ATTACHMENT_SOURCE_BYTES: usize = 4096;
const MAX_ATTACHMENT_BYTES: usize = 2 * 1024 * 1024;
const ATTACHMENT_REFERENCE_PREFIX: &str = "file:./.loki-attachments/";
/// 附件文件名响应头，UTF-8 字节直传（obs-text）。
const X_LOKI_FILENAME: HeaderName = HeaderName::from_static("x-loki-filename");
const ATTACHMENT_REFERENCE_ESCAPES: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Deserialize, Serialize)]
struct SupportedAgent {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
}

#[derive(Serialize)]
struct SupportedAgentsResponse {
    agents: Vec<SupportedAgent>,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-list-agents",
    method = "GET",
    path = "/agent-shell/agents",
    access = "paired",
    summary = "列出 Agent Shell 支持的 Agent",
    description = "列出 Emacs 能找到启动命令的 Agent，返回标识、显示名称和可用的 HTTPS 图标地址。"
)]
async fn list_agents(
    State(emacs): State<Arc<EmacsService>>,
) -> Result<Json<SupportedAgentsResponse>, Response> {
    let mut agents: Vec<SupportedAgent> =
        agent_shell_catalog(&emacs, "loki-assistant-agent-shell-list-agents").await?;
    for agent in &mut agents {
        if agent.id.trim().is_empty() || agent.name.trim().is_empty() {
            return Err(ReadError::InvalidResponse.into_response());
        }
        agent.icon = agent
            .icon
            .as_deref()
            .and_then(|icon| url::Url::parse(icon).ok())
            .filter(|icon| icon.scheme() == "https" && icon.has_host())
            .map(Into::into);
    }
    Ok(Json(SupportedAgentsResponse { agents }))
}

#[derive(Deserialize, Serialize)]
struct AgentShellProject {
    id: String,
    name: String,
    path: String,
}

#[derive(Serialize)]
struct ProjectsResponse {
    projects: Vec<AgentShellProject>,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-list-projects",
    method = "GET",
    path = "/agent-shell/projects",
    access = "paired",
    summary = "列出可开启 Agent Shell 会话的项目",
    description = "按 Emacs project 的最近使用顺序返回符合条件的项目标识、名称和根目录绝对路径。"
)]
async fn list_projects(
    State(emacs): State<Arc<EmacsService>>,
) -> Result<Json<ProjectsResponse>, Response> {
    let projects: Vec<AgentShellProject> =
        agent_shell_catalog(&emacs, "loki-assistant-agent-shell-list-projects").await?;
    if projects.iter().any(|project| {
        !valid_creation_id(&project.id)
            || project.name.trim().is_empty()
            || !std::path::Path::new(&project.path).is_absolute()
            || project.path.contains('\0')
    }) {
        return Err(ReadError::InvalidResponse.into_response());
    }
    Ok(Json(ProjectsResponse { projects }))
}

async fn agent_shell_catalog<T: serde::de::DeserializeOwned>(
    emacs: &EmacsService,
    function: &'static str,
) -> Result<T, Response> {
    let script = format!(
        "(when (require 'loki-assistant-agent-shell nil t) \
           (when (fboundp '{function}) \
             (let ((reply ({function}))) \
               (when (stringp reply) \
                 (base64-encode-string (encode-coding-string reply 'utf-8) t)))))"
    );
    agent_shell_reply(emacs, &script).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSessionRequest {
    project_id: String,
    agent_id: String,
    resume_session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SessionSelectionOutcome {
    Created { session_id: String },
    Listed { sessions: Vec<HistorySession> },
    ProjectNotFound,
    AgentNotFound,
    HistoryUnsupported,
    HistoryFailed,
    HistorySessionNotFound,
    HistoryTimeout,
    Failed,
    Unavailable,
}

impl SessionSelectionOutcome {
    fn into_error(self) -> Response {
        let (status, code, message) = match self {
            Self::Created { .. } | Self::Listed { .. } => {
                return ReadError::InvalidResponse.into_response();
            }
            Self::Unavailable => return ReadError::Unavailable.into_response(),
            Self::HistoryTimeout => return ReadError::Timeout.into_response(),
            Self::ProjectNotFound => (
                StatusCode::NOT_FOUND,
                "agent-shell-project-not-found",
                "找不到可开启 Agent Shell 会话的项目。",
            ),
            Self::AgentNotFound => (
                StatusCode::NOT_FOUND,
                "agent-shell-agent-not-found",
                "找不到所选 Agent。",
            ),
            Self::HistoryUnsupported => (
                StatusCode::CONFLICT,
                "agent-shell-history-unsupported",
                "所选 Agent 不支持查询或继续历史会话。",
            ),
            Self::HistoryFailed => (
                StatusCode::CONFLICT,
                "agent-shell-history-failed",
                "Emacs 无法读取所选 Agent 的历史会话。",
            ),
            Self::HistorySessionNotFound => (
                StatusCode::NOT_FOUND,
                "agent-shell-history-session-not-found",
                "找不到所选项目与 Agent 的历史会话。",
            ),
            Self::Failed => (
                StatusCode::CONFLICT,
                "agent-shell-create-failed",
                "Emacs 无法开启所选 Agent 的会话。",
            ),
        };
        error_response(status, ErrorSource::Business, code, message)
    }
}

#[derive(Deserialize, Serialize)]
struct HistorySession {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    project_id: String,
    agent_id: String,
}

#[derive(Serialize)]
struct HistoryResponse {
    sessions: Vec<HistorySession>,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-list-history",
    method = "GET",
    path = "/agent-shell/history",
    access = "paired",
    summary = "列出 Agent Shell 历史会话",
    description = "按项目标识和 Agent 配置标识查询可继续的历史会话。"
)]
async fn list_history(
    State(emacs): State<Arc<EmacsService>>,
    query: Result<Query<HistoryQuery>, QueryRejection>,
) -> Result<Response, Response> {
    let Query(query) = query
        .ok()
        .filter(|Query(query)| {
            valid_creation_id(&query.project_id) && valid_creation_id(&query.agent_id)
        })
        .ok_or_else(|| conversation_input_error("请求须包含有效的项目和 Agent 标识。"))?;
    let outcome: SessionSelectionOutcome = agent_shell_reply(
        &emacs,
        &conversation_call(
            "loki-assistant-agent-shell-list-history",
            &[
                ("project_id", &query.project_id),
                ("agent_id", &query.agent_id),
            ],
        ),
    )
    .await?;
    match outcome {
        SessionSelectionOutcome::Listed { sessions }
            if sessions
                .iter()
                .all(|session| valid_creation_id(&session.id)) =>
        {
            Ok((
                [(CACHE_CONTROL, "no-store")],
                Json(HistoryResponse { sessions }),
            )
                .into_response())
        }
        outcome => Err(outcome.into_error()),
    }
}

#[derive(Serialize)]
struct CreateSessionResponse {
    session_id: String,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-create-session",
    method = "POST",
    path = "/agent-shell/sessions",
    access = "paired",
    summary = "创建或继续 Agent Shell 会话",
    description = "按项目和 Agent 配置标识开启会话。提供历史会话标识时继续该会话。返回 Emacs buffer 名称。"
)]
async fn create_session(
    State(emacs): State<Arc<EmacsService>>,
    body: Result<Json<CreateSessionRequest>, JsonRejection>,
) -> Result<Response, Response> {
    let Json(body) = body
        .ok()
        .filter(|Json(body)| {
            valid_creation_id(&body.project_id)
                && valid_creation_id(&body.agent_id)
                && body
                    .resume_session_id
                    .as_deref()
                    .is_none_or(valid_creation_id)
        })
        .ok_or_else(|| conversation_input_error("项目、Agent 或历史会话标识无效。"))?;
    let mut arguments = vec![
        ("name", body.project_id.as_str()),
        ("argument", body.agent_id.as_str()),
    ];
    if let Some(resume_session_id) = &body.resume_session_id {
        arguments.push(("resume_id", resume_session_id));
    }
    let outcome: SessionSelectionOutcome = agent_shell_reply(
        &emacs,
        &conversation_call("loki-assistant-agent-shell-create-session", &arguments),
    )
    .await?;

    match outcome {
        SessionSelectionOutcome::Created { session_id } if !session_id.trim().is_empty() => Ok((
            StatusCode::CREATED,
            [(CACHE_CONTROL, "no-store")],
            Json(CreateSessionResponse { session_id }),
        )
            .into_response()),
        outcome => Err(outcome.into_error()),
    }
}

fn valid_creation_id(id: &str) -> bool {
    !id.trim().is_empty() && !id.chars().any(char::is_control)
}

async fn agent_shell_reply<T: serde::de::DeserializeOwned>(
    emacs: &EmacsService,
    script: &str,
) -> Result<T, Response> {
    read_agent_shell_reply(emacs, script)
        .await
        .map_err(ReadError::into_response)
}

async fn read_agent_shell_reply<T: DeserializeOwned>(
    emacs: &EmacsService,
    script: &str,
) -> Result<T, ReadError> {
    let reply = conversation_gateway(emacs, script)
        .await
        .and_then(|reply| reply.ok_or(ReadError::Unavailable))?;
    serde_json::from_slice(&reply).map_err(|_| ReadError::InvalidResponse)
}

#[derive(Deserialize, Serialize)]
struct SessionCommand {
    name: String,
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_hint: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct SessionMetadataOption {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct SessionModeValue {
    id: String,
    name: String,
}

#[derive(Deserialize, Serialize)]
struct SessionMetadata {
    commands: Vec<SessionCommand>,
    models: Vec<SessionMetadataOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_model_id: Option<String>,
    modes: Vec<SessionMetadataOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_mode: Option<SessionModeValue>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SessionMetadataOutcome {
    Ready(SessionMetadata),
    Missing,
    Initializing,
}

fn metadata_response(metadata: SessionMetadata) -> Response {
    ([(CACHE_CONTROL, "no-store")], Json(metadata)).into_response()
}

fn metadata_initializing_response() -> Response {
    error_response(
        StatusCode::CONFLICT,
        ErrorSource::Business,
        "agent-shell-metadata-initializing",
        "Agent Shell 会话正在初始化，稍后可以重新读取元数据。",
    )
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-session-metadata",
    method = "GET",
    path = "/agent-shell/sessions/{session_id}/metadata",
    access = "paired",
    summary = "读取 Agent Shell 会话元数据",
    description = "一次读取指定会话的斜杠命令、可用模型和模式，以及当前模型和模式标识。"
)]
async fn read_session_metadata(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let session_id = conversation_session_id(session_id)?;
    let outcome: SessionMetadataOutcome = agent_shell_reply(
        &emacs,
        &conversation_call(
            "loki-assistant-agent-shell-session-metadata",
            &[("name", &session_id)],
        ),
    )
    .await?;
    match outcome {
        SessionMetadataOutcome::Ready(metadata) => Ok(metadata_response(metadata)),
        SessionMetadataOutcome::Missing => Err(ReadError::Missing.into_response()),
        SessionMetadataOutcome::Initializing => Err(metadata_initializing_response()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetSessionModelRequest {
    model_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SessionModelOutcome {
    Ready(SessionMetadata),
    Pending,
    Missing,
    Initializing,
    ModelNotFound,
    Busy,
    Failed,
    OutcomeUnknown,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-set-session-model",
    method = "PUT",
    path = "/agent-shell/sessions/{session_id}/model",
    access = "paired",
    summary = "设置 Agent Shell 会话模型",
    description = "按模型标识设置指定会话的模型，等待 Agent 确认后返回完整会话元数据。"
)]
async fn set_session_model(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
    body: Result<Json<SetSessionModelRequest>, JsonRejection>,
) -> Result<Response, Response> {
    let session_id = conversation_session_id(session_id)?;
    let Json(body) = body
        .ok()
        .filter(|Json(body)| valid_creation_id(&body.model_id))
        .ok_or_else(|| conversation_input_error("模型标识无效。"))?;
    let outcome = tokio::time::timeout(
        MODEL_CHANGE_TIMEOUT,
        await_session_model_change(&emacs, &session_id, &body.model_id),
    )
    .await
    .map_err(|_| model_outcome_unknown_response())??;
    match outcome {
        SessionModelOutcome::Ready(metadata)
            if metadata.current_model_id.as_deref() == Some(body.model_id.as_str()) =>
        {
            Ok(metadata_response(metadata))
        }
        SessionModelOutcome::Missing => Err(ReadError::Missing.into_response()),
        SessionModelOutcome::Initializing => Err(metadata_initializing_response()),
        SessionModelOutcome::ModelNotFound => Err(error_response(
            StatusCode::NOT_FOUND,
            ErrorSource::Business,
            "agent-shell-model-not-found",
            "当前 Agent Shell 会话没有此模型。",
        )),
        SessionModelOutcome::Busy => Err(session_busy_response()),
        SessionModelOutcome::Failed => Err(error_response(
            StatusCode::CONFLICT,
            ErrorSource::Business,
            "agent-shell-model-change-failed",
            "Agent 未能切换会话模型。",
        )),
        SessionModelOutcome::Pending
        | SessionModelOutcome::Ready(_)
        | SessionModelOutcome::OutcomeUnknown => Err(model_outcome_unknown_response()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetSessionModeRequest {
    mode_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SessionModeOutcome {
    Ready(SessionMetadata),
    Pending,
    Missing,
    Initializing,
    ModeNotFound,
    Busy,
    Failed,
    OutcomeUnknown,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-set-session-mode",
    method = "PUT",
    path = "/agent-shell/sessions/{session_id}/mode",
    access = "paired",
    summary = "设置 Agent Shell 会话模式",
    description = "按模式标识设置指定会话的模式，等待 Agent 确认后返回完整会话元数据。"
)]
async fn set_session_mode(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
    body: Result<Json<SetSessionModeRequest>, JsonRejection>,
) -> Result<Response, Response> {
    let session_id = conversation_session_id(session_id)?;
    let Json(body) = body
        .ok()
        .filter(|Json(body)| valid_creation_id(&body.mode_id))
        .ok_or_else(|| conversation_input_error("模式标识无效。"))?;
    let outcome = tokio::time::timeout(
        MODEL_CHANGE_TIMEOUT,
        await_session_mode_change(&emacs, &session_id, &body.mode_id),
    )
    .await
    .map_err(|_| mode_outcome_unknown_response())??;
    match outcome {
        SessionModeOutcome::Ready(metadata)
            if metadata
                .current_mode
                .as_ref()
                .is_some_and(|m| m.id == body.mode_id) =>
        {
            Ok(metadata_response(metadata))
        }
        SessionModeOutcome::Missing => Err(ReadError::Missing.into_response()),
        SessionModeOutcome::Initializing => Err(metadata_initializing_response()),
        SessionModeOutcome::ModeNotFound => Err(error_response(
            StatusCode::NOT_FOUND,
            ErrorSource::Business,
            "agent-shell-mode-not-found",
            "当前 Agent Shell 会话没有此模式。",
        )),
        SessionModeOutcome::Busy => Err(session_busy_response()),
        SessionModeOutcome::Failed => Err(error_response(
            StatusCode::CONFLICT,
            ErrorSource::Business,
            "agent-shell-mode-change-failed",
            "Agent 未能切换会话模式。",
        )),
        SessionModeOutcome::Pending
        | SessionModeOutcome::Ready(_)
        | SessionModeOutcome::OutcomeUnknown => Err(mode_outcome_unknown_response()),
    }
}

async fn await_session_mode_change(
    emacs: &EmacsService,
    session_id: &str,
    mode_id: &str,
) -> Result<SessionModeOutcome, Response> {
    let operation_id = Uuid::new_v4().to_string();
    let change = conversation_call(
        "loki-assistant-agent-shell-set-session-mode",
        &[
            ("name", session_id),
            ("mode_id", mode_id),
            ("operation_id", &operation_id),
        ],
    );
    let mut outcome =
        read_agent_shell_reply(emacs, &change)
            .await
            .map_err(|error| match error {
                ReadError::Timeout | ReadError::InvalidResponse => mode_outcome_unknown_response(),
                error => error.into_response(),
            })?;
    if matches!(outcome, SessionModeOutcome::Pending) {
        let result = conversation_call(
            "loki-assistant-agent-shell-session-mode-result",
            &[("name", session_id), ("operation_id", &operation_id)],
        );
        while matches!(outcome, SessionModeOutcome::Pending) {
            tokio::time::sleep(MODEL_CHANGE_POLL_INTERVAL).await;
            outcome = read_agent_shell_reply(emacs, &result)
                .await
                .map_err(|_| mode_outcome_unknown_response())?;
        }
    }
    Ok(outcome)
}

fn mode_outcome_unknown_response() -> Response {
    error_response(
        StatusCode::GATEWAY_TIMEOUT,
        ErrorSource::Emacs,
        "agent-shell-mode-outcome-unknown",
        "未能确认会话模式是否已切换，请重新读取会话元数据。",
    )
}

async fn await_session_model_change(
    emacs: &EmacsService,
    session_id: &str,
    model_id: &str,
) -> Result<SessionModelOutcome, Response> {
    let operation_id = Uuid::new_v4().to_string();
    let change = conversation_call(
        "loki-assistant-agent-shell-set-session-model",
        &[
            ("name", session_id),
            ("model_id", model_id),
            ("operation_id", &operation_id),
        ],
    );
    let mut outcome =
        read_agent_shell_reply(emacs, &change)
            .await
            .map_err(|error| match error {
                ReadError::Timeout | ReadError::InvalidResponse => model_outcome_unknown_response(),
                error => error.into_response(),
            })?;
    if matches!(outcome, SessionModelOutcome::Pending) {
        let result = conversation_call(
            "loki-assistant-agent-shell-session-model-result",
            &[("name", session_id), ("operation_id", &operation_id)],
        );
        while matches!(outcome, SessionModelOutcome::Pending) {
            tokio::time::sleep(MODEL_CHANGE_POLL_INTERVAL).await;
            outcome = read_agent_shell_reply(emacs, &result)
                .await
                .map_err(|_| model_outcome_unknown_response())?;
        }
    }
    Ok(outcome)
}

fn model_outcome_unknown_response() -> Response {
    error_response(
        StatusCode::GATEWAY_TIMEOUT,
        ErrorSource::Emacs,
        "agent-shell-model-outcome-unknown",
        "未能确认会话模型是否已切换，请重新读取会话元数据。",
    )
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct ConversationPermissionOption {
    option_id: String,
    kind: String,
    label: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct ConversationPermission {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_kind: Option<String>,
    options: Vec<ConversationPermissionOption>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct ConversationFormOption {
    value: serde_json::Value,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct ConversationFormField {
    key: String,
    #[serde(rename = "type")]
    field_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<Vec<ConversationFormOption>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<serde_json::Value>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct ConversationForm {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    fields: Vec<ConversationFormField>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct ConversationBlock {
    id: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collapsed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permission: Option<ConversationPermission>,
    #[serde(skip_serializing_if = "Option::is_none")]
    form: Option<ConversationForm>,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ConversationChange {
    Snapshot {
        blocks: Vec<ConversationBlock>,
        #[serde(skip_serializing_if = "Option::is_none")]
        snapshot_end_revision: Option<u64>,
    },
    Update {
        blocks: Vec<ConversationBlock>,
    },
    Closed,
    Error {
        message: &'static str,
    },
}

#[derive(Serialize, JsonSchema)]
struct ConversationEvent {
    session_id: String,
    revision: u64,
    #[serde(flatten)]
    change: ConversationChange,
}

impl SseEvent for ConversationEvent {
    const EVENT: &'static str = "agent-shell";
}

struct ConversationRead {
    revision: u64,
    change: ConversationChange,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationQuery {
    recent: Option<u8>,
    scope: Option<ConversationScope>,
    after: Option<u64>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ConversationScope {
    All,
    Current,
}

#[derive(Clone, Copy)]
enum ConversationRange {
    Recent(u8),
    Scope(ConversationScope),
}

impl ConversationRange {
    fn recent(self) -> Option<u8> {
        match self {
            Self::Recent(count) => Some(count),
            Self::Scope(_) => None,
        }
    }

    fn scope(self) -> Option<ConversationScope> {
        match self {
            Self::Recent(_) => None,
            Self::Scope(scope) => Some(scope),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum EmacsConversationRead {
    Snapshot {
        revision: u64,
        blocks: Vec<ConversationBlock>,
        snapshot_end_revision: Option<u64>,
    },
    Update {
        revision: u64,
        blocks: Vec<ConversationBlock>,
    },
    Closed {
        revision: u64,
    },
    Missing,
}

enum ReadError {
    Unavailable,
    InvalidResponse,
    Timeout,
    Missing,
}

impl ReadError {
    fn details(&self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "emacs-unavailable",
                "无法读取 Emacs 上的 Agent Shell 会话。",
            ),
            Self::InvalidResponse => (
                StatusCode::BAD_GATEWAY,
                "invalid-emacs-response",
                "Emacs 返回的 Agent Shell 会话数据无效。",
            ),
            Self::Timeout => (
                StatusCode::GATEWAY_TIMEOUT,
                "emacs-timeout",
                "读取 Agent Shell 会话超时。",
            ),
            Self::Missing => (
                StatusCode::NOT_FOUND,
                "agent-shell-session-not-found",
                "找不到 Agent Shell 会话。",
            ),
        }
    }

    fn into_response(self) -> Response {
        let (status, code, message) = self.details();
        let source = match self {
            Self::Missing => ErrorSource::Business,
            _ => ErrorSource::Emacs,
        };
        error_response(status, source, code, message)
    }
}

fn conversation_session_id(
    session_id: Result<Path<String>, PathRejection>,
) -> Result<String, Response> {
    let Path(session_id) = session_id.map_err(|_| conversation_path_error())?;
    Ok(session_id)
}

fn conversation_path_error() -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        ErrorSource::Services,
        "invalid-request",
        "Agent Shell 会话的 buffer 名称编码无效。",
    )
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-events",
    method = "GET",
    path = "/agent-shell/sessions/{session_id}/events",
    access = "paired",
    sse_event = ConversationEvent,
    summary = "订阅 Agent Shell 会话内容",
    description = "按状态中心公布的会话标识订阅内容。after 可指定已收到的最后版本，版本失效时返回快照。默认从最近一条开始，recent=N 可指定最近 N 条，scope=current 仅返回当前 request-count 周期。"
)]
async fn conversation_events(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
    query: Result<Query<ConversationQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session_id = conversation_session_id(session_id)?;
    if !sse::accepts_event_stream(&headers) {
        return Err(error_response(
            StatusCode::NOT_ACCEPTABLE,
            ErrorSource::Services,
            "agent-shell-stream-required",
            "请通过事件流订阅 Agent Shell 会话。",
        ));
    }
    let Query(query) = query
        .ok()
        .ok_or_else(|| conversation_input_error("recent、scope 或 after 参数无效。"))?;
    if query.recent == Some(0) || query.recent.is_some_and(|count| count > 100) {
        return Err(conversation_input_error("recent 必须是 1 到 100 的整数。"));
    }
    if query.recent.is_some() && query.scope.is_some() {
        return Err(conversation_input_error("recent 与 scope 不能同时指定。"));
    }
    let range = query
        .recent
        .map(ConversationRange::Recent)
        .or_else(|| query.scope.map(ConversationRange::Scope))
        .unwrap_or_else(|| {
            if query.after.is_some() {
                ConversationRange::Scope(ConversationScope::All)
            } else {
                ConversationRange::Recent(1)
            }
        });

    let (initial, source) = open_conversation(emacs, &session_id, range, query.after)
        .await
        .map_err(ReadError::into_response)?;
    if initial
        .as_ref()
        .is_some_and(|initial| !matches!(initial.change, ConversationChange::Snapshot { .. }))
    {
        return Err(ReadError::InvalidResponse.into_response());
    }
    let revision = initial
        .as_ref()
        .map(|initial| initial.revision)
        .or(query.after)
        .ok_or_else(|| ReadError::InvalidResponse.into_response())?;
    let initial_event = initial.map(|initial| ConversationEvent {
        session_id: session_id.clone(),
        revision: initial.revision,
        change: initial.change,
    });
    let updates = stream::unfold(Some((source, session_id, revision)), |state| async move {
        let (mut source, session_id, revision) = state?;
        let (next_revision, change) = match source.next(&session_id, revision).await {
            Ok(update) => (update.revision, update.change),
            Err(ReadError::Missing) => (revision, ConversationChange::Closed),
            Err(error) => (
                revision,
                ConversationChange::Error {
                    message: error.details().2,
                },
            ),
        };
        let continued = matches!(
            change,
            ConversationChange::Snapshot { .. } | ConversationChange::Update { .. }
        );
        let event = ConversationEvent {
            session_id: session_id.clone(),
            revision: next_revision,
            change,
        };
        Some((
            event,
            continued.then_some((source, session_id, next_revision)),
        ))
    });
    let events = stream::iter(initial_event).chain(updates);
    Ok(([(CACHE_CONTROL, "no-store")], sse::response(events)).into_response())
}

enum ConversationSource {
    Push {
        socket: BufReader<TcpStream>,
        needs_ack: bool,
    },
    Poll {
        emacs: Arc<EmacsService>,
        range: ConversationRange,
    },
}

impl ConversationSource {
    async fn next(
        &mut self,
        session_id: &str,
        revision: u64,
    ) -> Result<ConversationRead, ReadError> {
        match self {
            Self::Push { socket, needs_ack } => {
                // 关闭事件可能已在读取缓冲区中，确认写入失败时仍读取最后一帧。
                if *needs_ack {
                    let _ = socket.get_mut().write_all(b"\n").await;
                }
                let event = read_pushed_event(socket, Some(revision)).await?;
                *needs_ack = true;
                Ok(event)
            }
            Self::Poll { emacs, range } => loop {
                if let Some(update) =
                    read_conversation(emacs, session_id, Some(revision), *range).await?
                {
                    return Ok(update);
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            },
        }
    }
}

async fn open_conversation(
    emacs: Arc<EmacsService>,
    session_id: &str,
    range: ConversationRange,
    after: Option<u64>,
) -> Result<(Option<ConversationRead>, ConversationSource), ReadError> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| ReadError::Unavailable)?;
    let port = listener
        .local_addr()
        .map_err(|_| ReadError::Unavailable)?
        .port();
    let token = Uuid::new_v4().simple().to_string();
    let name = STANDARD.encode(session_id);
    let (recent, scope) = conversation_range_arguments(range);
    let read = conversation_read_expression("nil", &recent, &scope);
    let resume = after.map(|after| {
        format!(
            "((fboundp 'loki-assistant-agent-shell-stream-resume) \
              (if (loki-assistant-agent-shell-stream-resume name {port} \"{token}\" {recent} {scope} {after}) 'resuming 'missing))"
        )
    }).unwrap_or_default();
    let script = format!(
        "(when (require 'loki-assistant-agent-shell nil t) \
           (let ((name (decode-coding-string (base64-decode-string \"{name}\") 'utf-8))) \
             (cond {resume} \
                   ((fboundp 'loki-assistant-agent-shell-stream-subscribe) \
                    (if (loki-assistant-agent-shell-stream-subscribe name {port} \"{token}\" {recent} {scope}) t 'missing)) \
                   (t {read}))))"
    );
    let reply = eval_conversation(&emacs, &script).await?;
    match reply.as_str() {
        "missing" => Err(ReadError::Missing),
        "t" | "resuming" => {
            let mut socket = tokio::time::timeout(PUSH_CONNECT_TIMEOUT, async {
                loop {
                    let (socket, _) = listener
                        .accept()
                        .await
                        .map_err(|_| ReadError::Unavailable)?;
                    let mut socket = BufReader::new(socket);
                    if let Ok(line) = read_push_line(&mut socket, token.len() + 1).await
                        && line == [token.as_bytes(), b"\n"].concat()
                    {
                        return Ok::<_, ReadError>(socket);
                    }
                }
            })
            .await
            .map_err(|_| ReadError::Timeout)??;
            let first = if reply == "resuming" {
                None
            } else {
                Some(
                    tokio::time::timeout(
                        PUSH_SNAPSHOT_TIMEOUT,
                        read_pushed_event(&mut socket, None),
                    )
                    .await
                    .map_err(|_| ReadError::Timeout)??,
                )
            };
            let needs_ack = first.is_some();
            Ok((first, ConversationSource::Push { socket, needs_ack }))
        }
        _ => {
            let first =
                decode_conversation_reply(&reply, None)?.ok_or(ReadError::InvalidResponse)?;
            Ok((Some(first), ConversationSource::Poll { emacs, range }))
        }
    }
}

async fn read_push_line(
    socket: &mut BufReader<TcpStream>,
    limit: usize,
) -> Result<Vec<u8>, ReadError> {
    let mut line = Vec::new();
    socket
        .take(limit as u64)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| ReadError::Unavailable)?;
    match line.last() {
        Some(b'\n') => Ok(line),
        Some(_) => Err(ReadError::InvalidResponse),
        None => Err(ReadError::Unavailable),
    }
}

async fn read_pushed_event(
    socket: &mut BufReader<TcpStream>,
    revision: Option<u64>,
) -> Result<ConversationRead, ReadError> {
    let line = read_push_line(socket, sse::EVENT_LIMIT).await?;
    parse_conversation_reply(&line, revision)?.ok_or(ReadError::InvalidResponse)
}

fn conversation_range_arguments(range: ConversationRange) -> (String, String) {
    let recent = range
        .recent()
        .map_or_else(|| "nil".to_owned(), |count| count.to_string());
    let scope = match range.scope() {
        Some(ConversationScope::Current) => "\"current\"".to_owned(),
        Some(ConversationScope::All) | None => "nil".to_owned(),
    };
    (recent, scope)
}

fn conversation_read_expression(cursor: &str, recent: &str, scope: &str) -> String {
    format!(
        "(when (fboundp 'loki-assistant-agent-shell-stream-read) \
           (let ((reply (loki-assistant-agent-shell-stream-read name {cursor} {recent} {scope}))) \
             (when (stringp reply) \
               (base64-encode-string (encode-coding-string reply 'utf-8) t))))"
    )
}

async fn read_conversation(
    emacs: &EmacsService,
    session_id: &str,
    revision: Option<u64>,
    range: ConversationRange,
) -> Result<Option<ConversationRead>, ReadError> {
    let cursor = revision.map_or_else(|| "nil".to_owned(), |revision| revision.to_string());
    let (recent, scope) = conversation_range_arguments(range);
    let name = STANDARD.encode(session_id);
    let read = conversation_read_expression(&cursor, &recent, &scope);
    let script = format!(
        "(when (require 'loki-assistant-agent-shell nil t) \
           (let ((name (decode-coding-string (base64-decode-string \"{name}\") 'utf-8))) \
             {read}))"
    );
    decode_conversation_reply(&eval_conversation(emacs, &script).await?, revision)
}

fn decode_conversation_reply(
    reply: &str,
    revision: Option<u64>,
) -> Result<Option<ConversationRead>, ReadError> {
    let reply = decode_gateway_reply(reply)?.ok_or(ReadError::Unavailable)?;
    parse_conversation_reply(&reply, revision)
}

fn parse_conversation_reply(
    reply: &[u8],
    revision: Option<u64>,
) -> Result<Option<ConversationRead>, ReadError> {
    let read: Option<EmacsConversationRead> =
        serde_json::from_slice(reply).map_err(|_| ReadError::InvalidResponse)?;
    let Some(read) = read else { return Ok(None) };
    let (revision, change) = match read {
        EmacsConversationRead::Snapshot {
            revision,
            blocks,
            snapshot_end_revision,
        } => {
            if snapshot_end_revision.is_some_and(|end| end < revision) {
                return Err(ReadError::InvalidResponse);
            }
            (
                revision,
                ConversationChange::Snapshot {
                    blocks,
                    snapshot_end_revision,
                },
            )
        }
        EmacsConversationRead::Update {
            revision: next,
            blocks,
        } if revision.is_some_and(|current| next > current) => {
            (next, ConversationChange::Update { blocks })
        }
        EmacsConversationRead::Update { .. } => return Err(ReadError::InvalidResponse),
        EmacsConversationRead::Closed { revision: next } if revision.is_some() => {
            (next, ConversationChange::Closed)
        }
        EmacsConversationRead::Closed { .. } | EmacsConversationRead::Missing => {
            return Err(ReadError::Missing);
        }
    };
    Ok(Some(ConversationRead { revision, change }))
}

async fn conversation_gateway(
    emacs: &EmacsService,
    script: &str,
) -> Result<Option<Vec<u8>>, ReadError> {
    decode_gateway_reply(&eval_conversation(emacs, script).await?)
}

async fn conversation_gateway_json<T: DeserializeOwned>(
    emacs: &EmacsService,
    script: &str,
) -> Result<T, Response> {
    conversation_gateway(emacs, script)
        .await
        .and_then(|reply| reply.ok_or(ReadError::Unavailable))
        .and_then(|reply| serde_json::from_slice(&reply).map_err(|_| ReadError::InvalidResponse))
        .map_err(ReadError::into_response)
}

async fn eval_conversation(emacs: &EmacsService, script: &str) -> Result<String, ReadError> {
    emacs
        .eval_running(script)
        .await
        .map_err(|error| match error {
            EmacsError::Timeout => ReadError::Timeout,
            EmacsError::InvalidResponse(_) => ReadError::InvalidResponse,
            _ => ReadError::Unavailable,
        })?
        .ok_or(ReadError::Unavailable)
}

fn decode_gateway_reply(reply: &str) -> Result<Option<Vec<u8>>, ReadError> {
    if reply == "nil" {
        return Ok(None);
    }
    let reply: String = serde_json::from_str(reply).map_err(|_| ReadError::InvalidResponse)?;
    STANDARD
        .decode(reply)
        .map(Some)
        .map_err(|_| ReadError::InvalidResponse)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageRequest {
    text: String,
    #[serde(default)]
    attachments: Vec<String>,
}

#[derive(Serialize)]
struct AcceptedResponse {
    accepted: bool,
}

fn accepted_response() -> Response {
    (
        StatusCode::ACCEPTED,
        [(CACHE_CONTROL, "no-store")],
        Json(AcceptedResponse { accepted: true }),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum MessageOutcome {
    Accepted,
    Missing,
    Unavailable,
    Invalid,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-submit-message",
    method = "POST",
    path = "/agent-shell/sessions/{session_id}/messages",
    access = "paired",
    summary = "向 Agent Shell 会话发送消息",
    description = "向 Agent Shell 会话提交至多 16 KiB 的 UTF-8 文本和可选上传附件 ID。Emacs 按会话状态直接提交、引导正在运行的轮次或排队。"
)]
async fn submit_message(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
    peer: Option<Extension<AuthenticatedPeer>>,
    body: Result<Json<MessageRequest>, JsonRejection>,
) -> Result<Response, Response> {
    let session_id = conversation_session_id(session_id)?;
    let Json(body) = body
        .ok()
        .filter(|Json(body)| {
            body.text.len() <= MAX_MESSAGE_BYTES
                && !body.text.contains('\0')
                && (!body.text.trim().is_empty() || !body.attachments.is_empty())
                && body.attachments.iter().all(|id| valid_upload_id(id))
        })
        .ok_or_else(|| conversation_input_error("消息文本或附件无效，文本最多 16 KiB UTF-8。"))?;
    let script = if body.attachments.is_empty() {
        conversation_call(
            "loki-assistant-agent-shell-send-message",
            &[("name", &session_id), ("argument", &body.text)],
        )
    } else {
        let scope = upload_scope(peer);
        let attachments = serde_json::to_string(&body.attachments).expect("附件 ID 可序列化");
        if attachments.len() > MAX_MESSAGE_BYTES {
            return Err(conversation_input_error(
                "消息附件 ID 数组最多 16 KiB UTF-8。",
            ));
        }
        conversation_call(
            "loki-assistant-agent-shell-send-message",
            &[
                ("name", &session_id),
                ("argument", &body.text),
                ("scope", &scope),
                ("attachments", &attachments),
            ],
        )
    };
    let outcome = conversation_gateway_json(&emacs, &script).await?;

    match outcome {
        MessageOutcome::Accepted => Ok(accepted_response()),
        MessageOutcome::Missing => Err(ReadError::Missing.into_response()),
        MessageOutcome::Unavailable => Err(ReadError::Unavailable.into_response()),
        MessageOutcome::Invalid => Err(conversation_input_error("消息引用了无效的上传附件。")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PermissionResponseRequest {
    option_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PermissionOutcome {
    Accepted,
    Missing,
    NotFound,
    OptionNotFound,
    Unavailable,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-respond-permission",
    method = "PUT",
    path = "/agent-shell/sessions/{session_id}/permissions/{permission_id}/response",
    access = "paired",
    summary = "回应 Agent Shell 会话的权限请求",
    description = "按会话内容块 permission 中的 id 与 option_id 提交所选选项，HTTP 202 表示 Emacs 已提交回应。拒绝选项由 Emacs 同时中断本轮。"
)]
async fn respond_permission(
    State(emacs): State<Arc<EmacsService>>,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Json<PermissionResponseRequest>, JsonRejection>,
) -> Result<Response, Response> {
    let Path((session_id, permission_id)) = path.map_err(|_| conversation_path_error())?;
    let Json(body) = body
        .ok()
        .filter(|Json(body)| {
            valid_creation_id(&permission_id) && valid_creation_id(&body.option_id)
        })
        .ok_or_else(|| conversation_input_error("权限请求或选项标识无效。"))?;
    let outcome: PermissionOutcome = agent_shell_reply(
        &emacs,
        &conversation_call(
            "loki-assistant-agent-shell-respond-permission",
            &[
                ("name", &session_id),
                ("permission_id", &permission_id),
                ("option_id", &body.option_id),
            ],
        ),
    )
    .await?;
    match outcome {
        PermissionOutcome::Accepted => Ok(accepted_response()),
        PermissionOutcome::Missing => Err(ReadError::Missing.into_response()),
        PermissionOutcome::NotFound => Err(error_response(
            StatusCode::NOT_FOUND,
            ErrorSource::Business,
            "agent-shell-permission-not-found",
            "该权限请求已被回应或不存在。",
        )),
        PermissionOutcome::OptionNotFound => Err(error_response(
            StatusCode::NOT_FOUND,
            ErrorSource::Business,
            "agent-shell-permission-option-not-found",
            "当前权限请求没有此选项。",
        )),
        PermissionOutcome::Unavailable => Err(ReadError::Unavailable.into_response()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FormResponseRequest {
    action: FormResponseAction,
    #[serde(default)]
    values: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FormResponseAction {
    Accept,
    Decline,
    Cancel,
}

impl FormResponseAction {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Decline => "decline",
            Self::Cancel => "cancel",
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum FormOutcome {
    Accepted,
    Missing,
    NotFound,
    Invalid,
    Unavailable,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-respond-form",
    method = "PUT",
    path = "/agent-shell/sessions/{session_id}/forms/{form_id}/response",
    access = "paired",
    summary = "回应 Agent Shell 表单请求",
    description = "向仍待回应的 elicitation form 提交选择或取消动作，HTTP 202 表示 Emacs 已提交回应。"
)]
async fn respond_form(
    State(emacs): State<Arc<EmacsService>>,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Json<FormResponseRequest>, JsonRejection>,
) -> Result<Response, Response> {
    let Path((session_id, form_id)) = path.map_err(|_| conversation_path_error())?;
    let Json(body) = body
        .ok()
        .filter(|Json(body)| {
            valid_creation_id(&session_id)
                && valid_creation_id(&form_id)
                && body
                    .values
                    .as_ref()
                    .is_none_or(serde_json::Value::is_object)
                && (!matches!(body.action, FormResponseAction::Accept)
                    || body
                        .values
                        .as_ref()
                        .is_some_and(serde_json::Value::is_object))
        })
        .ok_or_else(|| conversation_input_error("表单标识、动作或字段值无效。"))?;
    let values = body
        .values
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
    let values = serde_json::to_string(&values).expect("表单值可序列化");
    let action = body.action.as_str();
    let outcome: FormOutcome = agent_shell_reply(
        &emacs,
        &conversation_call(
            "loki-assistant-agent-shell-respond-form",
            &[
                ("name", &session_id),
                ("form_id", &form_id),
                ("action", action),
                ("values", &values),
            ],
        ),
    )
    .await?;
    match outcome {
        FormOutcome::Accepted => Ok(accepted_response()),
        FormOutcome::Missing => Err(ReadError::Missing.into_response()),
        FormOutcome::NotFound => Err(error_response(
            StatusCode::NOT_FOUND,
            ErrorSource::Business,
            "agent-shell-form-not-found",
            "该表单请求已被回应或不存在。",
        )),
        FormOutcome::Invalid => Err(conversation_input_error("表单字段值不符合请求。")),
        FormOutcome::Unavailable => Err(ReadError::Unavailable.into_response()),
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RestartOutcome {
    Accepted,
    Missing,
    Busy,
    NotRestartable,
    Unavailable,
}

async fn session_action<T: DeserializeOwned>(
    emacs: &EmacsService,
    session_id: Result<Path<String>, PathRejection>,
    function: &'static str,
) -> Result<T, Response> {
    let session_id = conversation_session_id(session_id)?;
    let script = conversation_call(function, &[("name", &session_id)]);
    conversation_gateway(emacs, &script)
        .await
        .and_then(|reply| reply.ok_or(ReadError::Unavailable))
        .and_then(|reply| serde_json::from_slice(&reply).map_err(|_| ReadError::InvalidResponse))
        .map_err(ReadError::into_response)
}

fn session_busy_response() -> Response {
    error_response(
        StatusCode::CONFLICT,
        ErrorSource::Business,
        "agent-shell-session-busy",
        "当前会话仍在处理请求，或含有待发送的消息。",
    )
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-restarts",
    method = "POST",
    path = "/agent-shell/sessions/{session_id}/restarts",
    access = "paired",
    summary = "重启 Agent Shell 会话",
    description = "在 Emacs 中重启指定 Agent Shell 会话并恢复已有历史。"
)]
async fn restart_session(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let outcome = session_action(
        &emacs,
        session_id,
        "loki-assistant-agent-shell-restart-session",
    )
    .await?;
    match outcome {
        RestartOutcome::Accepted => Ok(accepted_response()),
        RestartOutcome::Missing => Err(ReadError::Missing.into_response()),
        RestartOutcome::Unavailable => Err(ReadError::Unavailable.into_response()),
        RestartOutcome::Busy => Err(session_busy_response()),
        RestartOutcome::NotRestartable => Err(error_response(
            StatusCode::CONFLICT,
            ErrorSource::Business,
            "agent-shell-session-not-restartable",
            "当前会话无法重启并恢复历史。",
        )),
    }
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-delete-buffer",
    method = "DELETE",
    path = "/agent-shell/sessions/{session_id}/buffer",
    access = "paired",
    summary = "清空 Agent Shell 会话缓冲区",
    description = "清空 Emacs 中指定会话的显示内容，保留当前会话和输入草稿；成功返回 204 空 body。"
)]
async fn delete_buffer(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let outcome = session_action(
        &emacs,
        session_id,
        "loki-assistant-agent-shell-clear-buffer",
    )
    .await?;
    match outcome {
        MessageOutcome::Accepted => {
            Ok((StatusCode::NO_CONTENT, [(CACHE_CONTROL, "no-store")]).into_response())
        }
        MessageOutcome::Missing => Err(ReadError::Missing.into_response()),
        MessageOutcome::Unavailable => Err(ReadError::Unavailable.into_response()),
        MessageOutcome::Invalid => Err(ReadError::InvalidResponse.into_response()),
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CloseOutcome {
    Accepted,
    Missing,
    Busy,
    NotClosable,
    Unavailable,
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-close-session",
    method = "DELETE",
    path = "/agent-shell/sessions/{session_id}",
    access = "paired",
    summary = "关闭 Agent Shell 会话",
    description = "关闭 Emacs 中指定的 Agent Shell 缓冲区并保留 Agent 的已保存会话历史。"
)]
async fn close_session(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let outcome = session_action(
        &emacs,
        session_id,
        "loki-assistant-agent-shell-close-session",
    )
    .await?;
    match outcome {
        CloseOutcome::Accepted => Ok(accepted_response()),
        CloseOutcome::Missing => Err(ReadError::Missing.into_response()),
        CloseOutcome::Unavailable => Err(ReadError::Unavailable.into_response()),
        CloseOutcome::Busy => Err(session_busy_response()),
        CloseOutcome::NotClosable => Err(error_response(
            StatusCode::CONFLICT,
            ErrorSource::Business,
            "agent-shell-session-not-closable",
            "Emacs 拒绝关闭当前会话。",
        )),
    }
}

/// 已提交会话中的附件：正文为原始字节，名称与 MIME 经响应头交付。
struct ConversationAttachment {
    name: String,
    mime: String,
    data: Vec<u8>,
}

#[derive(Deserialize)]
struct EmacsAttachmentFile {
    name: String,
    path: String,
    mime: Option<String>,
}

/// 写入临时文件交给 Emacs 的上传载荷；Lisp 侧协议保持 Base64 JSON 不变。
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct AttachmentUploadPayload {
    name: String,
    mime: String,
    data: String,
    sha256: String,
}

#[derive(Deserialize, Serialize)]
struct UploadedAttachment {
    id: String,
    path: String,
    source: String,
    name: String,
    mime: String,
    bytes: usize,
    sha256: String,
}

#[derive(Serialize)]
struct AttachmentReleaseResponse {
    released: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AttachmentUploadOutcome {
    Found(UploadedAttachment),
    Released,
    Missing,
    NotFound,
    Referenced,
    Unavailable,
    Invalid,
}

impl AttachmentUploadOutcome {
    fn into_error(self) -> Response {
        match self {
            Self::Missing => ReadError::Missing.into_response(),
            Self::NotFound => error_response(
                StatusCode::NOT_FOUND,
                ErrorSource::Business,
                "agent-shell-upload-not-found",
                "会话中找不到该上传附件。",
            ),
            Self::Referenced => error_response(
                StatusCode::CONFLICT,
                ErrorSource::Business,
                "agent-shell-upload-referenced",
                "该上传附件已被会话消息引用。",
            ),
            Self::Unavailable => ReadError::Unavailable.into_response(),
            Self::Invalid => conversation_input_error("上传附件数据无效。"),
            Self::Found(_) | Self::Released => ReadError::InvalidResponse.into_response(),
        }
    }
}

fn upload_scope(peer: Option<Extension<AuthenticatedPeer>>) -> String {
    peer.map_or_else(
        || "local".into(),
        |Extension(peer)| peer.endpoint_id().to_string(),
    )
}

fn valid_upload_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_sha256(sha256: &str) -> bool {
    sha256.len() == 64
        && sha256
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn upload_reference_directory(scope: &str, sha256: &str) -> String {
    format!(
        "{ATTACHMENT_REFERENCE_PREFIX}{:x}/{sha256}/",
        Sha256::digest(scope)
    )
}

fn upload_response(
    outcome: AttachmentUploadOutcome,
    scope: &str,
    sha256: &str,
    expected_bytes: Option<usize>,
) -> Result<Response, Response> {
    let AttachmentUploadOutcome::Found(upload) = outcome else {
        return Err(outcome.into_error());
    };
    let reference = upload_reference_directory(scope, sha256);
    let encoded_name = upload.source.strip_prefix(&reference);
    if upload.sha256 != sha256
        || !valid_upload_id(&upload.id)
        || !FsPath::new(&upload.path).is_absolute()
        || upload.path.chars().any(char::is_control)
        || !valid_attachment_name(&upload.name)
        || !valid_attachment_mime(&upload.mime)
        || upload.source.len() > MAX_ATTACHMENT_SOURCE_BYTES
        || !encoded_name.is_some_and(|name| {
            !name.contains('/')
                && percent_decode_str(name)
                    .decode_utf8()
                    .is_ok_and(|value| value == upload.name)
        })
        || upload.bytes > MAX_ATTACHMENT_BYTES
        || expected_bytes.is_some_and(|bytes| upload.bytes != bytes)
    {
        return Err(ReadError::InvalidResponse.into_response());
    }
    Ok(([(CACHE_CONTROL, "no-store")], Json(upload)).into_response())
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-upload-attachment",
    method = "POST",
    path = "/agent-shell/sessions/{session_id}/attachments",
    access = "paired",
    summary = "上传 Agent Shell 会话附件",
    description = "正文为最多 2 MiB 的附件原始字节，名称、MIME 与 SHA-256 摘要经 X-Loki-Filename、Content-Type 和 X-Loki-Sha256 头携带，在同一设备和会话内按摘要复用。"
)]
async fn upload_attachment(
    State(emacs): State<Arc<EmacsService>>,
    session_id: Result<Path<String>, PathRejection>,
    peer: Option<Extension<AuthenticatedPeer>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Response> {
    let session_id = conversation_session_id(session_id)?;
    let scope = upload_scope(peer);
    let invalid_upload = || {
        conversation_input_error(
            "附件名称、MIME 类型、数据或 SHA-256 摘要无效，原始数据最多 2 MiB。",
        )
    };
    let name = header_text(&headers, "x-loki-filename").ok_or_else(invalid_upload)?;
    let mime = header_text(&headers, header::CONTENT_TYPE)
        .and_then(|value| value.split(';').next().map(|kind| kind.trim().to_owned()))
        .ok_or_else(invalid_upload)?;
    let sha256 = header_text(&headers, "x-loki-sha256").ok_or_else(invalid_upload)?;
    if !valid_attachment_name(&name)
        || !valid_attachment_mime(&mime)
        || !valid_attachment_content(&mime, &body)
        || !valid_sha256(&sha256)
        || format!("{:x}", Sha256::digest(&body)) != sha256
        || upload_reference_directory(&scope, &sha256).len()
            + utf8_percent_encode(&name, ATTACHMENT_REFERENCE_ESCAPES)
                .to_string()
                .len()
            > MAX_ATTACHMENT_SOURCE_BYTES
    {
        return Err(invalid_upload());
    }
    let payload = AttachmentUploadPayload {
        name: name.clone(),
        mime,
        data: STANDARD.encode(&body),
        sha256: sha256.clone(),
    };
    let file =
        tempfile::NamedTempFile::new().map_err(|_| ReadError::Unavailable.into_response())?;
    let json = serde_json::to_vec(&payload).map_err(|_| ReadError::Unavailable.into_response())?;
    tokio::fs::write(file.path(), json)
        .await
        .map_err(|_| ReadError::Unavailable.into_response())?;
    let path = file
        .path()
        .to_str()
        .ok_or_else(|| ReadError::Unavailable.into_response())?;
    let outcome = conversation_gateway_json(
        &emacs,
        &conversation_call(
            "loki-assistant-agent-shell-upload-attachment",
            &[("name", &session_id), ("scope", &scope), ("path", path)],
        ),
    )
    .await?;
    upload_response(outcome, &scope, &sha256, Some(body.len()))
}

/// 读取 UTF-8 直传的请求头文本。
fn header_text<N: header::AsHeaderName>(headers: &HeaderMap, name: N) -> Option<String> {
    let value = headers.get(name)?;
    std::str::from_utf8(value.as_bytes())
        .ok()
        .map(str::to_owned)
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-read-upload",
    method = "GET",
    path = "/agent-shell/sessions/{session_id}/uploads/{sha256}",
    access = "paired",
    summary = "查询可复用的 Agent Shell 会话附件",
    description = "按 SHA-256 查询该设备在会话内已上传的附件；不存在时返回 404 agent-shell-upload-not-found。"
)]
async fn read_upload(
    State(emacs): State<Arc<EmacsService>>,
    params: Result<Path<(String, String)>, PathRejection>,
    peer: Option<Extension<AuthenticatedPeer>>,
) -> Result<Response, Response> {
    let Path((session_id, sha256)) = params.map_err(|_| conversation_path_error())?;
    if !valid_sha256(&sha256) {
        return Err(conversation_input_error("上传附件的 SHA-256 摘要无效。"));
    }
    let scope = upload_scope(peer);
    let outcome = conversation_gateway_json(
        &emacs,
        &conversation_call(
            "loki-assistant-agent-shell-find-upload",
            &[
                ("name", &session_id),
                ("scope", &scope),
                ("sha256", &sha256),
            ],
        ),
    )
    .await?;
    upload_response(outcome, &scope, &sha256, None)
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-release-upload",
    method = "DELETE",
    // 与 GET 通配读取共用 `/attachments/{*source}` 注册（axum 同位置不允许
    // 参数节点与通配节点并存）；客户端 URL 不变，尾段即 upload_id。
    path = "/agent-shell/sessions/{session_id}/attachments/{*source}",
    access = "paired",
    summary = "释放待引用的 Agent Shell 会话附件",
    description = "删除该设备上传且尚未被提交消息引用的附件，路径尾段为上传 ID。"
)]
async fn release_upload(
    State(emacs): State<Arc<EmacsService>>,
    params: Result<Path<(String, String)>, PathRejection>,
    peer: Option<Extension<AuthenticatedPeer>>,
) -> Result<Response, Response> {
    let Path((session_id, id)) = params.map_err(|_| conversation_path_error())?;
    if !valid_upload_id(&id) {
        return Err(conversation_input_error("上传附件 ID 无效。"));
    }
    let scope = upload_scope(peer);
    let outcome = conversation_gateway_json(
        &emacs,
        &conversation_call(
            "loki-assistant-agent-shell-release-upload",
            &[("name", &session_id), ("scope", &scope), ("id", &id)],
        ),
    )
    .await?;
    match outcome {
        AttachmentUploadOutcome::Released => Ok((
            [(CACHE_CONTROL, "no-store")],
            Json(AttachmentReleaseResponse { released: true }),
        )
            .into_response()),
        error => Err(error.into_error()),
    }
}

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "agent-shell-read-attachment",
    method = "GET",
    path = "/agent-shell/sessions/{session_id}/attachments/{*source}",
    access = "paired",
    summary = "下载 Agent Shell 会话附件",
    description = "由 Emacs 核对已提交会话的附件引用，services 返回文件原始字节，文件名与 MIME 类型经 X-Loki-Filename 和 Content-Type 响应头携带。"
)]
async fn read_attachment(
    State(emacs): State<Arc<EmacsService>>,
    params: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, Response> {
    let Path((session_id, source)) = params.map_err(|_| conversation_path_error())?;
    let attachment = conversation_attachment(&emacs, session_id, &source)
        .await?
        .ok_or_else(|| {
            error_response(
                StatusCode::NOT_FOUND,
                ErrorSource::Business,
                "agent-shell-attachment-not-found",
                "会话中找不到可下载的附件。",
            )
        })?;
    // 文件名允许 UTF-8 直传；响应头以 obs-text 字节携带。
    let name = HeaderValue::from_maybe_shared(attachment.name.into_bytes())
        .map_err(|_| ReadError::InvalidResponse.into_response())?;
    let mime = HeaderValue::from_str(&attachment.mime)
        .map_err(|_| ReadError::InvalidResponse.into_response())?;
    Ok((
        StatusCode::OK,
        [
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (header::CONTENT_TYPE, mime),
            (X_LOKI_FILENAME, name),
        ],
        attachment.data,
    )
        .into_response())
}

async fn conversation_attachment(
    emacs: &EmacsService,
    session_id: String,
    source: &str,
) -> Result<Option<ConversationAttachment>, Response> {
    if source.trim().is_empty()
        || source.len() > MAX_ATTACHMENT_SOURCE_BYTES
        || source.chars().any(char::is_control)
    {
        return Err(conversation_input_error("附件来源无效。"));
    }
    let reply = conversation_gateway(
        emacs,
        &conversation_call(
            "loki-assistant-agent-shell-read-attachment",
            &[("name", &session_id), ("argument", source)],
        ),
    )
    .await
    .and_then(|reply| reply.ok_or(ReadError::Unavailable))
    .and_then(|reply| {
        serde_json::from_slice::<Option<EmacsAttachmentFile>>(&reply)
            .map_err(|_| ReadError::InvalidResponse)
    })
    .map_err(ReadError::into_response)?;
    let Some(reply) = reply else {
        return Ok(None);
    };
    read_attachment_file(reply)
        .await
        .map_err(ReadError::into_response)
}

async fn read_attachment_file(
    attachment: EmacsAttachmentFile,
) -> Result<Option<ConversationAttachment>, ReadError> {
    let path = FsPath::new(&attachment.path);
    if !valid_attachment_name(&attachment.name)
        || !path.is_absolute()
        || attachment.path.chars().any(char::is_control)
        || attachment
            .mime
            .as_deref()
            .is_some_and(|mime| !valid_attachment_mime(mime))
    {
        return Err(ReadError::InvalidResponse);
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await
    else {
        return Ok(None);
    };
    let metadata = file
        .metadata()
        .await
        .map_err(|_| ReadError::InvalidResponse)?;
    if !metadata.is_file() || metadata.len() > MAX_ATTACHMENT_BYTES as u64 {
        return Err(ReadError::InvalidResponse);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_ATTACHMENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| ReadError::InvalidResponse)?;
    let mime = attachment.mime.unwrap_or_else(|| {
        attachment_image_mime(&bytes)
            .unwrap_or_else(|| attachment_name_mime(&attachment.name))
            .to_owned()
    });
    if !valid_attachment_content(&mime, &bytes) {
        return Err(ReadError::InvalidResponse);
    }
    Ok(Some(ConversationAttachment {
        name: attachment.name,
        mime,
        data: bytes,
    }))
}

fn valid_attachment_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= MAX_ATTACHMENT_SOURCE_BYTES
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

fn valid_attachment_mime(mime: &str) -> bool {
    mime.split_once('/').is_some_and(|(kind, subtype)| {
        [kind, subtype].into_iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'.' | b'+' | b'-')
                })
        })
    })
}

fn valid_attachment_content(mime: &str, bytes: &[u8]) -> bool {
    bytes.len() <= MAX_ATTACHMENT_BYTES
        && (!mime.starts_with("image/") || attachment_image_mime(bytes) == Some(mime))
}

fn attachment_image_mime(bytes: &[u8]) -> Option<&'static str> {
    let format = image::guess_format(bytes).ok()?;
    matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP
    )
    .then(|| format.to_mime_type())
}

fn attachment_name_mime(name: &str) -> &'static str {
    match FsPath::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("org") => "text/org",
        Some("md" | "markdown") => "text/markdown",
        Some("txt" | "log") => "text/plain",
        Some("csv") => "text/csv",
        Some("tsv") => "text/tab-separated-values",
        Some("json") => "application/json",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn conversation_input_error(message: &'static str) -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        ErrorSource::Services,
        "invalid-request",
        message,
    )
}

fn conversation_call(function: &'static str, arguments: &[(&'static str, &str)]) -> String {
    let mut bindings = String::new();
    let mut call_args = String::new();
    for (name, value) in arguments {
        let value = STANDARD.encode(value);
        bindings.push_str(&format!(
            "({name} (decode-coding-string (base64-decode-string \"{value}\") 'utf-8)) "
        ));
        call_args.push(' ');
        call_args.push_str(name);
    }
    format!(
        "(when (require 'loki-assistant-agent-shell nil t) \
           (when (fboundp '{function}) \
             (let* ({bindings}(reply ({function}{call_args}))) \
               (base64-encode-string (encode-coding-string (or reply \"null\") 'utf-8) t))))"
    )
}
