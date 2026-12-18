mod protocol;
mod routes;
mod service;

#[cfg(test)]
mod tests;

pub(crate) use protocol::DocumentSummary;
pub use service::DocService;

use crate::modules::discover::registry::ModuleRegistration;

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static DOC_MODULE: ModuleRegistration = ModuleRegistration {
    id: "doc",
    name: "文档",
    description: "通过 Emacs 和 Org-roam 读取文档、保存网页全文及管理稍后阅读。",
    version: env!("CARGO_PKG_VERSION"),
};
