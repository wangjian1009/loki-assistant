use std::{
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::ElfeedService;
use crate::modules::{
    config::service::ConfigService,
    emacs::{
        config::EmacsConfig,
        service::{CommandOutput, CommandRunner, EmacsService, ServiceFuture},
    },
    notification::NotificationService,
    status::StatusService,
};

#[derive(Debug, Default)]
struct Runner {
    /// 记录 gateway 收到的请求 JSON，供测试断言转发内容。
    requests: Arc<Mutex<Vec<Value>>>,
    /// 设置后替代默认回执，用于构造异常的 Emacs 响应。
    reply_override: Arc<Mutex<Option<Value>>>,
}

impl CommandRunner for Runner {
    fn run<'a>(&'a self, _: &'a str, args: &'a [String]) -> ServiceFuture<'a, CommandOutput> {
        let requests = self.requests.clone();
        let reply_override = self.reply_override.clone();
        Box::pin(async move {
            let script = &args[3];
            let encoded = Regex::new(r"base64-decode-string[^A-Za-z0-9+/=]+([A-Za-z0-9+/=]+)")
                .unwrap()
                .captures(script)
                .unwrap()[1]
                .to_owned();
            let path = String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap();
            let request: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            requests.lock().unwrap().push(request.clone());
            let reply = match reply_override.lock().unwrap().clone() {
                Some(reply) => reply,
                None => default_reply(&request),
            };
            let result = if let Some(reply_file) = request["reply_file"].as_str() {
                fs::write(reply_file, serde_json::to_vec(&reply).unwrap()).unwrap();
                "t".to_owned()
            } else {
                serde_json::to_string(&STANDARD.encode(reply.to_string())).unwrap()
            };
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

fn default_reply(request: &Value) -> Value {
    match request["operation"].as_str().unwrap() {
        "list_entries" => {
            // 按请求中的 include 返回附加字段，模拟 Emacs 侧行为。
            let include: Vec<&str> = request["include"]
                .as_array()
                .map(|values| values.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut entry = json!({"id":"https://example.org/post","title":"文章","link":"https://example.org/post","date":1734800000,"feed_id":"https://example.org/feed","feed_title":"示例","tags":["unread"],"has_enclosures":false});
            if include.contains(&"summary") {
                entry["summary"] = json!("正文纯文本摘要");
            }
            if include.contains(&"thumbnail") {
                entry["thumbnail"] = json!("https://example.org/thumb.png");
            }
            json!({"result":{"entries":[entry],"has_more":false,"next_cursor":null}})
        }
        "get_entry" => {
            json!({"result":{"entry":{"id":"https://example.org/post","title":"文章","link":"https://example.org/post","date":1734800000,"feed_id":"https://example.org/feed","feed_title":"示例","tags":["unread"],"has_enclosures":false,"content_type":"text/plain","content":"正文","enclosures":[]}}})
        }
        "set_read" => json!({"result":{"id":request["id"],"read":request["read"]}}),
        "set_read_batch" => json!({"result":{"updated":1}}),
        "update" => json!({"result":{"updating":true,"pending_feeds":1}}),
        other => panic!("未知操作 {other}"),
    }
}

fn router() -> Router {
    router_with(Arc::new(Runner::default()))
}

fn router_with(runner: Arc<Runner>) -> Router {
    let mut metadata = EmacsConfig::metadata();
    metadata.items[0].default = Some(json!("/fake/emacsclient"));
    let emacs = Arc::new(EmacsService::with_runner(
        EmacsConfig::new(Arc::new(ConfigService::new(metadata))),
        Arc::new(NotificationService::new()),
        Arc::new(StatusService::new()),
        runner,
        Duration::from_secs(2),
    ));
    ElfeedService::new(emacs).router()
}

async fn request(router: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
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
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn elfeed_routes_forward_queries_and_responses() {
    let router = router();
    let (status, body) = request(
        &router,
        "GET",
        "/elfeed/entries?unread=true&limit=1",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entries"][0]["id"], "https://example.org/post");
    let (status, body) = request(
        &router,
        "GET",
        "/elfeed/entries/https%3A%2F%2Fexample.org%2Fpost",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entry"]["content"], "正文");
}

#[tokio::test]
async fn elfeed_routes_validate_read_batch_requests_and_forward_updates() {
    let runner = Arc::new(Runner::default());
    let router = router_with(runner.clone());
    // ids 变体：read 必填，请求按 set_read_batch 转发
    let (status, body) = request(
        &router,
        "PATCH",
        "/elfeed/entries",
        json!({"ids":["a"],"read":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["updated"], 1);
    // filter 变体：按筛选条件标记未读
    let (status, body) = request(
        &router,
        "PATCH",
        "/elfeed/entries",
        json!({"filter":{"unread":true},"read":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["updated"], 1);
    let forwarded = runner.requests.lock().unwrap();
    assert_eq!(forwarded[0]["operation"], "set_read_batch");
    assert_eq!(forwarded[0]["ids"], json!(["a"]));
    assert_eq!(forwarded[0]["read"], json!(true));
    assert!(forwarded[0].get("filter").is_none());
    assert_eq!(forwarded[1]["operation"], "set_read_batch");
    assert_eq!(forwarded[1]["filter"], json!({"unread":true}));
    assert_eq!(forwarded[1]["read"], json!(false));
    assert!(forwarded[1].get("ids").is_none());
    drop(forwarded);
    // ids 与 filter 同时提供返回 400
    let (status, body) = request(
        &router,
        "PATCH",
        "/elfeed/entries",
        json!({"ids":["a"],"filter":{},"read":true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid-request");
    // 缺失 read 返回 400
    let (status, body) = request(&router, "PATCH", "/elfeed/entries", json!({"ids":["a"]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid-request");
    // 旧的标签字段作为未知字段返回 400
    let (status, body) = request(
        &router,
        "PATCH",
        "/elfeed/entries",
        json!({"ids":["a"],"read":true,"add_tags":["starred"]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid-request");
    // filter 中的 tag 键已删除，出现即返回 400
    let (status, body) = request(
        &router,
        "PATCH",
        "/elfeed/entries",
        json!({"filter":{"tag":["unread"]},"read":true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid-request");
    let (status, body) = request(&router, "POST", "/elfeed/updates", json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["pending_feeds"], 1);
}

#[tokio::test]
async fn elfeed_list_entries_rejects_tag_query() {
    // 条目列表不再接受 tag 查询参数，出现即按无效参数处理
    let router = router();
    let (status, body) = request(&router, "GET", "/elfeed/entries?tag=unread", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["source"], "business");
    assert_eq!(body["error"]["code"], "invalid-request");
}

#[tokio::test]
async fn elfeed_list_entries_dedups_include_and_forwards_to_emacs() {
    let runner = Arc::new(Runner::default());
    let router = router_with(runner.clone());
    let (status, body) = request(
        &router,
        "GET",
        "/elfeed/entries?include=summary&include=thumbnail&include=summary",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entries"][0]["summary"], "正文纯文本摘要");
    assert_eq!(
        body["entries"][0]["thumbnail"],
        "https://example.org/thumb.png"
    );
    let forwarded = runner.requests.lock().unwrap();
    assert_eq!(forwarded[0]["operation"], "list_entries");
    assert_eq!(forwarded[0]["include"], json!(["summary", "thumbnail"]));
}

#[tokio::test]
async fn elfeed_list_entries_omits_include_fields_by_default() {
    let runner = Arc::new(Runner::default());
    let router = router_with(runner.clone());
    let (status, body) = request(&router, "GET", "/elfeed/entries", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["entries"][0].get("summary").is_none());
    assert!(body["entries"][0].get("thumbnail").is_none());
    let forwarded = runner.requests.lock().unwrap();
    assert!(forwarded[0].get("include").is_none());
}

#[tokio::test]
async fn elfeed_list_entries_rejects_unknown_include() {
    let router = router();
    let (status, body) = request(&router, "GET", "/elfeed/entries?include=body", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["source"], "business");
    assert_eq!(body["error"]["code"], "invalid-request");
    let (status, _) = request(
        &router,
        "GET",
        "/elfeed/entries?include=summary&include=cover",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn elfeed_list_entries_rejects_invalid_summary_and_thumbnail_replies() {
    // Emacs 回执中 summary 超长、含控制字符或 thumbnail 非合法文本时按无效响应处理。
    let cases = [
        json!({"summary": "a".repeat(1025)}),
        json!({"summary": "摘要\u{7}含控制字符"}),
        json!({"thumbnail": " "}),
    ];
    for extra in cases {
        let runner = Arc::new(Runner::default());
        let mut entry = json!({
            "id": "https://example.org/post",
            "title": "文章",
            "link": null,
            "date": 1734800000,
            "feed_id": "https://example.org/feed",
            "feed_title": null,
            "tags": [],
            "has_enclosures": false
        });
        for (key, value) in extra.as_object().unwrap() {
            entry[key] = value.clone();
        }
        *runner.reply_override.lock().unwrap() = Some(json!({
            "result": {"entries": [entry], "has_more": false, "next_cursor": null}
        }));
        let router = router_with(runner.clone());
        let (status, body) = request(
            &router,
            "GET",
            "/elfeed/entries?include=summary&include=thumbnail",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"]["source"], "emacs");
        assert_eq!(body["error"]["code"], "invalid-emacs-response");
    }
}
