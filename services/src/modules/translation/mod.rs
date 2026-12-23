//! 通过本机 LLM 代理翻译有序文本段，客户端保留原文和排版。
mod cache;
mod config;
mod engine;
mod routes;
#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use axum::Router;
use futures_util::future::{BoxFuture, WeakShared};
use tokio::sync::Semaphore;

use crate::{
    modules::{
        config::service::ConfigService,
        discover::registry::{MODULE_DESCRIPTORS, ModuleRegistration},
    },
    process::Process,
    runtime::RuntimeConfig,
    services::{EXTENSIONS, ExtensionFuture, ExtensionRegistration, ServiceExtension},
};

const MODULE: &str = "translation";
const CLIENT: &str = "translation";

#[linkme::distributed_slice(MODULE_DESCRIPTORS)]
static DESCRIPTOR: ModuleRegistration = ModuleRegistration {
    id: MODULE,
    name: "AI 翻译",
    description: "使用本机 AI 统一代理分批翻译文本，按原顺序推送译文。",
    version: env!("CARGO_PKG_VERSION"),
};

#[linkme::distributed_slice(EXTENSIONS)]
static EXTENSION: ExtensionRegistration = ExtensionRegistration {
    build: |context| {
        let directory = ConfigService::storage_path()
            .ok()
            .and_then(|p| Some(p.parent()?.parent()?.join(".cache/assistant/translation")));
        Arc::new(TranslationModule(Arc::new(TranslationService::new(
            context.config.clone(),
            directory,
        ))))
    },
};

type Job = BoxFuture<'static, Result<Vec<engine::Translated>, &'static str>>;

#[derive(Debug)]
struct TranslationService {
    config: Arc<ConfigService>,
    address: OnceLock<SocketAddr>,
    active: Process<HashMap<[u8; 32], WeakShared<Job>>>,
    cache: Process<cache::Cache>,
    slots: Arc<Semaphore>,
}

impl TranslationService {
    fn new(config: Arc<ConfigService>, directory: Option<PathBuf>) -> Self {
        Self {
            config,
            address: OnceLock::new(),
            active: Process::start(HashMap::new()),
            cache: Process::start(cache::Cache::new(directory)),
            slots: Arc::new(Semaphore::new(4)),
        }
    }
}

#[derive(Debug)]
struct TranslationModule(Arc<TranslationService>);

impl ServiceExtension for TranslationModule {
    fn router(&self) -> Router {
        crate::http::mount_routes(Router::new(), MODULE).with_state(self.0.clone())
    }

    fn run(self: Arc<Self>, port: u16) -> ExtensionFuture<'static> {
        // 地址只取启动时的回环监听配置，端口以实际绑定结果为准。
        if let Ok(runtime) = RuntimeConfig::from_env(port) {
            let _ = self
                .0
                .address
                .set(SocketAddr::new(runtime.http_addr.ip(), port));
        }
        Box::pin(std::future::ready(()))
    }

    fn stop(&self) -> ExtensionFuture<'_> {
        Box::pin(std::future::ready(()))
    }
}
