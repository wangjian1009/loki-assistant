use std::collections::HashSet;

use serde_json::Value;

use super::{
    model::{ConfigDataType, ConfigItemMetadata, ConfigItemOptions, ListMetadata},
    registry::named_type,
};

pub(super) fn readable(item: &ConfigItemMetadata) -> bool {
    item.remote_access.allows_read() && !password_data(&item.data_type, item.list.as_ref())
}

pub(super) fn password_data(data_type: &ConfigDataType, list: Option<&ListMetadata>) -> bool {
    let mut current = data_type.clone();
    let mut references = HashSet::new();
    loop {
        match current {
            ConfigDataType::Password { .. } | ConfigDataType::PasswordReference => return true,
            ConfigDataType::List => {
                return list.is_some_and(|list| password_data(&list.item_type, None));
            }
            ConfigDataType::Ref(name) => {
                if !references.insert(name.clone()) {
                    return false;
                }
                let Some(definition) = name
                    .split_once('.')
                    .and_then(|(module, kind)| named_type(module, kind))
                else {
                    return false;
                };
                current = definition.data_type;
            }
            _ => return false,
        }
    }
}

pub(super) fn project_value(options: &ConfigItemOptions, value: &mut Value) {
    let Some(structure) = &options.structure else {
        return;
    };
    for field in &structure.fields {
        if password_data(&field.data_type, field.list.as_ref()) {
            if let Some(records) = value.as_array_mut() {
                for record in records {
                    if let Some(record) = record.as_object_mut() {
                        record.remove(&field.key);
                    }
                }
            } else if let Some(record) = value.as_object_mut() {
                record.remove(&field.key);
            }
        }
    }
}
