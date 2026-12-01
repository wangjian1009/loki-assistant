use loki_services_macros::loki_config;
use zeroize::Zeroizing;

use super::protocol::Error;
use crate::modules::config::{
    model::{ConfigDataType, ConfigItemMetadata, ConfigModuleMetadata, ConfigRemoteAccess},
    service::{ConfigService, ConfigServiceError},
};

const MODULE: &str = "dy";
const USERNAME: &str = "username";
const PASSWORD: &str = "password";

#[loki_config]
fn metadata() -> ConfigModuleMetadata {
    ConfigModuleMetadata {
        id: MODULE.into(),
        name: "Dy".into(),
        description: "设置电脑服务用于搜索和下载的 Dy 账号。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            item(USERNAME, "用户名", ConfigDataType::String),
            item(
                PASSWORD,
                "密码",
                ConfigDataType::Password {
                    path: "loki-assistant/dy/account.gpg".into(),
                    key: None,
                },
            ),
        ],
    }
}

fn item(key: &str, name: &str, data_type: ConfigDataType) -> ConfigItemMetadata {
    ConfigItemMetadata {
        key: key.into(),
        name: name.into(),
        description: "供电脑服务按需登录 Dy 使用。".into(),
        data_type,
        remote_access: ConfigRemoteAccess::Local,
        required: false,
        default: None,
        dictionary: None,
        list: None,
        checker: None,
        file_path: None,
        executable: None,
    }
}

pub(super) async fn credentials(
    config: &ConfigService,
) -> Result<(String, Zeroizing<String>), Error> {
    let username = config.value(MODULE, USERNAME).await.map_err(map_error)?;
    let username = username
        .value
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or(Error::ConfigRequired)?;
    let password = Zeroizing::new(
        config
            .read_password(MODULE, PASSWORD, None, None)
            .await
            .map_err(map_error)?,
    );
    if password.is_empty() {
        return Err(Error::ConfigRequired);
    }
    Ok((username.to_owned(), password))
}

fn map_error(error: ConfigServiceError) -> Error {
    match error {
        ConfigServiceError::ValueNotSet { .. } => Error::ConfigRequired,
        _ => Error::Upstream,
    }
}
