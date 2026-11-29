use loki_services_macros::loki_status;

use crate::modules::status::model::{
    StatusFieldMetadata, StatusItemMetadata, StatusModuleMetadata, StatusSchema,
};

use super::{CONNECTION, EXPORTS, MODULE_ID, NODE_ID};

#[loki_status]
fn webdav_status() -> StatusModuleMetadata {
    StatusModuleMetadata {
        id: MODULE_ID.into(),
        name: "WebDAV 同步".into(),
        description: "已登记的 WebDAV 节点及其最近的连接信息。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![
            StatusItemMetadata::new(
                NODE_ID,
                "节点 Endpoint ID",
                "已登记节点的公钥。",
                StatusSchema::string(),
            )
            .local_only(),
            StatusItemMetadata::new(
                CONNECTION,
                "节点连接信息",
                "由已认证的 WebDAV 节点报告的公网 IP 和 HTTP 端口。",
                StatusSchema::Object {
                    fields: vec![
                        StatusFieldMetadata::new(
                            "public_ip",
                            "公网 IP",
                            "节点报告的公网 IP，未知时为空。",
                            StatusSchema::string(),
                        )
                        .nullable(),
                        StatusFieldMetadata::new(
                            "port",
                            "WebDAV HTTP 端口",
                            "节点上正在监听的 WebDAV HTTP 端口。",
                            StatusSchema::Integer,
                        ),
                    ],
                },
            )
            .local_only(),
            StatusItemMetadata::new(
                EXPORTS,
                "目录访问地址",
                "在线节点已确认的目录及其回环访问地址。",
                StatusSchema::Array {
                    items: Box::new(StatusSchema::Object {
                        fields: vec![
                            StatusFieldMetadata::new(
                                "name",
                                "目录名称",
                                "WebDAV 导出的目录名称。",
                                StatusSchema::string(),
                            ),
                            StatusFieldMetadata::new(
                                "url",
                                "访问地址",
                                "节点本机或使用相同端口转发时可使用的回环 URL。",
                                StatusSchema::string(),
                            ),
                        ],
                    }),
                },
            )
            .local_only(),
        ],
    }
}
