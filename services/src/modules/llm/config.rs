use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use loki_services_macros::loki_config;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;

use crate::modules::config::{
    model::{
        CheckerMetadata, ConfigDataType, ConfigItemMetadata, ConfigItemOptions,
        ConfigModuleMetadata, ListMetadata, NamedType, RecordReference, StructureField,
        StructureMetadata,
    },
    registry::{ConfigItemRegistration, ConfigTypeRegistration},
    service::{
        ConfigService, ConfigServiceError, NotificationConfirmedFields, NotificationRequest,
        NotificationValidationError,
    },
};

pub(super) const MODULE: &str = "llm";
pub(super) const PROVIDERS: &str = "providers";
pub(super) const CLIENTS: &str = "clients";
pub(super) const PROVIDER_TOKEN: &str = "token";
const CLIENT_NOTIFICATION: &str = "/llm/config/clients";
use super::protocol::Protocol;
use super::service::LlmService;
pub(super) const MONITORING_FILTER: &str = "monitoring_filter";
const MONITORING_HISTORY: &str = "monitoring_history";
pub(super) const MONITORING_RETENTION: &str = "monitoring_retention";
const DEFAULT_RETENTION: usize = 500;
const HISTORY_LIMIT: usize = 10;
const PROVIDER_NOTIFICATION: &str = "/llm/config/providers";

#[loki_config]
fn metadata() -> ConfigModuleMetadata {
    ConfigModuleMetadata {
        id: MODULE.into(),
        name: "AI 统一代理".into(),
        description: "配置支持 Codex 或 Claude 协议的上游供应商。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            collection(
                PROVIDERS,
                "供应商",
                "分别填写协议的版本化基础 URI，并为供应商设置一个可选 Token。",
            ),
            collection(
                CLIENTS,
                "LLM 客户端",
                "填写名称和供应商，保存时自动生成客户端令牌。",
            ),
            setting(
                MONITORING_FILTER,
                "请求详情监控条件",
                "填写 protocols、clients 或 upstreams 数组，条件为空时关闭详情采集。",
                ConfigDataType::Structure,
                json!({}),
            ),
            ConfigItemMetadata {
                list: Some(ListMetadata {
                    item_type: ConfigDataType::Structure,
                    min_items: None,
                    max_items: Some(HISTORY_LIMIT),
                }),
                ..setting(
                    MONITORING_HISTORY,
                    "请求监控过滤历史",
                    "保存最近使用的过滤条件，可从实时请求列表恢复。",
                    ConfigDataType::List,
                    json!([]),
                )
            },
            setting(
                MONITORING_RETENTION,
                "请求详情保留条数",
                "保留最近的请求详情缓存条数。设为 0 时清理已完成的缓存。",
                ConfigDataType::Integer,
                json!(DEFAULT_RETENTION),
            ),
        ],
    }
}

fn setting(
    key: &str,
    name: &str,
    description: &str,
    data_type: ConfigDataType,
    default: Value,
) -> ConfigItemMetadata {
    ConfigItemMetadata {
        key: key.into(),
        name: name.into(),
        description: description.into(),
        data_type,
        remote_access: Default::default(),
        required: false,
        default: Some(default),
        dictionary: None,
        list: None,
        checker: None,
        file_path: None,
        executable: None,
    }
}

#[linkme::distributed_slice(crate::modules::config::registry::CONFIG_TYPES)]
static PROTOCOL_TYPE: ConfigTypeRegistration = ConfigTypeRegistration {
    module_id: MODULE,
    name: "protocol",
    definition: || NamedType {
        data_type: ConfigDataType::String,
        values: Protocol::ALL
            .into_iter()
            .map(|protocol| {
                json!(protocol)
                    .as_str()
                    .expect("协议序列化为字符串")
                    .to_owned()
            })
            .collect(),
        reference: None,
    },
};

#[linkme::distributed_slice(crate::modules::config::registry::CONFIG_TYPES)]
static CLIENT_ID_TYPE: ConfigTypeRegistration = ConfigTypeRegistration {
    module_id: MODULE,
    name: "client_id",
    definition: || NamedType {
        data_type: ConfigDataType::String,
        values: Vec::new(),
        reference: Some(RecordReference {
            target: "llm.clients",
            key_field: "id",
            label_field: "name",
        }),
    },
};

#[linkme::distributed_slice(crate::modules::config::registry::CONFIG_TYPES)]
static PROVIDER_ID_TYPE: ConfigTypeRegistration = ConfigTypeRegistration {
    module_id: MODULE,
    name: "provider_id",
    definition: || NamedType {
        data_type: ConfigDataType::String,
        values: Vec::new(),
        reference: Some(RecordReference {
            target: "llm.providers",
            key_field: "id",
            label_field: "id",
        }),
    },
};

#[linkme::distributed_slice(crate::modules::config::registry::CONFIG_ITEMS)]
static FILTER_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE,
    key: MONITORING_FILTER,
    options: || ConfigItemOptions {
        structure: Some(Monitor::structure()),
        validate_value: Some(|value| {
            parse_filter(value.clone())
                .map(|_| ())
                .map_err(|error| error.to_string())
        }),
        ..Default::default()
    },
};

#[linkme::distributed_slice(crate::modules::config::registry::CONFIG_ITEMS)]
static HISTORY_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE,
    key: MONITORING_HISTORY,
    options: || ConfigItemOptions {
        structure: Some(Monitor::structure()),
        validate_value: Some(|value| {
            parse_history(value.clone())
                .map(|_| ())
                .map_err(|error| error.to_string())
        }),
        ..Default::default()
    },
};

#[linkme::distributed_slice(crate::modules::config::registry::CONFIG_ITEMS)]
static RETENTION_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE,
    key: MONITORING_RETENTION,
    options: || ConfigItemOptions {
        validate_value: Some(|value| {
            value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .map(|_| ())
                .ok_or_else(|| "请求详情保留条数须为可表示的非负整数。".into())
        }),
        ..Default::default()
    },
};

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Monitor {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    protocols: Vec<Protocol>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    clients: Vec<Uuid>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    upstreams: Vec<String>,
}

impl Monitor {
    fn structure() -> StructureMetadata {
        StructureMetadata {
            id_field: None,
            label_field: None,
            add_label: None,
            type_name: "Monitor".into(),
            show_all_fields: true,
            fields: [
                ("protocols", "协议", "llm.protocol"),
                ("clients", "客户端", "llm.client_id"),
                ("upstreams", "供应商", "llm.provider_id"),
            ]
            .into_iter()
            .map(|(key, label, reference)| StructureField {
                list: Some(ListMetadata {
                    item_type: ConfigDataType::Ref(reference.into()),
                    min_items: None,
                    max_items: None,
                }),
                ..field(key, label, ConfigDataType::List)
            })
            .collect(),
        }
    }

    fn normalize(&mut self) {
        self.protocols.sort_unstable();
        self.protocols.dedup();
        self.clients.sort_unstable();
        self.clients.dedup();
        for upstream in &mut self.upstreams {
            *upstream = upstream.trim().to_owned();
        }
        self.upstreams.retain(|upstream| !upstream.is_empty());
        self.upstreams.sort_unstable();
        self.upstreams.dedup();
    }

    fn is_empty(&self) -> bool {
        self.protocols.is_empty() && self.clients.is_empty() && self.upstreams.is_empty()
    }

    pub(super) fn matches(&self, request: &super::protocol::RequestStatus) -> bool {
        !self.is_empty()
            && (self.protocols.is_empty() || self.protocols.contains(&request.protocol))
            && (self.clients.is_empty() || self.clients.contains(&request.client_id))
            && (self.upstreams.is_empty() || self.upstreams.contains(&request.upstream))
    }
}

#[derive(Serialize)]
pub(super) struct MonitoringFilters {
    filter: Monitor,
    history: Vec<Monitor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MonitoringPatch {
    pub filter: Monitor,
}

fn parse_filter(value: Value) -> Result<Monitor, ConfigServiceError> {
    let mut filter: Monitor = serde_json::from_value(value)
        .map_err(|_| ConfigServiceError::InvalidValue("请求监控条件格式无效。".into()))?;
    filter.normalize();
    Ok(filter)
}

fn parse_history(value: Value) -> Result<Vec<Monitor>, ConfigServiceError> {
    let filters: Vec<Monitor> = serde_json::from_value(value)
        .map_err(|_| ConfigServiceError::InvalidValue("请求监控过滤历史格式无效。".into()))?;
    Ok(normalize_history(filters))
}

fn normalize_history(filters: impl IntoIterator<Item = Monitor>) -> Vec<Monitor> {
    let mut history = Vec::new();
    for mut filter in filters {
        filter.normalize();
        if !filter.is_empty() && !history.contains(&filter) {
            history.push(filter);
            if history.len() == HISTORY_LIMIT {
                break;
            }
        }
    }
    history
}

pub(super) async fn monitoring_filter(
    config: &ConfigService,
) -> Result<Monitor, ConfigServiceError> {
    parse_filter(config.value(MODULE, MONITORING_FILTER).await?.value)
}

pub(super) async fn monitoring(
    config: &ConfigService,
) -> Result<MonitoringFilters, ConfigServiceError> {
    let mut values = config.module_values(MODULE).await?;
    Ok(MonitoringFilters {
        filter: parse_filter(
            values
                .remove(MONITORING_FILTER)
                .expect("监控条件有默认值")
                .value,
        )?,
        history: parse_history(
            values
                .remove(MONITORING_HISTORY)
                .expect("过滤历史有默认值")
                .value,
        )?,
    })
}

pub(super) async fn set_monitoring_filter(
    config: &ConfigService,
    mut filter: Monitor,
) -> Result<MonitoringFilters, ConfigServiceError> {
    filter.normalize();
    config
        .update_items(MODULE, move |items| {
            let mut history = stored_history(items)?;
            let mut updates = Map::new();
            updates.insert(MONITORING_FILTER.into(), json!(filter));
            if !filter.is_empty() {
                history.retain(|item| item != &filter);
                history.insert(0, filter.clone());
                history.truncate(HISTORY_LIMIT);
                updates.insert(MONITORING_HISTORY.into(), json!(history));
            }
            Ok((updates, MonitoringFilters { filter, history }))
        })
        .await
}

fn stored_history(items: &Map<String, Value>) -> Result<Vec<Monitor>, ConfigServiceError> {
    items
        .get(MONITORING_HISTORY)
        .cloned()
        .map(parse_history)
        .transpose()
        .map(Option::unwrap_or_default)
}

fn collection(key: &str, name: &str, description: &str) -> ConfigItemMetadata {
    ConfigItemMetadata {
        key: key.into(),
        name: name.into(),
        description: description.into(),
        data_type: ConfigDataType::List,
        remote_access: Default::default(),
        required: false,
        default: Some(json!([])),
        dictionary: None,
        list: Some(ListMetadata {
            item_type: ConfigDataType::Structure,
            min_items: None,
            max_items: None,
        }),
        checker: None,
        file_path: None,
        executable: None,
    }
}

#[linkme::distributed_slice(crate::modules::config::registry::CONFIG_ITEMS)]
static CLIENT_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE,
    key: CLIENTS,
    options: || ConfigItemOptions {
        monitor: Some(crate::modules::config::model::ConfigMonitor {
            id: "client",
            endpoint: CLIENT_NOTIFICATION,
        }),
        generate_id: true,
        create_fields: vec!["name", "upstream"],
        structure: Some(StructureMetadata {
            id_field: Some("id".into()),
            label_field: Some("name".into()),
            add_label: Some("新增 LLM 客户端".into()),
            type_name: "LLMClient".into(),
            show_all_fields: true,
            fields: vec![
                StructureField {
                    required: true,
                    ..field("id", "客户端 UUID", ConfigDataType::Key)
                },
                StructureField {
                    required: true,
                    monitor: Some("client".into()),
                    ..field("name", "客户端名称", ConfigDataType::String)
                },
                StructureField {
                    required: true,
                    monitor: Some("client".into()),
                    ..field(
                        "upstream",
                        "供应商",
                        ConfigDataType::Ref("llm.provider_id".into()),
                    )
                },
                StructureField {
                    read_only: true,
                    ..field("token", "客户端 Token", ConfigDataType::String)
                },
            ],
        }),
        ..ConfigItemOptions::default()
    },
};

#[linkme::distributed_slice(crate::modules::config::registry::CONFIG_ITEMS)]
static PROVIDER_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE,
    key: PROVIDERS,
    options: || ConfigItemOptions {
        monitor: Some(crate::modules::config::model::ConfigMonitor {
            id: "provider",
            endpoint: PROVIDER_NOTIFICATION,
        }),
        structure: Some(StructureMetadata {
            id_field: Some("id".into()),
            label_field: Some("id".into()),
            add_label: Some("新增供应商".into()),
            type_name: "LlmProvider".into(),
            show_all_fields: true,
            fields: vec![
                StructureField {
                    required: true,
                    checker: Some(CheckerMetadata {
                        pattern: "^[A-Za-z0-9_-]{1,64}$".into(),
                        description: "请输入 1 至 64 个字母、数字、下划线或连字符。".into(),
                        emacs_pattern: None,
                    }),
                    ..field("id", "供应商 ID", ConfigDataType::Key)
                },
                StructureField {
                    monitor: Some("provider".into()),
                    ..field("codex_uri", "Codex 基础 URI", ConfigDataType::String)
                },
                StructureField {
                    monitor: Some("provider".into()),
                    ..field("claude_uri", "Claude 基础 URI", ConfigDataType::String)
                },
                StructureField {
                    monitor: Some("provider".into()),
                    ..field(
                        PROVIDER_TOKEN,
                        "供应商 Token",
                        ConfigDataType::Password {
                            path: "loki-assistant/llm/{key}.gpg".into(),
                            key: None,
                        },
                    )
                },
            ],
        }),
        ..ConfigItemOptions::default()
    },
};

fn field(key: &str, label: &str, data_type: ConfigDataType) -> StructureField {
    StructureField {
        key: key.into(),
        label: label.into(),
        monitor: None,
        data_type,
        list: None,
        required: false,
        default_template: None,
        checker: None,
        read_only: false,
        options: None,
    }
}

pub(super) fn provider_uri(record: &Value, field: &str) -> Result<Option<Url>, String> {
    let Some(raw) = record[field]
        .as_str()
        .map(str::trim)
        .filter(|uri| !uri.is_empty())
    else {
        return Ok(None);
    };
    let url = Url::parse(raw)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or_else(|| format!("{field} 必须是无凭据、查询参数或片段的 HTTP(S) 基础 URI。"))?;
    Ok(Some(url))
}

pub(crate) fn notification_router(service: Arc<LlmService>) -> Router {
    Router::new()
        .route(
            &format!("{PROVIDER_NOTIFICATION}/{{id}}"),
            post(validate_provider).delete(refresh_after_commit),
        )
        .route(
            &format!("{CLIENT_NOTIFICATION}/{{name}}"),
            post(prepare_client).delete(refresh_after_commit),
        )
        .with_state(service)
}

async fn validate_provider(
    State(service): State<Arc<LlmService>>,
    change: Extension<NotificationRequest>,
    Json(record): Json<Value>,
) -> Response {
    for field in ["codex_uri", "claude_uri"] {
        if let Err(message) = provider_uri(&record, field) {
            return invalid("llm-provider-uri", message);
        }
    }
    refresh_after_commit(State(service), change).await
}

async fn prepare_client(
    State(service): State<Arc<LlmService>>,
    Extension(change): Extension<NotificationRequest>,
    Json(record): Json<Value>,
) -> Response {
    if !record["name"]
        .as_str()
        .is_some_and(|name| !name.trim().is_empty())
    {
        return invalid("llm-client-name", "客户端名称不能为空。".into());
    }
    let Some(upstream) = record["upstream"].as_str() else {
        return invalid("llm-provider-not-found", "请选择供应商。".into());
    };
    let Some(id) = record["id"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
    else {
        return invalid("llm-client-id", "客户端 UUID 无效。".into());
    };
    let generated = match service
        .prepare_client(upstream.to_owned(), change.created.then_some(id))
        .await
    {
        Ok(token) => token,
        Err(message) => return invalid("llm-client-validation", message),
    };
    let mut response = refresh_after_commit(State(service), Extension(change)).await;
    if let Some(token) = generated {
        response
            .extensions_mut()
            .insert(NotificationConfirmedFields(
                [("token".into(), json!(token))].into_iter().collect(),
            ));
    }
    response
}

async fn refresh_after_commit(
    State(service): State<Arc<LlmService>>,
    Extension(change): Extension<NotificationRequest>,
) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    change.settle_with(&mut response, move |confirmed| async move {
        if confirmed && let Err(error) = service.reload_authorization().await {
            log::warn!("刷新 LLM 鉴权配置失败：{error}");
        }
    });
    response
}

fn invalid(code: &str, message: String) -> Response {
    let mut response = StatusCode::UNPROCESSABLE_ENTITY.into_response();
    response
        .extensions_mut()
        .insert(NotificationValidationError {
            code: code.into(),
            message,
            clear_password_fields: Vec::new(),
        });
    response
}

/// 仅在离线转换时为旧客户端记录补齐 UUID。
pub(crate) fn migrate_client_keys(document: &mut Value) -> Result<bool, ConfigServiceError> {
    let invalid = || ConfigServiceError::Storage("无法确认旧 LLM 客户端的 UUID。".into());
    let mut instances = std::collections::BTreeMap::new();
    let states = document["monitor_states"][MODULE]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let Some(records) = document
        .get_mut("modules")
        .and_then(|modules| modules.get_mut(MODULE))
        .and_then(|module| module.get_mut(CLIENTS))
        .and_then(Value::as_array_mut)
    else {
        return Ok(false);
    };
    for record in records {
        if record.get("id").is_some() {
            continue;
        }
        let name = record["name"].as_str().ok_or_else(invalid)?.to_owned();
        let pending = states
            .iter()
            .find(|state| state["item"] == CLIENTS && state["instance"] == name);
        let id = record["token"]
            .as_str()
            .and_then(super::service::token_id)
            .or_else(|| {
                pending
                    .filter(|state| state["record_operation"] == "create")
                    .and_then(|state| state["revision"].as_str())
                    .and_then(|revision| Uuid::parse_str(revision).ok())
            })
            .ok_or_else(invalid)?;
        let initial_name =
            if let Some(state) = pending.filter(|state| state["record_operation"] == "create") {
                json!({"accepted":null,"editing":{"revision":state["revision"],"value":name}})
            } else {
                json!({"accepted":{"revision":Uuid::nil(),"value":name},"editing":null})
            };
        instances.insert(name, id.to_string());
        record["id"] = json!(id);
        record["name"] = initial_name;
    }
    if let Some(states) = document
        .get_mut("monitor_states")
        .and_then(|states| states.get_mut(MODULE))
        .and_then(Value::as_array_mut)
    {
        for state in states.iter_mut().filter(|state| state["item"] == CLIENTS) {
            if let Some(id) = state["instance"]
                .as_str()
                .and_then(|name| instances.get(name))
            {
                state["instance"] = json!(id);
            }
        }
    }
    Ok(!instances.is_empty())
}
