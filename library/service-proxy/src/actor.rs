use std::sync::mpsc;

type Command<S> = Box<dyn FnOnce(&mut S) + Send>;

/// 独立线程处理同步入口的请求，也可在单线程 Tokio runtime 中调用。
pub(crate) struct Actor<S>(mpsc::Sender<Command<S>>);

impl<S> Clone for Actor<S> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<S: Send + 'static> Actor<S> {
    pub(crate) fn start(mut state: S, name: &str) -> Self {
        let (sender, receiver) = mpsc::channel::<Command<S>>();
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    command(&mut state);
                }
            })
            .expect("无法启动状态处理线程");
        Self(sender)
    }

    pub(crate) fn post(&self, command: impl FnOnce(&mut S) + Send + 'static) {
        assert!(self.0.send(Box::new(command)).is_ok(), "状态处理线程已退出");
    }

    pub(crate) fn call<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut S) -> T + Send + 'static,
    ) -> T {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.post(move |state| {
            let _ = sender.send(command(state));
        });
        receiver.recv().expect("状态处理线程未返回结果")
    }
}
