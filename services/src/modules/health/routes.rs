use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{
        Path, State,
        rejection::{JsonRejection, PathRejection},
    },
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::Response,
};
use loki_services_macros::loki_api;

use super::{
    protocol::{
        Failure, HealthResponse, MeasurementDay, MeasurementDays, MeasurementPatch,
        SavedMeasurements, SyncMeasurements, valid_date,
    },
    service::{HealthService, SyncError},
};
use crate::{
    http::error::{ErrorSource, response},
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
        crate::http::mount_routes(Router::new(), "health-measurements")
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
    mount_group = "health-measurements",
    mount = "HealthService",
    id = "list-measurement-days",
    method = "GET",
    path = "/health/measurements/days",
    access = "paired",
    summary = "列出健康测量日期",
    description = "返回各日期当前的测量修订号。"
)]
async fn list_measurement_days(
    State(service): State<HealthService>,
) -> Result<Json<MeasurementDays>, Response> {
    service.list_days().await.map(Json).map_err(error_response)
}

#[loki_api(
    module = "health",
    mount_group = "health-measurements",
    mount = "HealthService",
    id = "read-measurement-day",
    method = "GET",
    path = "/health/measurements/days/{date}",
    access = "paired",
    summary = "读取指定日期的健康测量",
    description = "返回日期、修订号和当天的测量。"
)]
async fn read_measurement_day(
    State(service): State<HealthService>,
    date: Result<Path<String>, PathRejection>,
) -> Result<Json<MeasurementDay>, Response> {
    let date = measurement_date(date)?;
    service
        .read_day(date)
        .await
        .map(Json)
        .map_err(error_response)
}

#[loki_api(
    module = "health",
    mount_group = "health-measurements",
    mount = "HealthService",
    id = "update-measurement-day",
    method = "PATCH",
    path = "/health/measurements/days/{date}",
    access = "paired",
    summary = "更新指定日期的健康测量",
    description = "保存当天的一批测量后返回实际新增或更新的行数。"
)]
async fn update_measurement_day(
    State(service): State<HealthService>,
    date: Result<Path<String>, PathRejection>,
    request: Result<Json<MeasurementPatch>, JsonRejection>,
) -> Result<Json<SavedMeasurements>, Response> {
    let date = measurement_date(date)?;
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

fn measurement_date(date: Result<Path<String>, PathRejection>) -> Result<String, Response> {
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
    use ErrorSource::{Business, Emacs, Services};
    use StatusCode as Status;

    let (status, source, code, message) = match error {
        SyncError::Business(Failure::InvalidRequest) => (
            Status::BAD_REQUEST,
            Business,
            "invalid-request",
            "请核对健康测量请求的日期及字段。",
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
            "无法将健康测量提交给 Emacs。",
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
            "Emacs 无法完成健康测量请求。",
        ),
    };
    response(status, source, code, message)
}
