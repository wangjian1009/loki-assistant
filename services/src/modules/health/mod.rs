mod medication;
mod protocol;
mod routes;
mod service;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::Router;

use crate::modules::{discover::registry::ModuleRegistration, emacs::service::EmacsService};
use crate::runtime::RuntimeState;

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static HEALTH_MODULE: ModuleRegistration = ModuleRegistration {
    id: "health",
    name: "服务健康",
    description: "提供服务健康状态、健康日记及服药计划同步。",
    version: env!("CARGO_PKG_VERSION"),
};

#[derive(Clone, Debug)]
pub struct Module {
    diary: service::HealthService,
}

impl Module {
    pub fn new(emacs: Arc<EmacsService>) -> Self {
        Self {
            diary: service::HealthService::new(emacs),
        }
    }

    pub fn router(&self, runtime: Arc<RuntimeState>) -> Router {
        routes::router(runtime).merge(self.diary.router())
    }
}
