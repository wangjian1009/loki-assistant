use std::time::Duration;

use dav_server::{
    davpath::DavPath,
    ls::{DavLock, DavLockSystem, LsFuture},
    memls::MemLs,
};
use tokio::sync::{mpsc, oneshot};
use xmltree::Element;

type Operation = Box<dyn for<'a> FnOnce(&'a MemLs) -> LsFuture<'a, ()> + Send>;

#[derive(Clone, Debug)]
pub(super) struct Locks(mpsc::Sender<Operation>);

impl Locks {
    pub(super) fn start() -> Self {
        let (sender, mut requests) = mpsc::channel::<Operation>(32);
        tokio::spawn(async move {
            let locks = MemLs::new();
            while let Some(request) = requests.recv().await {
                request(&locks).await;
            }
        });
        Self(sender)
    }

    fn call<T: Send + 'static>(
        &self,
        operation: impl for<'a> FnOnce(&'a MemLs) -> LsFuture<'a, T> + Send + 'static,
    ) -> LsFuture<'_, T> {
        Box::pin(async move {
            let (reply, result) = oneshot::channel();
            let request: Operation = Box::new(|locks| {
                Box::pin(async move {
                    let _ = reply.send(operation(locks).await);
                })
            });
            self.0.send(request).await.expect("WebDAV 锁任务已停止");
            result.await.expect("WebDAV 锁任务未返回结果")
        })
    }
}

impl DavLockSystem for Locks {
    fn lock(
        &self,
        path: &DavPath,
        principal: Option<&str>,
        owner: Option<&Element>,
        timeout: Option<Duration>,
        shared: bool,
        deep: bool,
    ) -> LsFuture<'_, Result<DavLock, DavLock>> {
        let path = path.clone();
        let principal = principal.map(str::to_owned);
        let owner = owner.cloned();
        self.call(move |locks| {
            locks.lock(
                &path,
                principal.as_deref(),
                owner.as_ref(),
                timeout,
                shared,
                deep,
            )
        })
    }

    fn unlock(&self, path: &DavPath, token: &str) -> LsFuture<'_, Result<(), ()>> {
        let path = path.clone();
        let token = token.to_owned();
        self.call(move |locks| locks.unlock(&path, &token))
    }

    fn refresh(
        &self,
        path: &DavPath,
        token: &str,
        timeout: Option<Duration>,
    ) -> LsFuture<'_, Result<DavLock, ()>> {
        let path = path.clone();
        let token = token.to_owned();
        self.call(move |locks| locks.refresh(&path, &token, timeout))
    }

    fn check(
        &self,
        path: &DavPath,
        principal: Option<&str>,
        ignore_principal: bool,
        deep: bool,
        submitted_tokens: &[String],
    ) -> LsFuture<'_, Result<(), DavLock>> {
        let path = path.clone();
        let principal = principal.map(str::to_owned);
        let tokens = submitted_tokens.to_vec();
        self.call(move |locks| {
            locks.check(&path, principal.as_deref(), ignore_principal, deep, &tokens)
        })
    }

    fn discover(&self, path: &DavPath) -> LsFuture<'_, Vec<DavLock>> {
        let path = path.clone();
        self.call(move |locks| locks.discover(&path))
    }

    fn delete(&self, path: &DavPath) -> LsFuture<'_, Result<(), ()>> {
        let path = path.clone();
        self.call(move |locks| locks.delete(&path))
    }
}
