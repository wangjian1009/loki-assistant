use axum::{
    http::{HeaderMap, header::ACCEPT},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
};
use futures_util::{Stream, StreamExt};
use schemars::{JsonSchema, schema_for};
use serde::Serialize;

pub(crate) const MEDIA_TYPE: &str = "text/event-stream";
pub(crate) const EVENT_LIMIT: usize = 1_048_576;

pub(crate) fn accepts_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value.split(',').any(|range| {
                let mut parts = range.split(';');
                let media_type = parts.next().unwrap_or_default().trim();
                media_type.eq_ignore_ascii_case(MEDIA_TYPE)
                    && parts
                        .filter_map(|param| param.trim().split_once('='))
                        .find(|(name, _)| name.trim().eq_ignore_ascii_case("q"))
                        .is_none_or(|(_, quality)| {
                            quality
                                .trim()
                                .parse::<f32>()
                                .is_ok_and(|value| value > 0.0 && value <= 1.0)
                        })
            })
        })
}

/// SSE 事件的名称和 JSON 数据类型。
pub trait SseEvent: Serialize + JsonSchema {
    const EVENT: &'static str;
}

pub fn metadata<T: SseEvent>() -> crate::modules::discover::model::SseEventMetadata {
    crate::modules::discover::model::SseEventMetadata {
        event: T::EVENT,
        data_schema: serde_json::to_value(schema_for!(T)).expect("JSON Schema 可以序列化"),
    }
}

/// 远程与 loopback 统一使用标准 text/event-stream；KeepAlive 每 15 秒发送注释心跳。
pub(crate) fn response<T: SseEvent>(events: impl Stream<Item = T> + Send + 'static) -> Response {
    Sse::new(events.map(|data| Event::default().event(T::EVENT).json_data(data)))
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::time::Duration;

    use axum::body::BodyDataStream;
    use futures_util::StreamExt;
    use serde_json::Value;

    /// 从响应数据流累积文本并解析下一个 SSE 事件，跳过注释心跳帧。
    pub(crate) async fn next_sse_event(
        frames: &mut BodyDataStream,
        buffer: &mut String,
    ) -> (String, Value) {
        loop {
            if let Some(event) = take_event(buffer) {
                return event;
            }
            let frame = tokio::time::timeout(Duration::from_secs(5), frames.next())
                .await
                .expect("等待 SSE 事件超时")
                .expect("SSE 数据流意外结束")
                .expect("SSE 数据帧读取失败");
            buffer.push_str(std::str::from_utf8(&frame).expect("SSE 帧应为 UTF-8"));
        }
    }

    /// 从缓冲区切出一个完整事件块；注释（心跳）块跳过后继续找。
    fn take_event(buffer: &mut String) -> Option<(String, Value)> {
        loop {
            let end = buffer.find("\n\n")?;
            let block: String = buffer.drain(..end + 2).collect();
            if let Some(event) = parse_block(&block) {
                return Some(event);
            }
        }
    }

    /// 解析整段 SSE 响应文本为事件列表，跳过注释心跳块。
    pub(crate) fn parse_sse_frames(bytes: &[u8]) -> Vec<(String, Value)> {
        let text = std::str::from_utf8(bytes).expect("SSE 响应应为 UTF-8");
        text.split("\n\n").filter_map(parse_block).collect()
    }

    /// 解析单个数据帧（axum Sse 每帧恰好一个事件）。
    pub(crate) fn parse_sse_frame(frame: &[u8]) -> (String, Value) {
        let text = std::str::from_utf8(frame).expect("SSE 帧应为 UTF-8");
        parse_block(text).expect("SSE 帧应包含完整事件")
    }

    fn parse_block(block: &str) -> Option<(String, Value)> {
        let mut event = String::new();
        let mut data = String::new();
        let mut saw_field = false;
        for line in block.lines() {
            if let Some(value) = line.strip_prefix("event:") {
                event = value.trim().to_owned();
                saw_field = true;
            } else if let Some(value) = line.strip_prefix("data:") {
                data.push_str(value.strip_prefix(' ').unwrap_or(value));
                saw_field = true;
            }
        }
        if !saw_field {
            return None;
        }
        Some((
            event,
            serde_json::from_str(&data).expect("SSE data 应为 JSON"),
        ))
    }
}
