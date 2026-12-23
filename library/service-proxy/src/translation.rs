//! 订阅翻译服务的有限事件流。每次请求独占接收端，切换文章时随接收端取消。
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::{
    network::{RequestHandle, ResponsError, ServiceRequest, SseEventType, SseUpdate},
    service_proxy::ServiceProxy,
};

#[derive(Serialize, Debug)]
pub(crate) struct Segment {
    pub id: String,
    pub kind: &'static str,
    pub text: String,
}

#[derive(Deserialize, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Progress {
    Started { total: usize },
    Segment { id: String, text: String },
    Completed,
    Failed { message: String },
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Translation {
        data: Progress,
    },
    #[serde(other)]
    Unknown,
}

impl SseEventType for Event {
    fn supported(&self) -> bool {
        matches!(self, Self::Translation { .. })
    }
}

pub(crate) struct Stream {
    request: RequestHandle,
    events: mpsc::UnboundedReceiver<Result<Progress, ResponsError>>,
}

impl Stream {
    pub fn open(proxy: &ServiceProxy, generation: u64, segments: &[Segment]) -> Self {
        let (sender, events) = mpsc::unbounded_channel();
        let end = sender.clone();
        let request = proxy.request_sse::<Event>(
            generation,
            ServiceRequest {
                method: http::Method::POST,
                path: "/translation/translations".into(),
                query: vec![],
                headers: vec![],
                body: Some(serde_json::json!({
                    "source_language": "auto",
                    "target_language": "zh-CN",
                    "segments": segments,
                })),
            },
            move |update| {
                if let SseUpdate::Event(Event::Translation { data }) = update {
                    let _ = sender.send(Ok(data));
                }
            },
            move |result| {
                if let Err(error) = result {
                    let _ = end.send(Err(error));
                }
            },
        );
        Self { request, events }
    }

    pub async fn next(&mut self) -> Result<Progress, String> {
        match self.events.recv().await {
            Some(Ok(event)) => Ok(event),
            Some(Err(ResponsError::Services(e))) if e.status == 404 => {
                Err("请更新电脑端的翻译服务".into())
            }
            Some(Err(error)) => Err(error.message().to_owned()),
            None => Err("翻译中断，请重试".into()),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.request.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_translation_frames_and_ignores_other_events() {
        let frames = [
            r#"{"event":"translation","data":{"kind":"started","total":1}}"#,
            r#"{"event":"translation","data":{"kind":"segment","id":"0","text":"你好"}}"#,
            r#"{"event":"translation","data":{"kind":"completed"}}"#,
            r#"{"event":"translation","data":{"kind":"failed","message":"模型请求失败"}}"#,
        ];
        for frame in frames {
            let event: Event = serde_json::from_str(frame).unwrap();
            assert!(event.supported());
        }
        let other: Event = serde_json::from_str(r#"{"event":"status","data":{}}"#).unwrap();
        assert!(!other.supported());
    }
}
