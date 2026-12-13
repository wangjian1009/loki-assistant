mod protocol;
mod routes;
mod service;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use axum::Router;

use crate::modules::discover::registry::ModuleRegistration;

use self::service::ArchiveService;

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static ARCHIVE_MODULE: ModuleRegistration = ModuleRegistration {
    id: "archive",
    name: "归档",
    description: "接收分享的文件，供本机和已绑定设备按文件类型查询与预览。",
    version: env!("CARGO_PKG_VERSION"),
};

#[derive(Debug)]
pub(crate) struct Module(ArchiveService);

impl Module {
    pub(crate) fn new(directory: Option<PathBuf>) -> Self {
        Self(ArchiveService::new(directory))
    }

    pub(crate) fn router(&self) -> Router {
        routes::router(self.0.clone())
    }
}
