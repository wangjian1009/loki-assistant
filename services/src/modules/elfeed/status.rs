use loki_services_macros::loki_status;

use crate::modules::status::model::{
    StatusFieldMetadata as Field, StatusItemMetadata, StatusModuleMetadata, StatusSchema,
};

#[loki_status]
fn elfeed_status_metadata() -> StatusModuleMetadata {
    StatusModuleMetadata {
        id: "elfeed".into(),
        name: "Elfeed RSS".into(),
        description: "经 Emacs elfeed 提供 RSS 阅读能力的状态。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            StatusItemMetadata::new(
                "unread_count",
                "未读条目数",
                "Elfeed 当前搜索过滤器范围内带有 unread 标签的条目数。",
                StatusSchema::Integer,
            ),
            StatusItemMetadata::new(
                "update",
                "更新进度",
                "Elfeed RSS 更新队列状态。",
                StatusSchema::Object {
                    fields: vec![
                        Field::new(
                            "updating",
                            "更新中",
                            "更新队列是否非空。",
                            StatusSchema::Boolean,
                        ),
                        Field::new(
                            "pending_feeds",
                            "待更新订阅数",
                            "更新队列中剩余订阅数。",
                            StatusSchema::Integer,
                        ),
                        Field::new(
                            "last_update",
                            "最后更新时间",
                            "最后一次数据库更新时间，Unix 秒。",
                            StatusSchema::Integer,
                        ),
                    ],
                },
            ),
        ],
    }
}
