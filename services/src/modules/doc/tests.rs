use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::DocService;
use crate::{
    modules::{
        config::service::ConfigService,
        emacs::{
            config::EmacsConfig,
            service::{CommandOutput, CommandRunner, EmacsService, ServiceFuture},
        },
        notification::NotificationService,
        status::StatusService,
    },
    runtime::RuntimeState,
};

#[derive(Debug)]
struct Runner {
    daily_directory: Option<PathBuf>,
}

impl CommandRunner for Runner {
    fn run<'a>(&'a self, _: &'a str, args: &'a [String]) -> ServiceFuture<'a, CommandOutput> {
        Box::pin(async move {
            assert_eq!(args[0], "--alternate-editor=/usr/bin/true");
            let script = &args[3];
            assert!(script.contains("loki-assistant-doc-request"));
            let path = regex::Regex::new(r"base64-decode-string[^A-Za-z0-9+/=]+([A-Za-z0-9+/=]+)")
                .unwrap()
                .captures(script)
                .unwrap();
            let path =
                PathBuf::from(String::from_utf8(STANDARD.decode(&path[1]).unwrap()).unwrap());
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            let request: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            let document = json!({
                "id": "article", "title": "中文标题", "kind": "article", "domain": "general",
                "node_type": "file", "tags": [], "date": null
            });
            let reply = match request["operation"].as_str() {
                Some("daily_directory") => {
                    json!({"result": {"directory": self.daily_directory.as_ref().unwrap()}})
                }
                Some("patch_daily_blocks") if request["date"] == "2026-11-24" => {
                    assert_eq!(request["previous_blocks"], json!([]));
                    assert!(request.get("update").is_none());
                    json!({"result": {"blocks": request["blocks"]}})
                }
                Some("patch_daily_blocks") if request["date"] == "2026-11-26" => {
                    json!({"error": "daily-template-unavailable"})
                }
                Some("patch_daily_blocks") => json!({"error": "daily-block-conflict"}),
                Some("get") => {
                    assert_eq!(request["id"], "article");
                    let mut document = document;
                    document["content"] = json!("中文\n\"引号\" \\ 路径");
                    json!({"result":document})
                }
                Some("capture") if request["target"] == "article" => {
                    assert_eq!(
                        request["info"]["body"].as_str().unwrap().len(),
                        2 * 1024 * 1024
                    );
                    assert!(script.len() < 8192);
                    let mut result = json!({
                        "status":"saved", "url": request["info"]["url"], "document":document
                    });
                    let open = request["info"]["url"] == "https://example.com/open";
                    assert_eq!(request["info"]["open_after_capture"], open);
                    if open {
                        result["opened"] = json!(false);
                    }
                    json!({"result":result})
                }
                Some("capture") => {
                    assert_eq!(request["target"], "unregistered");
                    json!({"error":"capture-target-not-found"})
                }
                Some("capture_read_later") => {
                    assert_eq!(
                        request["info"],
                        json!({
                            "title": "稍后阅读", "url": "https://example.org/links"
                        })
                    );
                    json!({"result":{"entry": read_later_entry()}})
                }
                Some("list_read_later") => {
                    json!({"result":{"entries":[read_later_entry(), read_later_without_url()]}})
                }
                Some("mark_read_later_read") if request["id"] == "日记/网页" => {
                    json!({"result":{"id":request["id"],"read_at":"2026-11-24T01:00:00Z"}})
                }
                Some("mark_read_later_read") => json!({"error":"read-later-not-found"}),
                Some("delete_read_later") if request["id"] == "日记/网页" => {
                    json!({"result":{"id":request["id"]}})
                }
                Some("delete_read_later") => json!({"error":"read-later-not-found"}),
                _ => panic!("未识别文档操作"),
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

fn read_later_entry() -> Value {
    json!({
        "id": "日记/网页", "title": "稍后阅读", "url": "https://example.org/links",
        "captured_at": "2026-11-24T00:00:00Z"
    })
}

fn read_later_without_url() -> Value {
    json!({"id":"日记","title":"无链接的标题","url":null,"captured_at":null})
}

async fn request(
    router: Router,
    method: &str,
    path: &str,
    body: Body,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let response = router
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.unwrap();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&bytes).unwrap(),
    )
}

fn doc_router() -> Router {
    doc_router_at(None)
}

pub(super) fn doc_router_at(daily_directory: Option<PathBuf>) -> Router {
    let mut metadata = EmacsConfig::metadata();
    metadata.items[0].default = Some(json!("/fake/emacsclient"));
    let gateway = Arc::new(EmacsService::with_runner(
        EmacsConfig::new(Arc::new(ConfigService::new(metadata))),
        Arc::new(NotificationService::new()),
        Arc::new(StatusService::new()),
        Arc::new(Runner { daily_directory }),
        Duration::from_secs(2),
    ));
    DocService::new(gateway).router()
}

#[tokio::test]
async fn get_and_post_share_the_path_and_forward_opaque_targets_to_emacs() {
    let router = doc_router();
    let page = json!({
        "title": "中文标题", "url": "https://example.com/a",
        "captured_at": "2026-11-18T12:30:00Z", "body": "x".repeat(2 * 1024 * 1024)
    });
    let (status, headers, body) = request(
        router.clone(),
        "POST",
        "/doc/article",
        Body::from(page.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(headers[header::LOCATION], "/doc/article");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(body["document"]["id"], "article");
    assert!(body.get("opened").is_none());

    let mut open_page = page.clone();
    open_page["url"] = json!("https://example.com/open");
    open_page["open_after_capture"] = json!(true);
    let (status, headers, body) = request(
        router.clone(),
        "POST",
        "/doc/article",
        Body::from(open_page.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(headers[header::LOCATION], "/doc/article");
    assert_eq!(body["opened"], false);

    let (status, _, body) = request(router.clone(), "GET", "/doc/article", Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["document"]["content"], "中文\n\"引号\" \\ 路径");

    let (status, _, body) = request(
        router,
        "POST",
        "/doc/unregistered",
        Body::from(page.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "capture-target-not-found");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("不支持")
    );
}

#[tokio::test]
async fn read_later_routes_forward_requests_and_replies_to_emacs() {
    let router = doc_router();
    let path = "/doc/read-later/entries";
    let (status, headers, body) = request(
        router.clone(),
        "POST",
        path,
        Body::from(json!({"title":"稍后阅读","url":"https://example.org/links"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(body, json!({"api_version":"1","entry":read_later_entry()}));

    let (status, _, body) = request(router.clone(), "GET", path, Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"api_version":"1","entries":[read_later_entry(), read_later_without_url()]})
    );

    let (status, _, body) = request(
        router.clone(),
        "PATCH",
        "/doc/read-later/entries/%E6%97%A5%E8%AE%B0%2F%E7%BD%91%E9%A1%B5",
        Body::from(json!({"read":true}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], "日记/网页");
    assert_eq!(body["read_at"], "2026-11-24T01:00:00Z");

    // 仅支持标记为已读，其余取值拒绝。
    let (status, _, body) = request(
        router.clone(),
        "PATCH",
        "/doc/read-later/entries/%E6%97%A5%E8%AE%B0%2F%E7%BD%91%E9%A1%B5",
        Body::from(json!({"read":false}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid-request");

    let (status, headers, body) = request(
        router.clone(),
        "DELETE",
        "/doc/read-later/entries/%E6%97%A5%E8%AE%B0%2F%E7%BD%91%E9%A1%B5",
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(body, json!({"api_version":"1","id":"日记/网页"}));

    let (status, _, body) = request(
        router.clone(),
        "PATCH",
        "/doc/read-later/entries/missing",
        Body::from(json!({"read":true}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "read-later-not-found");

    // 旧命令式路径已删除：POST .../read 不再存在。
    let response = router
        .clone()
        .oneshot(
            Request::post("/doc/read-later/entries/missing/read")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let (status, _, body) = request(
        router,
        "DELETE",
        "/doc/read-later/entries/missing",
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "read-later-not-found");
}

#[tokio::test]
async fn discovery_exposes_the_read_later_list_and_daily_sse_to_paired_devices() {
    let app = crate::http::router(Arc::new(RuntimeState::default()));
    let (status, _, body) = request(app, "GET", "/discover/modules/doc", Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    let apis = body["apis"].as_array().unwrap();
    assert_eq!(apis.len(), 8);
    let remote_apis: Vec<_> = apis.iter().filter(|api| api["access"] != "local").collect();
    assert_eq!(remote_apis.len(), 3);
    for (method, path, sse) in [
        ("GET", "/doc/read-later/entries", false),
        ("GET", "/doc/daily/blocks", true),
        ("PATCH", "/doc/daily/{date}/blocks", true),
    ] {
        let api = remote_apis
            .iter()
            .find(|api| api["method"] == method && api["path"] == path)
            .unwrap();
        assert_eq!(api["access"], "paired");
        assert_eq!(api["supports_sse"], sse);
        if sse {
            assert_eq!(api["sse_events"][0]["event"], "daily");
        }
    }
    for method in ["DELETE", "PATCH"] {
        assert!(apis.iter().any(|api| {
            api["path"] == "/doc/read-later/entries/{id}" && api["method"] == method
        }));
    }
    for method in ["GET", "POST"] {
        assert!(apis.iter().any(|api| {
            api["path"] == "/doc/{id}" && api["method"] == method && api["access"] == "local"
        }));
    }
}

async fn daily_response(
    router: Router,
    method: &str,
    path: &str,
    body: Body,
) -> (StatusCode, Vec<Value>) {
    let response = router
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::ACCEPT, "text/event-stream")
                .header(header::CONTENT_TYPE, "application/json")
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(parts.headers[header::CONTENT_TYPE], "text/event-stream");
    let bytes = to_bytes(body, usize::MAX).await.unwrap();
    let events = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|json| serde_json::from_str(json).unwrap())
        .collect();
    (parts.status, events)
}

#[tokio::test]
async fn parallel_daily_queries_stream_ordered_independent_results() {
    let daily = tempfile::tempdir().unwrap();
    fs::write(
        daily.path().join("2026-11-24.org"),
        concat!(
            "#+FILETAGS: :daily:\n",
            "* TODO [#A] 体重 :health:\n",
            ":PROPERTIES:\n:HEALTH_RECORD_TYPE: metric\n:END:\n",
            "| 68.4 kg |\n",
            ":HEALTH_META:\n| meta |\n:END:\n",
            "** 笔记\n内容\n",
        )
        .replace('\n', "\r\n"),
    )
    .unwrap();
    fs::write(daily.path().join("2026-11-23.org"), "* 出门散步\n").unwrap();
    let router = doc_router_at(Some(daily.path().to_path_buf()));
    let (full, filtered) = tokio::join!(
        daily_response(router.clone(), "GET", "/doc/daily/blocks", Body::empty()),
        daily_response(
            router.clone(),
            "GET",
            "/doc/daily/blocks?from=2026-11-24&tag=daily&local_tag=health&tasks=true&property=health_record_type%3Dmetric&body=68.4",
            Body::empty(),
        ),
    );
    assert_eq!(full.0, StatusCode::OK);
    assert_eq!(full.1[0]["date"], "2026-11-23");
    assert_eq!(full.1[1]["date"], "2026-11-24");
    assert_eq!(full.1[1]["blocks"].as_array().unwrap().len(), 2);
    assert_eq!(full.1[2], json!({"type": "done"}));

    assert_eq!(filtered.0, StatusCode::OK);
    assert_eq!(
        filtered.1,
        vec![
            json!({"type": "blocks", "date": "2026-11-24", "blocks": [{
                "title": "TODO [#A] 体重",
                "tags": ["health"],
                "properties": {"HEALTH_RECORD_TYPE": "metric"},
                "content": "| 68.4 kg |\n:HEALTH_META:\n| meta |\n:END:\n",
            }]}),
            json!({"type": "done"}),
        ]
    );
    let (_, _, invalid) = request(router, "GET", "/doc/daily/blocks", Body::empty()).await;
    assert_eq!(invalid["error"]["code"], "sse-required");
}

#[tokio::test]
async fn oversized_block_fragments_fit_in_remote_frames_and_reassemble() {
    let daily = tempfile::tempdir().unwrap();
    let content = "原始正文 \" \\继续\n".repeat(300_000);
    fs::write(
        daily.path().join("2026-11-24.org"),
        format!("* 日记\n{content}"),
    )
    .unwrap();
    let response = doc_router_at(Some(daily.path().to_path_buf()))
        .oneshot(
            Request::builder()
                .uri("/doc/daily/blocks")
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
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(bytes.len() > 4 * 1024 * 1024);
    let events = crate::http::sse::test_util::parse_sse_frames(&bytes);
    let mut expected = 0;
    let mut reassembled = String::new();
    let mut last = false;
    let mut done = false;
    for (index, (event, data)) in events.iter().enumerate() {
        assert_eq!(event, "daily");
        // 手机端 SSE 读取按单事件 1 MiB 设限，分片后 data 不得超限。
        assert!(serde_json::to_string(data).unwrap().len() <= crate::http::sse::EVENT_LIMIT);
        if data["type"] == "done" {
            assert!(last);
            assert_eq!(index, events.len() - 1);
            done = true;
        } else {
            assert!(!last);
            assert_eq!(data["type"], "block_fragment");
            assert_eq!(data["part"], expected);
            expected += 1;
            last = data["last"].as_bool().unwrap();
            reassembled.push_str(data["content"].as_str().unwrap());
        }
    }
    assert!(done && expected > 1);
    let rebuilt: Value = serde_json::from_str(&reassembled).unwrap();
    assert_eq!(rebuilt["content"], content);
}

#[tokio::test]
async fn patch_reports_saved_blocks_or_terminal_failure() {
    let router = doc_router();
    let block = json!({"title":"日记","tags":[],"properties":{},"content":"正文\n"});
    let update = || Body::from(json!({"blocks": [block]}).to_string());
    let (status, saved) = daily_response(
        router.clone(),
        "PATCH",
        "/doc/daily/2026-11-24/blocks",
        update(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        saved,
        vec![
            json!({"type": "blocks", "date": "2026-11-24", "blocks": [block]}),
            json!({"type": "done"}),
        ]
    );
    let (status, failed) = daily_response(
        router.clone(),
        "PATCH",
        "/doc/daily/2026-11-25/blocks",
        update(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["type"], "failed");
    assert_eq!(failed[0]["status"], 409);
    assert_eq!(failed[0]["code"], "daily-block-conflict");

    let (_, failed) =
        daily_response(router, "PATCH", "/doc/daily/2026-11-26/blocks", update()).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["type"], "failed");
    assert_eq!(failed[0]["status"], 503);
    assert_eq!(failed[0]["code"], "daily-template-unavailable");
}
