use std::{io, net::IpAddr, path::PathBuf, sync::Arc};

use anyhow::Context;
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::EndpointId;
use loki_services_macros::loki_config;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::Notify;

use crate::modules::config::{
    model::{
        CheckerMetadata, ConfigDataType, ConfigItemMetadata, ConfigItemOptions,
        ConfigModuleMetadata, ConfigMonitor, ConfigRemoteAccess, ListMetadata, StructureField,
        StructureMetadata,
    },
    registry::{CONFIG_ITEMS, ConfigItemRegistration},
    service::{
        ConfigService, ConfigServiceError, NotificationRequest, NotificationValidationError,
    },
};
use crate::modules::password::service::SYSTEM_PASSWORD_PREFIX;

use super::MODULE_ID;

type ConfigContext = (Arc<ConfigService>, Arc<Notify>);

pub(super) const DIRECTORIES: &str = "directories";
pub(super) const PASSWORD: &str = "password";
pub(super) const WEB_DAV_SERVER: &str = "WebDAVServer";
const DIRECTORY_NOTIFICATION: &str = "/webdav/config/directory";
const SERVER_NOTIFICATION: &str = "/webdav/config/server";
const DEPLOYMENT_FILE: &str = "deployment_file";

#[derive(Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisteredNode {
    pub(super) node_id: EndpointId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) public_ip: Option<IpAddr>,
}

#[linkme::distributed_slice(CONFIG_ITEMS)]
static SERVER_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE_ID,
    key: WEB_DAV_SERVER,
    options: || ConfigItemOptions {
        read_only: true,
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
            fields: vec![
                node_field("node_id", "节点 Endpoint ID", true),
                node_field("public_ip", "公网 IP", false),
            ],
        }),
        validate_value: Some(validate_node),
        ..ConfigItemOptions::default()
    },
};

fn node_field(key: &str, label: &str, required: bool) -> StructureField {
    StructureField {
        monitor: Some("server".into()),
        required,
        ..field(key, label, ConfigDataType::String, None)
    }
}

fn validate_node(value: &Value) -> Result<(), String> {
    serde_json::from_value::<RegisteredNode>(value.clone())
        .map(|_| ())
        .map_err(|_| "WebDAV 节点记录无效。".into())
}

pub(crate) fn migrate_node_registration(document: &mut Value) -> Result<bool, ConfigServiceError> {
    let Some(module) = document
        .get_mut("modules")
        .and_then(|modules| modules.get_mut(MODULE_ID))
        .and_then(Value::as_object_mut)
    else {
        return Ok(false);
    };
    let mut changed = module.remove(DEPLOYMENT_FILE).is_some();
    let mut discard_server_state = false;
    if let Some(record) = module
        .get_mut(WEB_DAV_SERVER)
        .and_then(Value::as_object_mut)
    {
        if record.contains_key("accepted") {
            // 初次登记等待确认时，整份候选记录保存在同一个版本槽中。
            for version in ["accepted", "editing"] {
                let Some(slot) = record.get_mut(version) else {
                    continue;
                };
                if let Some(fields) = slot.get_mut("value").and_then(Value::as_object_mut)
                    && strip_node_fields(fields)
                {
                    changed = true;
                    if !fields.contains_key("node_id") {
                        *slot = Value::Null;
                        discard_server_state |= version == "editing";
                    }
                }
            }
            if record.values().all(Value::is_null) {
                module.remove(WEB_DAV_SERVER);
                changed = true;
                discard_server_state = true;
            }
        } else {
            let removed_fields = strip_node_fields(record);
            changed |= removed_fields;
            if !record.contains_key("node_id") {
                module.remove(WEB_DAV_SERVER);
                changed = true;
                discard_server_state = true;
            } else if removed_fields
                && let Some(node_id) = record.get("node_id")
                && node_id["accepted"].is_null()
                && let Some(id) = node_id["editing"].get("value").and_then(Value::as_str)
            {
                // 旧部署记录的首个节点声明仍待确认，按尚无已登记节点的编辑保存。
                let mut candidate = json!({"node_id": id});
                if let Some(slot) = record.get("public_ip") {
                    let version = if slot["editing"].is_null() {
                        "accepted"
                    } else {
                        "editing"
                    };
                    if let Some(ip) = slot[version].get("value") {
                        candidate["public_ip"] = ip.clone();
                    }
                }
                *record = Map::from_iter([
                    ("accepted".into(), Value::Null),
                    (
                        "editing".into(),
                        json!({
                            "revision": node_id["editing"]["revision"],
                            "value": candidate,
                        }),
                    ),
                ]);
            }
        }
    }
    if let Some(states) = document
        .get_mut("monitor_states")
        .and_then(|states| states.get_mut(MODULE_ID))
        .and_then(Value::as_array_mut)
    {
        let previous = states.len();
        states.retain(|state| {
            state["item"] != DEPLOYMENT_FILE
                && !(discard_server_state && state["item"] == WEB_DAV_SERVER)
        });
        changed |= states.len() != previous;
    }
    Ok(changed)
}

fn strip_node_fields(fields: &mut Map<String, Value>) -> bool {
    let previous = fields.len();
    fields.retain(|key, _| matches!(key.as_str(), "node_id" | "public_ip"));
    fields.len() != previous
}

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
                StructureField {
                    required: false,
                    ..field(
                        PASSWORD,
                        "目录访问密码",
                        ConfigDataType::Password {
                            path: format!("{SYSTEM_PASSWORD_PREFIX}webdav/directories/{{key}}.gpg"),
                            key: None,
                        },
                        Some((
                            r"^[^\x00\r\n]{1,256}$",
                            "请输入 1 至 256 个字符的单行密码。新建时留空将自动生成。",
                        )),
                    )
                },
            ],
        }),
        create_fields: vec!["name", "local_path", PASSWORD],
        generate_password: Some(generate_password),
        validate_value: Some(|value| {
            if value.as_array().is_some_and(|directories| {
                directories
                    .iter()
                    .all(|directory| directory[PASSWORD].is_string())
            }) {
                Ok(())
            } else {
                Err("每个 WebDAV 同步目录都需要访问密码。".into())
            }
        }),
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
        description: "查看已登记的 WebDAV 节点，管理需要同步的目录。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            item(
                WEB_DAV_SERVER,
                "WebDAVServer",
                "由 services 根据在线节点声明登记。",
                ConfigDataType::Structure,
                None,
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
    async fn confirm_node() -> StatusCode {
        StatusCode::NO_CONTENT
    }
    Router::new()
        .route(
            &format!("{SERVER_NOTIFICATION}/{{value}}"),
            post(confirm_node).delete(confirm_node),
        )
        .route(
            &format!("{DIRECTORY_NOTIFICATION}/{{name}}"),
            post(validate_directory).delete(|| async { StatusCode::NO_CONTENT }),
        )
        .with_state(context)
}

async fn validate_directory(
    State((config, directory_rejected)): State<ConfigContext>,
    Extension(change): Extension<NotificationRequest>,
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
        Err(error) => {
            // 等配置中心记录校验结果后，再更新告警和导出列表。
            tokio::spawn(async move {
                change.confirmed().await;
                directory_rejected.notify_one();
            });
            rejected("webdav-directory", error)
        }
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

#[derive(Debug, thiserror::Error)]
#[error("本机同步目录不存在")]
pub(super) struct LocalDirectoryMissing;

pub(super) fn is_missing_directory(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

pub(super) async fn canonical_sync_path(value: &str) -> anyhow::Result<PathBuf> {
    let path = absolute_path(value)?;
    let path = match tokio::fs::canonicalize(path).await {
        Err(error) if is_missing_directory(&error) => return Err(LocalDirectoryMissing.into()),
        result => result.context("无法打开本机同步目录")?,
    };
    anyhow::ensure!(
        tokio::fs::metadata(&path).await?.is_dir(),
        "本机同步路径必须是目录"
    );
    let private = private_root().await?;
    anyhow::ensure!(
        !path.starts_with(&private) && !private.starts_with(&path),
        "本机同步目录不能覆盖 services 私有配置目录"
    );
    Ok(path)
}

pub(super) async fn private_root() -> anyhow::Result<PathBuf> {
    let config = ConfigService::storage_path()?;
    let directory = config.parent().context("无法定位 services 私有配置目录")?;
    tokio::fs::create_dir_all(directory).await?;
    Ok(tokio::fs::canonicalize(directory).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[tokio::test]
    async fn migrates_saved_registration_without_archiving_removed_fields() {
        let node_id = iroh::SecretKey::from_bytes(&[41; 32]).public();
        let field = |value| {
            json!({
                "accepted": {"revision": Uuid::nil(), "value": value},
                "editing": null,
            })
        };
        let record = json!({"node_id": node_id, "public_ip": "192.0.2.14"});
        let document = json!({
            "format_version": 2,
            "modules": {
                "webdav": {
                    "WebDAVServer": {
                        "node_id": field(record["node_id"].clone()),
                        "public_ip": field(record["public_ip"].clone()),
                        "service_type": field(json!("loki-webdav")),
                        "port": field(json!(47322)),
                        "deployment_file": field(json!("/tmp/webdav.yml")),
                    },
                    "deployment_file": field(json!("/tmp/another-webdav.yml")),
                    "directories": [],
                },
            },
            "monitor_states": {},
            "_system": {},
        });
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.yml");
        std::fs::write(&path, serde_yaml_ng::to_string(&document).unwrap()).unwrap();

        assert!(ConfigService::rewrite_storage(&path, migrate_node_registration, false).unwrap());
        assert!(!ConfigService::rewrite_storage(&path, migrate_node_registration, false).unwrap());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        let migrated: Value =
            serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let module = &migrated["webdav"];
        assert_eq!(
            module,
            &json!({
                "WebDAVServer": {
                    "node_id": record["node_id"],
                    "public_ip": record["public_ip"],
                },
                "directories": [],
            }),
        );
        let loaded = ConfigService::load(&path).unwrap();
        assert_eq!(
            loaded.value(MODULE_ID, WEB_DAV_SERVER).await.unwrap().value,
            record,
        );
    }

    #[test]
    fn migrates_legacy_deployment_and_pending_registration() {
        let node_id = iroh::SecretKey::from_bytes(&[42; 32]).public();
        let mut document = json!({
            "modules": {"webdav": {"WebDAVServer": {"deployment_file": {}}}},
            "monitor_states": {"webdav": [{"item": "WebDAVServer"}, {"item": "directories"}]},
        });
        assert!(migrate_node_registration(&mut document).unwrap());
        assert!(document["modules"]["webdav"].get(WEB_DAV_SERVER).is_none());
        assert_eq!(
            document["monitor_states"]["webdav"],
            json!([{"item": "directories"}])
        );

        let revision = Uuid::new_v4();
        for pending in [
            json!({
                "accepted": null,
                "editing": {"revision": revision, "value": {"node_id": node_id, "port": 47322}},
            }),
            json!({
                "node_id": {"accepted": null, "editing": {"revision": revision, "value": node_id}},
                "deployment_file": {},
            }),
        ] {
            document["modules"]["webdav"][WEB_DAV_SERVER] = pending;
            assert!(migrate_node_registration(&mut document).unwrap());
            assert_eq!(
                document["modules"]["webdav"][WEB_DAV_SERVER],
                json!({
                    "accepted": null,
                    "editing": {"revision": revision, "value": {"node_id": node_id}},
                }),
            );
            assert!(!migrate_node_registration(&mut document).unwrap());
        }
    }
}
