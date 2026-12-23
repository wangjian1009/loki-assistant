mod actor;
pub mod agent_shell;
pub mod alert;
pub mod archive;
pub mod debug_http;
pub mod doc;
pub mod download;
pub mod reading;
pub mod rss;
// Dy 只在私有变体中提供，public 变体不编译该模块，产物中不残留任何 Dy 符号。
#[cfg(feature = "assistant_private")]
pub mod dy;
pub mod error;
pub mod mail;
pub mod network;
pub mod pairing;
pub mod password;
pub mod service_proxy;
pub mod slack;
mod translation;
