use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use iroh::SecretKey;
use loki_webdav_protocol::DeployConfig;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::modules::{
    config::service::{ConfigService, ConfigServiceError, Password},
    network,
    password::service::SYSTEM_PASSWORD_PREFIX,
};

const STATE_KEY: &str = "webdav_identity";

#[derive(Deserialize, Serialize)]
struct Keys {
    server: SecretKey,
    controller: SecretKey,
}

#[derive(Deserialize, Serialize)]
struct Identity {
    version: u32,
    node_id: String,
    controller_id: String,
    credential: Password,
}

fn identity_error() -> ConfigServiceError {
    ConfigServiceError::Storage("WebDAV 身份格式无效或公私钥不匹配。".into())
}

async fn keys(config: &ConfigService, create: bool) -> Result<Option<Keys>> {
    if !create && config.system_value(STATE_KEY).await.is_none() {
        return Ok(None);
    }
    let storage = config.clone();
    Ok(config
        .update_system_value(STATE_KEY, async move |previous| {
            let credential = Password::new(format!("{SYSTEM_PASSWORD_PREFIX}webdav/identity.gpg"));
            let parse = |value: String| {
                serde_json::from_str::<Keys>(&Zeroizing::new(value)).map_err(|_| identity_error())
            };
            if let Some(value) = previous {
                let identity: Identity =
                    serde_json::from_value(value.clone()).map_err(|_| identity_error())?;
                if identity.version != 1 || identity.credential.path() != credential.path() {
                    return Err(identity_error());
                }
                let keys = parse(credential.read(&storage).await?)?;
                if identity.node_id != keys.server.public().to_string()
                    || identity.controller_id != keys.controller.public().to_string()
                {
                    return Err(identity_error());
                }
                return Ok((Some(value), Some(keys)));
            }
            let keys = match credential.read_optional(&storage).await? {
                Some(value) => parse(value)?,
                None => {
                    let keys = Keys {
                        server: SecretKey::generate(),
                        controller: SecretKey::generate(),
                    };
                    let serialized =
                        Zeroizing::new(serde_json::to_string(&keys).map_err(|_| identity_error())?);
                    credential.import(&storage, &serialized).await?;
                    keys
                }
            };
            let identity = Identity {
                version: 1,
                node_id: keys.server.public().to_string(),
                controller_id: keys.controller.public().to_string(),
                credential,
            };
            let value = serde_json::to_value(identity).map_err(|_| identity_error())?;
            Ok((Some(value), Some(keys)))
        })
        .await?)
}

pub(super) async fn active(
    config: &ConfigService,
) -> Result<Option<(SecretKey, iroh::EndpointId)>> {
    Ok(keys(config, false)
        .await?
        .map(|keys| (keys.controller, keys.server.public())))
}

pub(super) async fn relay(config: &ConfigService) -> Result<(Option<String>, Option<String>)> {
    let configured = config.value("network", "relay_url").await?;
    let url = configured.value.as_str().unwrap_or_default().trim();
    if url.is_empty() {
        return Ok((None, None));
    }
    url.parse::<iroh::RelayUrl>()
        .map_err(|_| anyhow::anyhow!("WebDAV 中转地址无效"))?;
    let token = network::relay_token(config).await?;
    ensure!(!token.trim().is_empty(), "WebDAV 中转缺少已配置的令牌");
    Ok((Some(url.to_owned()), Some(token)))
}

pub(super) async fn private_root() -> Result<PathBuf> {
    let config = ConfigService::storage_path()?;
    let dir = config.parent().context("无法定位 services 私有配置目录")?;
    tokio::fs::create_dir_all(dir).await?;
    Ok(tokio::fs::canonicalize(dir).await?)
}

pub(super) async fn export(config: &ConfigService, value: &str) -> Result<String> {
    let path = super::config::absolute_path(value)?;
    let name = path.file_name().context("需要指定部署文件名")?;
    let private = private_root().await?;
    let parent = tokio::fs::canonicalize(path.parent().context("需要指定部署文件目录")?)
        .await
        .context("部署文件所在目录必须存在")?;
    ensure!(
        parent.starts_with(&private),
        "部署文件必须位于 services 私有配置目录内"
    );
    let path = parent.join(name);
    let (relay_url, relay_token) = relay(config).await?;
    let keys = keys(config, true)
        .await?
        .context("无法生成 WebDAV 节点身份")?;
    let node = keys.server.public().to_string();
    let seed = Zeroizing::new(keys.server.to_bytes());
    let mut secret_key = String::with_capacity(64);
    for byte in seed.iter() {
        use std::fmt::Write as _;
        write!(&mut secret_key, "{byte:02x}").expect("写入 String 不会失败");
    }
    let record = DeployConfig {
        secret_key,
        controller_id: keys.controller.public().to_string(),
        relay_url,
        relay_token,
    };
    let bytes =
        Zeroizing::new(serde_json::to_vec_pretty(&record).context("无法编码 WebDAV 部署文件")?);
    tokio::task::spawn_blocking(move || write_private(&path, &bytes))
        .await?
        .context("无法保存 WebDAV 部署文件")?;
    Ok(node)
}

fn write_private(target: &Path, bytes: &[u8]) -> Result<()> {
    let parent = target.parent().context("无法定位部署文件目录")?;
    let temporary = parent.join(format!(".webdav-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        match std::fs::hard_link(&temporary, target) {
            Ok(()) => File::open(parent)?.sync_all()?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let existing = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(target)?;
                let metadata = existing.metadata()?;
                ensure!(
                    metadata.is_file() && metadata.permissions().mode() & 0o777 == 0o600,
                    "同名文件必须是权限为 600 的普通部署文件"
                );
                let mut contents = Zeroizing::new(Vec::new());
                existing
                    .take(bytes.len() as u64 + 1)
                    .read_to_end(&mut contents)?;
                ensure!(
                    contents.as_slice() == bytes,
                    "同名文件已存在，请使用新的部署文件名"
                );
            }
            Err(error) => bail!(error),
        }
        Ok(())
    })();
    let removed = std::fs::remove_file(temporary);
    result?;
    Ok(removed?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deployment_files_are_private_idempotent_and_never_replace_an_existing_entry() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("deploy.json");
        write_private(&output, b"first").unwrap();
        assert_eq!(
            std::fs::metadata(&output).unwrap().permissions().mode() & 0o777,
            0o600
        );
        write_private(&output, b"first").unwrap();
        assert!(write_private(&output, b"second").is_err());
        let symlink = directory.path().join("alias");
        std::os::unix::fs::symlink(&output, &symlink).unwrap();
        assert!(write_private(&symlink, b"first").is_err());
        assert_eq!(std::fs::read(output).unwrap(), b"first");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
    }
}
