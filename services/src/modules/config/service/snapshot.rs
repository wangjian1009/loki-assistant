use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{
    ConfigService, ConfigServiceError, StoredValues,
    notifications::{JOURNAL, NotificationValidationError, Pending, pending},
    system,
};
use crate::modules::config::{registry::item_options, storage::FileStorage};

const FORMAT_VERSION: u32 = 2;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::modules::config) struct Snapshot {
    format_version: u32,
    modules: StoredValues,
    #[serde(default)]
    monitor_states: std::collections::BTreeMap<String, Vec<MonitorState>>,
    #[serde(rename = "_system", default)]
    system: Map<String, Value>,
}

#[derive(Deserialize)]
struct MonitorState {
    monitor: String,
    item: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    related_items: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unset_items: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed_items: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instance: Option<String>,
    revision: Uuid,
    status: MonitorStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    record_operation: Option<RecordOperation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<NotificationValidationError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_revision: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed_password_entries: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MonitorStatus {
    Pending,
    Processing,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordOperation {
    Create,
    Delete,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionedField {
    accepted: Option<VersionedValue>,
    editing: Option<VersionedValue>,
}

#[derive(Deserialize)]
struct VersionedValue {
    revision: Uuid,
    #[serde(flatten)]
    change: FieldChange,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FieldChange {
    Set { value: Value },
    Remove { remove: bool },
}

impl VersionedValue {
    fn value(self) -> Option<Value> {
        match self.change {
            FieldChange::Set { value } => Some(value),
            FieldChange::Remove { .. } => None,
        }
    }
}

impl MonitorState {
    fn to_entry(&self, module: &str, item: &str, value: Value, previous: Option<Value>) -> Pending {
        let key = self.instance.clone().unwrap_or_else(|| {
            value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string())
        });
        Pending {
            id: self.revision,
            module: module.into(),
            item: item.into(),
            instance: self.instance.clone(),
            key,
            value,
            previous,
            delete: if self.instance.is_some() {
                self.record_operation == Some(RecordOperation::Delete)
            } else {
                self.removed_items.iter().any(|removed| removed == item)
            },
            validation_error: self.error.clone().filter(|_| {
                self.error_revision == Some(self.revision)
                    || matches!(self.status, MonitorStatus::Failed)
            }),
            removed_password_entries: self.removed_password_entries.clone(),
            related: Vec::new(),
        }
    }
}

impl Snapshot {
    pub(in crate::modules::config) fn decode(self) -> Result<StoredValues, ConfigServiceError> {
        if self.format_version != FORMAT_VERSION {
            return Err(ConfigServiceError::Storage("不支持的配置文件版本。".into()));
        }
        let mut values = self.modules;
        let mut journal = Map::new();
        let mut candidates = std::collections::BTreeMap::<Uuid, Vec<Pending>>::new();
        for (module, items) in &mut values {
            let states = self
                .monitor_states
                .get(module)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut removed = Vec::new();
            for (item, value) in &mut *items {
                let options = item_options(module, item);
                let Some(monitor) = options.monitor else {
                    continue;
                };
                let item_states: Vec<_> = states
                    .iter()
                    .filter(|state| {
                        (state.item == *item || state.related_items.contains(item))
                            && state.monitor == monitor.id
                    })
                    .collect();
                if let Some(structure) = &options.structure
                    && let Some(key) = &structure.id_field
                    && let Some(records) = value.as_array_mut()
                {
                    let monitored_id = structure
                        .fields
                        .iter()
                        .any(|field| field.key == *key && field.monitor.is_some());
                    let mut accepted_records = Vec::with_capacity(records.len());
                    for record in records.drain(..) {
                        let instance = record_instance(&record[key], monitored_id)
                            .ok_or_else(invalid_snapshot)?;
                        let state = item_states
                            .iter()
                            .find(|state| state.instance.as_deref() == Some(instance))
                            .copied();
                        let (accepted, candidate) = decode_fields(&record, structure, state)?;
                        let is_new = state.is_some_and(|state| {
                            state.record_operation == Some(RecordOperation::Create)
                        });
                        if candidate[key].as_str() != Some(instance)
                            || (!is_new && accepted[key].as_str() != Some(instance))
                        {
                            return Err(invalid_snapshot());
                        }
                        if let Some(state) = state {
                            let previous = (!is_new).then(|| accepted.clone());
                            let entry = state.to_entry(module, item, candidate, previous);
                            candidates.entry(state.revision).or_default().push(entry);
                        }
                        if !is_new {
                            accepted_records.push(accepted);
                        }
                    }
                    if accepted_records.is_empty()
                        && item_states
                            .iter()
                            .any(|state| state.unset_items.contains(item))
                    {
                        removed.push(item.clone());
                    } else {
                        *records = accepted_records;
                    }
                } else if let Some(structure) = &options.structure
                    && value.is_object()
                    && value.get("accepted").is_none()
                {
                    let state = item_states.first().copied();
                    let (accepted, candidate) = decode_fields(value, structure, state)?;
                    if let Some(state) = state {
                        let previous = (accepted
                            .as_object()
                            .is_some_and(|fields| !fields.is_empty()))
                        .then(|| accepted.clone());
                        let entry = state.to_entry(module, item, candidate, previous);
                        candidates.entry(state.revision).or_default().push(entry);
                    }
                    *value = accepted;
                } else {
                    let slot = read_field(value, item_states.first().copied())?;
                    let accepted = decode_accepted(slot.accepted)?;
                    if let Some(state) = item_states.first() {
                        let candidate = slot
                            .editing
                            .and_then(VersionedValue::value)
                            .or_else(|| accepted.clone())
                            .ok_or_else(invalid_snapshot)?;
                        let entry = state.to_entry(module, item, candidate, accepted.clone());
                        candidates.entry(state.revision).or_default().push(entry);
                    }
                    if let Some(accepted) = accepted {
                        *value = accepted;
                    } else {
                        removed.push(item.clone());
                    }
                }
            }
            for item in removed {
                items.remove(&item);
            }
        }
        for (module, states) in &self.monitor_states {
            for state in states {
                if item_options(module, &state.item).monitor.is_none() {
                    continue;
                }
                let mut members = candidates
                    .remove(&state.revision)
                    .ok_or_else(invalid_snapshot)?;
                if members.len() != 1 + state.related_items.len() {
                    return Err(invalid_snapshot());
                }
                let index = members
                    .iter()
                    .position(|entry| entry.item == state.item)
                    .ok_or_else(invalid_snapshot)?;
                let mut primary = members.remove(index);
                primary.related = members;
                journal.insert(primary.id.to_string(), json!(primary));
            }
        }
        if !candidates.is_empty() {
            return Err(invalid_snapshot());
        }
        if !journal.is_empty() {
            values.insert(JOURNAL.into(), journal);
        }
        if !self.system.is_empty() {
            values.insert(system::SECTION.into(), self.system);
        }
        Ok(values)
    }
}

fn record_instance(value: &Value, monitored: bool) -> Option<&str> {
    if monitored && value.is_object() {
        // 完整的版本与编辑状态校验由 decode_fields 完成。
        let accepted = &value["accepted"];
        let slot = if accepted.is_null() {
            &value["editing"]
        } else {
            accepted
        };
        slot["value"].as_str()
    } else {
        value.as_str()
    }
}

fn decode_fields(
    value: &Value,
    structure: &crate::modules::config::model::StructureMetadata,
    state: Option<&MonitorState>,
) -> Result<(Value, Value), ConfigServiceError> {
    let mut accepted = value.as_object().ok_or_else(invalid_snapshot)?.clone();
    let mut candidate = accepted.clone();
    for field in structure
        .fields
        .iter()
        .filter(|field| field.monitor.is_some())
    {
        if structure.id_field.as_ref() == Some(&field.key)
            && accepted.get(&field.key).is_some_and(Value::is_string)
        {
            continue;
        }
        let Some(value) = accepted.remove(&field.key) else {
            continue;
        };
        candidate.remove(&field.key);
        let slot = read_field(&value, state)?;
        let current = decode_accepted(slot.accepted)?;
        let next = match slot.editing {
            Some(edit) => edit.value(),
            None => current.clone(),
        };
        if let Some(value) = current {
            accepted.insert(field.key.clone(), value);
        }
        if let Some(value) = next {
            candidate.insert(field.key.clone(), value);
        }
    }
    Ok((Value::Object(accepted), Value::Object(candidate)))
}

fn read_field(
    value: &Value,
    state: Option<&MonitorState>,
) -> Result<VersionedField, ConfigServiceError> {
    let slot: VersionedField =
        serde_json::from_value(value.clone()).map_err(|_| invalid_snapshot())?;
    if slot.editing.as_ref().is_some_and(|edit| {
        state.is_none_or(|state| state.revision != edit.revision)
            || matches!(edit.change, FieldChange::Remove { remove: false })
    }) {
        return Err(invalid_snapshot());
    }
    Ok(slot)
}

fn decode_accepted(value: Option<VersionedValue>) -> Result<Option<Value>, ConfigServiceError> {
    match value.map(|value| value.change) {
        Some(FieldChange::Set { value }) => Ok(Some(value)),
        Some(FieldChange::Remove { .. }) => Err(invalid_snapshot()),
        None => Ok(None),
    }
}

fn invalid_snapshot() -> ConfigServiceError {
    ConfigServiceError::Storage("配置文件中的编辑状态无效。".into())
}

impl ConfigService {
    pub(crate) fn rewrite_storage(
        path: impl AsRef<std::path::Path>,
        update: impl FnOnce(&mut Value) -> Result<bool, ConfigServiceError>,
        back_up: bool,
    ) -> Result<bool, ConfigServiceError> {
        let storage = FileStorage::new(path)?;
        let Some(mut document) = storage.read_document()? else {
            return Ok(false);
        };
        if document.get("format_version").is_none() || !update(&mut document)? {
            return Ok(false);
        }
        let snapshot: Snapshot =
            serde_json::from_value(document).map_err(|_| invalid_snapshot())?;
        let values = snapshot.decode()?;
        if back_up {
            storage.back_up()?;
        }
        storage.write_atomic(&values)?;
        Ok(true)
    }

    pub fn migrate_storage(path: impl AsRef<std::path::Path>) -> Result<bool, ConfigServiceError> {
        let storage = FileStorage::new(path)?;
        let Some((values, true)) = storage.read()? else {
            return Ok(false);
        };
        storage.write_atomic(&values)?;
        Ok(true)
    }

    pub(crate) fn rewrite_values(
        path: impl AsRef<std::path::Path>,
        update: impl FnOnce(&mut Value) -> Result<bool, ConfigServiceError>,
    ) -> Result<bool, ConfigServiceError> {
        let storage = FileStorage::new(path)?;
        let Some((values, _)) = storage.read()? else {
            return Ok(false);
        };
        let mut document = json!(values);
        if !update(&mut document)? {
            return Ok(false);
        }
        storage.write_atomic(&document)?;
        storage.sync_parent()?;
        Ok(true)
    }

    pub(crate) async fn editing_snapshot(&self, module: &str) -> Result<Value, ConfigServiceError> {
        let metadata = self.module_metadata(module).await?;
        let values = self.stored_values().await;
        let mut data = values.get(module).cloned().unwrap_or_default();
        data.retain(|key, _| metadata.item(key).is_some());
        let mut states = Vec::new();
        for edit in pending(&values)
            .into_iter()
            .filter(|edit| edit.module == module)
        {
            let Some(monitor) = item_options(module, &edit.item).monitor else {
                continue;
            };
            for member in std::iter::once(&edit).chain(&edit.related) {
                if !member.delete {
                    let options = item_options(module, &member.item);
                    if let Some(instance) = member.instance.as_deref()
                        && let Some(key) = options
                            .structure
                            .as_ref()
                            .and_then(|structure| structure.id_field.as_deref())
                    {
                        let records = data.entry(member.item.clone()).or_insert_with(|| json!([]));
                        if let Some(records) = records.as_array_mut() {
                            if let Some(record) =
                                records.iter_mut().find(|record| record[key] == instance)
                            {
                                let mut candidate = member.value.clone();
                                options.preserve_read_only_record_fields(record, &mut candidate);
                                *record = candidate;
                            } else {
                                records.push(member.value.clone());
                            }
                        }
                    } else {
                        data.insert(member.item.clone(), member.value.clone());
                    }
                }
            }
            let removed_items = std::iter::once(&edit)
                .chain(&edit.related)
                .filter(|member| member.instance.is_none() && member.delete)
                .map(|member| &member.item)
                .collect::<Vec<_>>();
            let record_operation = edit.instance.as_ref().and_then(|_| {
                if edit.delete {
                    Some("delete")
                } else if edit.previous.is_none() {
                    Some("create")
                } else {
                    None
                }
            });
            let mut state = json!({
                "monitor": monitor.id,
                "item": edit.item,
                "related_items": edit.related.iter().map(|member| &member.item).collect::<Vec<_>>(),
                "removed_items": removed_items,
                "instance": edit.instance,
                "status": if edit.validation_error.is_some() { "failed" } else { "pending" },
                "record_operation": record_operation,
                "error": edit.validation_error,
            });
            let options = item_options(module, &edit.item);
            if options.mutable_key
                && !edit.delete
                && let Some(instance) = edit.instance.as_deref()
                && let Ok(key) = options.notification_key_field()
                && let Some(candidate) = edit.value[key].as_str()
                && candidate != instance
            {
                state["candidate_instance"] = json!(candidate);
            }
            states.push(state);
        }
        for (key, value) in &mut data {
            let options = item_options(module, key);
            if let Some(structure) = &options.structure {
                let redact = |record: &mut Value| {
                    for field in structure
                        .fields
                        .iter()
                        .filter(|field| field.data_type.is_password())
                    {
                        if let Some(value) = record.get_mut(&field.key) {
                            *value = json!({"configured": true});
                        }
                    }
                };
                if let Some(records) = value.as_array_mut() {
                    records.iter_mut().for_each(redact);
                } else {
                    redact(value);
                }
            } else if metadata
                .item(key)
                .is_some_and(|item| item.data_type.is_password())
            {
                *value = json!({"configured": true});
            }
        }
        Ok(json!({"module_id": module, "data": data, "monitor_states": states}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrates_versioned_record_ids_and_preserves_rejected_edits() {
        let operation = Uuid::new_v4();
        let saved = |value| {
            json!({
                "accepted": {"revision": Uuid::nil(), "value": value},
                "editing": null,
            })
        };
        let editing = |value| {
            json!({
                "accepted": null,
                "editing": {"revision": operation, "value": value},
            })
        };
        let password = format!("loki-assistant/webdav/directories/draft.pending-{operation}.gpg");
        let document = json!({
            "format_version": 2,
            "modules": {
                "webdav": {
                    "directories": [
                        {
                            "name": saved(json!("saved")),
                            "local_path": saved(json!("/tmp/saved")),
                            "password": saved(json!("loki-assistant/webdav/directories/saved.gpg")),
                        },
                        {
                            "name": editing(json!("draft")),
                            "local_path": editing(json!("/tmp/draft")),
                            "password": editing(json!(password)),
                        },
                    ],
                },
                "plugin": {"count": 42},
            },
            "_system": {"test": "保留"},
            "monitor_states": {
                "webdav": [{
                    "monitor": "directory",
                    "item": "directories",
                    "instance": "draft",
                    "record_operation": "create",
                    "status": "failed",
                    "revision": operation,
                    "error_revision": operation,
                    "error": {"code": "invalid-path", "message": "需要修正本机目录。"},
                }],
            },
        });
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.yml");
        std::fs::write(&path, serde_yaml_ng::to_string(&document).unwrap()).unwrap();

        let service = ConfigService::load(&path).unwrap();
        let persisted = std::fs::read_to_string(&path).unwrap();
        let disk: Value = serde_yaml_ng::from_str(&persisted).unwrap();
        assert!(disk.get("format_version").is_none());
        assert!(disk.get("monitor_states").is_none());
        assert!(!persisted.contains("revision"));
        assert_eq!(disk["_system"], document["_system"]);
        assert_eq!(disk["plugin"]["count"], 42);
        assert_eq!(disk["webdav"]["directories"].as_array().unwrap().len(), 1);
        assert_eq!(disk["webdav"]["directories"][0]["name"], "saved");
        assert_eq!(
            disk[JOURNAL][operation.to_string()]["value"]["password"],
            password
        );

        let draft = service.editing_snapshot("webdav").await.unwrap();
        assert_eq!(draft["data"]["directories"][1]["name"], "draft");
        assert_eq!(
            draft["data"]["directories"][1]["password"],
            json!({"configured":true})
        );
        assert_eq!(draft["monitor_states"][0]["error"]["code"], "invalid-path");
        assert!(!draft.to_string().contains("revision"));
        assert_eq!(
            ConfigService::load(&path)
                .unwrap()
                .editing_snapshot("webdav")
                .await
                .unwrap(),
            draft,
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), persisted);
    }
}
