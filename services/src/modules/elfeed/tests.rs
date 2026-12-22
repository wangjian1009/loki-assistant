use std::{fs, sync::Arc, time::Duration};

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

#[derive(Debug)]
struct Runner;

impl CommandRunner for Runner {
    fn run<'a>(&'a self, _: &'a str, args: &'a [String]) -> ServiceFuture<'a, CommandOutput> {
        Box::pin(async move {
            let script = &args[3];
            let encoded = Regex::new(r"base64-decode-string[^A-Za-z0-9+/=]+([A-Za-z0-9+/=]+)")
                .unwrap()
                .captures(script)
                .unwrap()[1]
                .to_owned();
            let path = String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap();
            let request: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            let reply = match request["operation"].as_str().unwrap() {
                "list_feeds" => {
                    json!({"result":{"feeds":[{"id":"https://example.org/feed","title":"示例","author":null,"tags":["科技"],"unread_count":2,"entry_count":3,"last_entry_date":1734800000}]}})
                }
                "list_entries" => {
                    json!({"result":{"entries":[{"id":"https://example.org/post","title":"文章","link":"https://example.org/post","date":1734800000,"feed_id":"https://example.org/feed","feed_title":"示例","tags":["unread"],"has_enclosures":false}],"has_more":false,"next_cursor":null}})
                }
                "get_entry" => {
                    json!({"result":{"entry":{"id":"https://example.org/post","title":"文章","link":"https://example.org/post","date":1734800000,"feed_id":"https://example.org/feed","feed_title":"示例","tags":["unread"],"has_enclosures":false,"content_type":"text/plain","content":"正文","enclosures":[]}}})
                }
                "set_read" => json!({"result":{"id":request["id"],"read":request["read"]}}),
                "patch_tags" => json!({"result":{"updated":1}}),
                "update" => json!({"result":{"updating":true,"pending_feeds":1}}),
                other => panic!("未知操作 {other}"),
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

fn router() -> Router {
    let mut metadata = EmacsConfig::metadata();
    metadata.items[0].default = Some(json!("/fake/emacsclient"));
    let emacs = Arc::new(EmacsService::with_runner(
        EmacsConfig::new(Arc::new(ConfigService::new(metadata))),
        Arc::new(NotificationService::new()),
        Arc::new(StatusService::new()),
        Arc::new(Runner),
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
    let (status, body) = request(&router, "GET", "/elfeed/feeds", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["feeds"][0]["id"], "https://example.org/feed");
    let (status, body) = request(
        &router,
        "GET",
        "/elfeed/entries?tag=unread&limit=1",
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
async fn elfeed_routes_validate_batch_requests_and_forward_updates() {
    let router = router();
    let (status, body) = request(
        &router,
        "PATCH",
        "/elfeed/entries",
        json!({"ids":["a"],"add_tags":["starred"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["updated"], 1);
    let (status, body) = request(
        &router,
        "PATCH",
        "/elfeed/entries",
        json!({"ids":["a"],"filter":{},"add_tags":["starred"]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid-request");
    let (status, body) = request(&router, "POST", "/elfeed/updates", json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["pending_feeds"], 1);
}
