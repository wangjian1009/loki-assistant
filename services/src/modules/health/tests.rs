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
    http::sse::test_util::next_sse_event,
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
    interrupt_stream: bool,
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
                    let from = request["from"].as_str();
                    let through = request["through"].as_str();
                    let kind = request["kind"].as_str().map(str::to_owned);
                    let expected = ["2025-12-04", "2025-12-05"]
                        .into_iter()
                        .filter(|date| {
                            from.is_none_or(|from| from <= *date)
                                && through.is_none_or(|through| *date <= through)
                        })
                        .collect::<Vec<_>>();
                    let interrupted = self.interrupt_stream;
                    let next_health_day = self.next_health_day.clone();
                    tokio::spawn(async move {
                        for (index, date) in expected.into_iter().enumerate() {
                            if index > 0
                                && let Some(ready) = &next_health_day
                            {
                                ready.notified().await;
                            }
                            let mut event = day_event(date);
                            match kind.as_deref() {
                                Some(kind) => {
                                    for field in ["measurements", "workouts", "medication_records"]
                                    {
                                        if field != kind {
                                            event["day"][field] = json!([]);
                                        }
                                    }
                                }
                                _ => {}
                            }
                            // 兼容仍省略空服药数组的旧 Emacs。
                            if event["day"]["medication_records"] == json!([]) {
                                event["day"]
                                    .as_object_mut()
                                    .unwrap()
                                    .remove("medication_records");
                            }
                            write_stream_event(&mut socket, event).await;
                        }
                        if !interrupted {
                            write_stream_event(&mut socket, json!({"type": "complete"})).await;
                        }
                    });
                    json!({"result": true})
                }
                Some("sync_day") => {
                    let date = request["date"].as_str().unwrap();
                    assert_eq!(request, sync_day_request(date));
                    match date {
                        "2025-12-04" => json!({"result": {"changed": 3}}),
                        "2025-12-05" => json!({"result": {"changed": 0}}),
                        "2025-12-06" => json!({"error": "health-daily-conflict"}),
                        date => panic!("不应将该日期交给 Emacs：{date}"),
                    }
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
        "workouts": workout_day(date)["workouts"],
        "medication_records": medication_records()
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

fn sync_measurements(date: &str) -> Value {
    let mut measurements = measurement();
    if date == "2025-12-06" {
        measurements[0]["base"] = json!({"value": "6.5"});
        measurements[1]["base"] = json!({"value": null});
    }
    measurements
}

fn medication_records() -> Value {
    json!([{
        "name": "药品样例",
        "time": "08:30",
        "taken_time": "08:33:15",
        "quantity": "0.5",
        "unit": "片"
    }])
}

fn sync_day_body(date: &str) -> Value {
    json!({
        "measurements": sync_measurements(date),
        "workouts": workout_day(date)["workouts"],
        "medication_records": medication_records()
    })
}

fn sync_day_request(date: &str) -> Value {
    let mut request = sync_day_body(date);
    request["operation"] = json!("sync_day");
    request["date"] = json!(date);
    request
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
        ..SavedBatchRunner::default()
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
    let response = router_with_runner(SavedBatchRunner {
        interrupt_stream: true,
        ..SavedBatchRunner::default()
    })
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
async fn daily_sync_forwards_all_health_records_as_one_request() {
    let app = router();
    let mut invalid_dose = sync_day_body("2025-12-04");
    invalid_dose["medication_records"][0]["quantity"] = json!("0");
    let empty = json!({"measurements": [], "workouts": [], "medication_records": []});
    for (date, body, expected_status, expected_body) in [
        (
            "2025-12-04",
            sync_day_body("2025-12-04"),
            StatusCode::OK,
            json!({"changed": 3}),
        ),
        (
            "2025-12-05",
            sync_day_body("2025-12-05"),
            StatusCode::OK,
            json!({"changed": 0}),
        ),
        (
            "2025-12-06",
            sync_day_body("2025-12-06"),
            StatusCode::CONFLICT,
            json!("health-daily-conflict"),
        ),
        (
            "2025-12-04",
            empty,
            StatusCode::BAD_REQUEST,
            json!("invalid-request"),
        ),
        (
            "2025-12-04",
            invalid_dose,
            StatusCode::BAD_REQUEST,
            json!("invalid-request"),
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::patch(format!("/health/days/{date}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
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
            assert_eq!(body["error"]["code"], expected_body);
        }
    }
}

#[tokio::test]
async fn health_uses_one_stream_for_all_date_and_kind_queries() {
    let app = router();
    for (uri, mut events) in [
        (
            "/health/days",
            vec![day_event("2025-12-04"), day_event("2025-12-05")],
        ),
        ("/health/days?through=2025-12-03", vec![]),
        (
            "/health/days?from=2025-12-05",
            vec![day_event("2025-12-05")],
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(uri)
                    .header(header::ACCEPT, "text/event-stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut frames = response.into_body().into_data_stream();
        let mut buffer = String::new();
        events.push(json!({"type": "complete"}));
        for expected in events {
            assert_eq!(
                next_sse_event(&mut frames, &mut buffer).await,
                ("health-days".to_owned(), expected)
            );
        }
        assert!(frames.next().await.is_none());
    }
    for kind in ["measurements", "workouts", "medication_records"] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!(
                    "/health/days?from=2025-12-04&through=2025-12-04&kind={kind}"
                ))
                .header(header::ACCEPT, "text/event-stream")
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut frames = response.into_body().into_data_stream();
        let mut buffer = String::new();
        let mut expected = day_event("2025-12-04");
        for field in ["measurements", "workouts", "medication_records"] {
            if field != kind {
                expected["day"][field] = json!([]);
            }
        }
        assert_eq!(next_sse_event(&mut frames, &mut buffer).await.1, expected);
        assert_eq!(
            next_sse_event(&mut frames, &mut buffer).await.1,
            json!({"type": "complete"})
        );
        assert!(frames.next().await.is_none());
    }
}

#[tokio::test]
async fn health_rejects_old_query_routes_invalid_dates_and_non_stream_requests() {
    let app = router();
    for (uri, accept, status, code) in [
        (
            "/health/days",
            "application/json",
            StatusCode::NOT_ACCEPTABLE,
            Some("health-sse-required"),
        ),
        (
            "/health/days?from=2025-02-29",
            "text/event-stream",
            StatusCode::BAD_REQUEST,
            Some("invalid-request"),
        ),
        (
            "/health/days?from=2025-12-05&through=2025-12-04",
            "text/event-stream",
            StatusCode::BAD_REQUEST,
            Some("invalid-request"),
        ),
        (
            "/health/days?kind=unknown",
            "text/event-stream",
            StatusCode::BAD_REQUEST,
            Some("invalid-request"),
        ),
        (
            "/health/days/2025-12-04",
            "text/event-stream",
            StatusCode::METHOD_NOT_ALLOWED,
            None,
        ),
        (
            "/health/days/2025-12-04/workouts",
            "text/event-stream",
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            "/health/days/2025-12-04/measurements",
            "text/event-stream",
            StatusCode::METHOD_NOT_ALLOWED,
            None,
        ),
        (
            "/health/measurements/query",
            "text/event-stream",
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            "/health/measurements/sync",
            "text/event-stream",
            StatusCode::NOT_FOUND,
            None,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(uri)
                    .header(header::ACCEPT, accept)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{uri}");
        if let Some(code) = code {
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap()["error"]["code"],
                code
            );
        }
    }
}
