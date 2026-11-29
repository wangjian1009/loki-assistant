use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::XbloomService;
use crate::modules::{
    config::service::ConfigService,
    emacs::{
        config::EmacsConfig,
        service::{CommandOutput, CommandRunner, EmacsService, ServiceFuture},
    },
    network::remote::{
        DispatchRequest, HttpDispatcher, QueryParameter, RequestContext, RequestDispatcher,
        ResponseMode,
    },
    notification::NotificationService,
    status::StatusService,
};

#[derive(Debug)]
struct Runner;

impl CommandRunner for Runner {
    fn run<'a>(&'a self, _: &'a str, args: &'a [String]) -> ServiceFuture<'a, CommandOutput> {
        Box::pin(async move {
            let script = &args[3];
            assert!(script.contains("loki-assistant-xbloom-service-request"));
            let path = regex::Regex::new(r"base64-decode-string[^A-Za-z0-9+/=]+([A-Za-z0-9+/=]+)")
                .unwrap();
            let argument = &path.captures(script).unwrap()[1];
            let path =
                PathBuf::from(String::from_utf8(STANDARD.decode(argument).unwrap()).unwrap());
            let request: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let recipe = json!({
                "id": "日记配方", "storage": "daily",
                "data": {
                    "title": "中文咖啡",
                    "brewing": {"dose_g": 15.5, "grinder_enabled": false},
                    "pours": [{"volume_ml": 51.0, "pause_s": 0.0}]
                }
            });
            let result = match request["operation"].as_str().unwrap() {
                "list" => {
                    assert_eq!(request, json!({"operation":"list","q":"咖啡"}));
                    let library_recipe = json!({
                        "id": "库配方", "storage": "library", "data": {"title": "官方咖啡"}
                    });
                    json!({"recipes":[recipe, library_recipe]})
                }
                "create" => {
                    assert_eq!(request["info"]["based_on_id"], "库配方");
                    assert_eq!(
                        request["info"]["recipe"]["brewing"]["grinder_enabled"],
                        false
                    );
                    json!({"recipe":recipe,"indexed":true})
                }
                "update" => {
                    assert_eq!(request["id"], "日记配方");
                    assert_eq!(request["recipe"]["pours"][0]["pause_s"], 0.0);
                    json!({"recipe":recipe,"indexed":true})
                }
                "sync" => {
                    if !request["change"].is_null() {
                        assert_eq!(request["change"]["kind"], "update");
                        assert_eq!(request["change"]["id"], "日记配方");
                        assert_eq!(request["change"]["base_revision"], "a".repeat(64));
                        assert_eq!(request["fingerprint"].as_str().unwrap().len(), 64);
                    }
                    let mut recipe = recipe;
                    recipe["revision"] = json!("b".repeat(64));
                    json!({"recipes":[recipe]})
                }
                op => panic!("意外的 Emacs 操作 {op}"),
            };
            let encoded = STANDARD.encode(serde_json::to_vec(&json!({"result":result})).unwrap());
            let result = serde_json::to_string(&encoded).unwrap();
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

fn service(log: Option<PathBuf>) -> XbloomService {
    let mut metadata = EmacsConfig::metadata();
    metadata.items[0].default = Some(json!("/fake/emacsclient"));
    let gateway = EmacsService::with_runner(
        EmacsConfig::new(Arc::new(ConfigService::new(metadata))),
        Arc::new(NotificationService::new()),
        Arc::new(StatusService::new()),
        Arc::new(Runner),
        Duration::from_secs(2),
    );
    XbloomService::new(Arc::new(gateway), log)
}

#[tokio::test]
async fn recipe_routes_forward_structured_data_to_emacs() {
    let router = service(None).router();
    let id = "%E6%97%A5%E8%AE%B0%E9%85%8D%E6%96%B9";
    let detail = format!("/xbloom/recipes/{id}");
    let data = json!({
        "title": "中文咖啡",
        "brewing": {"dose_g":15.5,"grinder_enabled":false},
        "pours":[{"volume_ml":51.0,"pause_s":0.0}]
    });

    for (method, uri, body, status) in [
        (
            "GET",
            "/xbloom/recipes?q=%E5%92%96%E5%95%A1",
            Value::Null,
            StatusCode::OK,
        ),
        (
            "POST",
            "/xbloom/recipes",
            json!({"recipe":data,"based_on_id":"库配方"}),
            StatusCode::CREATED,
        ),
        ("PUT", &detail, json!({"recipe":data}), StatusCode::OK),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response["api_version"], "1");
        let recipe = if uri.contains('?') {
            assert_eq!(response["recipes"].as_array().unwrap().len(), 2);
            assert_eq!(response["recipes"][1]["id"], "库配方");
            assert!(response.get("next_offset").is_none());
            &response["recipes"][0]
        } else {
            &response["recipe"]
        };
        assert_eq!(recipe["id"], "日记配方");
        assert_eq!(recipe["data"]["brewing"]["dose_g"], 15.5);
        assert_eq!(recipe["data"]["brewing"]["grinder_enabled"], false);
        assert_eq!(recipe["data"]["pours"][0]["volume_ml"], 51.0);
        assert_eq!(recipe["data"]["pours"][0]["pause_s"], 0.0);
    }
}

#[tokio::test]
async fn paired_device_can_read_complete_recipe_list_while_writes_are_local() {
    let router = service(None).router();
    let dispatcher = HttpDispatcher::new(move || Some(router.clone()));
    let peer_id = iroh::SecretKey::generate().public();
    let detail = "/xbloom/recipes/%E6%97%A5%E8%AE%B0%E9%85%8D%E6%96%B9";
    for (method, path, query, status) in [
        (
            Method::GET,
            "/xbloom/recipes",
            vec![QueryParameter {
                name: "q".into(),
                value: "咖啡".into(),
            }],
            StatusCode::OK,
        ),
        (
            Method::POST,
            "/xbloom/recipes",
            vec![],
            StatusCode::FORBIDDEN,
        ),
        (Method::PUT, detail, vec![], StatusCode::FORBIDDEN),
    ] {
        let response = dispatcher
            .dispatch(
                RequestContext {
                    request_id: uuid::Uuid::new_v4(),
                    peer_id,
                },
                DispatchRequest {
                    method,
                    path: path.into(),
                    query,
                    body: None,
                    response_mode: ResponseMode::Json,
                },
            )
            .await;
        assert_eq!(response.status(), status);
        if status == StatusCode::OK {
            let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            let payload: Value = serde_json::from_slice(&bytes).unwrap();
            let recipe = &payload["recipes"][0];
            assert_eq!(recipe["id"], "日记配方");
            assert_eq!(recipe["data"]["brewing"]["dose_g"], 15.5);
            assert_eq!(recipe["data"]["pours"][0]["volume_ml"], 51.0);
        }
    }
}

#[tokio::test]
async fn recipe_detail_get_is_unavailable_on_local_router() {
    let response = service(None)
        .router()
        .oneshot(
            Request::get("/xbloom/recipes/daily")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["error"]["code"], "method-not-allowed");
}

#[tokio::test]
async fn paired_sync_persists_brew_entries_and_rejects_conflicting_replays() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("brew.json");
    let mut router = service(Some(path.clone())).router();
    let entry = json!({
        "id": "ec18d388-b063-461c-aba5-02ce5863ebd6",
        "brewed_at": 1700000000000_u64,
        "method": "studio",
        "recipe_id": "日记配方",
        "title": "中文咖啡"
    });
    let mutation = json!({
        "kind": "update",
        "id": "日记配方",
        "base_revision": "a".repeat(64),
        "recipe": {"title": "中文咖啡"}
    });
    let request = json!({"entries": [entry], "change": mutation});
    let mut changed = entry.clone();
    changed["title"] = json!("冲突日志");
    for (restart, body, status) in [
        (false, request.clone(), StatusCode::OK),
        (false, request, StatusCode::OK),
        (true, json!({}), StatusCode::OK),
        (false, json!({"entries": [changed]}), StatusCode::CONFLICT),
        (
            false,
            json!({"change": {"kind": "update", "id": "日记配方", "base_revision": "invalid", "recipe": {"title":"中文咖啡"}}}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        if restart {
            router = service(Some(path.clone())).router();
        }
        let response = router
            .clone()
            .oneshot(
                Request::post("/xbloom/sync")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        if status == StatusCode::OK {
            assert_eq!(payload["entries"].as_array().unwrap().len(), 1);
            assert_eq!(payload["entries"][0]["id"], entry["id"]);
            assert_eq!(payload["entries"][0]["title"], entry["title"]);
            assert_eq!(payload["recipes"][0]["revision"], "b".repeat(64));
        } else if status == StatusCode::CONFLICT {
            assert_eq!(payload["error"]["code"], "brew-entry-conflict");
        }
    }
}
