//! 密钥导出 actor：后台任务发起与去重、成功结果内存缓存、到期清理。
//!
//! 可变状态（缓存、进行中标志、等待者回复通道、到期定时器）只由本 actor
//! 任务独占，外部经 `mpsc` 发送 [`ExportMessage`]，随消息附一次性回复通道。
//! 后台导出任务由 actor `tokio::spawn`，脱离请求生命周期：请求返回、超时、
//! 手机端断开都不会取消导出或杀掉其 gpg 子进程；子进程句柄由后台任务独占
//! 持有直至任务结束。

use std::{future, pin::Pin, sync::Arc, time::Duration};

use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

use super::service::{ExportedSecretKey, PasswordError, Store};
use crate::modules::notification::{NotificationService, protocol::NotificationRequest};

/// 后台导出任务总超时，同时作为导出 gpg 命令的单命令超时。
///
/// 依据：gpg-agent `pinentry-timeout` 默认 0（agent 不限制 pinentry 等待，
/// 见 man gpg-agent），此时 pinentry-mac 使用自身默认 60 秒输入窗口
/// （pinentry-mac 源码 pinentry.c：`pinentry.timeout = 60`）；取 120 秒
/// 覆盖人工输入口令并为导出本身留出余量。
pub(super) const EXPORT_TASK_TIMEOUT: Duration = Duration::from_secs(120);

/// 导出成功结果的内存缓存时长；仅驻内存，到期由 actor 定时器自行清除。
pub(super) const EXPORT_CACHE_TTL: Duration = Duration::from_secs(300);

/// 单次请求等待 actor 应答的最长时间；超时返回 `ExportInProgress`。
pub(super) const EXPORT_WAIT: Duration = Duration::from_secs(1);

/// 共享的导出成功结果；armor 以 `Zeroizing` 持有，最后一个引用 Drop 时擦除。
pub(crate) type SharedKeys = Arc<Vec<ExportedSecretKey>>;

type ExportReply = Result<SharedKeys, PasswordError>;

/// actor 消息：请求私钥，结果经随附的一次性回复通道返回。
pub(super) enum ExportMessage {
    Acquire {
        /// 来源设备标识（绑定设备 Endpoint ID，本机调用为 `local`），
        /// 仅用于日志与通知，不参与导出逻辑。
        device: String,
        passphrase: Option<Zeroizing<String>>,
        reply: oneshot::Sender<ExportReply>,
    },
}

/// 后台导出任务的完成事件。
enum ExportEvent {
    Finished(ExportReply),
}

/// 到期定时器动作：让 select 分支对定时器的借用与消息处理互不冲突。
enum TimerAction {
    Keep,
    Clear,
    Reset(Pin<Box<tokio::time::Sleep>>),
}

/// 密钥导出 actor 任务。
pub(super) struct ExportVault {
    store: Arc<Store>,
    notification: Arc<NotificationService>,
    incoming: mpsc::UnboundedReceiver<ExportMessage>,
    events: mpsc::UnboundedReceiver<ExportEvent>,
    events_tx: mpsc::UnboundedSender<ExportEvent>,
}

impl ExportVault {
    /// 启动 actor 任务，返回消息入口句柄。
    pub(super) fn start(
        store: Arc<Store>,
        notification: Arc<NotificationService>,
    ) -> mpsc::UnboundedSender<ExportMessage> {
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let (events_tx, events) = mpsc::unbounded_channel();
        let vault = Self {
            store,
            notification,
            incoming,
            events,
            events_tx,
        };
        tokio::spawn(vault.run());
        incoming_tx
    }

    async fn run(self) {
        let Self {
            store,
            notification,
            mut incoming,
            mut events,
            events_tx,
        } = self;
        // 以下可变状态只由本任务读写。
        let mut cache: Option<SharedKeys> = None;
        let mut waiters: Vec<oneshot::Sender<ExportReply>> = Vec::new();
        let mut in_flight = false;
        let mut expiry: Option<Pin<Box<tokio::time::Sleep>>> = None;
        loop {
            let action = tokio::select! {
                message = incoming.recv() => match message {
                    Some(ExportMessage::Acquire { device, passphrase, reply }) => {
                        // 危险操作感知：每次请求到达都记日志；系统通知只在
                        // 命中缓存或发起新任务时发送，trigger 为后台提交，
                        // 不阻塞应答。
                        log::info!("密钥导出请求到达：device={device}");
                        if let Some(keys) = &cache {
                            // 缓存命中：发送到达通知并立即应答。
                            notify_export_request(&notification, &device);
                            let _ = reply.send(Ok(Arc::clone(keys)));
                        } else {
                            // 结果未决：只登记等待者、不应答，由调用方 1 秒超时
                            // 返回「导出中」。
                            waiters.push(reply);
                            if !in_flight {
                                // 同一时刻只允许一个后台导出任务（并发去重），
                                // 后续请求共享该任务的结果。任务携带的口令仅
                                // 用于本次导出。
                                notify_export_request(&notification, &device);
                                in_flight = true;
                                log::info!("密钥导出后台任务启动");
                                let store = Arc::clone(&store);
                                let events = events_tx.clone();
                                tokio::spawn(async move {
                                    let result = tokio::time::timeout(
                                        EXPORT_TASK_TIMEOUT,
                                        store.export_keys_with_timeout(
                                            passphrase.as_ref(),
                                            EXPORT_TASK_TIMEOUT,
                                        ),
                                    )
                                    .await
                                    .map_err(|_| PasswordError::Timeout)
                                    .and_then(|result| result)
                                    .map(Arc::new);
                                    let _ = events.send(ExportEvent::Finished(result));
                                });
                            }
                        }
                        TimerAction::Keep
                    }
                    // 全部句柄已丢弃：退出，缓存随局部变量 Drop 被 zeroize。
                    None => break,
                },
                event = events.recv() => match event {
                    Some(ExportEvent::Finished(result)) => {
                        // 任务结束：无论成败都清除进行中标志并应答全部等待者。
                        in_flight = false;
                        let action = match &result {
                            Ok(keys) => {
                                // 成功结果写入内存缓存，到期定时器由本 select
                                // 循环自行驱动清理。
                                log::info!("密钥导出后台任务成功，共 {} 个私钥", keys.len());
                                cache = Some(Arc::clone(keys));
                                log::info!(
                                    "密钥导出结果写入内存缓存，{} 秒后过期",
                                    EXPORT_CACHE_TTL.as_secs()
                                );
                                TimerAction::Reset(Box::pin(tokio::time::sleep(
                                    EXPORT_CACHE_TTL,
                                )))
                            }
                            // 失败不缓存；进行中标志已清除，重试请求可重新发起。
                            // 失败通知只含中文原因类别与时间，不含口令、私钥
                            // armor 或 GPG 原始错误。
                            Err(error) => {
                                log::info!(
                                    "密钥导出后台任务失败：code={}",
                                    error.code()
                                );
                                notify_export_failure(&notification, error);
                                TimerAction::Keep
                            }
                        };
                        for waiter in waiters.drain(..) {
                            let _ = waiter.send(result.clone());
                        }
                        action
                    }
                    // events_tx 由本任务持有，通道不应关闭。
                    None => break,
                },
                // 缓存到期：actor 自身的时间驱动清理，不依赖外部调用触发。
                _ = async {
                    match &mut expiry {
                        Some(timer) => timer.await,
                        None => future::pending().await,
                    }
                } => {
                    log::info!("密钥导出内存缓存过期，已清除");
                    cache = None;
                    TimerAction::Clear
                }
            };
            expiry = match action {
                TimerAction::Keep => expiry,
                TimerAction::Clear => None,
                TimerAction::Reset(timer) => Some(timer),
            };
        }
    }
}

/// 危险操作感知：命中缓存或发起新后台任务的导出请求到达时向用户发送系统
/// 通知，只含来源设备标识与时间；后台任务进行中到达的重复请求（返回 409）
/// 不通知，避免客户端自动重试刷屏。`trigger` 后台提交，不阻塞 actor 与
/// 请求应答。
fn notify_export_request(notification: &NotificationService, device: &str) {
    notification.trigger(NotificationRequest {
        title: "密码密钥导出请求".to_owned(),
        body: Some(format!(
            "有设备正在请求导出 GPG 私钥，属危险操作，请确认是本人发起。\n来源设备：{device}\n时间：{}",
            now_text()
        )),
        app: None,
        callback_url: None,
    });
}

/// 导出后台任务失败通知：正文为中文失败类别（口令输入失败、超时、私钥
/// 不存在等），不含口令、私钥 armor 或 GPG 原始错误。
fn notify_export_failure(notification: &NotificationService, error: &PasswordError) {
    notification.trigger(NotificationRequest {
        title: "密码密钥导出失败".to_owned(),
        body: Some(format!("{error}\n时间：{}", now_text())),
        app: None,
        callback_url: None,
    });
}

/// 通知正文使用的本地时间文本。
fn now_text() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}
