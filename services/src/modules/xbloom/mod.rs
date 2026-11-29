mod brew_log;
mod protocol;
mod routes;
mod service;

#[cfg(test)]
mod tests;

pub use service::XbloomService;

use crate::modules::discover::registry::ModuleRegistration;

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static XBLOOM_MODULE: ModuleRegistration = ModuleRegistration {
    id: "xbloom",
    name: "xBloom",
    description: "查询 Org 配方库和日记，并与已绑定设备同步配方和冲煮日志。",
    version: env!("CARGO_PKG_VERSION"),
};
