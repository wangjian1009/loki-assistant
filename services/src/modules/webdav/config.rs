use std::{
    collections::BTreeMap,
    fs, io,
    net::IpAddr,
    path::{Path as FilePath, PathBuf},
    sync::Arc,
};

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
        CONFIG_NOTIFICATION_JOURNAL, ConfigService, ConfigServiceError, NotificationRequest,
        NotificationValidationError, adjacent_pending_password_path,
    },
};
use crate::modules::password::service::{
    WEBDAV_PASSWORD_PREFIX, copy_ciphertext, remove_migrated_ciphertext,
};

use super::MODULE_ID;

type ConfigContext = (Arc<ConfigService>, Arc<Notify>);

pub(super) const DIRECTORIES: &str = "directories";
pub(super) const DIRECTORY_URL: &str = "url";
pub(super) const PASSWORD: &str = "password";
const OLD_WEBDAV_PASSWORD_PREFIX: &str = "loki-assistant/network/webdav/";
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

pub(crate) fn migrate_credentials(
    config: &FilePath,
    store: &FilePath,
) -> Result<bool, ConfigServiceError> {
    let mut moves = BTreeMap::new();
    let changed = ConfigService::rewrite_values(config, |document| {
        let mut rewrite = |reference: &mut Value| {
            if let Some(source) = reference.as_str()
                && let Some(destination) = migrated_credential_path(source)
            {
                moves.insert(source.to_owned(), destination.clone());
                *reference = Value::String(destination);
            }
        };
        if let Some(credential) = document
            .get_mut("_system")
            .and_then(|system| system.get_mut("webdav_identity"))
            .and_then(|identity| identity.get_mut("credential"))
        {
            rewrite(credential);
        }
        if let Some(directories) = document
            .get_mut(MODULE_ID)
            .and_then(|module| module.get_mut(DIRECTORIES))
            .and_then(Value::as_array_mut)
        {
            for directory in directories {
                if let Some(password) = directory.get_mut(PASSWORD) {
                    rewrite(password);
                }
            }
        }
        if let Some(entries) = document
            .get_mut(CONFIG_NOTIFICATION_JOURNAL)
            .and_then(Value::as_object_mut)
        {
            for entry in entries
                .values_mut()
                .filter(|entry| entry["module"] == MODULE_ID && entry["item"] == DIRECTORIES)
            {
                for slot in ["value", "previous"] {
                    if let Some(password) = entry
                        .get_mut(slot)
                        .and_then(|record| record.get_mut(PASSWORD))
                    {
                        rewrite(password);
                    }
                }
            }
        }
        for (source, destination) in &moves {
            copy_ciphertext(store, source, destination).map_err(|error| {
                ConfigServiceError::Storage(format!("迁移 WebDAV 密码条目失败：{error}"))
            })?;
        }
        Ok(!moves.is_empty())
    })?;
    if changed {
        for (source, destination) in moves {
            match remove_migrated_ciphertext(store, &source, &destination) {
                Ok(()) => {
                    let old_path = store.join(source);
                    for directory in old_path.ancestors().skip(1).take_while(|directory| {
                        directory.starts_with(store.join(OLD_WEBDAV_PASSWORD_PREFIX))
                            || directory.starts_with(
                                store
                                    .join(WEBDAV_PASSWORD_PREFIX)
                                    .join("directories/pending"),
                            )
                    }) {
                        let _ = fs::remove_dir(directory);
                    }
                }
                Err(error) => log::warn!("清理已迁移的 WebDAV 密码条目失败：{error}"),
            }
        }
    }
    Ok(changed)
}

fn migrated_credential_path(source: &str) -> Option<String> {
    let (relative, old_prefix) = match source.strip_prefix(OLD_WEBDAV_PASSWORD_PREFIX) {
        Some(relative) => (relative, true),
        None => (source.strip_prefix(WEBDAV_PASSWORD_PREFIX)?, false),
    };
    if let Some(pending) = relative.strip_prefix("directories/pending/") {
        let (id, file) = pending.split_once('/')?;
        if file.contains('/') {
            return None;
        }
        let id = uuid::Uuid::parse_str(id).ok()?;
        let base = format!("{WEBDAV_PASSWORD_PREFIX}directories/{file}");
        if base.ends_with(".gpg") {
            return Some(adjacent_pending_password_path(&base, id));
        }
    }
    if old_prefix
        && (relative == "identity.gpg"
            || relative
                .strip_prefix("directories/")
                .is_some_and(|name| !name.contains('/') && name.ends_with(".gpg")))
    {
        Some(format!("{WEBDAV_PASSWORD_PREFIX}{relative}"))
    } else {
        None
    }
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
                    read_only: true,
                    required: false,
                    monitor: None,
                    ..field(DIRECTORY_URL, "访问 URL", ConfigDataType::String, None)
                },
                StructureField {
                    required: false,
                    ..field(
                        PASSWORD,
                        "目录访问密码",
                        ConfigDataType::Password {
                            path: format!("{WEBDAV_PASSWORD_PREFIX}directories/{{key}}.gpg"),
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
        stage_password_in_place: true,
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

    #[tokio::test]
    async fn moves_legacy_ciphertext_and_resumes_staged_directory_edits() {
        let temporary = tempfile::tempdir().unwrap();
        let config = temporary.path().join("config.yml");
        let store = temporary.path().join("store");
        let operation = Uuid::new_v4();
        let old_base = format!("{OLD_WEBDAV_PASSWORD_PREFIX}directories/notes.gpg");
        let old_candidate =
            format!("{OLD_WEBDAV_PASSWORD_PREFIX}directories/pending/{operation}/notes.gpg");
        let old_identity = format!("{OLD_WEBDAV_PASSWORD_PREFIX}identity.gpg");
        let new_base = format!("{WEBDAV_PASSWORD_PREFIX}directories/notes.gpg");
        let new_candidate = adjacent_pending_password_path(&new_base, operation);
        let new_identity = format!("{WEBDAV_PASSWORD_PREFIX}identity.gpg");
        let files = [
            (&old_base, &new_base, b"accepted".as_slice()),
            (&old_candidate, &new_candidate, b"staged".as_slice()),
            (&old_identity, &new_identity, b"identity".as_slice()),
        ];
        for (source, _, ciphertext) in files {
            let file = store.join(source);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, ciphertext).unwrap();
        }
        let settled = |value| json!({"accepted": {"revision": Uuid::nil(), "value": value}});
        let document = json!({
            "format_version": 2,
            "modules": {
                "webdav": {"directories": [{
                    "name": settled(json!("notes")),
                    "local_path": settled(json!("/tmp/notes")),
                    "password": {
                        "accepted": {"revision": Uuid::nil(), "value": old_base},
                        "editing": {"revision": operation, "value": old_candidate},
                    },
                }]},
            },
            "monitor_states": {"webdav": [{
                "monitor": "directory", "item": "directories", "instance": "notes",
                "revision": operation, "status": "pending",
            }]},
            "_system": {"webdav_identity": {"credential": old_identity}},
        });
        let original = serde_yaml_ng::to_string(&document).unwrap();
        fs::write(&config, &original).unwrap();

        let conflicting = store.join(&new_base);
        fs::create_dir_all(conflicting.parent().unwrap()).unwrap();
        fs::write(&conflicting, b"different").unwrap();
        assert!(migrate_credentials(&config, &store).is_err());
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
        assert_eq!(fs::read(&conflicting).unwrap(), b"different");
        assert!(store.join(&old_base).is_file());
        fs::remove_file(conflicting).unwrap();

        assert!(migrate_credentials(&config, &store).unwrap());
        assert!(!migrate_credentials(&config, &store).unwrap());
        assert!(!store.join(OLD_WEBDAV_PASSWORD_PREFIX).exists());
        assert!(
            !store
                .join(WEBDAV_PASSWORD_PREFIX)
                .join("directories/pending")
                .exists()
        );
        for (source, destination, ciphertext) in files {
            assert!(!store.join(source).exists());
            assert_eq!(fs::read(store.join(destination)).unwrap(), ciphertext);
        }
        let stored: Value = serde_yaml_ng::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(stored["webdav"]["directories"][0]["password"], new_base);
        assert_eq!(
            stored["_system"]["webdav_identity"]["credential"],
            new_identity
        );
        let pending = &stored[CONFIG_NOTIFICATION_JOURNAL][operation.to_string()];
        assert_eq!(pending["value"]["password"], new_candidate);
        assert_eq!(pending["previous"]["password"], new_base);
        assert!(ConfigService::load(&config).is_ok());
    }
}
