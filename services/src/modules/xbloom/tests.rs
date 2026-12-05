use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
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
            let payload = match request["operation"].as_str().unwrap() {
                "list" => {
                    assert_eq!(request, json!({"operation":"list","q":"咖啡"}));
                    let library_recipe = json!({
                        "id": "库配方", "storage": "library", "data": {"title": "官方咖啡"}
                    });
                    json!({"result":{"recipes":[recipe, library_recipe]}})
                }
                "create" => {
                    assert_eq!(request["info"]["based_on_id"], "库配方");
                    assert_eq!(
                        request["info"]["recipe"]["brewing"]["grinder_enabled"],
                        false
                    );
                    json!({"result":{"recipe":recipe,"indexed":true}})
                }
                "sync" => {
                    let change = &request["change"];
                    assert_eq!(change["kind"], "update");
                    assert_eq!(change["id"], "日记配方");
                    assert_eq!(request["fingerprint"].as_str().unwrap().len(), 64);
                    // 过期修订号由 Emacs 端乐观锁拒绝。
                    if change["base_revision"] == "c".repeat(64) {
                        json!({"error":"recipe-conflict"})
                    } else {
                        assert_eq!(change["base_revision"], "a".repeat(64));
                        let mut recipe = recipe;
                        recipe["revision"] = json!("b".repeat(64));
                        json!({"result":{"recipes":[recipe]}})
                    }
                }
                op => panic!("意外的 Emacs 操作 {op}"),
            };
            let encoded = STANDARD.encode(serde_json::to_vec(&payload).unwrap());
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

fn recipe_data() -> Value {
    json!({
        "title": "中文咖啡",
        "brewing": {"dose_g":15.5,"grinder_enabled":false},
        "pours":[{"volume_ml":51.0,"pause_s":0.0}]
    })
}

async fn send(
    router: &axum::Router,
    method: &str,
    uri: &str,
    headers: HeaderMap,
    body: Value,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(name.unwrap(), value);
    }
    let response = router
        .clone()
        .oneshot(
            request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let payload = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, headers, payload)
}

fn if_match(revision: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::IF_MATCH,
        HeaderValue::from_str(&format!("\"{revision}\"")).unwrap(),
    );
    headers
}

#[tokio::test]
async fn recipe_routes_forward_structured_data_to_emacs() {
    let router = service(None).router();
    let id = "%E6%97%A5%E8%AE%B0%E9%85%8D%E6%96%B9";
    let detail = format!("/xbloom/recipes/{id}");
    let data = recipe_data();

    let (status, _, response) = send(
        &router,
        "GET",
        "/xbloom/recipes?q=%E5%92%96%E5%95%A1",
        HeaderMap::new(),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(response.get("api_version").is_none());
    assert_eq!(response["recipes"].as_array().unwrap().len(), 2);
    assert_eq!(response["recipes"][1]["id"], "库配方");
    assert_eq!(response["recipes"][0]["id"], "日记配方");

    let (status, _, response) = send(
        &router,
        "POST",
        "/xbloom/recipes",
        HeaderMap::new(),
        json!({"recipe":data,"based_on_id":"库配方"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(response.get("api_version").is_none());
    assert_eq!(response["recipe"]["id"], "日记配方");
    assert_eq!(response["indexed"], true);

    // PUT 携带 If-Match，成功响应带新 ETag 与修订号。
    let (status, headers, response) = send(
        &router,
        "PUT",
        &detail,
        if_match(&"a".repeat(64)),
        json!({"recipe":data}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::ETAG],
        HeaderValue::from_str(&format!("\"{}\"", "b".repeat(64))).unwrap()
    );
    assert!(response.get("api_version").is_none());
    assert_eq!(response["revision"], "b".repeat(64));
    let recipe = &response;
    assert_eq!(recipe["id"], "日记配方");
    assert_eq!(recipe["data"]["brewing"]["dose_g"], 15.5);
    assert_eq!(recipe["data"]["brewing"]["grinder_enabled"], false);
    assert_eq!(recipe["data"]["pours"][0]["volume_ml"], 51.0);
    assert_eq!(recipe["data"]["pours"][0]["pause_s"], 0.0);
}

#[tokio::test]
async fn update_requires_a_strong_if_match_and_preserves_recipe_conflict() {
    let router = service(None).router();
    let detail = "/xbloom/recipes/%E6%97%A5%E8%AE%B0%E9%85%8D%E6%96%B9";
    let data = recipe_data();

    // 缺失或非法的 If-Match 一律 400，不触发 Emacs 调用。
    for headers in [
        HeaderMap::new(),
        if_match("invalid"),
        if_match(&"A".repeat(64)),
        if_match(&"a".repeat(63)),
    ] {
        let (status, _, response) =
            send(&router, "PUT", detail, headers, json!({"recipe":data})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(response["error"]["code"], "invalid-request");
    }

    // 修订号过期时保留 409 recipe-conflict 语义。
    let (status, _, response) = send(
        &router,
        "PUT",
        detail,
        if_match(&"c".repeat(64)),
        json!({"recipe":data}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(response["error"]["code"], "recipe-conflict");
}

#[tokio::test]
async fn paired_device_reads_and_writes_recipes_and_brew_entries() {
    let router = service(None).router();
    let dispatcher = HttpDispatcher::new(move || Some(router.clone()));
    let peer_id = iroh::SecretKey::generate().public();
    let detail = "/xbloom/recipes/%E6%97%A5%E8%AE%B0%E9%85%8D%E6%96%B9";
    let mut json_headers = HeaderMap::new();
    json_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let mut put_headers = json_headers.clone();
    put_headers.insert(
        header::IF_MATCH,
        HeaderValue::from_str(&format!("\"{}\"", "a".repeat(64))).unwrap(),
    );
    for (method, path, query, headers, body, status) in [
        (
            Method::GET,
            "/xbloom/recipes",
            vec![QueryParameter {
                name: "q".into(),
                value: "咖啡".into(),
            }],
            HeaderMap::new(),
            Vec::new(),
            StatusCode::OK,
        ),
        (
            Method::POST,
            "/xbloom/recipes",
            vec![],
            json_headers.clone(),
            json!({"recipe":recipe_data(),"based_on_id":"库配方"})
                .to_string()
                .into_bytes(),
            StatusCode::CREATED,
        ),
        (
            Method::PUT,
            detail,
            vec![],
            put_headers.clone(),
            json!({"recipe":recipe_data()}).to_string().into_bytes(),
            StatusCode::OK,
        ),
        (
            Method::GET,
            "/xbloom/brew-entries",
            vec![],
            HeaderMap::new(),
            Vec::new(),
            StatusCode::OK,
        ),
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
                    headers,
                    body,
                },
            )
            .await;
        assert_eq!(response.status(), status, "{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        if path == "/xbloom/recipes" && status == StatusCode::OK {
            let recipe = &payload["recipes"][0];
            assert_eq!(recipe["id"], "日记配方");
            assert_eq!(recipe["data"]["brewing"]["dose_g"], 15.5);
            assert_eq!(recipe["data"]["pours"][0]["volume_ml"], 51.0);
        }
        if path == "/xbloom/brew-entries" {
            assert_eq!(payload, json!({"entries":[]}));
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
async fn brew_entries_persist_and_reject_conflicting_replays() {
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
    let mut changed = entry.clone();
    changed["title"] = json!("冲突日志");
    let invalid = entry.clone();
    for (restart, method, uri, body, status) in [
        (
            false,
            "POST",
            "/xbloom/brew-entries",
            json!({"entries": [entry]}),
            StatusCode::OK,
        ),
        // 相同内容重放幂等。
        (
            false,
            "POST",
            "/xbloom/brew-entries",
            json!({"entries": [entry.clone()]}),
            StatusCode::OK,
        ),
        // 重启后从磁盘加载。
        (
            true,
            "GET",
            "/xbloom/brew-entries",
            Value::Null,
            StatusCode::OK,
        ),
        (
            false,
            "POST",
            "/xbloom/brew-entries",
            json!({"entries": [changed]}),
            StatusCode::CONFLICT,
        ),
        (
            false,
            "POST",
            "/xbloom/brew-entries",
            json!({"entries": [invalid, {"id":"not-a-uuid"}]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            false,
            "POST",
            "/xbloom/brew-entries",
            json!({"entries": []}),
            StatusCode::BAD_REQUEST,
        ),
        // 旧的 /xbloom/sync 已删除。
        (
            false,
            "POST",
            "/xbloom/sync",
            json!({}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        if restart {
            router = service(Some(path.clone())).router();
        }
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
        assert_eq!(response.status(), status, "{method} {uri}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        if status == StatusCode::NOT_FOUND {
            continue;
        }
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        if status == StatusCode::OK {
            assert_eq!(payload["entries"].as_array().unwrap().len(), 1);
            assert_eq!(payload["entries"][0]["id"], entry["id"]);
            assert_eq!(payload["entries"][0]["title"], entry["title"]);
        } else if status == StatusCode::CONFLICT {
            assert_eq!(payload["error"]["code"], "brew-entry-conflict");
        } else {
            assert_eq!(payload["error"]["code"], "invalid-request");
        }
    }
}
