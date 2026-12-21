//! 手机端密码库：整库密文镜像 + rPGP 本地解密/加密 + 清单式增量同步。
//!
//! 安全边界：密文镜像可落盘；GPG 私钥经平台 HUKS 指纹门禁包裹后落盘（`key.enc`），
//! 解锁后的私钥材料仅存于密钥保险库 actor 线程内存中，绝不跨 NAPI 返回 ArkTS；
//! 密码条目和文件解密的明文均只交给内存调用方。

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{actor::Actor, error::ResponsError, service_proxy::ServiceProxy};

mod client;
mod crypto;
mod fields;
mod store;
mod sync;

pub use client::ExportedKey;
pub use fields::{OtpParameters, PasswordEntry, TotpCode};
pub use store::SyncReport;

/// 密钥状态机：内存已解锁 / HUKS 包裹已落盘待指纹解锁 / 尚未从电脑获取。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeyState {
    Unlocked,
    Wrapped,
    Absent,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct CreateEntryRequest {
    /// 相对路径，须以 `.gpg` 结尾，例如 `github.com.gpg` 或 `apple.com/汪键.gpg`。
    pub file: String,
    pub password: String,
    #[serde(default)]
    pub login: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// otpauth:// URI 或裸 base32 secret。
    #[serde(default)]
    pub otp: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

/// 待上传队列摘要，供界面展示同步角标与冲突提示。
/// creates 为本机新建条目数，overwrites 为编辑覆盖条目数（count = creates + overwrites）。
#[derive(Clone, Deserialize, Serialize)]
pub struct PendingSummary {
    pub count: usize,
    pub creates: usize,
    pub overwrites: usize,
    pub conflicts: Vec<String>,
}

/// 密钥保险库状态：仅 actor 线程可触碰。
struct VaultState {
    key: Option<crypto::VaultKey>,
}

#[derive(Clone)]
pub struct Password {
    proxy: Arc<ServiceProxy>,
    store: store::Store,
    vault: Actor<VaultState>,
    syncing: Arc<AtomicBool>,
}

impl Password {
    pub fn new(proxy: Arc<ServiceProxy>, root: PathBuf) -> Self {
        Self {
            proxy,
            store: store::Store::new(root),
            vault: Actor::start(VaultState { key: None }, "password-vault"),
            syncing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 执行一次增量同步（在线操作）。重复触发时直接拒绝，界面无需自行防抖。
    pub async fn sync(&self, endpoint: &str) -> Result<SyncReport, ResponsError> {
        if self
            .syncing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(sync::local_error("已有同步正在进行".into()));
        }
        let result = sync::run(&self.proxy, endpoint, &self.store).await;
        self.syncing.store(false, Ordering::Release);
        result
    }

    /// 请求电脑导出 GPG 私钥，由调用方选择密钥并执行平台门禁流程。
    pub async fn fetch_key(
        &self,
        endpoint: &str,
        passphrase: Option<&str>,
    ) -> Result<Vec<ExportedKey>, ResponsError> {
        client::export_keys(&self.proxy, endpoint, passphrase).await
    }

    /// 用 armor 私钥与口令解锁内存密钥库；回环验证口令正确性，失败返回中文原因。
    pub fn unlock_key(&self, armor: &str, passphrase: Option<&str>) -> Result<(), String> {
        let key = crypto::unlock(armor, passphrase)?;
        self.vault.call(move |state| state.key = Some(key));
        Ok(())
    }

    /// 清空内存私钥（退出/超时锁定时调用）。
    pub fn lock(&self) {
        self.vault.call(|state| state.key = None);
    }

    pub fn key_state(&self) -> KeyState {
        if self.vault.call(|state| state.key.is_some()) {
            KeyState::Unlocked
        } else if self.store.wrapped_key_exists() {
            KeyState::Wrapped
        } else {
            KeyState::Absent
        }
    }

    /// 已解锁私钥的主密钥指纹（大写十六进制），未解锁返回 None。
    pub fn key_fingerprint(&self) -> Option<String> {
        self.vault
            .call(|state| state.key.as_ref().map(|key| key.fingerprint.clone()))
    }

    /// 本地镜像中密码条目的相对路径（离线可用）。
    pub fn entries(&self) -> Result<Vec<String>, String> {
        Ok(self
            .store
            .list_mirror()
            .into_iter()
            .filter(|file| file.ends_with(".gpg"))
            .collect())
    }

    /// 读取并解密单个条目（离线可用，须已解锁私钥）。
    pub fn read_entry(&self, file: &str) -> Result<PasswordEntry, String> {
        client::validate_relative_path(file).map_err(|error| error.message().to_owned())?;
        let bytes = self
            .store
            .read_file(file)
            .map_err(|_| format!("本地镜像中没有 {file}，请先同步"))?;
        let content = self.vault.call(move |state| {
            let Some(key) = &state.key else {
                return Err("密钥尚未解锁".to_owned());
            };
            crypto::decrypt(key, &bytes)
        })?;
        Ok(fields::parse(file, &content))
    }

    /// 使用本机保险库解密任意 OpenPGP 文件，返回受限的内存缓冲区。
    pub fn decrypt_document(
        &self,
        ciphertext: Vec<u8>,
        limit: usize,
    ) -> Result<Zeroizing<Vec<u8>>, String> {
        self.vault.call(move |state| {
            let key = state.key.as_ref().ok_or("密钥尚未解锁")?;
            crypto::decrypt_document(key, &ciphertext, limit)
        })
    }

    /// 创建新条目：rPGP 加密为本地镜像文件并加入待上传队列；下次 sync 推送服务端。
    pub fn create_entry(&self, request: &CreateEntryRequest) -> Result<(), String> {
        let file = request.file.trim();
        client::validate_relative_path(file).map_err(|error| error.message().to_owned())?;
        if !file.ends_with(".gpg") {
            return Err("条目路径必须以 .gpg 结尾".into());
        }
        if self
            .store
            .mirror_path(file)
            .is_some_and(|path| path.exists())
        {
            return Err(format!("{file} 已存在，请换个名称"));
        }
        let mut pending = self.store.load_pending();
        if pending.iter().any(|item| item.file == file) {
            return Err(format!("{file} 已在待上传队列中"));
        }
        validate_password(&request.password)?;

        let content = compose_content(request);
        let recipients = self.store.load_manifest().recipients;
        let bytes = self.encrypt_content(&recipients, &content)?;

        self.store
            .write_file(file, &bytes)
            .map_err(|error| format!("写入本地镜像失败：{error}"))?;
        pending.push(store::PendingItem {
            file: file.to_owned(),
            sha256: sync::sha256_hex(&bytes),
            base_etag: None,
            conflict: false,
        });
        self.store
            .save_pending(&pending)
            .map_err(|error| format!("保存待上传队列失败：{error}"))?;
        Ok(())
    }

    /// 编辑既有条目：请求字段与创建同构，界面用旧值预填全部字段后提交，
    /// 未识别行经 notes 原样带回（parse 时已并入 notes）。
    /// 流程：解密旧密文验证可读 → 新内容重新加密覆盖镜像 → 携带基线 ETag 入待上传队列，
    /// 下次 sync 以 If-Match 条件覆盖上传，两端并发编辑时由服务端 412 暴露冲突。
    pub fn update_entry(&self, request: &CreateEntryRequest) -> Result<PasswordEntry, String> {
        let file = request.file.trim();
        if !file.ends_with(".gpg") {
            return Err("条目路径必须以 .gpg 结尾".into());
        }
        // 路径校验、镜像存在性与解密验证一步完成
        self.read_entry(file)?;
        validate_password(&request.password)?;

        let manifest = self.store.load_manifest();
        let base_etag = manifest.files.get(file).map(|meta| meta.sha256.clone());
        let content = compose_content(request);
        let bytes = self.encrypt_content(&manifest.recipients, &content)?;

        self.store
            .write_file(file, &bytes)
            .map_err(|error| format!("写入本地镜像失败：{error}"))?;
        let mut pending = self.store.load_pending();
        match pending.iter_mut().find(|item| item.file == file) {
            // 待上传条目被再次编辑：刷新密文摘要并清除冲突标记，基线 ETag 保持不变
            Some(item) => {
                item.sha256 = sync::sha256_hex(&bytes);
                item.conflict = false;
            }
            None => pending.push(store::PendingItem {
                file: file.to_owned(),
                sha256: sync::sha256_hex(&bytes),
                base_etag,
                conflict: false,
            }),
        }
        self.store
            .save_pending(&pending)
            .map_err(|error| format!("保存待上传队列失败：{error}"))?;
        Ok(fields::parse(file, &content))
    }

    pub fn pending(&self) -> PendingSummary {
        let items = self.store.load_pending();
        PendingSummary {
            count: items.len(),
            creates: items.iter().filter(|item| item.base_etag.is_none()).count(),
            overwrites: items.iter().filter(|item| item.base_etag.is_some()).count(),
            conflicts: items
                .iter()
                .filter(|item| item.conflict)
                .map(|item| item.file.clone())
                .collect(),
        }
    }

    /// 放弃冲突条目：从待上传队列移除并删除本地镜像，下次同步拉回服务端版本。
    pub fn discard_pending(&self, file: &str) -> Result<(), String> {
        let mut items = self.store.load_pending();
        let before = items.len();
        items.retain(|item| item.file != file);
        if items.len() == before {
            return Err(format!("{file} 不在待上传队列中"));
        }
        self.store
            .save_pending(&items)
            .map_err(|error| format!("保存待上传队列失败：{error}"))?;
        self.store
            .remove_file(file)
            .map_err(|error| format!("清理本地镜像失败：{error}"))?;
        Ok(())
    }

    /// 生成 TOTP 验证码（离线可用）；算法不支持或参数无效返回 None。
    pub fn totp_code(&self, params: &OtpParameters, now_ms: u64) -> Option<TotpCode> {
        fields::totp(params, now_ms)
    }

    /// 用已解锁私钥加密明文（actor 线程内执行，密钥不出保险库）。
    fn encrypt_content(&self, recipients: &[String], content: &str) -> Result<Vec<u8>, String> {
        let recipients = recipients.to_vec();
        let content = content.to_owned();
        self.vault.call(move |state| {
            let Some(key) = &state.key else {
                return Err("密钥尚未解锁".to_owned());
            };
            crypto::encrypt(key, &recipients, &content)
        })
    }
}

/// 密码字段校验：非空且不含换行或控制字符（保证 pass 首行格式可逆）。
fn validate_password(password: &str) -> Result<(), String> {
    if password.is_empty()
        || password
            .chars()
            .any(|character| character == '\n' || character == '\r' || character.is_control())
    {
        return Err("密码不能为空，且不能包含换行或控制字符".into());
    }
    Ok(())
}

/// 组装 pass 风格明文：首行密码，其后 `key: value` 字段行，末尾备注。
fn compose_content(request: &CreateEntryRequest) -> String {
    let mut content = String::new();
    content.push_str(&request.password);
    content.push('\n');
    if let Some(login) = request
        .login
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        content.push_str(&format!("login: {login}\n"));
    }
    if let Some(url) = request
        .url
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        content.push_str(&format!("url: {url}\n"));
    }
    if let Some(otp) = request
        .otp
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        content.push_str(&format!("otp: {otp}\n"));
    }
    if let Some(notes) = request
        .notes
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        content.push_str(notes.trim_end());
        content.push('\n');
    }
    content
}

#[cfg(test)]
mod tests {
    use crate::network::Network;

    use super::*;

    const TEST_KEY_ARMOR: &str = include_str!("testdata/test_secret_key.asc");

    /// 本组用例只走离线本地路径（vault/store），proxy 传一个未配置的实例即可。
    fn temp_password() -> (tempfile::TempDir, Password) {
        let directory = tempfile::tempdir().unwrap();
        let proxy = ServiceProxy::new(Arc::new(Network::new()), tokio::runtime::Handle::current());
        let password = Password::new(proxy, directory.path().to_path_buf());
        password
            .unlock_key(TEST_KEY_ARMOR, None)
            .expect("测试私钥应解锁");
        (directory, password)
    }

    #[tokio::test]
    async fn create_then_read_roundtrip() {
        let (_guard, password) = temp_password();
        assert_eq!(password.key_state(), KeyState::Unlocked);

        password
            .create_entry(&CreateEntryRequest {
                file: "apple.com/汪键.gpg".into(),
                password: "hunter2".into(),
                login: Some("loki".into()),
                url: Some("https://apple.com".into()),
                otp: None,
                notes: Some("备注一行".into()),
            })
            .expect("创建应成功");

        // 创建后进入待上传队列，且本地镜像可读
        let pending = password.pending();
        assert_eq!(pending.count, 1);
        assert!(pending.conflicts.is_empty());
        // 兼容旧镜像中的收件人文件，不把它当成密码条目展示。
        password.store.write_file(".gpg-id", b"recipient").unwrap();
        assert_eq!(
            password.entries().unwrap(),
            vec!["apple.com/汪键.gpg".to_owned()]
        );

        let entry = password
            .read_entry("apple.com/汪键.gpg")
            .expect("解密应成功");
        assert_eq!(entry.password, "hunter2");
        assert_eq!(entry.login.as_deref(), Some("loki"));
        assert_eq!(entry.url.as_deref(), Some("https://apple.com"));
        assert_eq!(entry.notes, "备注一行");
    }

    #[tokio::test]
    async fn create_rejects_duplicates_and_bad_input() {
        let (_guard, password) = temp_password();
        let base = CreateEntryRequest {
            file: "a.gpg".into(),
            password: "pw".into(),
            login: None,
            url: None,
            otp: None,
            notes: None,
        };
        password.create_entry(&base).unwrap();
        assert!(password.create_entry(&base).is_err()); // 已在 pending
        assert!(
            password
                .create_entry(&CreateEntryRequest {
                    file: "../esc.gpg".into(),
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            password
                .create_entry(&CreateEntryRequest {
                    file: "b.txt".into(),
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            password
                .create_entry(&CreateEntryRequest {
                    password: "a\nb".into(),
                    file: "c.gpg".into(),
                    ..base.clone()
                })
                .is_err()
        );
    }

    #[tokio::test]
    async fn read_entry_requires_unlock() {
        let (_guard, password) = temp_password();
        password
            .create_entry(&CreateEntryRequest {
                file: "a.gpg".into(),
                password: "pw".into(),
                login: None,
                url: None,
                otp: None,
                notes: None,
            })
            .unwrap();
        password.lock();
        // 锁后无 key.enc（测试目录里不存在）→ absent
        assert_eq!(password.key_state(), KeyState::Absent);
        assert!(password.read_entry("a.gpg").is_err());
    }

    #[tokio::test]
    async fn discard_pending_restores_server_view() {
        let (_guard, password) = temp_password();
        password
            .create_entry(&CreateEntryRequest {
                file: "a.gpg".into(),
                password: "pw".into(),
                login: None,
                url: None,
                otp: None,
                notes: None,
            })
            .unwrap();
        password.discard_pending("a.gpg").unwrap();
        assert_eq!(password.pending().count, 0);
        assert!(password.entries().unwrap().is_empty());
        assert!(password.discard_pending("a.gpg").is_err());
    }

    #[tokio::test]
    async fn update_entry_overwrites_and_queues_with_base_etag() {
        let (_guard, password) = temp_password();
        // 模拟一次已完成同步的条目：镜像有密文、manifest 有记录、pending 队列为空
        password
            .create_entry(&CreateEntryRequest {
                file: "a.gpg".into(),
                password: "old".into(),
                login: Some("loki".into()),
                url: None,
                otp: None,
                notes: None,
            })
            .unwrap();
        let bytes = password.store.read_file("a.gpg").unwrap();
        let sha = sync::sha256_hex(&bytes);
        password
            .store
            .save_manifest(&store::LocalManifest {
                generated_at: 1,
                recipients: vec![],
                files: [(
                    "a.gpg".to_owned(),
                    store::FileMeta {
                        sha256: sha.clone(),
                        size: bytes.len() as u64,
                    },
                )]
                .into(),
            })
            .unwrap();
        password.store.save_pending(&[]).unwrap();

        let updated = password
            .update_entry(&CreateEntryRequest {
                file: "a.gpg".into(),
                password: "new".into(),
                login: Some("loki".into()),
                url: None,
                otp: None,
                notes: Some("备注".into()),
            })
            .unwrap();

        let entry = password.read_entry("a.gpg").unwrap();
        assert_eq!(
            serde_json::to_value(updated).unwrap(),
            serde_json::to_value(&entry).unwrap()
        );
        assert_eq!(entry.password, "new");
        assert_eq!(entry.login.as_deref(), Some("loki"));
        assert_eq!(entry.notes, "备注");
        let summary = password.pending();
        assert_eq!(
            (summary.count, summary.creates, summary.overwrites),
            (1, 0, 1)
        );
        // 基线 ETag 为编辑时的服务端清单值，供 sync 以 If-Match 覆盖上传
        assert_eq!(
            password.store.load_pending()[0].base_etag.as_deref(),
            Some(sha.as_str())
        );

        // 待上传期间再次编辑：基线不变，摘要刷新，队列仍一条
        password
            .update_entry(&CreateEntryRequest {
                file: "a.gpg".into(),
                password: "newer".into(),
                login: None,
                url: None,
                otp: None,
                notes: None,
            })
            .unwrap();
        let summary = password.pending();
        assert_eq!((summary.count, summary.overwrites), (1, 1));
        assert_eq!(
            password.store.load_pending()[0].base_etag.as_deref(),
            Some(sha.as_str())
        );
        assert_eq!(password.read_entry("a.gpg").unwrap().password, "newer");
    }

    #[tokio::test]
    async fn update_before_first_upload_stays_create() {
        let (_guard, password) = temp_password();
        let request = CreateEntryRequest {
            file: "a.gpg".into(),
            password: "v1".into(),
            login: None,
            url: None,
            otp: None,
            notes: None,
        };
        password.create_entry(&request).unwrap();
        password
            .update_entry(&CreateEntryRequest {
                password: "v2".into(),
                ..request
            })
            .unwrap();
        // 从未上传过的条目再编辑仍是新建语义（If-None-Match: *）
        let summary = password.pending();
        assert_eq!(
            (summary.count, summary.creates, summary.overwrites),
            (1, 1, 0)
        );
        assert!(password.store.load_pending()[0].base_etag.is_none());
        assert_eq!(password.read_entry("a.gpg").unwrap().password, "v2");
    }

    #[tokio::test]
    async fn update_rejects_missing_or_bad_input() {
        let (_guard, password) = temp_password();
        let base = CreateEntryRequest {
            file: "a.gpg".into(),
            password: "pw".into(),
            login: None,
            url: None,
            otp: None,
            notes: None,
        };
        // 镜像中不存在
        assert!(password.update_entry(&base).is_err());
        password.create_entry(&base).unwrap();
        // 空密码与非 .gpg 路径拒绝
        assert!(
            password
                .update_entry(&CreateEntryRequest {
                    password: String::new(),
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            password
                .update_entry(&CreateEntryRequest {
                    file: "a.txt".into(),
                    ..base.clone()
                })
                .is_err()
        );
        // 锁定后拒绝编辑
        password.lock();
        assert!(password.update_entry(&base).is_err());
    }

    #[test]
    fn compose_content_layout() {
        let content = compose_content(&CreateEntryRequest {
            file: "a.gpg".into(),
            password: "pw".into(),
            login: Some("loki".into()),
            url: None,
            otp: Some("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQ".into()),
            notes: Some("多行\n备注".into()),
        });
        assert_eq!(
            content,
            "pw\nlogin: loki\notp: otpauth://totp/x?secret=GEZDGNBVGY3TQOJQ\n多行\n备注\n"
        );
    }
}
