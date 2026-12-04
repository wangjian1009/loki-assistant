use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsString,
    fmt::Debug,
    fs::{self, DirBuilder, OpenOptions},
    future::Future,
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::{
    export::{EXPORT_WAIT, ExportMessage, ExportVault, SharedKeys},
    payload,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    sync::{mpsc, oneshot},
    time::timeout,
};
use zeroize::Zeroizing;

use crate::process::{Process, WeakProcess};

use crate::modules::config::{executable, model::ExecutableMetadata};
use crate::modules::notification::NotificationService;

pub(crate) const SYSTEM_PASSWORD_PREFIX: &str = "loki-assistant/network/";
pub(crate) const WEBDAV_PASSWORD_PREFIX: &str = "loki-assistant/webdav/";

#[derive(Debug)]
pub(crate) struct PasswordEnvironment {
    pub(crate) program: String,
    pub(crate) store: PathBuf,
    pub(crate) recipients: Vec<String>,
    pub(crate) signing_keys: Vec<String>,
    options: Vec<String>,
}

impl PasswordEnvironment {
    pub(crate) fn from_env() -> Result<Self, PasswordError> {
        let paths = std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
            .unwrap_or_default();
        let program = executable::find(
            &ExecutableMetadata {
                default_program: "gpg".into(),
                search_paths: vec!["/opt/homebrew/bin".into(), "/usr/local/bin".into()],
            },
            &paths,
        )
        .ok_or(PasswordError::Process)?;
        let store = Self::store_from_env()?;
        let mut environment = Self::new(program, store);
        environment.recipients = env_words("PASSWORD_STORE_KEY");
        environment.signing_keys = env_words("PASSWORD_STORE_SIGNING_KEY");
        environment.options = env_words("PASSWORD_STORE_GPG_OPTS");
        Ok(environment)
    }

    pub(crate) fn store_from_env() -> Result<PathBuf, PasswordError> {
        store_path(
            std::env::var_os("PASSWORD_STORE_DIR"),
            std::env::var_os("HOME"),
        )
    }

    pub(crate) fn new(program: String, store: PathBuf) -> Self {
        Self {
            program,
            store,
            recipients: Vec::new(),
            signing_keys: Vec::new(),
            options: Vec::new(),
        }
    }
}

pub(super) fn store_path(
    store: Option<OsString>,
    home: Option<OsString>,
) -> Result<PathBuf, PasswordError> {
    let store = store
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".password-store"))
        })
        .ok_or(PasswordError::NotConfigured)?;
    std::path::absolute(store).map_err(|_| PasswordError::StoreUnavailable)
}

fn env_words(key: &str) -> Vec<String> {
    std::env::var(key)
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

pub(crate) type CommandFuture<'a> =
    Pin<Box<dyn Future<Output = Result<CommandOutput, PasswordError>> + Send + 'a>>;

pub(crate) trait CommandRunner: Debug + Send + Sync {
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        input: Option<&'a [u8]>,
    ) -> CommandFuture<'a>;
}

// 不派生 Debug，避免诊断输出包含解密结果。
pub(crate) struct CommandOutput {
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct ProcessCommandRunner;

impl CommandRunner for ProcessCommandRunner {
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        input: Option<&'a [u8]>,
    ) -> CommandFuture<'a> {
        Box::pin(async move {
            let mut child = Command::new(program)
                .args(args)
                .env("LC_ALL", "C")
                .stdin(if input.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| PasswordError::Process)?;
            let stdin = child.stdin.take();
            let write = async move {
                if let (Some(mut stdin), Some(input)) = (stdin, input) {
                    stdin.write_all(input).await?;
                }
                Ok::<_, std::io::Error>(())
            };
            let (output, written) = tokio::join!(child.wait_with_output(), write);
            let output = output.map_err(|_| PasswordError::Process)?;
            if output.status.success() {
                written.map_err(|_| PasswordError::Process)?;
            }
            Ok(CommandOutput {
                status: output.status.code(),
                stdout: output.stdout,
            })
        })
    }
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum PasswordError {
    #[error("请求格式无效，请按接口约定提供查询参数。")]
    InvalidRequest,
    #[error("无法从服务启动环境确定密码库。")]
    NotConfigured,
    #[error("本地密码库不可用，请检查目录和访问权限。")]
    StoreUnavailable,
    #[error("密码条目不存在。")]
    EntryNotFound,
    #[error("file 必须是密码库内的相对 .gpg 文件路径，不允许路径穿越、隐藏路径或库外符号链接。")]
    InvalidPath,
    #[error("无法运行 GPG，请检查可执行程序及其依赖。")]
    Process,
    #[error("GPG 执行失败（退出码 {status:?}），请检查 GPG agent 和密钥权限。")]
    CommandFailed { status: Option<i32> },
    #[error("GPG 操作超时，请检查 GPG agent 或 pinentry。")]
    Timeout,
    #[error("密码条目解密后不是有效的 UTF-8 内容。")]
    InvalidOutput,
    #[error("无法确定或验证密码条目的 GPG 收件人。")]
    Recipients,
    #[error("同步目标已在电脑端变化，请重新获取清单后重试。")]
    SyncConflict,
    #[error("收件人的 GPG 私钥不存在或无法导出。")]
    KeyNotFound,
    #[error("密钥导出中，请在电脑端完成口令输入后稍候重试。")]
    ExportInProgress,
}

impl PasswordError {
    /// 稳定错误码：HTTP 错误外壳与导出失败日志共用，避免两处维护。
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid-request",
            Self::NotConfigured => "password-not-configured",
            Self::StoreUnavailable | Self::Recipients => "password-store-unavailable",
            Self::EntryNotFound => "password-entry-not-found",
            Self::InvalidPath => "invalid-password-path",
            Self::SyncConflict => "password-sync-conflict",
            Self::KeyNotFound => "password-key-not-found",
            Self::ExportInProgress => "password-key-exporting",
            Self::Process => "pass-unavailable",
            Self::CommandFailed { .. } => "pass-command-failed",
            Self::Timeout => "pass-timeout",
            Self::InvalidOutput => "invalid-pass-response",
        }
    }
}

/// 同步上传解码后的密文上限。
pub(crate) const SYNC_UPLOAD_LIMIT: usize = 64 * 1024;

/// manifest 中的单个可同步文件。
pub(crate) struct SyncEntry {
    pub(crate) path: String,
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

/// 密文库同步清单数据。
pub(crate) struct SyncManifest {
    pub(crate) generated_at: u64,
    pub(crate) recipients: Vec<String>,
    pub(crate) files: Vec<SyncEntry>,
}

// 不派生 Debug，避免诊断输出包含密文数据。
pub(crate) struct SyncFile {
    pub(crate) sha256: String,
    pub(crate) size: u64,
    pub(crate) data_base64: String,
}

/// 条件写入结果；created 表示写入前目标不存在。
pub(crate) struct SyncWriteOutcome {
    pub(crate) sha256: String,
    pub(crate) size: u64,
    pub(crate) created: bool,
}

// 不派生 Debug，避免诊断输出包含私钥 armor；armor 以 Zeroizing 持有，
// Drop 时擦除内存。
pub(crate) struct ExportedSecretKey {
    pub(crate) fingerprint: String,
    pub(crate) armor: Zeroizing<String>,
}

#[derive(Debug)]
pub struct PasswordService {
    store: Arc<Store>,
    agent: Process<SessionKeys>,
    writers: Process<HashMap<String, WeakProcess<()>>>,
    exporter: mpsc::UnboundedSender<ExportMessage>,
}

#[derive(Debug)]
pub(super) struct Store {
    environment: Option<PasswordEnvironment>,
    runner: Arc<dyn CommandRunner>,
    timeout: Duration,
    #[cfg(test)]
    fixture_payload: bool,
}

struct SessionKey {
    algorithm: u8,
    bytes: Zeroizing<Vec<u8>>,
}

#[derive(Default)]
struct SessionKeys {
    keys: VecDeque<([u8; 32], Instant, Arc<SessionKey>)>,
}

impl SessionKeys {
    async fn key(
        &mut self,
        store: &Store,
        snapshot: &CiphertextSnapshot,
    ) -> Result<Arc<SessionKey>, PasswordError> {
        self.keys.retain(|(_, expiry, _)| *expiry > Instant::now());
        if let Some(index) = self
            .keys
            .iter()
            .position(|(hash, _, _)| *hash == snapshot.digest)
        {
            let entry = self.keys.remove(index).expect("已找到会话密钥");
            let key = entry.2.clone();
            self.keys.push_back(entry);
            return Ok(key);
        }

        let key = Arc::new(store.session_key(snapshot).await?);
        if self.keys.len() == 64 {
            self.keys.pop_front();
        }
        self.keys.push_back((
            snapshot.digest,
            Instant::now() + Duration::from_secs(300),
            key.clone(),
        ));
        Ok(key)
    }
}

// gpg-agent 和 Rust 解密任务读取同一份密文。
struct CiphertextSnapshot {
    directory: PathBuf,
    digest: [u8; 32],
}

impl CiphertextSnapshot {
    fn create(source: &Path) -> Result<Self, PasswordError> {
        let directory = std::env::temp_dir().join(format!("loki-gpg-{}", uuid::Uuid::new_v4()));
        DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(|_| PasswordError::StoreUnavailable)?;
        let mut snapshot = Self {
            directory,
            digest: [0; 32],
        };
        let mut ciphertext = fs::File::open(source).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                PasswordError::EntryNotFound
            } else {
                PasswordError::StoreUnavailable
            }
        })?;
        let mut copy = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(snapshot.file())
            .map_err(|_| PasswordError::StoreUnavailable)?;
        let mut digest = Sha256::new();
        let mut buffer = [0; 16384];
        loop {
            let size = ciphertext
                .read(&mut buffer)
                .map_err(|_| PasswordError::StoreUnavailable)?;
            if size == 0 {
                break;
            }
            digest.update(&buffer[..size]);
            copy.write_all(&buffer[..size])
                .map_err(|_| PasswordError::StoreUnavailable)?;
        }
        snapshot.digest = digest.finalize().into();
        Ok(snapshot)
    }

    fn file(&self) -> PathBuf {
        self.directory.join("entry.gpg")
    }
}

impl Drop for CiphertextSnapshot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

impl PasswordService {
    pub(crate) fn new(
        environment: Option<PasswordEnvironment>,
        notification: Arc<NotificationService>,
    ) -> Self {
        Self::with_runner(
            environment,
            Arc::new(ProcessCommandRunner),
            Duration::from_secs(30),
            notification,
        )
    }

    pub(crate) fn with_runner(
        environment: Option<PasswordEnvironment>,
        runner: Arc<dyn CommandRunner>,
        timeout: Duration,
        notification: Arc<NotificationService>,
    ) -> Self {
        Self::from_store(
            Store {
                environment,
                runner,
                timeout,
                #[cfg(test)]
                fixture_payload: false,
            },
            notification,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_fixture_runner(
        environment: Option<PasswordEnvironment>,
        runner: Arc<dyn CommandRunner>,
        timeout: Duration,
        notification: Arc<NotificationService>,
    ) -> Self {
        Self::from_store(
            Store {
                environment,
                runner,
                timeout,
                fixture_payload: true,
            },
            notification,
        )
    }

    fn from_store(store: Store, notification: Arc<NotificationService>) -> Self {
        let store = Arc::new(store);
        Self {
            exporter: ExportVault::start(Arc::clone(&store), notification),
            store,
            agent: Process::start(SessionKeys::default()),
            writers: Process::start(HashMap::new()),
        }
    }

    async fn writer(&self, file: &str) -> Result<Process<()>, PasswordError> {
        validate_file(file)?;
        // 普通文件路径以写入规则校验，拒绝目录别名和符号链接。
        let file = file.to_owned();
        Ok(self
            .writers
            .call(move |writers| {
                writers.retain(|_, writer| writer.upgrade().is_some());
                if let Some(writer) = writers.get(&file).and_then(WeakProcess::upgrade) {
                    return writer;
                }
                let writer = Process::start(());
                writers.insert(file, writer.downgrade());
                writer
            })
            .await)
    }

    pub(crate) async fn save(&self, file: &str, secret: &str) -> Result<(), PasswordError> {
        let writer = self.writer(file).await?;
        let store = self.store.clone();
        let (file, secret) = (file.to_owned(), secret.to_owned());
        let keep_alive = writer.clone();
        writer
            .run(async move {
                let _writer = keep_alive;
                store.save(&file, &secret).await
            })
            .await
    }

    pub(crate) async fn save_multiline(
        &self,
        file: &str,
        contents: &str,
    ) -> Result<(), PasswordError> {
        let writer = self.writer(file).await?;
        let store = self.store.clone();
        let (file, contents) = (file.to_owned(), contents.to_owned());
        let keep_alive = writer.clone();
        writer
            .run(async move {
                let _writer = keep_alive;
                store.save_multiline(&file, &contents).await
            })
            .await
    }

    pub(crate) async fn remove(&self, file: &str) -> Result<(), PasswordError> {
        let writer = self.writer(file).await?;
        let store = self.store.clone();
        let file = file.to_owned();
        let keep_alive = writer.clone();
        writer
            .run(async move {
                let _writer = keep_alive;
                store.remove(&file).await
            })
            .await
    }

    pub async fn entries(&self, query: &str) -> Result<Vec<String>, PasswordError> {
        self.store.entries(query).await
    }

    pub async fn fetch(&self, file: &str) -> Result<String, PasswordError> {
        self.fetch_entry(file, false).await
    }

    pub(super) async fn fetch_public(&self, file: &str) -> Result<String, PasswordError> {
        self.fetch_entry(file, true).await
    }

    async fn fetch_entry(&self, file: &str, public: bool) -> Result<String, PasswordError> {
        let snapshot = Arc::new(self.store.snapshot(file, public).await?);
        let store = self.store.clone();
        let agent_snapshot = snapshot.clone();
        let key = self
            .agent
            .with(move |keys| Box::pin(async move { keys.key(&store, &agent_snapshot).await }))
            .await?;
        #[cfg(test)]
        if self.store.fixture_payload {
            return self.store.decrypt_fixture(&snapshot).await;
        }
        tokio::task::spawn_blocking(move || {
            payload::decrypt(&snapshot.file(), key.algorithm, key.bytes.as_slice())
                .map_err(|_| PasswordError::InvalidOutput)
        })
        .await
        .map_err(|_| PasswordError::InvalidOutput)?
    }

    pub(crate) async fn missing_entries(
        &self,
        paths: HashSet<String>,
    ) -> Result<HashSet<String>, PasswordError> {
        self.store.missing_entries(paths).await
    }

    pub(crate) async fn sync_manifest(&self) -> Result<SyncManifest, PasswordError> {
        self.store.sync_manifest().await
    }

    pub(crate) async fn sync_read(&self, file: &str) -> Result<SyncFile, PasswordError> {
        self.store.sync_read(file).await
    }

    /// 条件写入密文：仅允许 `*.gpg` 路径，按路径排队后原子写入。
    pub(crate) async fn sync_write(
        &self,
        file: &str,
        ciphertext: &[u8],
        if_none_match: bool,
        if_match: Option<&str>,
    ) -> Result<SyncWriteOutcome, PasswordError> {
        if if_none_match && if_match.is_some() {
            return Err(PasswordError::InvalidRequest);
        }
        if ciphertext.len() > SYNC_UPLOAD_LIMIT {
            return Err(PasswordError::InvalidRequest);
        }
        // validate_file 只接受 .gpg 路径，.gpg-id 等收件人文件留在电脑端维护。
        validate_file(file)?;
        if internal_relative(Path::new(file)) {
            return Err(PasswordError::InvalidPath);
        }
        let writer = self.writer(file).await?;
        let store = self.store.clone();
        let (file, ciphertext) = (file.to_owned(), ciphertext.to_vec());
        let if_match = if_match.map(str::to_owned);
        let keep_alive = writer.clone();
        writer
            .run(async move {
                let _writer = keep_alive;
                store
                    .sync_write(&file, &ciphertext, if_none_match, if_match.as_deref())
                    .await
            })
            .await
    }

    /// handler 取钥入口：向密钥导出 actor 发消息，最多等待 `EXPORT_WAIT`。
    ///
    /// 缓存命中或后台任务在等待窗口内完成时由 actor 应答结果；超时未决返回
    /// `ExportInProgress` 供客户端稍后重试。等待超时只丢弃本次回复通道，
    /// 后台导出任务与 gpg 子进程归 actor 管理，不随调用方取消。
    pub(crate) async fn acquire_keys(
        &self,
        passphrase: Option<Zeroizing<String>>,
        device: &str,
    ) -> Result<SharedKeys, PasswordError> {
        let (reply, response) = oneshot::channel();
        self.exporter
            .send(ExportMessage::Acquire {
                device: device.to_owned(),
                passphrase,
                reply,
            })
            .expect("密钥导出内部服务已退出");
        match timeout(EXPORT_WAIT, response).await {
            Ok(response) => response.expect("密钥导出内部服务未返回响应"),
            Err(_) => Err(PasswordError::ExportInProgress),
        }
    }

    /// 同步导出全部生效收件人的私钥；不经过后台任务与内存缓存，仅供测试。
    #[cfg(test)]
    pub(crate) async fn export_keys(
        &self,
        passphrase: Option<Zeroizing<String>>,
    ) -> Result<Vec<ExportedSecretKey>, PasswordError> {
        self.store.export_keys(passphrase.as_ref()).await
    }
}

impl Store {
    async fn save(&self, file: &str, secret: &str) -> Result<(), PasswordError> {
        if secret.is_empty() || secret.len() > 4096 || secret.chars().any(char::is_control) {
            return Err(PasswordError::InvalidRequest);
        }
        self.write_entry(file, secret).await
    }

    async fn save_multiline(&self, file: &str, contents: &str) -> Result<(), PasswordError> {
        if contents.is_empty()
            || contents.len() > 16 * 1024
            || contents.chars().any(|ch| ch.is_control() && ch != '\n')
        {
            return Err(PasswordError::InvalidRequest);
        }
        self.write_entry(file, contents).await
    }

    async fn write_entry(&self, file: &str, contents: &str) -> Result<(), PasswordError> {
        validate_file(file)?;
        let store = self.store().await?;
        let file = file.to_owned();
        let lookup_store = store.clone();
        let lookup_file = file.clone();
        let recipients_file = tokio::task::spawn_blocking(move || {
            check_write_path(&lookup_store, &lookup_file)?;
            recipient_file(&lookup_store, &lookup_file)
        })
        .await
        .map_err(|_| PasswordError::StoreUnavailable)??;
        let recipients = self.recipients(&store, recipients_file).await?;
        let mut args = vec![
            "--output".into(),
            "-".into(),
            "--compress-algo".into(),
            "none".into(),
            "--no-encrypt-to".into(),
            "--encrypt".into(),
        ];
        for recipient in recipients {
            args.extend(["--recipient".into(), recipient]);
        }
        let input = format!("{contents}\n");
        let ciphertext = self.run(args, Some(input.as_bytes())).await?;
        if ciphertext.is_empty() {
            return Err(PasswordError::InvalidOutput);
        }
        tokio::task::spawn_blocking(move || write_ciphertext(&store, &file, &ciphertext))
            .await
            .map_err(|_| PasswordError::StoreUnavailable)?
    }

    async fn recipients(
        &self,
        store: &Path,
        recipient_file: Option<PathBuf>,
    ) -> Result<Vec<String>, PasswordError> {
        let environment = self.environment()?;
        if !environment.recipients.is_empty() {
            return Ok(environment.recipients.clone());
        }
        let path = recipient_file.ok_or(PasswordError::Recipients)?;
        let path = fs::canonicalize(path).map_err(|_| PasswordError::Recipients)?;
        if !path.starts_with(store) || !path.is_file() {
            return Err(PasswordError::Recipients);
        }
        if !environment.signing_keys.is_empty() {
            let mut signature = path.as_os_str().to_owned();
            signature.push(".sig");
            let signature = fs::canonicalize(signature).map_err(|_| PasswordError::Recipients)?;
            if !signature.starts_with(store) || !signature.is_file() {
                return Err(PasswordError::Recipients);
            }
            let output = self
                .run(
                    vec![
                        "--status-fd".into(),
                        "1".into(),
                        "--verify".into(),
                        "--".into(),
                        gpg_path(&signature)?,
                        gpg_path(&path)?,
                    ],
                    None,
                )
                .await?;
            let status = String::from_utf8(output).map_err(|_| PasswordError::Recipients)?;
            if !status
                .lines()
                .filter_map(|line| line.strip_prefix("[GNUPG:] VALIDSIG "))
                .any(|signature| {
                    let mut fields = signature.split_whitespace();
                    let signer = fields.next();
                    let primary = fields.last();
                    environment
                        .signing_keys
                        .iter()
                        .any(|key| signer == Some(key.as_str()) || primary == Some(key.as_str()))
                })
            {
                return Err(PasswordError::Recipients);
            }
        }
        let contents = tokio::fs::read_to_string(path)
            .await
            .map_err(|_| PasswordError::Recipients)?;
        let recipients: Vec<_> = contents
            .lines()
            .map(|line| line.split('#').next().unwrap_or_default().trim())
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        if recipients.is_empty() {
            return Err(PasswordError::Recipients);
        }
        Ok(recipients)
    }

    async fn remove(&self, file: &str) -> Result<(), PasswordError> {
        validate_file(file)?;
        let store = self.store().await?;
        let file = file.to_owned();
        tokio::task::spawn_blocking(move || {
            check_write_path(&store, &file)?;
            match fs::remove_file(store.join(file)) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(_) => Err(PasswordError::StoreUnavailable),
            }
        })
        .await
        .map_err(|_| PasswordError::StoreUnavailable)?
    }

    fn environment(&self) -> Result<&PasswordEnvironment, PasswordError> {
        self.environment
            .as_ref()
            .ok_or(PasswordError::NotConfigured)
    }

    async fn store(&self) -> Result<PathBuf, PasswordError> {
        let store = self.environment()?.store.clone();
        tokio::task::spawn_blocking(move || {
            let store = fs::canonicalize(store).map_err(|_| PasswordError::StoreUnavailable)?;
            if !store.is_dir() {
                return Err(PasswordError::StoreUnavailable);
            }
            Ok(store)
        })
        .await
        .map_err(|_| PasswordError::StoreUnavailable)?
    }

    async fn run(
        &self,
        operation: Vec<String>,
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>, PasswordError> {
        self.run_with_timeout(operation, input, self.timeout).await
    }

    /// 以指定单命令超时运行 GPG；后台导出借此覆盖 pinentry 人工输入窗口。
    async fn run_with_timeout(
        &self,
        operation: Vec<String>,
        input: Option<&[u8]>,
        command_timeout: Duration,
    ) -> Result<Vec<u8>, PasswordError> {
        let environment = self.environment()?;
        let mut args = environment.options.clone();
        args.extend(["--batch".into(), "--no-tty".into(), "--quiet".into()]);
        args.extend(operation);
        self.run_gpg(&environment.program, &args, input, command_timeout)
            .await
    }

    async fn run_gpg(
        &self,
        program: &str,
        args: &[String],
        input: Option<&[u8]>,
        command_timeout: Duration,
    ) -> Result<Vec<u8>, PasswordError> {
        let output = timeout(command_timeout, self.runner.run(program, args, input))
            .await
            .map_err(|_| PasswordError::Timeout)??;
        if output.status != Some(0) {
            return Err(PasswordError::CommandFailed {
                status: output.status,
            });
        }
        Ok(output.stdout)
    }

    async fn entries(&self, query: &str) -> Result<Vec<String>, PasswordError> {
        if query.chars().any(char::is_control) {
            return Err(PasswordError::InvalidRequest);
        }
        let store = self.store().await?;
        let query = query.to_lowercase();
        tokio::task::spawn_blocking(move || list_files(&store, &query))
            .await
            .map_err(|_| PasswordError::StoreUnavailable)?
    }

    async fn snapshot(
        &self,
        file: &str,
        public: bool,
    ) -> Result<CiphertextSnapshot, PasswordError> {
        validate_file(file)?;
        if public && internal_path(Path::new(""), Path::new(file)) {
            return Err(PasswordError::EntryNotFound);
        }
        let store = self.store().await?;
        let file = file.to_owned();
        tokio::task::spawn_blocking(move || {
            let path = checked_file(&store, &file)?;
            if public && internal_path(&store, &path) {
                return Err(PasswordError::EntryNotFound);
            }
            CiphertextSnapshot::create(&path)
        })
        .await
        .map_err(|_| PasswordError::StoreUnavailable)?
    }

    async fn session_key(
        &self,
        snapshot: &CiphertextSnapshot,
    ) -> Result<SessionKey, PasswordError> {
        let status = Zeroizing::new(
            self.run(
                vec![
                    "--status-fd".into(),
                    "1".into(),
                    "--show-only-session-key".into(),
                    "--decrypt".into(),
                    "--".into(),
                    gpg_path(&snapshot.file())?,
                ],
                None,
            )
            .await?,
        );
        let key = status
            .split(|byte| *byte == b'\n')
            .find_map(|line| line.strip_prefix(b"[GNUPG:] SESSION_KEY "))
            .ok_or(PasswordError::InvalidOutput)?;
        let Some(colon) = key.iter().position(|byte| *byte == b':') else {
            return Err(PasswordError::InvalidOutput);
        };
        if colon == 0
            || key.len() <= colon + 1
            || !key[colon + 1..].iter().all(u8::is_ascii_hexdigit)
        {
            return Err(PasswordError::InvalidOutput);
        }
        // GnuPG 在 AEAD 状态中以「对称算法.AEAD 算法」表示算法编号。
        let algorithms =
            std::str::from_utf8(&key[..colon]).map_err(|_| PasswordError::InvalidOutput)?;
        let algorithm = if let Some((cipher, aead)) = algorithms.split_once('.') {
            aead.parse::<u8>()
                .map_err(|_| PasswordError::InvalidOutput)?;
            cipher
        } else {
            algorithms
        };
        let algorithm = algorithm
            .parse::<u8>()
            .map_err(|_| PasswordError::InvalidOutput)?;
        let mut bytes = Zeroizing::new(Vec::new());
        let mut characters = key[colon + 1..].chunks_exact(2);
        if !characters.remainder().is_empty() {
            return Err(PasswordError::InvalidOutput);
        }
        for pair in &mut characters {
            let hex = std::str::from_utf8(pair).map_err(|_| PasswordError::InvalidOutput)?;
            bytes.push(u8::from_str_radix(hex, 16).map_err(|_| PasswordError::InvalidOutput)?);
        }
        Ok(SessionKey { algorithm, bytes })
    }

    #[cfg(test)]
    async fn decrypt_fixture(
        &self,
        snapshot: &CiphertextSnapshot,
    ) -> Result<String, PasswordError> {
        let output = self
            .run(
                vec![
                    "--output".into(),
                    "-".into(),
                    "--decrypt".into(),
                    "--".into(),
                    gpg_path(&snapshot.file())?,
                ],
                None,
            )
            .await?;
        String::from_utf8(output).map_err(|_| PasswordError::InvalidOutput)
    }

    async fn missing_entries(
        &self,
        paths: HashSet<String>,
    ) -> Result<HashSet<String>, PasswordError> {
        let store = self.store().await?;
        tokio::task::spawn_blocking(move || {
            paths
                .into_iter()
                .filter(|path| {
                    matches!(
                        checked_file(&store, path),
                        Err(PasswordError::EntryNotFound)
                    )
                })
                .collect()
        })
        .await
        .map_err(|_| PasswordError::StoreUnavailable)
    }

    /// 枚举可同步的密文文件，并一次性下发生效的 GPG 收件人。
    async fn sync_manifest(&self) -> Result<SyncManifest, PasswordError> {
        let store = self.store().await?;
        let recipients = self.recipients(&store, Some(store.join(".gpg-id"))).await?;
        let scan = store.clone();
        let files = tokio::task::spawn_blocking(move || list_sync_files(&scan))
            .await
            .map_err(|_| PasswordError::StoreUnavailable)??;
        let generated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| PasswordError::StoreUnavailable)?
            .as_secs();
        Ok(SyncManifest {
            generated_at,
            recipients,
            files,
        })
    }

    /// 读取单个密文文件，返回 base64 内容与 sha256；内部凭据按不存在处理。
    async fn sync_read(&self, file: &str) -> Result<SyncFile, PasswordError> {
        validate_file(file)?;
        if internal_relative(Path::new(file)) {
            return Err(PasswordError::EntryNotFound);
        }
        let store = self.store().await?;
        let file = file.to_owned();
        tokio::task::spawn_blocking(move || {
            let path = checked_file(&store, &file)?;
            if internal_path(&store, &path) {
                return Err(PasswordError::EntryNotFound);
            }
            let data = fs::read(&path).map_err(|_| PasswordError::StoreUnavailable)?;
            Ok(SyncFile {
                sha256: hex_sha256(&data),
                size: data.len() as u64,
                data_base64: STANDARD.encode(&data),
            })
        })
        .await
        .map_err(|_| PasswordError::StoreUnavailable)?
    }

    /// 校验条件前缀后原子写入密文；前置状态不符一律返回 SyncConflict。
    async fn sync_write(
        &self,
        file: &str,
        ciphertext: &[u8],
        if_none_match: bool,
        if_match: Option<&str>,
    ) -> Result<SyncWriteOutcome, PasswordError> {
        // 必须携带且只携带一个条件：if_none_match 新建，if_match 按摘要覆盖。
        if !if_none_match && !valid_etag(if_match) {
            return Err(PasswordError::InvalidRequest);
        }
        let store = self.store().await?;
        let (file, ciphertext) = (file.to_owned(), ciphertext.to_vec());
        let if_match = if_match.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            check_write_path(&store, &file)?;
            let destination = store.join(&file);
            let existing = match fs::metadata(&destination) {
                Ok(metadata) if metadata.is_file() => Some(destination),
                Ok(_) => return Err(PasswordError::InvalidPath),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(_) => return Err(PasswordError::StoreUnavailable),
            };
            let created = existing.is_none();
            match (&existing, if_none_match, if_match.as_deref()) {
                (Some(_), true, _) => return Err(PasswordError::SyncConflict),
                (None, _, Some(_)) => return Err(PasswordError::SyncConflict),
                (Some(path), false, Some(etag)) => {
                    let data = fs::read(path).map_err(|_| PasswordError::StoreUnavailable)?;
                    if !hex_sha256(&data).eq_ignore_ascii_case(etag) {
                        return Err(PasswordError::SyncConflict);
                    }
                }
                _ => {}
            }
            write_ciphertext(&store, &file, &ciphertext)?;
            Ok(SyncWriteOutcome {
                sha256: hex_sha256(&ciphertext),
                size: ciphertext.len() as u64,
                created,
            })
        })
        .await
        .map_err(|_| PasswordError::StoreUnavailable)?
    }

    /// 同步导出，沿用默认命令超时；仅供测试。
    #[cfg(test)]
    async fn export_keys(
        &self,
        passphrase: Option<&Zeroizing<String>>,
    ) -> Result<Vec<ExportedSecretKey>, PasswordError> {
        self.export_keys_with_timeout(passphrase, self.timeout)
            .await
    }

    /// 依次导出生效收件人的私钥；同一私钥只导出一次。
    ///
    /// `export_timeout` 是 `--export-secret-keys` 命令的单命令超时：后台导出
    /// 传入加长值，覆盖 gpg 拉起 pinentry 等待人工输入口令的窗口；其余命令
    /// 沿用默认超时。
    pub(super) async fn export_keys_with_timeout(
        &self,
        passphrase: Option<&Zeroizing<String>>,
        export_timeout: Duration,
    ) -> Result<Vec<ExportedSecretKey>, PasswordError> {
        let store = self.store().await?;
        let recipients = self.recipients(&store, Some(store.join(".gpg-id"))).await?;
        let mut keys: Vec<ExportedSecretKey> = Vec::new();
        for recipient in &recipients {
            let fingerprint = self.secret_key_fingerprint(recipient).await?;
            if keys.iter().any(|key| key.fingerprint == fingerprint) {
                continue;
            }
            let mut operation = vec!["--export-secret-keys".into(), "--armor".into()];
            if passphrase.is_some() {
                operation.extend([
                    "--pinentry-mode".into(),
                    "loopback".into(),
                    "--passphrase-fd".into(),
                    "0".into(),
                ]);
            }
            operation.extend(["--".into(), fingerprint.clone()]);
            // 私钥缺失与口令错误统一按找不到密钥处理，不回显 GPG 细节。
            let armor = self
                .run_with_timeout(
                    operation,
                    passphrase.map(|value| value.as_bytes()),
                    export_timeout,
                )
                .await
                .map_err(|error| match error {
                    PasswordError::Timeout
                    | PasswordError::Process
                    | PasswordError::NotConfigured => error,
                    _ => PasswordError::KeyNotFound,
                })?;
            let armor = String::from_utf8(armor).map_err(|_| PasswordError::KeyNotFound)?;
            if armor.trim().is_empty() {
                return Err(PasswordError::KeyNotFound);
            }
            keys.push(ExportedSecretKey {
                fingerprint,
                armor: Zeroizing::new(armor),
            });
        }
        Ok(keys)
    }

    /// 查询收件人对应的私钥指纹；无私钥时返回 KeyNotFound。
    async fn secret_key_fingerprint(&self, recipient: &str) -> Result<String, PasswordError> {
        let listing = self
            .run(
                vec![
                    "--list-secret-keys".into(),
                    "--with-colons".into(),
                    "--".into(),
                    recipient.to_owned(),
                ],
                None,
            )
            .await
            .map_err(|_| PasswordError::KeyNotFound)?;
        let listing = String::from_utf8(listing).map_err(|_| PasswordError::KeyNotFound)?;
        listing
            .lines()
            .find_map(|line| {
                let fields: Vec<&str> = line.split(':').collect();
                if fields.first() != Some(&"fpr") {
                    return None;
                }
                let fingerprint = fields.get(9)?;
                (!fingerprint.is_empty()
                    && fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .then(|| fingerprint.to_uppercase())
            })
            .ok_or(PasswordError::KeyNotFound)
    }
}

/// etag 必须是 64 位十六进制的 sha256 摘要。
fn valid_etag(etag: Option<&str>) -> bool {
    match etag {
        Some(etag) => etag.len() == 64 && etag.bytes().all(|byte| byte.is_ascii_hexdigit()),
        None => false,
    }
}

fn hex_sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 枚举可同步文件：非隐藏的 .gpg 条目（内部前缀除外）与 .gpg-id / .gpg-id.sig。
fn list_sync_files(store: &Path) -> Result<Vec<SyncEntry>, PasswordError> {
    let mut files = Vec::new();
    let mut directories = vec![store.to_owned()];
    while let Some(directory) = directories.pop() {
        let entries = fs::read_dir(directory).map_err(|_| PasswordError::StoreUnavailable)?;
        for entry in entries {
            let entry = entry.map_err(|_| PasswordError::StoreUnavailable)?;
            let path = entry.path();
            let Some(relative) = path.strip_prefix(store).ok().and_then(Path::to_str) else {
                continue;
            };
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let file_type = entry
                .file_type()
                .map_err(|_| PasswordError::StoreUnavailable)?;
            if file_type.is_dir() {
                // 隐藏目录与符号链接目录不遍历，与查询接口一致。
                if !name.starts_with('.') {
                    directories.push(path);
                }
                continue;
            }
            let recipient_file = name == ".gpg-id" || name == ".gpg-id.sig";
            let target = if recipient_file {
                // 收件人文件只同步普通文件，符号链接不下发。
                if !file_type.is_file() {
                    continue;
                }
                path.clone()
            } else {
                if !name.ends_with(".gpg") || relative.split('/').any(|part| part.starts_with('.'))
                {
                    continue;
                }
                match checked_file(store, relative) {
                    Ok(target) if !internal_path(store, &target) => target,
                    Ok(_) => continue,
                    Err(PasswordError::InvalidPath | PasswordError::EntryNotFound) => continue,
                    Err(error) => return Err(error),
                }
            };
            let data = fs::read(&target).map_err(|_| PasswordError::StoreUnavailable)?;
            files.push(SyncEntry {
                path: relative.to_owned(),
                sha256: hex_sha256(&data),
                size: data.len() as u64,
            });
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(files)
}

fn gpg_path(path: &Path) -> Result<String, PasswordError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or(PasswordError::InvalidPath)
}

fn recipient_file(store: &Path, file: &str) -> Result<Option<PathBuf>, PasswordError> {
    let entry = store.join(file);
    let parent = entry.parent().ok_or(PasswordError::InvalidPath)?;
    for path in parent
        .ancestors()
        .take_while(|directory| directory.starts_with(store))
        .map(|directory| directory.join(".gpg-id"))
    {
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(Some(path)),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(PasswordError::Recipients),
        }
    }
    Ok(None)
}

fn write_ciphertext(store: &Path, file: &str, ciphertext: &[u8]) -> Result<(), PasswordError> {
    check_write_path(store, file)?;
    let destination = store.join(file);
    let parent = destination.parent().ok_or(PasswordError::InvalidPath)?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|_| PasswordError::StoreUnavailable)?;
    let temporary = parent.join(format!(".password-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        output.write_all(ciphertext)?;
        output.sync_all()?;
        fs::rename(&temporary, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map_err(|_| PasswordError::StoreUnavailable)
}

fn check_write_path(store: &Path, file: &str) -> Result<(), PasswordError> {
    let mut parts = file.split('/').peekable();
    let mut path = store.to_owned();
    while let Some(part) = parts.next() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                let valid = if parts.peek().is_none() {
                    metadata.is_file()
                } else {
                    metadata.is_dir()
                };
                if !valid {
                    return Err(PasswordError::InvalidPath);
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(_) => return Err(PasswordError::StoreUnavailable),
        }
    }
    Ok(())
}

pub(crate) fn validate_file(file: &str) -> Result<(), PasswordError> {
    if !file.ends_with(".gpg")
        || file.starts_with('/')
        || file.contains('\\')
        || file.chars().any(char::is_control)
        || file
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.'))
    {
        return Err(PasswordError::InvalidPath);
    }
    Ok(())
}

fn checked_file(store: &Path, file: &str) -> Result<PathBuf, PasswordError> {
    validate_file(file)?;
    let path = fs::canonicalize(store.join(file)).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            PasswordError::EntryNotFound
        } else {
            PasswordError::StoreUnavailable
        }
    })?;
    if !path.starts_with(store) {
        return Err(PasswordError::InvalidPath);
    }
    if !path.is_file() {
        return Err(PasswordError::EntryNotFound);
    }
    Ok(path)
}

pub(crate) fn copy_ciphertext(
    store: &Path,
    source: &str,
    destination: &str,
) -> std::io::Result<()> {
    for file in [source, destination] {
        validate_file(file).map_err(std::io::Error::other)?;
        check_write_path(store, file).map_err(std::io::Error::other)?;
    }
    let source = store.join(source);
    let destination = store.join(destination);
    let contents = match fs::read(&source) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let parent = destination.parent().expect("密码条目路径包含目录");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(parent)?;
    match fs::hard_link(&source, &destination) {
        Ok(()) => fs::File::open(parent)?.sync_all(),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            if fs::read(&destination)? == contents {
                Ok(())
            } else {
                Err(std::io::Error::new(
                    ErrorKind::AlreadyExists,
                    "新旧密码条目的密文不同。",
                ))
            }
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn remove_migrated_ciphertext(
    store: &Path,
    source: &str,
    destination: &str,
) -> std::io::Result<()> {
    for file in [source, destination] {
        validate_file(file).map_err(std::io::Error::other)?;
        check_write_path(store, file).map_err(std::io::Error::other)?;
    }
    let source = store.join(source);
    if let Ok(contents) = fs::read(&source)
        && contents == fs::read(store.join(destination))?
    {
        fs::remove_file(source)?;
    }
    Ok(())
}

/// 检查相对路径是否命中内部凭据前缀（大小写不敏感）。
fn internal_relative(relative: &Path) -> bool {
    [SYSTEM_PASSWORD_PREFIX, WEBDAV_PASSWORD_PREFIX]
        .into_iter()
        .any(|prefix| {
            let mut components = relative.iter();
            Path::new(prefix).iter().all(|part| {
                components.next().is_some_and(|component| {
                    component
                        .as_encoded_bytes()
                        .eq_ignore_ascii_case(part.as_encoded_bytes())
                })
            })
        })
}

fn internal_path(store: &Path, path: &Path) -> bool {
    path.strip_prefix(store).is_ok_and(internal_relative)
}

fn list_files(store: &Path, query: &str) -> Result<Vec<String>, PasswordError> {
    let mut files = Vec::new();
    let mut directories = vec![store.to_owned()];
    while let Some(directory) = directories.pop() {
        let entries = fs::read_dir(directory).map_err(|_| PasswordError::StoreUnavailable)?;
        for entry in entries {
            let entry = entry.map_err(|_| PasswordError::StoreUnavailable)?;
            let path = entry.path();
            let Some(relative) = path.strip_prefix(store).ok().and_then(Path::to_str) else {
                continue;
            };
            if relative.split('/').any(|part| part.starts_with('.')) || internal_path(store, &path)
            {
                continue;
            }
            if entry
                .file_type()
                .map_err(|_| PasswordError::StoreUnavailable)?
                .is_dir()
            {
                directories.push(path);
            } else if relative.to_lowercase().contains(query) {
                match checked_file(store, relative) {
                    Ok(target) if !internal_path(store, &target) => files.push(relative.to_owned()),
                    Ok(_) | Err(PasswordError::InvalidPath | PasswordError::EntryNotFound) => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }
    files.sort();
    Ok(files)
}
