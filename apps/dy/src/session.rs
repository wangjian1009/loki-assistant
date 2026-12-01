#[cfg(not(target_os = "macos"))]
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Session {
    pub token: String,
    pub device_id: String,
}

#[cfg(target_os = "macos")]
mod keychain {
    use anyhow::{Context, Result};
    use security_framework::{
        base::Error,
        passwords::{delete_generic_password, get_generic_password, set_generic_password},
    };

    use super::Session;

    // 沿用原 Keychain 服务标识，以便改名后继续读取已保存的会话。
    const SERVICE: &str = "cc.loki-assistant.dy-max";
    const ACCOUNT: &str = "session";
    const ITEM_NOT_FOUND: i32 = -25300;

    fn missing(error: &Error) -> bool {
        error.code() == ITEM_NOT_FOUND
    }

    impl Session {
        pub fn load() -> Result<Option<Self>> {
            match get_generic_password(SERVICE, ACCOUNT) {
                Ok(data) => serde_json::from_slice(&data).context("无法读取保存的登录会话"),
                Err(error) if missing(&error) => Ok(None),
                Err(error) => Err(error).context("无法读取 macOS Keychain"),
            }
        }

        pub fn save(&self) -> Result<()> {
            let value = serde_json::to_vec(self)?;
            set_generic_password(SERVICE, ACCOUNT, &value)
                .context("无法保存登录会话到 macOS Keychain")
        }

        pub fn delete() -> Result<()> {
            match delete_generic_password(SERVICE, ACCOUNT) {
                Ok(()) => Ok(()),
                Err(error) if missing(&error) => Ok(()),
                Err(error) => Err(error).context("无法从 macOS Keychain 删除登录会话"),
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl Session {
    pub fn load() -> Result<Option<Self>> {
        anyhow::bail!("登录会话需要 macOS Keychain")
    }

    pub fn save(&self) -> Result<()> {
        anyhow::bail!("登录会话需要 macOS Keychain")
    }

    pub fn delete() -> Result<()> {
        anyhow::bail!("登录会话需要 macOS Keychain")
    }
}
