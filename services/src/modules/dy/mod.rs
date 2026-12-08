mod config;
mod media_cache;
mod playback;
mod protocol;
mod routes;
mod service;
mod upstream;

pub(crate) use service::DyService;

use crate::modules::discover::registry::ModuleRegistration;

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static DY_MODULE: ModuleRegistration = ModuleRegistration {
    id: "dy",
    name: "dy",
    description: "搜索 Dy 视频、获取缩略图、播放 HLS 并发起通用下载。",
    version: env!("CARGO_PKG_VERSION"),
};
