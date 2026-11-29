use serde_json::json;

use super::*;

struct Credential {
    path: String,
    line: Option<String>,
    checker: Option<super::super::model::CheckerMetadata>,
    read_only: bool,
}

impl ConfigService {
    pub(in crate::modules::config) async fn read_password(
        &self,
        module: &str,
        key: &str,
        field: Option<&str>,
        instance: Option<&str>,
    ) -> Result<String, ConfigServiceError> {
        let credential = self.credential(module, key, field, instance).await?;
        let service = self.clone();
        let (module, key) = (module.to_owned(), key.to_owned());
        let field = field.map(str::to_owned);
        let instance = instance.map(str::to_owned);
        let password = if let (Some(field), Some(instance)) = (&field, &instance) {
            let [password] = self
                .read_record_passwords(&module, &key, instance, [field])
                .await?;
            password
        } else {
            self.record_credentials
                .run(async move {
                    Ok::<_, ConfigServiceError>(
                        service
                            .load_password_entry(&credential.path)
                            .await?
                            .as_deref()
                            .and_then(|contents| {
                                password_line(contents, credential.line.as_deref())
                            })
                            .map(str::to_owned),
                    )
                })
                .await?
        };
        password.ok_or(ConfigServiceError::ValueNotSet {
            module_id: module,
            key,
        })
    }

    pub(in crate::modules::config) async fn write_password(
        &self,
        module: &str,
        key: &str,
        field: Option<&str>,
        instance: Option<&str>,
        value: String,
    ) -> Result<bool, ConfigServiceError> {
        let credential = self.credential(module, key, field, instance).await?;
        if credential.read_only {
            return Err(ConfigServiceError::ReadOnly {
                module_id: module.into(),
                key: key.into(),
            });
        }
        if value.trim().is_empty() || value.chars().any(char::is_control) {
            return Err(ConfigServiceError::InvalidValue(
                "密码字段需要非空的单行字符串。".into(),
            ));
        }
        if let Some(checker) = &credential.checker {
            checker.validate(field.unwrap_or(key), &json!(value))?;
        }
        if let (Some(field), Some(instance)) = (field, instance)
            && self.has_notification(module, key)
        {
            let (_, pending) = self
                .notify_patch(
                    module.into(),
                    key.into(),
                    Some(instance.into()),
                    json!({field: value}),
                )
                .await?
                .ok_or(ConfigServiceError::ActionNotFound)?;
            return Ok(pending);
        }
        let service = self.clone();
        let instance = instance.map(str::to_owned);
        let field = field.map(str::to_owned);
        let (module, key) = (module.to_owned(), key.to_owned());
        self.record_credentials
            .run(async move {
                if let (Some(field), Some(instance)) = (field, instance) {
                    let options = item_options(&module, &key);
                    let id_field = options
                        .structure
                        .and_then(|value| value.id_field)
                        .ok_or(ConfigServiceError::ActionNotFound)?;
                    let current = service.value(&module, &key).await?;
                    let reference = current
                        .value
                        .as_array()
                        .and_then(|records| {
                            records.iter().find(|record| record[&id_field] == instance)
                        })
                        .and_then(|record| record[&field].as_str());
                    if reference != Some(&credential.path) {
                        return Err(ConfigServiceError::ActionNotFound);
                    }
                }
                let previous = service.load_password_entry(&credential.path).await?;
                let candidate =
                    replace_password_line(previous.as_deref(), credential.line.as_deref(), &value);
                service
                    .passwords()?
                    .save_multiline(&credential.path, &candidate)
                    .await
                    .map_err(|error| ConfigServiceError::Storage(error.to_string()))?;
                Ok(false)
            })
            .await
    }

    async fn credential(
        &self,
        module: &str,
        key: &str,
        field: Option<&str>,
        instance: Option<&str>,
    ) -> Result<Credential, ConfigServiceError> {
        let metadata = self.module_metadata(module).await?;
        let item = metadata
            .item(key)
            .ok_or_else(|| ConfigServiceError::ItemNotFound {
                module_id: module.into(),
                key: key.into(),
            })?;
        let options = item_options(module, key);
        let (data_type, checker, read_only, path) = if let Some(field) = field {
            let descriptor = options
                .password_field(field)
                .ok_or(ConfigServiceError::ActionNotFound)?;
            let path = match (&item.data_type, instance) {
                (ConfigDataType::List, Some(instance)) => {
                    Some(options.password_path(field, instance)?)
                }
                (ConfigDataType::Structure, None) => None,
                _ => return Err(ConfigServiceError::ActionNotFound),
            };
            (
                &descriptor.data_type,
                &descriptor.checker,
                descriptor.read_only,
                path,
            )
        } else if instance.is_none() {
            (&item.data_type, &item.checker, false, None)
        } else {
            return Err(ConfigServiceError::ActionNotFound);
        };
        let ConfigDataType::Password {
            path: template,
            key: line,
        } = data_type
        else {
            return Err(ConfigServiceError::ActionNotFound);
        };
        let path = path.unwrap_or_else(|| template.clone());
        if path.contains("{key}") {
            return Err(ConfigServiceError::ActionNotFound);
        }
        validate_file(&path).map_err(|error| ConfigServiceError::Storage(error.to_string()))?;
        Ok(Credential {
            path,
            line: line.clone(),
            checker: checker.clone(),
            read_only: options.read_only || read_only,
        })
    }
}

pub(super) fn password_line<'a>(contents: &'a str, field: Option<&str>) -> Option<&'a str> {
    let value = match field {
        None => contents.lines().next(),
        Some(name) => contents.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key == name).then(|| value.trim_start())
        }),
    };
    value.filter(|value| !value.trim().is_empty())
}

fn replace_password_line(previous: Option<&str>, field: Option<&str>, password: &str) -> String {
    let mut lines: Vec<_> = previous.unwrap_or_default().lines().collect();
    if lines.is_empty() {
        lines.push("");
    }
    let named;
    match field {
        None => lines[0] = password,
        Some(field) => {
            named = format!("{field}: {password}");
            if let Some(line) = lines
                .iter_mut()
                .skip(1)
                .find(|line| line.split_once(':').is_some_and(|(name, _)| name == field))
            {
                *line = &named;
            } else {
                lines.push(&named);
            }
        }
    }
    lines.join("\n")
}
