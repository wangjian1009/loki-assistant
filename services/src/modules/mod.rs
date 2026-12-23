//! 控制中心业务模块。

pub mod alert;
pub(crate) mod archive;
pub mod config;
pub mod control_center;
pub mod discover;
pub mod doc;
pub(crate) mod download;
pub(crate) mod dy;
pub mod elfeed;
pub mod emacs;
pub mod health;
pub mod llm;
mod mail;
pub mod network;
pub mod notification;
pub mod password;
pub(crate) mod reading;
pub mod service;
pub mod slack;
mod translation;
pub(crate) mod webdav;
pub mod xbloom;

pub mod status;
