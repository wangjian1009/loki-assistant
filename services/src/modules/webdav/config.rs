use std::{path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use loki_services_macros::loki_config;
use serde_json::{Value, json};

use crate::modules::config::{
    model::{
        CheckerMetadata, ConfigDataType, ConfigItemMetadata, ConfigItemOptions,
        ConfigModuleMetadata, ConfigMonitor, ConfigRemoteAccess, ListMetadata, StructureField,
        StructureMetadata,
    },
    registry::{CONFIG_ITEMS, ConfigItemRegistration},
    service::{ConfigService, NotificationRequest, NotificationValidationError},
};
use crate::modules::{password::service::SYSTEM_PASSWORD_PREFIX, status::StatusService};

use super::{MODULE_ID, deployment, publish_node};

type ConfigContext = (Arc<ConfigService>, Arc<StatusService>);

pub(super) const DEPLOYMENT_FILE: &str = "deployment_file";
pub(super) const DIRECTORIES: &str = "directories";
pub(super) const PASSWORD: &str = "password";
pub(super) const WEB_DAV_SERVER: &str = "WebDAVServer";
const EXPORT_NOTIFICATION: &str = "/webdav/config/deployment";
const DIRECTORY_NOTIFICATION: &str = "/webdav/config/directory";
const SERVER_NOTIFICATION: &str = "/webdav/config/server";
const DEFAULT_DEPLOYMENT_FILE: &str = "~/.assistant/loki-webdav-deploy.json";

#[linkme::distributed_slice(CONFIG_ITEMS)]
static SERVER_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE_ID,
    key: WEB_DAV_SERVER,
    options: || ConfigItemOptions {
        monitor: Some(ConfigMonitor {
            id: "server",
            endpoint: SERVER_NOTIFICATION,
        }),
        structure: Some(StructureMetadata {
            id_field: None,
            label_field: None,
            add_label: None,
            type_name: WEB_DAV_SERVER.into(),
            show_all_fields: true,
            fields: vec![StructureField {
                monitor: Some("server".into()),
                required: false,
                default_template: Some(DEFAULT_DEPLOYMENT_FILE.into()),
                ..field(DEPLOYMENT_FILE, "部署文件", ConfigDataType::String, None)
            }],
        }),
        validate_value: Some(|value| {
            if value
                .as_object()
                .is_some_and(|fields| fields.keys().all(|key| key == DEPLOYMENT_FILE))
            {
                Ok(())
            } else {
                Err("WebDAVServer 仅接受 deployment_file 字段。".into())
            }
        }),
        ..ConfigItemOptions::default()
    },
};

#[linkme::distributed_slice(CONFIG_ITEMS)]
static DEPLOYMENT_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE_ID,
    key: DEPLOYMENT_FILE,
    options: || ConfigItemOptions {
        monitor: Some(ConfigMonitor {
            id: "deployment",
            endpoint: EXPORT_NOTIFICATION,
        }),
        ..ConfigItemOptions::default()
    },
};

#[linkme::distributed_slice(CONFIG_ITEMS)]
static DIRECTORY_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE_ID,
    key: DIRECTORIES,
    options: || ConfigItemOptions {
        monitor: Some(ConfigMonitor {
            id: "directory",
            endpoint: DIRECTORY_NOTIFICATION,
        }),
        structure: Some(StructureMetadata {
            id_field: Some("name".into()),
            label_field: Some("name".into()),
            add_label: Some("新增同步目录".into()),
            type_name: "WebDavDirectory".into(),
            show_all_fields: true,
            fields: vec![
                field(
                    "name",
                    "远端目录名",
                    ConfigDataType::Key,
                    Some((
                        r"^[A-Za-z0-9_-]{1,64}$",
                        "请输入 1 至 64 个字母、数字、下划线或连字符。",
                    )),
                ),
                field(
                    "local_path",
                    "本机目录",
                    ConfigDataType::String,
                    Some((
                        r"^(?:/|~/)[^\x00\r\n]*$",
                        "请输入绝对路径或 ~/ 开头的目录。",
                    )),
                ),
                field(
                    PASSWORD,
                    "目录访问密码",
                    ConfigDataType::Password {
                        path: format!("{SYSTEM_PASSWORD_PREFIX}webdav/directories/{{key}}.gpg"),
                        key: None,
                    },
                    Some((
                        r"^[^\x00\r\n]{1,256}$",
                        "请输入 1 至 256 个字符的单行密码。",
                    )),
                ),
            ],
        }),
        create_fields: vec!["name", "local_path"],
        generate_password: Some(generate_password),
        ..ConfigItemOptions::default()
    },
};

fn generate_password() -> Result<String, String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| "无法生成 WebDAV 目录访问密码。".to_owned())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn field(
    key: &str,
    label: &str,
    data_type: ConfigDataType,
    checker: Option<(&str, &str)>,
) -> StructureField {
    StructureField {
        key: key.into(),
        label: label.into(),
        monitor: Some("directory".into()),
        data_type,
        list: None,
        required: true,
        default_template: None,
        checker: checker.map(|(pattern, description)| CheckerMetadata {
            pattern: pattern.into(),
            description: description.into(),
            emacs_pattern: None,
        }),
        read_only: false,
        options: None,
    }
}

#[loki_config]
fn webdav_configuration() -> ConfigModuleMetadata {
    ConfigModuleMetadata {
        id: MODULE_ID.into(),
        name: "WebDAV 同步".into(),
        description: "生成 WebDAV 节点部署文件并管理需要同步的目录。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            item(
                WEB_DAV_SERVER,
                "WebDAVServer",
                "保存后生成 WebDAV 节点接入 iroh 所需的本地部署文件。",
                ConfigDataType::Structure,
                None,
            ),
            item(
                DEPLOYMENT_FILE,
                "部署文件",
                "在 ~/.assistant 内选择文件路径，保存后生成仅本机用户可读的部署文件。",
                ConfigDataType::String,
                Some(json!("")),
            ),
            item(
                DIRECTORIES,
                "同步目录",
                "把本机目录映射到 WebDAV 节点并为每个目录设置独立访问密码。",
                ConfigDataType::List,
                Some(json!([])),
            ),
        ],
    }
}

fn item(
    key: &str,
    name: &str,
    description: &str,
    data_type: ConfigDataType,
    default: Option<Value>,
) -> ConfigItemMetadata {
    let list = (data_type == ConfigDataType::List).then_some(ListMetadata {
        item_type: ConfigDataType::Structure,
        min_items: None,
        max_items: None,
    });
    ConfigItemMetadata {
        key: key.into(),
        name: name.into(),
        description: description.into(),
        data_type,
        remote_access: ConfigRemoteAccess::Local,
        required: false,
        default,
        dictionary: None,
        list,
        checker: None,
        file_path: None,
        executable: None,
    }
}

pub(super) fn notification_router(context: ConfigContext) -> Router {
    Router::new()
        .route(
            &format!("{SERVER_NOTIFICATION}/{{value}}"),
            post(export_server).delete(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            &format!("{EXPORT_NOTIFICATION}/{{value}}"),
            post(export_deployment).delete(export_deployment),
        )
        .route(
            &format!("{DIRECTORY_NOTIFICATION}/{{name}}"),
            post(validate_directory).delete(|| async { StatusCode::NO_CONTENT }),
        )
        .with_state(context)
}

async fn validate_directory(
    State((config, _)): State<ConfigContext>,
    Path(name): Path<String>,
    Json(value): Json<Value>,
) -> Response {
    let outcome = async {
        let local = value["local_path"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("需要提供本机目录"))?;
        let local = canonical_sync_path(local).await?;
        let directories = config.value(MODULE_ID, DIRECTORIES).await?;
        for record in directories.value.as_array().into_iter().flatten() {
            if record["name"].as_str() == Some(name.as_str()) {
                continue;
            }
            if let Some(path) = record["local_path"].as_str()
                && let Ok(other) = canonical_sync_path(path).await
            {
                anyhow::ensure!(
                    !local.starts_with(&other) && !other.starts_with(&local),
                    "本机同步目录不能与另一个同步目录重叠"
                );
            }
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match outcome {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => rejected("webdav-directory", error),
    }
}

async fn export_deployment(
    State((config, status)): State<ConfigContext>,
    Extension(change): Extension<NotificationRequest>,
    Path(path): Path<String>,
) -> Response {
    if change.deleted || path.trim().is_empty() || path == "\0" {
        return StatusCode::NO_CONTENT.into_response();
    }
    export_identity(config, status, change, &path).await
}

async fn export_server(
    State((config, status)): State<ConfigContext>,
    Extension(change): Extension<NotificationRequest>,
    Json(value): Json<Value>,
) -> Response {
    let path = value[DEPLOYMENT_FILE]
        .as_str()
        .filter(|path| !path.trim().is_empty())
        .unwrap_or(DEFAULT_DEPLOYMENT_FILE);
    export_identity(config, status, change, path).await
}

async fn export_identity(
    config: Arc<ConfigService>,
    status: Arc<StatusService>,
    change: NotificationRequest,
    path: &str,
) -> Response {
    match deployment::export(&config, path).await {
        Ok(node) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            change.settle_with(&mut response, move |confirmed| async move {
                if confirmed {
                    publish_node(&status, &node).await;
                }
            });
            response
        }
        Err(error) => rejected("webdav-deployment-file", error),
    }
}

fn rejected(code: &str, error: anyhow::Error) -> Response {
    let mut response = StatusCode::UNPROCESSABLE_ENTITY.into_response();
    response
        .extensions_mut()
        .insert(NotificationValidationError {
            code: code.into(),
            message: error.to_string(),
            clear_password_fields: Vec::new(),
        });
    response
}

pub(super) fn absolute_path(value: &str) -> anyhow::Result<PathBuf> {
    if let Some(relative) = value.strip_prefix("~/") {
        let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("无法定位用户目录"))?;
        return Ok(home.join(relative));
    }
    let path = PathBuf::from(value);
    anyhow::ensure!(path.is_absolute(), "请输入绝对路径或 ~/ 开头的路径");
    Ok(path)
}

pub(super) async fn canonical_sync_path(value: &str) -> anyhow::Result<PathBuf> {
    use anyhow::Context;

    let path = absolute_path(value)?;
    let path = tokio::fs::canonicalize(path)
        .await
        .context("无法打开本机同步目录")?;
    anyhow::ensure!(
        tokio::fs::metadata(&path).await?.is_dir(),
        "本机同步路径必须是目录"
    );
    let private = deployment::private_root().await?;
    anyhow::ensure!(
        !path.starts_with(&private) && !private.starts_with(&path),
        "本机同步目录不能覆盖 services 私有配置目录"
    );
    Ok(path)
}
