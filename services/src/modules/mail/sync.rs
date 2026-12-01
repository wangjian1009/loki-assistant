use std::{
    path::PathBuf,
    process::{Output, Stdio},
    time::Duration,
};

use futures_util::FutureExt;
use serde::Deserialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time,
};

use super::{
    ENABLED, MODULE_ID, MailService, diagnostic,
    progress::{Phase, SyncProgress},
};
use crate::modules::alert::{AlertInput, AlertLevel};

const INTERVAL: Duration = Duration::from_secs(300);
const SYNC_DEADLINE: Duration = Duration::from_secs(120);
const INDEX_DEADLINE: Duration = Duration::from_secs(60);
const EMACS_RESULT_GRACE: Duration = Duration::from_secs(10);
const REFRESH_RETRY_INTERVAL: Duration = Duration::from_secs(5);
const MU_LOCK_BACKOFF: [u64; 4] = [250, 500, 1000, 2000];
const SYNC_ALERT: &str = "mail.sync";
const CONFIG_CALLBACK: &str = "/mail/config/open";

#[derive(Deserialize)]
pub(super) struct MuDatabase {
    #[serde(rename = "program")]
    _program: PathBuf,
    #[serde(rename = "home")]
    _home: PathBuf,
    index: Option<IndexCounts>,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum IndexUpdate {
    Running { index: IndexCounts },
    Completed { database: MuDatabase },
    Failed { error: String },
}

#[derive(Deserialize)]
pub(super) struct IndexCounts {
    checked: u64,
    updated: u64,
    cleaned_up: Option<u64>,
}

impl IndexCounts {
    pub(super) fn message(&self) -> String {
        let counts = format!(
            "mu server 已检查 {} 封，更新 {} 封",
            self.checked, self.updated
        );
        match self.cleaned_up {
            Some(removed) => format!("{counts}，清理 {removed} 封。"),
            None => format!("{counts}。"),
        }
    }
}

impl MailService {
    pub(super) async fn sync_loop(&self) {
        let mut changes = self.config.subscribe_module(MODULE_ID);
        let mut seen = None;
        let mut enabled = self.sync_enabled().await;
        let mut retry_pending = true;
        let next_sync = time::sleep(Duration::ZERO);
        let next_retry = time::sleep(Duration::ZERO);
        tokio::pin!(next_sync, next_retry);
        if !enabled {
            self.clear_sync_alert().await;
        }

        loop {
            let sync_due = tokio::select! {
                biased;
                change = changes.recv() => {
                    if change.is_none() { return; }
                    enabled = self.sync_enabled().await;
                    if !enabled {
                        self.clear_sync_alert().await;
                    }
                    next_sync.as_mut().reset(time::Instant::now());
                    continue;
                }
                _ = self.sync_progress.requested.notified() => true,
                _ = &mut next_sync, if enabled => true,
                _ = &mut next_retry, if retry_pending => false,
                _ = self.refresh_requested.notified(), if !retry_pending => false,
            };

            let (sync_error, indexed) = if sync_due {
                self.sync_progress.begin().await;
                self.sync_and_index().await
            } else {
                (None, Ok(()))
            };
            let mut requested = !sync_due || retry_pending;
            let refresh_error = match indexed {
                Ok(()) => {
                    if sync_due {
                        self.sync_progress.phase(Phase::Refreshing);
                    }
                    // 本次查询覆盖此前到达的请求。查询开始后到达的请求留给下一轮。
                    requested |= self.refresh_requested.notified().now_or_never().is_some();
                    self.refresh_unread(&mut seen).await.err()
                }
                Err(error) => Some(error),
            };
            if requested && refresh_error.is_some() {
                if !sync_due
                    && !retry_pending
                    && let Some(error) = &refresh_error
                {
                    log::warn!("邮件状态刷新已推迟：{error}");
                }
                next_retry
                    .as_mut()
                    .reset(time::Instant::now() + REFRESH_RETRY_INTERVAL);
                retry_pending = true;
            } else {
                retry_pending = false;
            }

            if sync_due {
                let errors: Vec<_> = [sync_error, refresh_error].into_iter().flatten().collect();
                let error = (!errors.is_empty()).then(|| errors.join("\n"));
                if let Some(error) = &error {
                    self.report_failure(error.clone()).await;
                } else {
                    self.clear_sync_alert().await;
                    log::info!("邮件同步和索引已完成，未读数已刷新");
                }
                self.sync_progress.finish(error).await;
                next_sync.as_mut().reset(time::Instant::now() + INTERVAL);
            }
        }
    }

    async fn sync_enabled(&self) -> bool {
        self.config
            .value(MODULE_ID, ENABLED)
            .await
            .is_ok_and(|value| value.value.as_bool() == Some(true))
    }

    async fn sync_and_index(&self) -> (Option<String>, Result<(), String>) {
        let path = match self.config_path().await {
            Ok(path) => path,
            Err(error) => return (None, Err(format!("无法读取 mbsync 配置路径。{error}"))),
        };
        let sync_error = match run(
            Command::new("mbsync")
                .args(["-V", "-c"])
                .arg(&path)
                .arg("loki-auto"),
            "mbsync",
            SYNC_DEADLINE,
            Some(&self.sync_progress),
        )
        .await
        {
            Ok(output) if output.status.success() => None,
            Ok(output) => Some(exit_message("mbsync", &output)),
            Err(error) => Some(error),
        };

        // 某个邮箱同步失败时，其他邮箱可能已经写入 Maildir。
        self.sync_progress.phase(Phase::Indexing);
        (sync_error, self.update_index().await)
    }

    async fn update_index(&self) -> Result<(), String> {
        if self.index_in_emacs().await? {
            return Ok(());
        }
        let output = run_mu_index(&self.sync_progress).await?;
        if output.status.success() {
            return Ok(());
        }
        // mu4e 可能在首次检查之后启动并取得数据库锁。
        if database_locked(&output) && self.index_in_emacs().await? {
            return Ok(());
        }
        Err(exit_message("mu index", &output))
    }

    async fn index_in_emacs(&self) -> Result<bool, String> {
        let request = uuid::Uuid::new_v4();
        let receipt = self.sync_progress.expect_index_result(request).await;
        let script = format!(
            r#"(progn
  (require 'loki-assistant-mail)
  (loki-assistant-mail-start-index "{request}" {}))"#,
            INDEX_DEADLINE.as_secs(),
        );
        let accepted = time::timeout(EMACS_RESULT_GRACE, self.emacs.eval_running(&script))
            .await
            .map_err(|_| "等待 Emacs 接收索引请求超时。")?
            .map_err(|error| format!("无法请求 Emacs 更新索引：{error}"))?;
        match accepted.as_deref() {
            None | Some("unavailable") => return Ok(false),
            Some("accepted") => {}
            _ => return Err("Emacs 返回的索引接收回执无效。".into()),
        }
        let database = time::timeout(INDEX_DEADLINE + EMACS_RESULT_GRACE, receipt)
            .await
            .map_err(|_| "等待 Emacs 返回索引结果超时。")?
            .map_err(|_| "Emacs 索引结果接收已结束。")??;
        if let Some(counts) = &database.index {
            self.sync_progress.message(counts.message());
        }
        Ok(true)
    }

    async fn report_failure(&self, body: String) {
        log::warn!("邮箱同步失败：{}", body.replace('\n', " "));
        if let Err(error) = self
            .alert
            .publish_silent(
                SYNC_ALERT,
                AlertInput {
                    app: Some(MODULE_ID.into()),
                    title: "邮箱同步失败".into(),
                    body: Some(body),
                    callback_url: Some(CONFIG_CALLBACK.into()),
                    level: AlertLevel::Error,
                },
            )
            .await
        {
            log::warn!("发布邮件同步告警失败：{error}");
        }
    }

    async fn clear_sync_alert(&self) {
        if let Err(error) = self.alert.clear(SYNC_ALERT).await {
            log::warn!("清理邮件同步告警失败：{error}");
        }
    }
}

async fn run_mu_index(progress: &SyncProgress) -> Result<Output, String> {
    let mut backoff = MU_LOCK_BACKOFF.into_iter();
    loop {
        let output = run(
            Command::new("mu").args(["index", "--nocolor"]),
            "mu index",
            INDEX_DEADLINE,
            Some(progress),
        )
        .await?;
        if !database_locked(&output) {
            return Ok(output);
        }
        let Some(delay) = backoff.next() else {
            return Ok(output);
        };
        time::sleep(Duration::from_millis(delay)).await;
    }
}

fn database_locked(output: &Output) -> bool {
    output.status.code() == Some(19)
        && String::from_utf8_lossy(&output.stderr).contains("database locked")
}

async fn run(
    command: &mut Command,
    name: &str,
    deadline: Duration,
    progress: Option<&SyncProgress>,
) -> Result<Output, String> {
    let mut child = command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                format!("无法启动 {name}。请检查可执行文件及 services 的 PATH。")
            }
            std::io::ErrorKind::PermissionDenied => {
                format!("无法启动 {name}。可执行文件的权限不足。")
            }
            _ => format!("无法启动 {name}（{}）。", error.kind()),
        })?;
    let mut stdout_pipe = child.stdout.take().expect("已配置标准输出管道");
    let mut stderr_pipe = child.stderr.take().expect("已配置标准错误管道");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let progress = progress.map(|progress| (progress, name));
    let result = time::timeout(deadline, async {
        let (status, _, _) = tokio::try_join!(
            child.wait(),
            read_output(
                &mut stdout_pipe,
                &mut stdout,
                progress,
                OutputStream::Stdout
            ),
            read_output(
                &mut stderr_pipe,
                &mut stderr,
                progress,
                OutputStream::Stderr
            ),
        )?;
        Ok::<_, std::io::Error>(status)
    })
    .await;
    let message = match result {
        Ok(Ok(status)) => {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        Ok(Err(error)) => {
            let message = format!("读取 {name} 执行结果失败（{}）。", error.kind());
            diagnostic::with_detail(message, name, &stderr)
        }
        Err(_) => {
            let message = format!("{name} 执行超过 {} 秒。", deadline.as_secs());
            diagnostic::with_detail(message, name, &stderr)
        }
    };
    let _ = child.kill().await;
    Err(message)
}

#[derive(Clone, Copy)]
enum OutputStream {
    Stdout,
    Stderr,
}

async fn read_output(
    pipe: &mut (impl AsyncRead + Unpin),
    output: &mut Vec<u8>,
    progress: Option<(&SyncProgress, &str)>,
    stream: OutputStream,
) -> std::io::Result<()> {
    let Some((progress, command)) = progress else {
        return pipe.read_to_end(output).await.map(|_| ());
    };
    const MAX_MESSAGE_BYTES: usize = 2048;
    let mut message = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = pipe.read(&mut buffer).await?;
        if count == 0 {
            publish_output(progress, command, &message, stream);
            return Ok(());
        }
        let bytes = &buffer[..count];
        output.extend_from_slice(bytes);
        // 命令的终端进度可以用回车覆盖同一行。
        for byte in bytes {
            if matches!(byte, b'\r' | b'\n') {
                publish_output(progress, command, &message, stream);
                message.clear();
            } else if message.len() < MAX_MESSAGE_BYTES {
                message.push(*byte);
            }
        }
    }
}

fn publish_output(progress: &SyncProgress, command: &str, bytes: &[u8], stream: OutputStream) {
    let message = String::from_utf8_lossy(bytes);
    if command == "mbsync" {
        let line = message.trim();
        if let Some(message) = diagnostic::mbsync_progress(line) {
            let local = match stream {
                OutputStream::Stdout => diagnostic::mbsync_local_progress(line),
                OutputStream::Stderr => None,
            };
            progress.message_with_local_detail(format!("mbsync · {message}"), local);
        }
        return;
    }
    let message = match message.as_bytes().first() {
        Some(b'\\' | b'|' | b'/' | b'-') if message[1..].starts_with(" indexing messages") => {
            &message[2..]
        }
        _ => message.trim(),
    };
    if !message.is_empty() {
        progress.message(message.into());
    }
}

fn exit_message(name: &str, output: &Output) -> String {
    if database_locked(output) {
        return format!("{name} 重试后仍无法打开已锁定的数据库。");
    }
    let message = match output.status.code() {
        Some(code) => format!("{name} 执行失败（退出码 {code}）。"),
        None => format!("{name} 已中断。"),
    };
    diagnostic::with_detail(message, name, &output.stderr)
}

#[cfg(test)]
pub(super) mod tests {
    use std::{os::unix::fs::PermissionsExt, sync::Arc};

    use axum::{
        Router,
        body::{Body, BodyDataStream, to_bytes},
        http::{Request, StatusCode},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use futures_util::StreamExt;
    use serde_json::json;
    use tokio::{io::AsyncWriteExt, sync::Notify};
    use tower::ServiceExt;

    use super::*;
    use crate::modules::{
        alert::AlertService,
        config::service::ConfigService,
        emacs::{config::EmacsConfig, service::EmacsService},
        notification::NotificationService,
        status::StatusService,
    };

    fn test_service(config: Arc<ConfigService>) -> Arc<MailService> {
        let status = Arc::new(StatusService::new());
        let notification = Arc::new(NotificationService::new());
        Arc::new(MailService {
            emacs: Arc::new(EmacsService::new(
                EmacsConfig::new(Arc::clone(&config)),
                Arc::clone(&notification),
                Arc::clone(&status),
            )),
            alert: Arc::new(AlertService::new(
                Arc::clone(&status),
                Arc::clone(&notification),
            )),
            config,
            notification,
            status: Arc::clone(&status),
            sync_progress: SyncProgress::new(status),
            refresh_requested: Notify::new(),
            stopping: Notify::new(),
        })
    }

    pub(in crate::modules) fn relay_test_sync_router() -> Router {
        let service = test_service(Arc::new(ConfigService::from_registry()));
        let router =
            crate::http::mount_routes(Router::new(), MODULE_ID).with_state(service.clone());
        tokio::spawn(async move {
            let progress = &service.sync_progress;
            progress.requested.notified().await;
            progress.begin().await;
            progress.message("同步测试邮件。".into());
            progress.finish(None).await;
        });
        router
    }

    async fn next_sync_event(events: &mut BodyDataStream) -> serde_json::Value {
        let frame = time::timeout(Duration::from_secs(2), events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let frame = std::str::from_utf8(&frame).unwrap();
        let data = frame.strip_prefix("event: sync\ndata: ").unwrap();
        serde_json::from_str(data).unwrap()
    }

    async fn next_remote_sync_event(events: &mut BodyDataStream) -> serde_json::Value {
        let frame = time::timeout(Duration::from_secs(2), events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let length = u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize;
        assert_eq!(frame.len() - 4, length);
        serde_json::from_slice(&frame[4..]).unwrap()
    }

    #[tokio::test]
    async fn start_sync_shares_download_and_index_progress() {
        let service = test_service(Arc::new(ConfigService::from_registry()));
        let app = crate::http::mount_routes(Router::new(), MODULE_ID).with_state(service.clone());
        let start = |accept| {
            app.clone().oneshot(
                Request::post("/mail/sync")
                    .header("accept", accept)
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let started = start("text/event-stream").await.unwrap();
        assert_eq!(started.status(), StatusCode::ACCEPTED);
        assert_eq!(started.headers()["content-type"], "text/event-stream");
        assert_eq!(started.headers()["cache-control"], "no-store");
        let mut events = started.into_body().into_data_stream();
        let initial = next_sync_event(&mut events).await;
        let id = &initial["sync"]["id"];
        assert_eq!(
            initial,
            json!({"api_version":"1", "sync":{"id":id,"phase":"queued","messages":[],"error":null}})
        );
        let default = start("application/json, text/event-stream;q=0")
            .await
            .unwrap();
        assert_eq!(default.status(), StatusCode::ACCEPTED);
        let payload = to_bytes(default.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&payload).unwrap(),
            json!({"api_version":"1","id":id})
        );
        let other = start("text/event-stream").await.unwrap();
        let mut other_events = other.into_body().into_data_stream();
        assert_eq!(next_sync_event(&mut other_events).await, initial);

        let remote = app
            .clone()
            .oneshot(
                Request::post("/mail/sync")
                    .header("accept", "text/event-stream")
                    .extension(crate::http::sse::RemoteSse)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(remote.status(), StatusCode::ACCEPTED);
        assert!(
            remote
                .extensions()
                .get::<crate::http::sse::FramedSse>()
                .is_some()
        );
        let mut remote_events = remote.into_body().into_data_stream();
        assert_eq!(
            next_remote_sync_event(&mut remote_events).await,
            json!({"event":"sync","data":initial})
        );

        let progress = &service.sync_progress;
        progress.begin().await;
        assert_eq!(
            next_sync_event(&mut events).await["sync"]["phase"],
            "downloading"
        );
        assert_eq!(
            next_sync_event(&mut other_events).await["sync"]["phase"],
            "downloading"
        );

        let download_messages = [
            "mbsync · 正在读取同步配置。",
            "qq-inbox · 正在处理同步通道",
            "mbsync · 正在打开邮件存储。",
            "INBOX · 正在打开远端邮箱",
            "QQ/收件箱 · 正在打开本地邮箱",
            "mbsync · IMAP 登录认证失败。",
            "mbsync · Channels: 1    Boxes: 1    Far: +0 *0 #0 -0    Near: +1 *0 #0 -0",
        ];
        let remote_download_messages = json!([
            "mbsync · 正在读取同步配置。",
            "mbsync · 正在处理同步通道。",
            "mbsync · 正在打开邮件存储。",
            "mbsync · 正在打开邮箱。",
            "mbsync · IMAP 登录认证失败。",
            download_messages.last().unwrap(),
        ]);
        let (mut mbsync_writer, mut mbsync_reader) = tokio::io::duplex(512);
        let mut mbsync_output = Vec::new();
        let read = read_output(
            &mut mbsync_reader,
            &mut mbsync_output,
            Some((progress, "mbsync")),
            OutputStream::Stdout,
        );
        let observe = async {
            mbsync_writer
                .write_all(
                    "Reading configuration file /private/config\n\
                      Channel qq-inbox\n\
                      Opening far side store private-store...\n\
                      Opening far side box INBOX...\r\n\
                      Opening near side box QQ/收件箱...\n\
                      IMAP command 'LOGIN user TOP-SECRET' returned an error\n\
                      unexpected output with another secret\n\
                      Channels: 1    Boxes: 1    Far: +0 *0 #0 -0    Near: +1 *0 #0 -0\n"
                        .as_bytes(),
                )
                .await
                .unwrap();
            for subscriber in [&mut events, &mut other_events] {
                loop {
                    let snapshot = next_sync_event(subscriber).await;
                    assert_eq!(snapshot["sync"]["id"], *id);
                    assert_eq!(snapshot["sync"]["phase"], "downloading");
                    let messages = snapshot["sync"]["messages"].as_array().unwrap();
                    assert!(download_messages.len() >= messages.len());
                    assert_eq!(
                        messages,
                        &json!(download_messages[..messages.len()])
                            .as_array()
                            .unwrap()[..]
                    );
                    if messages.len() == download_messages.len() {
                        break;
                    }
                }
            }
            loop {
                let event = next_remote_sync_event(&mut remote_events).await;
                assert_eq!(event["event"], "sync");
                let snapshot = &event["data"]["sync"];
                assert_eq!(snapshot["id"], *id);
                assert_eq!(snapshot["phase"], "downloading");
                let messages = snapshot["messages"].as_array().unwrap();
                let expected = remote_download_messages.as_array().unwrap();
                assert_eq!(messages, &expected[..messages.len()]);
                if messages.len() == expected.len() {
                    break;
                }
            }
            mbsync_writer.shutdown().await.unwrap();
        };
        let (result, ()) = tokio::join!(read, observe);
        result.unwrap();
        drop(other_events);
        drop(remote_events);

        progress.phase(Phase::Indexing);
        assert_eq!(
            next_sync_event(&mut events).await["sync"]["phase"],
            "indexing"
        );
        let request_id = uuid::Uuid::new_v4();
        let receipt = progress.expect_index_result(request_id).await;
        let index_update = |id, payload: serde_json::Value| {
            app.clone().oneshot(
                Request::post(format!("/mail/index/result/{id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
        };
        let running = json!({"status":"running", "index":{"checked":3,"updated":2,"cleaned_up":1}});
        assert_eq!(
            index_update(uuid::Uuid::new_v4(), running.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            index_update(request_id, running.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let counted = next_sync_event(&mut events).await;
        let mut messages = download_messages.to_vec();
        messages.push("mu server 已检查 3 封，更新 2 封，清理 1 封。");
        let messages = json!(messages);
        assert_eq!(counted["sync"]["phase"], "indexing");
        assert_eq!(counted["sync"]["messages"], messages);
        assert_eq!(
            index_update(request_id, running.clone())
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            index_update(request_id, json!({"status":"failed", "error":"索引中断"}))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            index_update(request_id, running).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let result = receipt.await.unwrap().err();
        assert_eq!(result.as_deref(), Some("索引中断"));
        progress.finish(result).await;
        let final_event = next_sync_event(&mut events).await;
        assert_eq!(
            final_event["sync"],
            json!({"id":id,"phase":"failed","messages":messages,"error":"索引中断"})
        );
        let queried = app
            .oneshot(
                Request::get(format!("/mail/sync/{}", id.as_str().unwrap()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(queried.status(), StatusCode::OK);
        let queried = to_bytes(queried.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&queried).unwrap(),
            final_event
        );
        assert!(
            time::timeout(Duration::from_secs(2), events.next())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn active_sync_shares_id_and_publishes_carriage_return_output_before_eof() {
        let status = Arc::new(StatusService::new());
        let progress = SyncProgress::new(Arc::clone(&status));
        let (initial, mut updates) = progress.request().await;
        let id = initial.id;
        assert_eq!(
            status.value(MODULE_ID, "sync_runs").await.unwrap().value,
            json!([{"id":id,"phase":"queued"}])
        );
        progress.begin().await;
        progress.phase(Phase::Indexing);
        assert_eq!(progress.request().await.0.id, id);
        assert!(progress.requested.notified().now_or_never().is_none());

        let (mut writer, mut reader) = tokio::io::duplex(128);
        let mut output = Vec::new();
        let read = read_output(
            &mut reader,
            &mut output,
            Some((&progress, "mu index")),
            OutputStream::Stdout,
        );
        let observe = async {
            writer
                .write_all(b"\\ indexing messages; checked: 2\r")
                .await
                .unwrap();
            loop {
                updates.changed().await.unwrap();
                let current = json!(&*updates.borrow_and_update());
                assert_eq!(current["phase"], "indexing");
                if current["messages"] == json!(["indexing messages; checked: 2"]) {
                    break;
                }
            }
            writer.write_all(b"indexing finished").await.unwrap();
            writer.shutdown().await.unwrap();
        };
        let (result, ()) = time::timeout(Duration::from_secs(2), async {
            tokio::join!(read, observe)
        })
        .await
        .unwrap();
        result.unwrap();
        progress.finish(None).await;
        assert_ne!(progress.request().await.0.id, id);
        let completed = json!(progress.snapshot(id).await.unwrap());
        assert_eq!(completed["phase"], "completed");
        assert_eq!(
            completed["messages"],
            json!(["indexing messages; checked: 2", "indexing finished"])
        );
    }

    #[tokio::test]
    async fn refresh_coalesces_requests_while_indexing() {
        let directory = tempfile::tempdir().unwrap();
        let client = directory.path().join("emacsclient");
        let ready = directory.path().join("ready");
        let write_reply = |result: &str| {
            std::fs::write(
                &ready,
                serde_json::to_string(&json!({"result": result}).to_string()).unwrap(),
            )
            .unwrap();
        };
        let write_messages = |messages: serde_json::Value| {
            let encoded = STANDARD.encode(json!({"messages": messages}).to_string());
            write_reply(&serde_json::to_string(&encoded).unwrap());
        };
        write_messages(json!([
            {"message_id": "latest@example.org", "subject": "带引号的“邮件”"},
            {"message_id": "earlier@example.org", "subject": null}
        ]));
        std::fs::write(
            &client,
            r##"#!/bin/sh
case "$4" in
    *loki-assistant-mail-unread-for-refresh*) ;;
    *) exit 1 ;;
esac
if [ -f "$0.busy" ]; then
    printf '%s\n' '"{\"result\":\"busy\"}"'
else
    cat "${0%/*}/ready"
fi
printf 'eval\n' >> "$0.calls"
"##,
        )
        .unwrap();
        std::fs::set_permissions(&client, std::fs::Permissions::from_mode(0o700)).unwrap();
        let busy = client.with_extension("busy");
        let calls = client.with_extension("calls");
        std::fs::write(&busy, "").unwrap();

        let config = Arc::new(ConfigService::from_registry());
        config
            .replace("emacs", "emacsclient_path", json!(client))
            .await
            .unwrap();
        let service = test_service(config);
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.sync_loop().await }
        });
        // 自动同步关闭时，启动仍应自动向 Emacs 查询未读邮件。
        time::timeout(Duration::from_secs(2), async {
            while !calls.exists() {
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        for _ in 0..10 {
            service.refresh_requested.notify_one();
        }
        time::sleep(Duration::from_millis(100)).await;
        let attempted_while_busy = std::fs::read_to_string(&calls).unwrap();
        std::fs::remove_file(busy).unwrap();
        let refreshed = time::timeout(REFRESH_RETRY_INTERVAL + Duration::from_secs(2), async {
            loop {
                if let Ok(status) = service.status.value(MODULE_ID, "unread_count").await {
                    break status.value;
                }
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        time::sleep(Duration::from_millis(100)).await;
        task.abort();
        let _ = task.await;
        let attempts = std::fs::read_to_string(calls).unwrap();

        assert_eq!(attempted_while_busy, "eval\n");
        assert_eq!(refreshed.unwrap(), json!(2));
        let read_status = async |key| service.status.value(MODULE_ID, key).await.unwrap().value;
        assert_eq!(
            read_status("unread_message_ids").await,
            json!(["latest@example.org", "earlier@example.org"])
        );
        assert_eq!(
            read_status("unread_subjects").await,
            json!(["带引号的“邮件”", "无主题"])
        );
        assert_eq!(attempts, "eval\neval\n");

        write_reply("unavailable");
        assert!(service.refresh_unread(&mut None).await.is_err());
        write_reply("\"malformed\"");
        assert!(service.refresh_unread(&mut None).await.is_err());
        assert_eq!(read_status("unread_count").await, json!(2));
        write_messages(json!([]));
        service.refresh_unread(&mut None).await.unwrap();
        assert_eq!(read_status("unread_count").await, json!(0));
    }

    #[tokio::test]
    async fn retains_mbsync_diagnostics_when_services_times_out() {
        let error = run(
            Command::new("/bin/sh").args([
                "-c",
                "printf '%s\n' 'Cannot connect to imap.example.org (192.0.2.1:993): Connection refused' >&2; exec /bin/sleep 30",
            ]),
            "mbsync",
            Duration::from_secs(1),
            None,
        )
        .await
        .unwrap_err();
        assert!(error.contains("mbsync 执行超过 1 秒"));
        assert!(error.contains("连接 imap.example.org:993 被拒绝"));
    }
}
