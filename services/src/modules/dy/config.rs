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
const ACCOUNT_ENTRY: &str = "loki-assistant/dy/account.gpg";

#[loki_config]
fn metadata() -> ConfigModuleMetadata {
    ConfigModuleMetadata {
        id: MODULE.into(),
        name: "Dy".into(),
        description: "设置电脑服务用于搜索、播放和下载的 Dy 账号。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            item(
                USERNAME,
                "用户名",
                ConfigDataType::Password {
                    path: ACCOUNT_ENTRY.into(),
                    key: Some("login".into()),
                },
            ),
            item(
                PASSWORD,
                "密码",
                ConfigDataType::Password {
                    path: ACCOUNT_ENTRY.into(),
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
    let username = config
        .read_password(MODULE, USERNAME, None, None)
        .await
        .map_err(map_error)?;
    let password = Zeroizing::new(
        config
            .read_password(MODULE, PASSWORD, None, None)
            .await
            .map_err(map_error)?,
    );
    if password.is_empty() {
        return Err(Error::ConfigRequired);
    }
    Ok((username.trim().to_owned(), password))
}

fn map_error(error: ConfigServiceError) -> Error {
    match error {
        ConfigServiceError::ValueNotSet { .. } => Error::ConfigRequired,
        _ => Error::Upstream,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::{fs, sync::Arc, time::Duration};

    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;
    use crate::modules::{
        config::Module,
        password::service::{
            CommandFuture, CommandOutput, CommandRunner, PasswordEnvironment, PasswordService,
        },
    };

    #[derive(Debug)]
    struct FixtureRunner;

    impl CommandRunner for FixtureRunner {
        fn run<'a>(
            &'a self,
            _program: &'a str,
            args: &'a [String],
            input: Option<&'a [u8]>,
        ) -> CommandFuture<'a> {
            Box::pin(async move {
                let stdout = if args.iter().any(|arg| arg == "--show-only-session-key") {
                    b"[GNUPG:] SESSION_KEY 9:1111\n".to_vec()
                } else if let Some(input) = input {
                    input.to_vec()
                } else {
                    fs::read(args.last().unwrap()).unwrap()
                };
                Ok(CommandOutput {
                    status: Some(0),
                    stdout,
                })
            })
        }
    }

    pub(in crate::modules::dy) fn fixture_config(root: &std::path::Path) -> ConfigService {
        let mut environment = PasswordEnvironment::new("fixture".into(), root.into());
        environment.recipients = vec!["fixture".into()];
        let passwords = Arc::new(PasswordService::with_fixture_runner(
            Some(environment),
            Arc::new(FixtureRunner),
            Duration::from_secs(1),
            crate::modules::notification::NotificationService::silent(),
        ));
        ConfigService::from_registry().with_password_service(passwords)
    }

    pub(in crate::modules::dy) fn account_fixture(root: &std::path::Path) -> ConfigService {
        let entry = root.join(ACCOUNT_ENTRY);
        fs::create_dir_all(entry.parent().unwrap()).unwrap();
        fs::write(entry, "fixture-password\nlogin: fixture-user\n").unwrap();
        fixture_config(root)
    }

    #[tokio::test]
    async fn username_and_password_writes_preserve_the_other_lines() {
        let fixture = tempfile::tempdir().unwrap();
        let entry = fixture.path().join(ACCOUNT_ENTRY);
        fs::create_dir_all(entry.parent().unwrap()).unwrap();
        fs::write(&entry, "old-password\nlogin: old-user\nnotes: keep\n").unwrap();
        let config = fixture_config(fixture.path());
        let app = Module::from_service(config.clone()).router();
        for (key, value) in [(USERNAME, "new-user"), (PASSWORD, "new-password")] {
            let request = Request::put(format!("/config/password/dy/{key}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"value": value}).to_string()))
                .unwrap();
            assert_eq!(
                app.clone().oneshot(request).await.unwrap().status(),
                StatusCode::OK
            );
        }
        assert_eq!(
            fs::read_to_string(entry).unwrap(),
            "new-password\nlogin: new-user\nnotes: keep\n",
        );
        let (username, password) = credentials(&config).await.unwrap();
        assert_eq!(username, "new-user");
        assert_eq!(password.as_str(), "new-password");
        assert_eq!(config.value(MODULE, USERNAME).await.unwrap().value, true);
    }
}
