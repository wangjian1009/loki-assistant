use std::time::Duration;

use loki_service_proxy::error::ResponsError;
use serde::Serialize;

use super::Password;

const EXPORT_DELAY: Duration = Duration::from_secs(3);
const EXPORT_RETRIES: u32 = 40;

#[derive(Serialize)]
pub(crate) struct KeyMaterial {
    armor: String,
    passphrase: Option<String>,
}

impl Password {
    /// 等待电脑完成导出，选择能解锁的私钥，并将包裹材料交给平台门禁。
    pub(crate) async fn fetch_key(
        &self,
        endpoint: String,
        passphrase: Option<String>,
        pending: impl FnOnce(),
    ) -> Result<KeyMaterial, String> {
        let mut pending = Some(pending);
        let mut retries = 0;
        let keys = loop {
            match self.vault.fetch_key(&endpoint, passphrase.as_deref()).await {
                Ok(keys) => break keys,
                Err(ResponsError::Services(error)) if error.code == "password-key-exporting" => {
                    if retries == EXPORT_RETRIES {
                        return Err("电脑端导出超时，请重试".into());
                    }
                    if let Some(pending) = pending.take() {
                        pending();
                    }
                    retries += 1;
                    tokio::time::sleep(EXPORT_DELAY).await;
                }
                Err(error) => return Err(error.message().to_owned()),
            }
        };
        let vault = self.vault.clone();
        tokio::task::spawn_blocking(move || {
            keys.into_iter()
                .find(|key| vault.unlock_key(&key.armor, passphrase.as_deref()).is_ok())
                .map(|key| KeyMaterial {
                    armor: key.armor,
                    passphrase,
                })
                .ok_or_else(|| "口令无法解锁私钥，请检查后重试".into())
        })
        .await
        .map_err(|_| "无法完成私钥解锁".to_owned())?
    }
}
