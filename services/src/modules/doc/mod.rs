mod daily;
mod protocol;
mod routes;
mod service;

#[cfg(test)]
mod tests;

pub use service::DocService;

#[cfg(test)]
pub(crate) fn relay_test_daily_router(directory: std::path::PathBuf) -> axum::Router {
    tests::doc_router_at(Some(directory))
}

use crate::modules::discover::registry::ModuleRegistration;

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static DOC_MODULE: ModuleRegistration = ModuleRegistration {
    id: "doc",
    name: "文档",
    description: "通过 Emacs 和 Org-roam 读取文档、查询和更新日记块、保存网页全文及管理稍后阅读。",
    version: env!("CARGO_PKG_VERSION"),
};
