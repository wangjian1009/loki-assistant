mod protocol;
mod routes;
mod service;
mod status;

#[cfg(test)]
mod tests;

pub use service::ElfeedService;

use crate::modules::discover::registry::ModuleRegistration;

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static ELFEED_MODULE: ModuleRegistration = ModuleRegistration {
    id: "elfeed",
    name: "Elfeed RSS",
    description: "经 Emacs elfeed 提供 RSS 阅读能力。",
    version: env!("CARGO_PKG_VERSION"),
};
