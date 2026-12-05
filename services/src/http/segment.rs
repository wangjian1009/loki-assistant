//! 原始字节资源的 HTTP Range 响应共享实现。
//!
//! 各模块以自身 Content-Type 与 416 错误描述复用同一套范围语义：
//! 无 Range 返回 200 全量，合法 Range 返回 206 与 Content-Range，
//! 非法 Range 返回 416 与 `Content-Range: bytes */{total}`。

use axum::{
    body::Bytes,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use super::error::{ErrorSource, response};

/// 416 响应的模块错误描述。
pub struct RangeError {
    pub code: &'static str,
    pub message: &'static str,
}

pub fn binary_segment(
    content_type: &'static str,
    data: Bytes,
    range: Option<&HeaderValue>,
    error: RangeError,
) -> Result<Response, Response> {
    let headers = [
        (header::CONTENT_TYPE, content_type),
        (header::ACCEPT_RANGES, "bytes"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    let Some(range) = range else {
        return Ok((headers, data).into_response());
    };
    let total = data.len();
    let (start, end) = range
        .to_str()
        .ok()
        .and_then(|value| byte_range(value, total))
        .ok_or_else(|| invalid_range(total, error))?;
    Ok((
        StatusCode::PARTIAL_CONTENT,
        headers,
        [(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}"),
        )],
        data.slice(start..=end),
    )
        .into_response())
}

fn byte_range(value: &str, total: usize) -> Option<(usize, usize)> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let last = total.checked_sub(1)?;
    if start.is_empty() {
        let count = end.parse::<usize>().ok()?;
        return (count > 0).then(|| (total.saturating_sub(count), last));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        last
    } else {
        end.parse::<usize>().ok()?.min(last)
    };
    (start <= end).then_some((start, end))
}

fn invalid_range(total: usize, error: RangeError) -> Response {
    let mut reply = response(
        StatusCode::RANGE_NOT_SATISFIABLE,
        ErrorSource::Services,
        error.code,
        error.message,
    );
    let value = HeaderValue::from_str(&format!("bytes */{total}")).unwrap();
    reply.headers_mut().insert(header::CONTENT_RANGE, value);
    reply
}
