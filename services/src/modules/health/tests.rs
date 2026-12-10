use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, net::UnixStream, sync::Notify};
use tower::ServiceExt;

use super::service::HealthService;
use crate::{
    http::{ResponseBodyLimit, sse::test_util::next_sse_event},
    modules::{
        config::service::ConfigService,
        emacs::{
            config::EmacsConfig,
            service::{CommandOutput, CommandRunner, EmacsService, ServiceFuture},
        },
        notification::NotificationService,
        status::StatusService,
    },
};

#[derive(Debug, Default)]
struct SavedBatchRunner {
    next_health_day: Option<Arc<Notify>>,
}

impl CommandRunner for SavedBatchRunner {
    fn run<'a>(&'a self, _: &'a str, args: &'a [String]) -> ServiceFuture<'a, CommandOutput> {
        Box::pin(async move {
            let script = &args[3];
            assert!(script.contains("(require 'loki-assistant-health nil t)"));
            assert!(script.contains("(loki-assistant-health-request "));
            let path_argument =
                regex::Regex::new(r"base64-decode-string[^A-Za-z0-9+/=]+([A-Za-z0-9+/=]+)")
                    .unwrap()
                    .captures(script)
                    .unwrap();
            let encoded_path = &path_argument[1];
            let path =
                PathBuf::from(String::from_utf8(STANDARD.decode(encoded_path).unwrap()).unwrap());
            let request: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let reply = match request["operation"].as_str() {
                Some("stream_days") => {
                    let path = PathBuf::from(request["socket"].as_str().unwrap());
                    assert_eq!(
                        path.parent()
                            .unwrap()
                            .metadata()
                            .unwrap()
                            .permissions()
                            .mode()
                            & 0o077,
                        0
                    );
                    let mut socket = UnixStream::connect(path).await.unwrap();
                    let through = request["through"].as_str();
                    assert_eq!(request["from"], "2025-12-04");
                    assert!(matches!(through, Some("2025-12-04" | "2025-12-05")));
                    let complete = through == Some("2025-12-05");
                    let next_health_day = self.next_health_day.clone();
                    tokio::spawn(async move {
                        write_stream_event(&mut socket, day_event("2025-12-04")).await;
                        if complete {
                            next_health_day.unwrap().notified().await;
                            write_stream_event(&mut socket, day_event("2025-12-05")).await;
                            write_stream_event(&mut socket, json!({"type": "complete"})).await;
                        }
                    });
                    json!({"result": true})
                }
                Some("read_days") => {
                    let days = match (request["from"].as_str(), request["through"].as_str()) {
                        (None, None) => {
                            assert_eq!(request, json!({"operation": "read_days"}));
                            json!([full_day("2025-12-05"), full_day("2025-12-04")])
                        }
                        (Some("2025-12-05"), Some("2025-12-05")) => {
                            assert_eq!(
                                request,
                                json!({"operation": "read_days", "from": "2025-12-05", "through": "2025-12-05"})
                            );
                            json!([full_day("2025-12-05")])
                        }
                        (Some("2025-12-04"), Some("2025-12-05")) => {
                            assert_eq!(
                                request,
                                json!({"operation": "read_days", "from": "2025-12-04", "through": "2025-12-05"})
                            );
                            json!([full_day("2025-12-04"), full_day("2025-12-05")])
                        }
                        (None, Some("2025-12-01")) => {
                            assert_eq!(
                                request,
                                json!({"operation": "read_days", "through": "2025-12-01"})
                            );
                            json!([])
                        }
                        (Some("2025-12-05"), None) => {
                            assert_eq!(
                                request,
                                json!({"operation": "read_days", "from": "2025-12-05"})
                            );
                            json!([full_day("2025-12-05")])
                        }
                        range => panic!("不应将该日期范围交给 Emacs：{range:?}"),
                    };
                    json!({"result": days})
                }
                Some("read_full_day") => {
                    let date = request["date"].as_str().unwrap();
                    assert_eq!(request, json!({"operation": "read_full_day", "date": date}));
                    json!({"result": full_day(date)})
                }
                Some("read_day") => {
                    let date = request["date"].as_str().unwrap();
                    assert_eq!(request, json!({"operation": "read_day", "date": date}));
                    json!({"result": measurement_day(date)})
                }
                Some("read_workouts") => {
                    let date = request["date"].as_str().unwrap();
                    assert_eq!(request, json!({"operation": "read_workouts", "date": date}));
                    json!({"result": workout_day(date)})
                }
                None => {
                    let date = request["date"].as_str().unwrap();
                    assert_eq!(
                        request,
                        json!({"date": date, "measurements": sync_measurements(date)})
                    );
                    match date {
                        "2025-12-04" => json!({"result": {"changed": 1}}),
                        "2025-12-05" => json!({"result": {"changed": 0}}),
                        "2025-12-06" => json!({"error": "health-daily-conflict"}),
                        date => panic!("不应将该日期交给 Emacs：{date}"),
                    }
                }
                Some(operation) => panic!("不支持的 Emacs 操作：{operation}"),
            };
            let result = serde_json::to_string(&STANDARD.encode(reply.to_string())).unwrap();
            let envelope = serde_json::to_string(&json!({"result": result}).to_string()).unwrap();
            Ok(CommandOutput {
                success: true,
                status: Some(0),
                stdout: envelope,
                stderr: String::new(),
            })
        })
    }
}

fn measurement() -> Value {
    json!([
        {
            "metric": "blood_glucose",
            "time": "09:41:39",
            "value": "7.0",
            "device_type": "sinocare_sn",
            "device_id": "SN-EXAMPLE"
        },
        {
            "metric": "uric_acid",
            "time": "09:41:53",
            "value": "300",
            "device_type": "sinocare_sn",
            "device_id": "SN-EXAMPLE",
            "device_name": "三诺血糖尿酸仪"
        },
        {
            "metric": "body_weight",
            "time": "09:42:17",
            "value": "68.05",
            "device_type": "huawei_health",
            "device_id": "1234567890",
            "device_name": "运动健康"
        },
        {
            "metric": "steps",
            "time": "",
            "value": "8234",
            "device_type": "huawei_health",
            "device_id": "",
            "device_name": "运动健康"
        },
        {
            "metric": "active_energy",
            "time": "",
            "value": "427.5",
            "device_type": "huawei_health",
            "device_id": "",
            "device_name": "运动健康"
        }
    ])
}

fn measurement_day(date: &str) -> Value {
    match date {
        "2025-12-04" => json!({"date": date, "measurements": measurement()}),
        "2025-12-05" | "2025-12-06" => json!({"date": date, "measurements": []}),
        date => panic!("不应将该日期交给 Emacs：{date}"),
    }
}

fn workout_day(date: &str) -> Value {
    match date {
        "2025-12-06" => json!({"date": date, "workouts": []}),
        "2025-12-04" | "2025-12-05" => json!({
            "date": date,
            "workouts": [{
                "activity": "室内跑步",
                "start_time": "18:22:15.125",
                "end_time": "19:02:15.125",
                "duration": "00:40:00",
                "distance": "5.0 km",
                "energy": "312 kcal",
                "average_heart_rate": "131 bpm",
                "max_heart_rate": null,
                "source": "huawei_health",
                "source_name": "运动健康"
            }]
        }),
        date => panic!("不应将该日期交给 Emacs：{date}"),
    }
}

fn full_day(date: &str) -> Value {
    json!({
        "date": date,
        "measurements": measurement_day(date)["measurements"],
        "workouts": workout_day(date)["workouts"]
    })
}

fn day_event(date: &str) -> Value {
    json!({"type": "day", "day": full_day(date)})
}

async fn write_stream_event(socket: &mut UnixStream, event: Value) {
    socket
        .write_all(format!("{event}\n").as_bytes())
        .await
        .unwrap();
}

fn range_result(days: Vec<Value>, has_more: bool) -> Value {
    json!({"days": days, "has_more": has_more})
}

fn sync_measurements(date: &str) -> Value {
    let mut measurements = measurement();
    if date == "2025-12-06" {
        measurements[0]["base"] = json!({"value": "6.5"});
        measurements[1]["base"] = json!({"value": null});
    }
    measurements
}

fn router() -> axum::Router {
    router_with_runner(SavedBatchRunner::default())
}

fn router_with_runner(runner: SavedBatchRunner) -> axum::Router {
    let mut metadata = EmacsConfig::metadata();
    metadata.items[0].default = Some(json!("/fake/emacsclient"));
    let gateway = Arc::new(EmacsService::with_runner(
        EmacsConfig::new(Arc::new(ConfigService::new(metadata))),
        Arc::new(NotificationService::new()),
        Arc::new(StatusService::new()),
        Arc::new(runner),
        Duration::from_secs(2),
    ));
    HealthService::new(gateway).router()
}

#[tokio::test]
async fn health_date_query_sends_each_day_before_the_next_is_ready() {
    let next_health_day = Arc::new(Notify::new());
    let app = router_with_runner(SavedBatchRunner {
        next_health_day: Some(next_health_day.clone()),
    });
    let response = app
        .oneshot(
            Request::get("/health/days?from=2025-12-04&through=2025-12-05")
                .header(header::ACCEPT, "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::VARY], "Accept");
    let mut frames = response.into_body().into_data_stream();
    let mut buffer = String::new();
    let (name, data) = next_sse_event(&mut frames, &mut buffer).await;
    assert_eq!(name, "health-days");
    assert_eq!(data, day_event("2025-12-04"));
    next_health_day.notify_one();
    let (_, data) = next_sse_event(&mut frames, &mut buffer).await;
    assert_eq!(data, day_event("2025-12-05"));
    let (_, data) = next_sse_event(&mut frames, &mut buffer).await;
    assert_eq!(data, json!({"type": "complete"}));
    assert!(frames.next().await.is_none());
}

#[tokio::test]
async fn health_date_query_reports_emacs_stream_closed_before_completion() {
    let response = router()
        .oneshot(
            Request::get("/health/days?from=2025-12-04&through=2025-12-04")
                .header(header::ACCEPT, "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut frames = response.into_body().into_data_stream();
    let mut buffer = String::new();
    let (_, data) = next_sse_event(&mut frames, &mut buffer).await;
    assert_eq!(data, day_event("2025-12-04"));
    let (_, data) = next_sse_event(&mut frames, &mut buffer).await;
    assert_eq!(data["type"], "error");
    assert_eq!(data["code"], "invalid-emacs-response");
    assert!(frames.next().await.is_none());
}

#[tokio::test]
async fn measurement_sync_forwards_daily_batches_and_returns_only_saved_results() {
    let app = router();
    for (date, expected_status, expected_changed, expected_error) in [
        ("2025-12-04", StatusCode::OK, Some(1), None),
        ("2025-12-05", StatusCode::OK, Some(0), None),
        (
            "2025-12-06",
            StatusCode::CONFLICT,
            None,
            Some("health-daily-conflict"),
        ),
        (
            "2025-02-29",
            StatusCode::BAD_REQUEST,
            None,
            Some("invalid-request"),
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::patch(format!("/health/days/{date}/measurements"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"measurements": sync_measurements(date)}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected_status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["changed"].as_u64(), expected_changed);
        assert_eq!(body["error"]["code"].as_str(), expected_error);
    }
}

#[tokio::test]
async fn health_routes_query_dates_and_read_daily_measurements_and_workouts() {
    let app = router();
    for (path, expected_status, expected_body) in [
        (
            "/health/days",
            StatusCode::OK,
            range_result(vec![full_day("2025-12-04"), full_day("2025-12-05")], false),
        ),
        (
            "/health/days?from=2025-12-05&through=2025-12-05",
            StatusCode::OK,
            range_result(vec![full_day("2025-12-05")], false),
        ),
        (
            "/health/days?from=2025-12-04&through=2025-12-05",
            StatusCode::OK,
            range_result(vec![full_day("2025-12-04"), full_day("2025-12-05")], false),
        ),
        (
            "/health/days?from=2025-12-05",
            StatusCode::OK,
            range_result(vec![full_day("2025-12-05")], false),
        ),
        (
            "/health/days?through=2025-12-01",
            StatusCode::OK,
            range_result(vec![], false),
        ),
        (
            "/health/days/2025-12-04",
            StatusCode::OK,
            full_day("2025-12-04"),
        ),
        (
            "/health/days/2025-12-05",
            StatusCode::OK,
            full_day("2025-12-05"),
        ),
        (
            "/health/days/2025-12-06",
            StatusCode::OK,
            full_day("2025-12-06"),
        ),
        (
            "/health/days/2025-12-04/measurements",
            StatusCode::OK,
            measurement_day("2025-12-04"),
        ),
        (
            "/health/days/2025-12-05/measurements",
            StatusCode::OK,
            measurement_day("2025-12-05"),
        ),
        (
            "/health/days/2025-12-04/workouts",
            StatusCode::OK,
            workout_day("2025-12-04"),
        ),
        (
            "/health/days/2025-12-05/workouts",
            StatusCode::OK,
            workout_day("2025-12-05"),
        ),
        (
            "/health/days/2025-02-29/measurements",
            StatusCode::BAD_REQUEST,
            Value::Null,
        ),
        (
            "/health/days/2025-02-29",
            StatusCode::BAD_REQUEST,
            Value::Null,
        ),
        (
            "/health/days/2025-02-29/workouts",
            StatusCode::BAD_REQUEST,
            Value::Null,
        ),
        (
            "/health/days?from=2025-02-29",
            StatusCode::BAD_REQUEST,
            Value::Null,
        ),
        (
            "/health/days?from=2025-12-05&through=2025-12-04",
            StatusCode::BAD_REQUEST,
            Value::Null,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected_status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        if expected_status == StatusCode::OK {
            assert_eq!(body, expected_body);
        } else {
            assert_eq!(body["error"]["code"], "invalid-request");
        }
    }
    for retired in [
        "/health/measurements/query",
        "/health/measurements/sync",
        "/health/measurements/days",
        "/health/measurements/days/2025-12-04",
    ] {
        let response = app
            .clone()
            .oneshot(Request::get(retired).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn health_range_fits_complete_days_in_the_response_limit() {
    let first = full_day("2025-12-04");
    let second = full_day("2025-12-05");
    let partial = range_result(vec![first.clone()], true);
    let complete = range_result(vec![first, second.clone()], false);
    let remaining = range_result(vec![second], false);
    let empty = range_result(vec![], false);
    let app = router();

    for (uri, limit, expected) in [
        ("/health/days", partial.to_string().len(), partial),
        ("/health/days", complete.to_string().len(), complete),
        (
            "/health/days?from=2025-12-05",
            remaining.to_string().len(),
            remaining,
        ),
        (
            "/health/days?through=2025-12-01",
            empty.to_string().len(),
            empty,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(uri)
                    .extension(ResponseBodyLimit(limit))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        let bytes = to_bytes(response.into_body(), limit).await.unwrap();
        assert_eq!(bytes.len(), limit);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    }
}

#[tokio::test]
async fn health_reads_report_when_a_single_date_exceeds_the_response_limit() {
    let partial = range_result(vec![full_day("2025-12-04")], true);
    let app = router();
    for (uri, result_len) in [
        ("/health/days", partial.to_string().len()),
        (
            "/health/days/2025-12-04",
            full_day("2025-12-04").to_string().len(),
        ),
        (
            "/health/days/2025-12-04/measurements",
            measurement_day("2025-12-04").to_string().len(),
        ),
        (
            "/health/days/2025-12-04/workouts",
            workout_day("2025-12-04").to_string().len(),
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(uri)
                    .extension(ResponseBodyLimit(result_len - 1))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "health-range-too-large");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("2025-12-04")
        );
    }
}
