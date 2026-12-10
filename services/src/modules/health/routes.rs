use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use loki_services_macros::loki_api;
use serde::Serialize;

use super::{
    protocol::{
        DayRange, Failure, FullHealthDay, HealthDaysEvent, HealthResponse, MeasurementPatch,
        SavedMeasurements, SyncMeasurements, valid_date,
    },
    service::{HealthService, SyncError},
};
use crate::{
    http::{
        ResponseBodyLimit,
        error::{ErrorSource, response},
        sse::{self, SseEvent},
    },
    modules::emacs::{json_request::RequestError, service::EmacsError},
    runtime::RuntimeState,
};

pub fn router(runtime: Arc<RuntimeState>) -> Router {
    crate::http::mount_routes(Router::new(), "health").with_state(runtime)
}

#[loki_api(
    module = "health",
    mount = "Arc<RuntimeState>",
    id = "healthz",
    method = "GET",
    path = "/healthz",
    access = "paired",
    summary = "读取服务健康状态",
    description = "返回服务名称、版本和运行时间。"
)]
async fn healthz(State(runtime): State<Arc<RuntimeState>>) -> Json<HealthResponse> {
    Json(HealthResponse::from_runtime(&runtime))
}

impl HealthService {
    pub fn router(&self) -> Router {
        crate::http::mount_routes(Router::new(), "health-days")
            .layer(middleware::map_response(
                |mut response: Response| async move {
                    response
                        .headers_mut()
                        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    response
                },
            ))
            .with_state(self.clone())
    }
}

#[loki_api(
    module = "health",
    mount_group = "health-days",
    mount = "HealthService",
    id = "list-health-days",
    method = "GET",
    path = "/health/days",
    access = "paired",
    sse_event = HealthDaysEvent,
    summary = "按日期范围查询健康记录",
    description = "按日期返回测量和锻炼摘要。可选 from 和 through 限定闭区间。接受 SSE 时逐日发送。JSON 中 has_more 为真时，以末个日期的次日作为新的 from 继续查询。"
)]
async fn read_health_days(
    State(service): State<HealthService>,
    range: Result<Query<DayRange>, QueryRejection>,
    limit: Option<Extension<ResponseBodyLimit>>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let Query(range) = range.map_err(|_| invalid_request())?;
    if !range.valid() {
        return Err(invalid_request());
    }
    let response = if sse::accepts_event_stream(&headers) {
        stream_health_days(service, range)
    } else {
        let days = service.read_days(range).await.map_err(error_response)?;
        range_response(days, response_limit(limit))?
    };
    Ok(([(header::VARY, "Accept")], response).into_response())
}

fn stream_health_days(service: HealthService, range: DayRange) -> Response {
    let source = stream::once(async move { service.stream_days(range).await });
    sse::response(source.flat_map(|source| {
        stream::unfold(Some(source), |source| async {
            let mut source = match source? {
                Ok(source) => source,
                Err(error) => return Some((stream_error(error), None)),
            };
            let event = match source.next().await {
                Ok(event) => event,
                Err(error) => return Some((stream_error(error), None)),
            };
            // 将 SSE 的 event、data 字段及末尾空行一并计入接收端的单帧上限。
            let overhead = b"event: \ndata: \n\n".len() + HealthDaysEvent::EVENT.len();
            match serde_json::to_vec(&event) {
                Ok(bytes) if bytes.len() + overhead <= sse::EVENT_LIMIT => {}
                Ok(_) => return Some((stream_error(SyncError::StreamTooLarge), None)),
                Err(_) => return Some((stream_error(SyncError::InvalidReply), None)),
            }
            let continued = matches!(event, HealthDaysEvent::Day { .. });
            Some((event, continued.then_some(Ok(source))))
        })
    }))
}

#[loki_api(
    module = "health",
    mount_group = "health-days",
    mount = "HealthService",
    id = "read-health-day",
    method = "GET",
    path = "/health/days/{date}",
    access = "paired",
    summary = "读取指定日期的完整健康记录",
    description = "返回日期和当天的测量、锻炼摘要。"
)]
async fn read_health_day(
    State(service): State<HealthService>,
    date: Result<Path<String>, PathRejection>,
    limit: Option<Extension<ResponseBodyLimit>>,
) -> Result<Response, Response> {
    let date = day_date(date)?;
    let day = service
        .read_full_day(date.clone())
        .await
        .map_err(error_response)?;
    day_response(day, &date, response_limit(limit))
}

#[loki_api(
    module = "health",
    mount_group = "health-days",
    mount = "HealthService",
    id = "read-measurement-day",
    method = "GET",
    path = "/health/days/{date}/measurements",
    access = "paired",
    summary = "读取指定日期的健康测量",
    description = "返回日期和当天的测量。"
)]
async fn read_measurement_day(
    State(service): State<HealthService>,
    date: Result<Path<String>, PathRejection>,
    limit: Option<Extension<ResponseBodyLimit>>,
) -> Result<Response, Response> {
    let date = day_date(date)?;
    let day = service
        .read_day(date.clone())
        .await
        .map_err(error_response)?;
    day_response(day, &date, response_limit(limit))
}

#[loki_api(
    module = "health",
    mount_group = "health-days",
    mount = "HealthService",
    id = "update-measurement-day",
    method = "PATCH",
    path = "/health/days/{date}/measurements",
    access = "paired",
    summary = "更新指定日期的健康测量",
    description = "保存当天的一批测量后返回实际新增或更新的行数。"
)]
async fn update_measurement_day(
    State(service): State<HealthService>,
    date: Result<Path<String>, PathRejection>,
    request: Result<Json<MeasurementPatch>, JsonRejection>,
) -> Result<Json<SavedMeasurements>, Response> {
    let date = day_date(date)?;
    let Json(request) = request.map_err(request_error)?;
    if request.measurements.is_empty() {
        return Err(invalid_request());
    }
    service
        .sync(SyncMeasurements {
            date,
            measurements: request.measurements,
        })
        .await
        .map(Json)
        .map_err(error_response)
}

#[loki_api(
    module = "health",
    mount_group = "health-days",
    mount = "HealthService",
    id = "read-workout-day",
    method = "GET",
    path = "/health/days/{date}/workouts",
    access = "paired",
    summary = "读取指定日期的单次运动摘要",
    description = "返回日期和按该日归档的单次运动摘要。"
)]
async fn read_workout_day(
    State(service): State<HealthService>,
    date: Result<Path<String>, PathRejection>,
    limit: Option<Extension<ResponseBodyLimit>>,
) -> Result<Response, Response> {
    let date = day_date(date)?;
    let day = service
        .read_workouts(date.clone())
        .await
        .map_err(error_response)?;
    day_response(day, &date, response_limit(limit))
}

fn response_limit(limit: Option<Extension<ResponseBodyLimit>>) -> usize {
    limit.map_or(usize::MAX, |Extension(limit)| limit.0)
}

fn range_response(mut days: Vec<FullHealthDay>, limit: usize) -> Result<Response, Response> {
    const MORE: &[u8] = br#"],"has_more":true}"#;
    const COMPLETE: &[u8] = br#"],"has_more":false}"#;

    days.sort_unstable_by(|left, right| left.date.cmp(&right.date));
    let mut body = br#"{"days":["#.to_vec();
    let mut days = days.into_iter().peekable();
    let mut first = true;
    let mut suffix = COMPLETE;
    while let Some(day) = days.next() {
        let bytes = encode_json(&day)?;
        let suffix_len = if days.peek().is_some() {
            MORE.len()
        } else {
            COMPLETE.len()
        };
        if body.len() + usize::from(!first) + bytes.len() + suffix_len > limit {
            if first {
                return Err(range_too_large(Some(&day.date)));
            }
            suffix = MORE;
            break;
        }
        if !first {
            body.push(b',');
        }
        body.extend(bytes);
        first = false;
    }
    body.extend_from_slice(suffix);
    if body.len() > limit {
        return Err(range_too_large(None));
    }
    Ok(json_bytes(body))
}

fn day_response(day: impl Serialize, date: &str, limit: usize) -> Result<Response, Response> {
    let body = encode_json(&day)?;
    if body.len() > limit {
        return Err(range_too_large(Some(date)));
    }
    Ok(json_bytes(body))
}

fn encode_json(value: &impl Serialize) -> Result<Vec<u8>, Response> {
    serde_json::to_vec(value).map_err(|_| error_response(SyncError::InvalidReply))
}

fn json_bytes(body: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

fn range_too_large(date: Option<&str>) -> Response {
    let message = match date {
        Some(date) => format!("{date} 的健康记录超过当前通道的响应大小上限。"),
        None => "健康查询结果超过当前通道的响应大小上限。".to_owned(),
    };
    response(
        StatusCode::UNPROCESSABLE_ENTITY,
        ErrorSource::Services,
        "health-range-too-large",
        message,
    )
}

fn day_date(date: Result<Path<String>, PathRejection>) -> Result<String, Response> {
    let Path(date) = date.map_err(|_| invalid_request())?;
    if !valid_date(&date) {
        return Err(invalid_request());
    }
    Ok(date)
}

fn invalid_request() -> Response {
    error_response(SyncError::Business(Failure::InvalidRequest))
}

fn request_error(error: JsonRejection) -> Response {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return response(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorSource::Services,
            "request-too-large",
            "健康测量请求超过大小限制。",
        );
    }
    invalid_request()
}

fn error_response(error: SyncError) -> Response {
    let (status, source, code, message) = error_details(error);
    response(status, source, code, message)
}

fn stream_error(error: SyncError) -> HealthDaysEvent {
    let (_, _, code, message) = error_details(error);
    HealthDaysEvent::Error {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

fn error_details(error: SyncError) -> (StatusCode, ErrorSource, &'static str, &'static str) {
    use ErrorSource::{Business, Emacs, Services};
    use StatusCode as Status;

    match error {
        SyncError::Business(Failure::InvalidRequest) => (
            Status::BAD_REQUEST,
            Business,
            "invalid-request",
            "请核对健康请求的日期及字段。",
        ),
        SyncError::Business(Failure::HealthDailyConflict) => (
            Status::CONFLICT,
            Business,
            "health-daily-conflict",
            "健康日记存在未保存的修改或映射冲突，请检查后重试。",
        ),
        SyncError::Business(Failure::HealthSaveFailed) => (
            Status::BAD_GATEWAY,
            Emacs,
            "health-save-failed",
            "Emacs 无法读写健康日记。",
        ),
        SyncError::Request(RequestError::Unavailable) => (
            Status::SERVICE_UNAVAILABLE,
            Emacs,
            "health-unavailable",
            "目标 Emacs 缺少健康日记模块。",
        ),
        SyncError::Request(RequestError::Gateway(
            EmacsError::ConnectionFailed(_) | EmacsError::Process(_),
        )) => (
            Status::SERVICE_UNAVAILABLE,
            Emacs,
            "emacs-unavailable",
            "请启动已配置的 Emacs server。",
        ),
        SyncError::Request(RequestError::Gateway(EmacsError::Timeout)) => (
            Status::GATEWAY_TIMEOUT,
            Emacs,
            "emacs-timeout",
            "Emacs 未在时限内完成操作，稍后可以重试。",
        ),
        SyncError::Request(RequestError::Transport) => (
            Status::INTERNAL_SERVER_ERROR,
            Services,
            "health-transport-failed",
            "无法将健康请求转交给 Emacs。",
        ),
        SyncError::StreamUnavailable => (
            Status::BAD_GATEWAY,
            Emacs,
            "health-stream-unavailable",
            "无法读取 Emacs 的健康日记事件流。",
        ),
        SyncError::StreamTooLarge => (
            Status::UNPROCESSABLE_ENTITY,
            Services,
            "health-range-too-large",
            "健康记录超过单个 SSE 事件的大小上限。",
        ),
        SyncError::InvalidReply
        | SyncError::Request(RequestError::Gateway(EmacsError::InvalidResponse(_))) => (
            Status::BAD_GATEWAY,
            Emacs,
            "invalid-emacs-response",
            "Emacs 返回了无效的健康同步结果。",
        ),
        SyncError::Request(RequestError::Gateway(_)) => (
            Status::BAD_GATEWAY,
            Emacs,
            "health-save-failed",
            "Emacs 无法完成健康日记请求。",
        ),
    }
}
