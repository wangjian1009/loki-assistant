use std::{io, sync::mpsc, thread};

use tokio::sync::oneshot;

type Command<S> = Box<dyn FnOnce(&mut S) + Send>;

/// 让同步入口和异步入口都能向独立的状态线程发送消息。
pub(crate) struct Actor<S>(mpsc::Sender<Command<S>>);

impl<S: Send + 'static> Actor<S> {
    pub(crate) fn start(name: &str, mut state: S) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<Command<S>>();
        thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                for command in receiver {
                    command(&mut state);
                }
            })?;
        Ok(Self(sender))
    }

    pub(crate) fn post(&self, command: impl FnOnce(&mut S) + Send + 'static) -> bool {
        self.0.send(Box::new(command)).is_ok()
    }

    pub(crate) fn request<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut S) -> T + Send + 'static,
    ) -> Option<T> {
        let (reply, response) = mpsc::sync_channel(1);
        self.post(move |state| {
            let _ = reply.send(command(state));
        });
        response.recv().ok()
    }

    pub(crate) fn call<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut S) -> T + Send + 'static,
    ) -> T {
        self.request(command).expect("状态任务已停止")
    }

    pub(crate) async fn request_async<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut S) -> T + Send + 'static,
    ) -> Option<T> {
        let (reply, response) = oneshot::channel();
        self.post(move |state| {
            let _ = reply.send(command(state));
        });
        response.await.ok()
    }
}
