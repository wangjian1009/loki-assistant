use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use loki_service_proxy::{
    password::{
        CreateEntryRequest, KeyState, Password as Vault, PasswordEntry, PendingSummary, SyncReport,
    },
    service_proxy::ServiceProxy,
};
use serde::Deserialize;

use crate::actor::Actor;

mod catalog;
#[cfg(target_env = "ohos")]
pub(crate) mod gpg;
#[cfg(target_env = "ohos")]
mod key;

pub use catalog::{Catalog, MatchRow};

#[derive(Deserialize)]
pub struct NewPasswordEntry {
    directory: String,
    name: String,
    password: String,
    login: Option<String>,
    url: Option<String>,
    otp: Option<String>,
    notes: Option<String>,
}

#[derive(Clone)]
struct EntrySummary {
    login: Option<String>,
    otp: bool,
}

impl From<&PasswordEntry> for EntrySummary {
    fn from(entry: &PasswordEntry) -> Self {
        Self {
            login: entry.login.clone().filter(|login| !login.is_empty()),
            otp: entry.otp.is_some(),
        }
    }
}

#[derive(Clone)]
pub struct Password {
    vault: Vault,
    summaries: Arc<Actor<BTreeMap<String, EntrySummary>>>,
}

impl Password {
    pub(crate) fn new(proxy: Arc<ServiceProxy>, directory: PathBuf) -> Self {
        Self {
            vault: Vault::new(proxy, directory),
            summaries: Arc::new(
                Actor::start("password-catalog", BTreeMap::new()).expect("无法创建密码库状态任务"),
            ),
        }
    }

    pub fn key_state(&self) -> KeyState {
        self.vault.key_state()
    }

    pub fn unlock_key(&self, armor: &str, passphrase: Option<&str>) -> Result<(), String> {
        self.vault.unlock_key(armor, passphrase)
    }

    pub fn lock(&self) {
        self.vault.lock();
        self.summaries.call(BTreeMap::clear);
    }

    pub fn key_fingerprint(&self) -> Option<String> {
        self.vault.key_fingerprint()
    }

    pub fn entries(&self) -> Result<Vec<String>, String> {
        self.vault.entries()
    }

    pub async fn sync(
        &self,
        endpoint: &str,
    ) -> Result<SyncReport, loki_service_proxy::error::ResponsError> {
        let report = self.vault.sync(endpoint).await?;
        if report.downloaded > 0 || report.deleted > 0 {
            self.summaries.call(BTreeMap::clear);
        }
        Ok(report)
    }

    pub fn browse(&self, directory: &str, query: &str) -> Result<Catalog, String> {
        let entries = self.entries()?;
        let summaries = self.summaries.call(|summaries| summaries.clone());
        Ok(catalog::browse(&entries, &summaries, directory, query))
    }

    pub fn matches(&self, application: &str) -> Result<Vec<MatchRow>, String> {
        let entries = self.entries()?;
        let summaries = self.summaries.call(|summaries| summaries.clone());
        Ok(catalog::matches(&entries, &summaries, application))
    }

    pub fn read_entry(&self, file: &str) -> Result<PasswordEntry, String> {
        let entry = self.vault.read_entry(file)?;
        self.remember_summary(&entry);
        Ok(entry)
    }

    pub fn create_entry(&self, request: NewPasswordEntry) -> Result<(), String> {
        let name = request.name.trim();
        if name.is_empty() || request.password.is_empty() {
            return Err("请填写名称和密码".into());
        }
        let file = if request.directory.is_empty() {
            format!("{name}.gpg")
        } else {
            format!("{}/{name}.gpg", request.directory)
        };
        self.vault.create_entry(&CreateEntryRequest {
            file,
            password: request.password,
            login: request.login,
            url: request.url,
            otp: request.otp,
            notes: request.notes,
        })
    }

    pub fn update_entry(&self, request: &CreateEntryRequest) -> Result<PasswordEntry, String> {
        let entry = self.vault.update_entry(request)?;
        self.remember_summary(&entry);
        Ok(entry)
    }

    pub fn pending(&self) -> PendingSummary {
        self.vault.pending()
    }

    pub fn discard_pending(&self, file: &str) -> Result<(), String> {
        self.vault.discard_pending(file)?;
        let file = file.to_owned();
        self.summaries.call(move |summaries| {
            summaries.remove(&file);
        });
        Ok(())
    }

    pub fn totp_code(
        &self,
        otp: &loki_service_proxy::password::OtpParameters,
        now_ms: f64,
    ) -> Result<Option<loki_service_proxy::password::TotpCode>, String> {
        if !now_ms.is_finite() || now_ms < 0.0 {
            return Err("时间戳须为非负数".into());
        }
        Ok(self.vault.totp_code(otp, now_ms as u64))
    }

    fn remember_summary(&self, entry: &PasswordEntry) {
        let summary = EntrySummary::from(entry);
        let file = entry.file.clone();
        self.summaries.call(move |summaries| {
            summaries.insert(file, summary);
        });
    }
}
