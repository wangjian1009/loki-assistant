use crate::network::{
    HeaderField, InvalidRequestReason, NetworkReason, Outcome, QueryParameter, RequestBody,
    RequestConnection, RequestHandle, ResponsError, ServiceRequest, ServiceResponse, SseEvent,
    SseUpdate, encode_path,
};
use crate::service_proxy::{ServiceProxy, ServiceSnapshot, StatusSubscription};
use http::Method;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{fmt::Write as _, sync::Arc};

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentShellPhase {
    Idle,
    Starting,
    Running,
    WaitingInput,
    Completed,
    Cancelled,
    Failed,
    Disconnected,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct AgentShellSession {
    pub id: String,
    pub agent_id: Option<String>,
    pub title: Option<String>,
    pub current_model_id: Option<String>,
    pub current_model_name: Option<String>,
    pub current_mode: Option<AgentShellSessionMode>,
    pub phase: AgentShellPhase,
    pub stop_reason: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct AgentShellAgent {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
}

#[derive(Deserialize)]
struct AgentShellAgentsResponse {
    agents: Vec<AgentShellAgent>,
}

#[derive(Deserialize, Serialize)]
pub struct AgentShellProject {
    pub id: String,
    pub name: String,
    pub path: Option<String>,
}

#[derive(Deserialize)]
struct AgentShellProjectsResponse {
    projects: Vec<AgentShellProject>,
}

#[derive(Deserialize, Serialize)]
pub struct AgentShellHistorySession {
    pub id: String,
    pub title: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Deserialize)]
struct AgentShellHistoryResponse {
    sessions: Vec<AgentShellHistorySession>,
}

#[derive(Deserialize)]
struct AgentShellCreatedSession {
    session_id: String,
}

#[derive(Deserialize, Serialize)]
pub struct AgentShellCommand {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct AgentShellSessionOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct AgentShellSessionMode {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize, Serialize)]
pub struct AgentShellSessionMetadata {
    pub commands: Vec<AgentShellCommand>,
    pub models: Vec<AgentShellSessionOption>,
    pub current_model_id: Option<String>,
    pub modes: Vec<AgentShellSessionOption>,
    pub current_mode: Option<AgentShellSessionMode>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct AgentShellBlock {
    pub id: String,
    pub kind: String,
    pub title: Option<String>,
    pub text: String,
    pub parent_id: Option<String>,
    pub collapsed: Option<bool>,
    pub permission: Option<AgentShellPermission>,
    pub form: Option<AgentShellForm>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct AgentShellForm {
    pub id: String,
    pub message: Option<String>,
    pub fields: Vec<AgentShellFormField>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct AgentShellFormField {
    pub key: String,
    #[serde(rename = "type")]
    pub field_type: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub required: bool,
    #[serde(default)]
    pub options: Vec<AgentShellFormOption>,
    pub value: Option<serde_json::Value>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct AgentShellFormOption {
    pub value: serde_json::Value,
    pub title: String,
    pub description: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct AgentShellPermission {
    pub id: String,
    pub title: Option<String>,
    pub tool_kind: Option<String>,
    pub options: Vec<AgentShellPermissionOption>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct AgentShellPermissionOption {
    pub option_id: String,
    pub kind: String,
    pub label: String,
}

#[derive(Deserialize, Serialize)]
pub struct AgentShellConversationEvent {
    pub session_id: String,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_end_revision: Option<u64>,
    #[serde(flatten)]
    pub update: AgentShellConversationUpdate,
}

/// 附件正文为原始字节；name/mime 取自响应头 X-Loki-Filename 与 Content-Type。
pub struct AgentShellAttachment {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

#[derive(Deserialize)]
pub struct AgentShellUpload {
    pub id: String,
    pub path: String,
    pub source: String,
    pub name: String,
    pub mime: String,
    pub bytes: usize,
    pub sha256: String,
}

/// 上传请求：正文为附件原始字节，name/mime/sha256 经请求头携带。
#[derive(Clone)]
pub struct AgentShellUploadRequest {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
    pub sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentShellConversationUpdate {
    Snapshot { blocks: Vec<AgentShellBlock> },
    Update { blocks: Vec<AgentShellBlock> },
    Closed,
    Error { message: Option<String> },
}

#[derive(Deserialize)]
struct EmacsStatus {
    agent_shell: Option<Vec<AgentShellSession>>,
}

impl AgentShellSession {
    pub fn from_snapshot(snapshot: &ServiceSnapshot) -> Option<Vec<Self>> {
        snapshot
            .status::<EmacsStatus>("emacs")
            .and_then(|status| status.agent_shell)
    }
}

pub struct AgentShell {
    proxy: Arc<ServiceProxy>,
}

impl AgentShell {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    pub async fn wait_for_connection(&self, generation: u64) -> Result<(), ResponsError> {
        self.proxy.wait_for_connection(generation).await
    }

    async fn request<T: DeserializeOwned + Send + 'static>(
        &self,
        generation: u64,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
    ) -> Result<ServiceResponse<T>, ResponsError> {
        loop {
            self.wait_for_connection(generation).await?;
            match self
                .proxy
                .request_with(generation, request.clone(), RequestConnection::Existing)
                .await
            {
                // 读取可重试。写请求只有确认未发出时才可重新执行。
                Err(error)
                    if error.is_connection_lost()
                        && (request.method == Method::GET
                            || error.outcome() == Outcome::NotSent) => {}
                result => return result,
            }
        }
    }

    /// 原始字节请求：与 `request` 相同的连接等待与可重试语义。
    async fn request_raw(
        &self,
        generation: u64,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
    ) -> Result<ServiceResponse<Vec<u8>>, ResponsError> {
        loop {
            self.wait_for_connection(generation).await?;
            match self
                .proxy
                .request_raw_with(generation, request.clone(), RequestConnection::Existing)
                .await
            {
                Err(error)
                    if error.is_connection_lost()
                        && (request.method == Method::GET
                            || error.outcome() == Outcome::NotSent) => {}
                result => return result,
            }
        }
    }

    pub async fn session_metadata(
        &self,
        endpoint: &str,
        session_id: &str,
    ) -> Result<AgentShellSessionMetadata, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let request = ServiceRequest::get(format!("{}/metadata", Self::session_path(session_id)?));
        self.request::<AgentShellSessionMetadata>(generation, request)
            .await
            .map(|response| response.data)
    }

    pub async fn set_session_model(
        &self,
        endpoint: &str,
        session_id: &str,
        model_id: &str,
    ) -> Result<AgentShellSessionMetadata, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let request = ServiceRequest {
            method: Method::PUT,
            path: format!("{}/model", Self::session_path(session_id)?),
            query: vec![],
            headers: vec![],
            body: Some(serde_json::json!({ "model_id": model_id })),
        };
        self.request::<AgentShellSessionMetadata>(generation, request)
            .await
            .map(|response| response.data)
    }

    pub async fn set_session_mode(
        &self,
        endpoint: &str,
        session_id: &str,
        mode_id: &str,
    ) -> Result<AgentShellSessionMetadata, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let request = ServiceRequest {
            method: Method::PUT,
            path: format!("{}/mode", Self::session_path(session_id)?),
            query: vec![],
            headers: vec![],
            body: Some(serde_json::json!({ "mode_id": mode_id })),
        };
        self.request::<AgentShellSessionMetadata>(generation, request)
            .await
            .map(|response| response.data)
    }

    pub async fn list_agents(&self, endpoint: &str) -> Result<Vec<AgentShellAgent>, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        Ok(self
            .request::<AgentShellAgentsResponse>(
                generation,
                ServiceRequest::get("/agent-shell/agents"),
            )
            .await?
            .data
            .agents)
    }

    pub async fn list_projects(
        &self,
        endpoint: &str,
    ) -> Result<Vec<AgentShellProject>, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let response = self
            .request::<AgentShellProjectsResponse>(
                generation,
                ServiceRequest::get("/agent-shell/projects"),
            )
            .await?;
        Ok(response.data.projects)
    }

    pub async fn create_session(
        &self,
        endpoint: &str,
        project_id: &str,
        agent_id: &str,
        resume_session_id: Option<&str>,
    ) -> Result<String, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let mut body = serde_json::json!({ "project_id": project_id, "agent_id": agent_id });
        if let Some(id) = resume_session_id {
            body["resume_session_id"] = id.into();
        }
        let request = ServiceRequest {
            method: Method::POST,
            path: "/agent-shell/sessions".into(),
            query: vec![],
            headers: vec![],
            body: Some(body),
        };
        let response = self
            .request::<AgentShellCreatedSession>(generation, request)
            .await?;
        Ok(response.data.session_id)
    }

    pub async fn list_history(
        &self,
        endpoint: &str,
        project_id: &str,
        agent_id: &str,
    ) -> Result<Vec<AgentShellHistorySession>, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let mut request = ServiceRequest::get("/agent-shell/history");
        request.query = vec![
            QueryParameter {
                name: "project_id".into(),
                value: project_id.into(),
            },
            QueryParameter {
                name: "agent_id".into(),
                value: agent_id.into(),
            },
        ];
        let response = self
            .request::<AgentShellHistoryResponse>(generation, request)
            .await?;
        Ok(response.data.sessions)
    }

    pub fn watch_status(
        &self,
        changed: impl FnMut(Option<Vec<AgentShellSession>>) -> bool + Send + 'static,
    ) -> StatusSubscription {
        self.proxy
            .subscribe(AgentShellSession::from_snapshot, changed)
    }

    pub fn watch_conversation(
        &self,
        session_id: String,
        full: bool,
        changed: impl FnMut(AgentShellConversationEvent) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        let generation = self.proxy.snapshot().generation;
        self.watch_conversation_for(generation, session_id, full, changed, ended)
    }

    pub fn watch_conversation_for(
        &self,
        generation: u64,
        session_id: String,
        full: bool,
        mut changed: impl FnMut(AgentShellConversationEvent) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        let query = (!full)
            .then(|| QueryParameter {
                name: "recent".into(),
                value: "10".into(),
            })
            .into_iter()
            .collect();
        self.watch_conversation_with(
            generation,
            session_id,
            query,
            move |update| {
                if let SseUpdate::Event(event) = update {
                    changed(event);
                }
            },
            ended,
        )
    }

    pub fn watch_conversation_from(
        &self,
        generation: u64,
        session_id: String,
        after: Option<u64>,
        changed: impl FnMut(SseUpdate<AgentShellConversationEvent>) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        self.watch_conversation_from_range(generation, session_id, None, after, changed, ended)
    }

    /// 按指定的最近记录范围恢复会话。范围校验由 services 执行。
    pub fn watch_conversation_from_range(
        &self,
        generation: u64,
        session_id: String,
        recent: Option<u8>,
        after: Option<u64>,
        changed: impl FnMut(SseUpdate<AgentShellConversationEvent>) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        let mut query = Vec::with_capacity(2);
        if let Some(recent) = recent {
            query.push(QueryParameter {
                name: "recent".into(),
                value: recent.to_string(),
            });
        }
        if let Some(revision) = after {
            query.push(QueryParameter {
                name: "after".into(),
                value: revision.to_string(),
            });
        }
        self.watch_conversation_with(generation, session_id, query, changed, ended)
    }

    /// 按服务端的 `current` 范围恢复当前请求周期，并保留版本游标。
    pub fn watch_conversation_current(
        &self,
        generation: u64,
        session_id: String,
        after: Option<u64>,
        changed: impl FnMut(SseUpdate<AgentShellConversationEvent>) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        let mut query = vec![QueryParameter {
            name: "scope".into(),
            value: "current".into(),
        }];
        if let Some(revision) = after {
            query.push(QueryParameter {
                name: "after".into(),
                value: revision.to_string(),
            });
        }
        self.watch_conversation_with(generation, session_id, query, changed, ended)
    }

    fn watch_conversation_with(
        &self,
        generation: u64,
        session_id: String,
        query: Vec<QueryParameter>,
        mut changed: impl FnMut(SseUpdate<AgentShellConversationEvent>) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        let path = Self::session_path(&session_id)?;
        let mut request = ServiceRequest::get(format!("{path}/events"));
        request.query.extend(query);
        Ok(self
            .proxy
            .request_sse_with::<SseEvent<AgentShellConversationEvent>>(
                generation,
                request,
                RequestConnection::Existing,
                move |update| match update {
                    SseUpdate::Opened(response) => changed(SseUpdate::Opened(response)),
                    SseUpdate::Event(event)
                        if event.event == "agent-shell" && event.data.session_id == session_id =>
                    {
                        changed(SseUpdate::Event(event.data));
                    }
                    _ => {}
                },
                ended,
            ))
    }

    pub async fn send_message(&self, session_id: &str, text: String) -> Result<(), ResponsError> {
        self.send_message_with_uploads(self.proxy.snapshot().generation, session_id, text, vec![])
            .await
    }

    pub async fn send_message_with_uploads(
        &self,
        generation: u64,
        session_id: &str,
        text: String,
        attachments: Vec<String>,
    ) -> Result<(), ResponsError> {
        let body = if attachments.is_empty() {
            serde_json::json!({ "text": text })
        } else {
            serde_json::json!({ "text": text, "attachments": attachments })
        };
        let request = ServiceRequest {
            method: Method::POST,
            path: format!("{}/messages", Self::session_path(session_id)?),
            query: vec![],
            headers: vec![],
            body: Some(body),
        };
        self.request::<serde_json::Value>(generation, request)
            .await
            .map(|_| ())
    }

    pub async fn find_upload(
        &self,
        generation: u64,
        session_id: &str,
        sha256: String,
    ) -> Result<Option<AgentShellUpload>, ResponsError> {
        let request = ServiceRequest::get(format!(
            "{}/uploads/{}",
            Self::session_path(session_id)?,
            Self::path_segment(&sha256)?
        ));
        match self.request::<AgentShellUpload>(generation, request).await {
            Ok(response) => Ok(Some(response.data)),
            Err(ResponsError::Services(error))
                if error.status == 404 && error.code == "agent-shell-upload-not-found" =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// 上传附件：正文是原始字节，元数据经头携带（通道 HeaderField 是 String，UTF-8 直传）。
    pub async fn upload_attachment(
        &self,
        generation: u64,
        session_id: &str,
        upload: AgentShellUploadRequest,
    ) -> Result<AgentShellUpload, ResponsError> {
        let request = ServiceRequest {
            method: Method::POST,
            path: format!("{}/attachments", Self::session_path(session_id)?),
            query: vec![],
            headers: vec![
                HeaderField {
                    name: "content-type".into(),
                    value: upload.mime,
                },
                HeaderField {
                    name: "x-loki-filename".into(),
                    value: upload.name,
                },
                HeaderField {
                    name: "x-loki-sha256".into(),
                    value: upload.sha256,
                },
            ],
            body: Some(RequestBody::Raw(upload.data)),
        };
        self.request::<AgentShellUpload>(generation, request)
            .await
            .map(|response| response.data)
    }

    pub async fn release_upload(
        &self,
        generation: u64,
        session_id: &str,
        upload_id: &str,
    ) -> Result<(), ResponsError> {
        let path = format!(
            "{}/attachments/{}",
            Self::session_path(session_id)?,
            Self::path_segment(upload_id)?
        );
        let request = ServiceRequest::<serde_json::Value> {
            method: Method::DELETE,
            path,
            query: vec![],
            headers: vec![],
            body: None,
        };
        self.request::<serde_json::Value>(generation, request)
            .await
            .map(|_| ())
    }

    pub async fn restart_session(&self, session_id: &str) -> Result<(), ResponsError> {
        self.request_session_action(
            Method::POST,
            format!("{}/restarts", Self::session_path(session_id)?),
        )
        .await
    }

    /// 权限应答是既有请求的完整替换，归 PUT。
    pub async fn respond_permission(
        &self,
        session_id: &str,
        permission_id: &str,
        option_id: &str,
    ) -> Result<(), ResponsError> {
        let request = ServiceRequest {
            method: Method::PUT,
            path: format!(
                "{}/permissions/{}/response",
                Self::session_path(session_id)?,
                Self::path_segment(permission_id)?
            ),
            query: vec![],
            headers: vec![],
            body: Some(serde_json::json!({ "option_id": option_id })),
        };
        self.request::<serde_json::Value>(self.proxy.snapshot().generation, request)
            .await
            .map(|_| ())
    }

    pub async fn respond_form(
        &self,
        session_id: &str,
        form_id: &str,
        action: &str,
        values: serde_json::Value,
    ) -> Result<(), ResponsError> {
        let request = ServiceRequest {
            method: Method::PUT,
            path: format!(
                "{}/forms/{}/response",
                Self::session_path(session_id)?,
                Self::path_segment(form_id)?
            ),
            query: vec![],
            headers: vec![],
            body: Some(serde_json::json!({ "action": action, "values": values })),
        };
        self.request::<serde_json::Value>(self.proxy.snapshot().generation, request)
            .await
            .map(|_| ())
    }

    /// 清空缓冲是删除子资源：DELETE + 204 空响应。
    pub async fn clear_buffer(&self, session_id: &str) -> Result<(), ResponsError> {
        let request = ServiceRequest::<serde_json::Value> {
            method: Method::DELETE,
            path: format!("{}/buffer", Self::session_path(session_id)?),
            query: vec![],
            headers: vec![],
            body: None,
        };
        let response = self
            .request_raw(self.proxy.snapshot().generation, request)
            .await?;
        if response.status != http::StatusCode::NO_CONTENT {
            return Err(NetworkReason::InvalidResponse.into());
        }
        Ok(())
    }

    pub async fn close_session(&self, session_id: &str) -> Result<(), ResponsError> {
        self.request_session_action(Method::DELETE, Self::session_path(session_id)?)
            .await
    }

    async fn request_session_action(
        &self,
        method: Method,
        path: String,
    ) -> Result<(), ResponsError> {
        let request = ServiceRequest::<serde_json::Value> {
            method,
            path,
            query: vec![],
            headers: vec![],
            body: None,
        };
        self.request::<serde_json::Value>(self.proxy.snapshot().generation, request)
            .await
            .map(|_| ())
    }

    /// 读取附件：source 在路径（逐段编码，`/` 保留），正文为原始字节。
    pub async fn read_attachment(
        &self,
        generation: u64,
        session_id: &str,
        source: String,
    ) -> Result<AgentShellAttachment, ResponsError> {
        if source.is_empty() {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        let request = ServiceRequest::get(format!(
            "{}/attachments/{}",
            Self::session_path(session_id)?,
            encode_path(&source)
        ));
        let response = self.request_raw(generation, request).await?;
        let invalid = || ResponsError::from(NetworkReason::InvalidResponse);
        let name = header(&response.headers, "x-loki-filename")
            .ok_or_else(invalid)?
            .to_owned();
        let mime = header(&response.headers, "content-type")
            .ok_or_else(invalid)?
            .to_owned();
        Ok(AgentShellAttachment {
            name,
            mime,
            data: response.data,
        })
    }

    pub fn attachment_target(&self) -> (Option<String>, u64) {
        let snapshot = self.proxy.snapshot();
        (snapshot.endpoint_id, snapshot.generation)
    }

    pub fn has_session(&self, generation: u64, session_id: &str) -> bool {
        let snapshot = self.proxy.snapshot();
        snapshot.generation == generation
            && AgentShellSession::from_snapshot(&snapshot)
                .is_some_and(|sessions| sessions.iter().any(|session| session.id == session_id))
    }

    pub fn watch_attachment_sessions(
        &self,
        changed: impl FnMut(Option<(String, Vec<String>)>) -> bool + Send + 'static,
    ) -> StatusSubscription {
        self.proxy.subscribe(
            |snapshot| {
                let endpoint = snapshot.endpoint_id.clone()?;
                let sessions = AgentShellSession::from_snapshot(snapshot)?;
                Some((
                    endpoint,
                    sessions.into_iter().map(|session| session.id).collect(),
                ))
            },
            changed,
        )
    }

    fn session_path(session_id: &str) -> Result<String, ResponsError> {
        Ok(format!(
            "/agent-shell/sessions/{}",
            Self::path_segment(session_id)?
        ))
    }

    fn path_segment(value: &str) -> Result<String, ResponsError> {
        if value.is_empty() || value.chars().any(char::is_control) {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        let mut segment = String::with_capacity(value.len());
        for byte in value.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                segment.push(char::from(byte));
            } else {
                let _ = write!(segment, "%{byte:02X}");
            }
        }
        Ok(segment)
    }
}

/// 大小写不敏感取响应头值。
fn header<'a>(headers: &'a [HeaderField], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(name))
        .map(|field| field.value.as_str())
}
