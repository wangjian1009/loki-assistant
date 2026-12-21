use std::{
    fs::File,
    future::Future,
    os::fd::{AsRawFd, RawFd},
    pin::Pin,
    sync::Arc,
};

pub use loki_service_proxy::doc::{Doc, DocDownloadError, DocumentFormat, DownloadedDocument};

use crate::password::gpg;

type DecryptFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
type DecryptRequest = dyn Fn(RawFd, RawFd) -> DecryptFuture + Send + Sync;

/// 应用层注册的解密入口。每个调用方可绑定自己的前台 Ability。
#[derive(Clone)]
pub struct GpgDecryptor {
    request: Arc<DecryptRequest>,
}

impl GpgDecryptor {
    /// 回调借用密文文件和明文输出，返回后由 Rust 关闭本端描述符。
    pub fn new<F, Fut>(request: F) -> Self
    where
        F: Fn(RawFd, RawFd) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        Self {
            request: Arc::new(move |ciphertext, plaintext| {
                Box::pin(request(ciphertext, plaintext))
            }),
        }
    }

    /// 收到授权和解密结果后，将明文交给调用方。
    #[cfg(target_env = "ohos")]
    pub async fn decrypt(&self, ciphertext: File) -> Result<Vec<u8>, String> {
        let output = gpg::create_output()?;
        (self.request)(ciphertext.as_raw_fd(), output.as_raw_fd()).await?;
        tokio::task::spawn_blocking(move || gpg::read_output(output))
            .await
            .map_err(|_| "无法读取解密结果".to_owned())?
    }

    #[cfg(not(target_env = "ohos"))]
    pub async fn decrypt(&self, ciphertext: File) -> Result<Vec<u8>, String> {
        let (read, write) = gpg::create_pipe()?;
        let reading = tokio::task::spawn_blocking(move || gpg::read_plaintext(read));
        let result = (self.request)(ciphertext.as_raw_fd(), write.as_raw_fd()).await;
        drop(write);
        result?;
        reading.await.map_err(|_| "无法读取解密结果".to_owned())?
    }
}
