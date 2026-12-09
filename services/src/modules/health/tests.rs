use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::service::HealthService;
use crate::modules::{
    config::service::ConfigService,
    emacs::{
        config::EmacsConfig,
        service::{CommandOutput, CommandRunner, EmacsService, ServiceFuture},
    },
    notification::NotificationService,
    status::StatusService,
};

const EMPTY_REVISION: &str = "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945";

#[derive(Debug)]
struct SavedBatchRunner;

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
                Some("list_days") => {
                    assert_eq!(request, json!({"operation": "list_days"}));
                    json!({"result": {"days": [{"date": "2025-12-04", "revision": "b".repeat(64)}]}})
                }
                Some("read_day") => {
                    let date = request["date"].as_str().unwrap();
                    assert_eq!(request, json!({"operation": "read_day", "date": date}));
                    json!({"result": measurement_day(date)})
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
        "2025-12-04" => {
            json!({"date": date, "revision": "b".repeat(64), "measurements": measurement()})
        }
        "2025-12-07" => json!({"date": date, "revision": EMPTY_REVISION, "measurements": []}),
        date => panic!("不应将该日期交给 Emacs：{date}"),
    }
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
    let mut metadata = EmacsConfig::metadata();
    metadata.items[0].default = Some(json!("/fake/emacsclient"));
    let gateway = Arc::new(EmacsService::with_runner(
        EmacsConfig::new(Arc::new(ConfigService::new(metadata))),
        Arc::new(NotificationService::new()),
        Arc::new(StatusService::new()),
        Arc::new(SavedBatchRunner),
        Duration::from_secs(2),
    ));
    HealthService::new(gateway).router()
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
                Request::patch(format!("/health/measurements/days/{date}"))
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
async fn measurement_routes_list_revisions_and_read_individual_days() {
    let app = router();
    for (path, expected_status, expected_body) in [
        (
            "/health/measurements/days",
            StatusCode::OK,
            json!({"days": [{"date": "2025-12-04", "revision": "b".repeat(64)}]}),
        ),
        (
            "/health/measurements/days/2025-12-04",
            StatusCode::OK,
            measurement_day("2025-12-04"),
        ),
        (
            "/health/measurements/days/2025-12-07",
            StatusCode::OK,
            measurement_day("2025-12-07"),
        ),
        (
            "/health/measurements/days/2025-02-29",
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
    for retired in ["/health/measurements/query", "/health/measurements/sync"] {
        let response = app
            .clone()
            .oneshot(Request::post(retired).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
