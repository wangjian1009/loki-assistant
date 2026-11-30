use std::{collections::HashSet, time::Duration};

use loki_services_macros::loki_status;
use serde::Deserialize;
use serde_json::json;
use tokio::time::timeout;

use super::{MODULE_ID, MailService, decode_emacs_payload, encoded_emacs_payload};
use crate::modules::{
    notification::protocol::NotificationRequest,
    status::model::{
        StatusFieldMetadata as Field, StatusItemMetadata, StatusModuleMetadata, StatusSchema,
    },
};

const UNREAD_COUNT: &str = "unread_count";
const UNREAD_SUBJECTS: &str = "unread_subjects";
const UNREAD_MESSAGE_IDS: &str = "unread_message_ids";
const UNREAD_PREVIEW_LIMIT: usize = 20;
pub(super) const SYNC_RUNS: &str = "sync_runs";
const QUERY_DEADLINE: Duration = Duration::from_secs(15);

#[derive(Debug, Deserialize)]
struct UnreadResult {
    messages: Vec<IndexedMail>,
}

#[derive(Debug, Deserialize)]
struct IndexedMail {
    message_id: String,
    subject: Option<String>,
}

impl IndexedMail {
    fn display_subject(&self) -> String {
        self.subject
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("无主题")
            .chars()
            .take(200)
            .collect()
    }
}

#[loki_status]
fn mail_status() -> StatusModuleMetadata {
    StatusModuleMetadata {
        id: MODULE_ID.into(),
        name: "邮件".into(),
        description: "Emacs mu4e 收件箱书签中的未读邮件状态。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            StatusItemMetadata::new(
                UNREAD_COUNT,
                "未读邮件数",
                "符合 Emacs mu4e 收件箱书签查询的未读邮件数量。",
                StatusSchema::Integer,
            ),
            StatusItemMetadata::new(
                UNREAD_SUBJECTS,
                "未读邮件主题",
                "收件箱书签中最近 20 封未读邮件的主题，按时间倒序排列。",
                StatusSchema::Array {
                    items: Box::new(StatusSchema::string()),
                },
            ),
            StatusItemMetadata::new(
                UNREAD_MESSAGE_IDS,
                "未读邮件 ID",
                "与未读邮件主题逐项对应的 Message-ID。",
                StatusSchema::Array {
                    items: Box::new(StatusSchema::string()),
                },
            ),
            StatusItemMetadata::new(
                SYNC_RUNS,
                "邮件同步进度",
                "当前和最近的邮件同步任务及其阶段。",
                StatusSchema::Array {
                    items: Box::new(StatusSchema::Object {
                        fields: vec![
                            Field::new("id", "任务 ID", "同步任务标识。", StatusSchema::string()),
                            Field::new("phase", "阶段", "邮件同步阶段。", StatusSchema::string()),
                        ],
                    }),
                },
            ),
        ],
    }
}

impl MailService {
    pub(super) async fn refresh_unread(
        &self,
        seen: &mut Option<HashSet<String>>,
    ) -> Result<(), String> {
        let messages = self.unread_mail().await?.messages;
        let (message_ids, subjects): (Vec<_>, Vec<_>) = messages
            .iter()
            .take(UNREAD_PREVIEW_LIMIT)
            .map(|mail| (&mail.message_id, mail.display_subject()))
            .unzip();
        self.status
            .publish_many(
                [(
                    MODULE_ID.into(),
                    [
                        (UNREAD_COUNT.into(), json!(messages.len())),
                        (UNREAD_SUBJECTS.into(), json!(subjects)),
                        (UNREAD_MESSAGE_IDS.into(), json!(message_ids)),
                    ]
                    .into(),
                )]
                .into(),
            )
            .await
            .map_err(|error| format!("发布未读邮件失败：{error}"))?;
        let Some(seen) = seen else {
            *seen = Some(messages.into_iter().map(|mail| mail.message_id).collect());
            return Ok(());
        };
        for mail in messages {
            if seen.insert(mail.message_id.clone()) {
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("message_id", &mail.message_id)
                    .finish();
                self.notification.trigger(NotificationRequest {
                    app: Some(MODULE_ID.into()),
                    title: "新邮件".into(),
                    body: Some(mail.display_subject()),
                    callback_url: Some(format!("/emacs/mail/open?{query}")),
                });
            }
        }
        Ok(())
    }

    async fn unread_mail(&self) -> Result<UnreadResult, String> {
        let script = encoded_emacs_payload(
            r#"(when (require 'loki-assistant-mail nil t)
                 (loki-assistant-mail-unread-for-refresh))"#,
        );
        let reply = timeout(QUERY_DEADLINE, self.emacs.eval_running(&script))
            .await
            .map_err(|_| "等待 Emacs 查询未读邮件超时。".to_owned())?
            .map_err(|error| format!("Emacs 查询未读邮件失败：{error}"))?;
        match reply.as_deref() {
            None | Some("nil" | "unavailable") => Err("Emacs 或 mu4e 暂不可用。".into()),
            Some("busy") => Err("mu4e 正在更新索引。".into()),
            Some(result) => decode_emacs_payload(result)
                .ok_or_else(|| "无法读取 Emacs 的未读邮件查询结果。".into()),
        }
    }
}
