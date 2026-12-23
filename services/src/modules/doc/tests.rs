use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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
    ciphertext: Option<PathBuf>,
}

const LARGE_DOCUMENT_SIZE: usize = 5 * 1024 * 1024;
const ARTICLE: &str = "中文\n\"引号\" \\ 路径";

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
                "node_type": "file", "tags": [], "date": null,
                "revision": format!("{:x}", Sha256::digest(ARTICLE))
            });
            let reply = match request["operation"].as_str() {
                Some("get") => {
                    assert_eq!(request["id"], "article");
                    let mut document = document;
                    document["content"] = json!(ARTICLE);
                    json!({"result":document})
                }
                Some("download")
                    if request["id"] == "article" || request["id"] == "large-article" =>
                {
                    assert!(request["required_file_tag"].is_null());
                    let mut document = document;
                    document["id"] = request["id"].clone();
                    document["content"] = if request["id"] == "large-article" {
                        let content = "x".repeat(LARGE_DOCUMENT_SIZE);
                        document["revision"] = json!(format!("{:x}", Sha256::digest(&content)));
                        json!(content)
                    } else {
                        json!(ARTICLE)
                    };
                    json!({"result":document})
                }
                Some("download") => {
                    let id = request["id"].as_str().unwrap();
                    assert_eq!(request["required_file_tag"], "阅读");
                    let mut document = document;
                    document["id"] = json!(id);
                    if id == "encrypted" {
                        document["tags"] = json!(["阅读"]);
                    }
                    let ciphertext = self.ciphertext.as_ref().unwrap();
                    document["revision"] = json!(format!(
                        "{:x}",
                        Sha256::digest(fs::read(ciphertext).unwrap())
                    ));
                    document["ciphertext_path"] = json!(ciphertext);
                    document["filename"] = json!(ciphertext.file_name().unwrap().to_str().unwrap());
                    json!({"result":document})
                }
                Some("list_by_file_tag") => {
                    assert_eq!(request["tag"], "阅读");
                    let mut book = document;
                    book["tags"] = json!(["阅读"]);
                    json!({"result": {"documents": [book]}})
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
            let result = if request["operation"] == "download"
                && matches!(request["id"].as_str(), Some("article" | "large-article"))
            {
                let reply_file = PathBuf::from(request["reply_file"].as_str().unwrap());
                assert!(reply_file.is_absolute());
                assert_eq!(
                    reply_file.metadata().unwrap().permissions().mode() & 0o777,
                    0o600
                );
                assert_eq!(
                    reply_file
                        .parent()
                        .unwrap()
                        .metadata()
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o700
                );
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
        .clone()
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
    doc_router_with_ciphertext(None)
}

fn doc_router_with_ciphertext(ciphertext: Option<PathBuf>) -> Router {
    let mut metadata = EmacsConfig::metadata();
    metadata.items[0].default = Some(json!("/fake/emacsclient"));
    let gateway = Arc::new(EmacsService::with_runner(
        EmacsConfig::new(Arc::new(ConfigService::new(metadata))),
        Arc::new(NotificationService::new()),
        Arc::new(StatusService::new()),
        Arc::new(Runner { ciphertext }),
        Duration::from_secs(2),
    ));
    let doc = DocService::new(gateway);
    doc.router().merge(crate::modules::reading::router(doc))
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
async fn discovery_exposes_only_doc_routes() {
    let app = crate::http::router(Arc::new(RuntimeState::default()));
    let (status, _, body) =
        request(app.clone(), "GET", "/discover/modules/doc", Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    let apis = body["apis"].as_array().unwrap();
    assert_eq!(apis.len(), 7);
    assert!(apis.iter().any(|api| {
        api["path"] == "/doc/{id}/download" && api["method"] == "GET" && api["access"] == "paired"
    }));
    let remote_apis: Vec<_> = apis.iter().filter(|api| api["access"] != "local").collect();
    assert_eq!(remote_apis.len(), 2);
    let api = remote_apis
        .iter()
        .find(|api| api["id"] != "download-document" && api["path"] != "/doc/{id}/download")
        .unwrap();
    assert_eq!(api["method"], "GET");
    assert_eq!(api["path"], "/doc/read-later/entries");
    assert_eq!(api["access"], "paired");
    assert_eq!(api["supports_sse"], false);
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
    for (method, path) in [
        ("GET", "/doc/daily/blocks"),
        ("PATCH", "/doc/daily/2026-11-24/blocks"),
        ("GET", "/daily/blocks"),
        ("PATCH", "/daily/2026-11-24/blocks"),
        ("GET", "/discover/modules/daily"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::ACCEPT, "text/event-stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
    }
}

#[tokio::test]
async fn reading_book_id_uses_the_shared_document_download() {
    let router = doc_router();
    let (status, headers, body) =
        request(router.clone(), "GET", "/reading/books", Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(body["api_version"], "1");
    assert_eq!(body["books"][0]["tags"], json!(["阅读"]));
    let revision = body["books"][0]["revision"].as_str().unwrap();
    assert!(body["books"][0].get("content").is_none());

    let id = body["books"][0]["id"].as_str().unwrap();
    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/doc/{id}/download"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    assert_eq!(parts.status, StatusCode::OK);
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        parts.headers[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        parts.headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"document.org\"; filename*=UTF-8''%E4%B8%AD%E6%96%87%E6%A0%87%E9%A2%98.org"
    );
    let bytes = to_bytes(body, 4096).await.unwrap();
    assert_eq!(bytes, ARTICLE.as_bytes());
    assert_eq!(revision, format!("{:x}", Sha256::digest(&bytes)));

    let response = router
        .oneshot(
            Request::get(format!("/doc/{id}/download"))
                .header(header::RANGE, "bytes=0-5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    assert_eq!(parts.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(parts.headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(parts.headers[header::CONTENT_RANGE], "bytes 0-5/24");
    assert_eq!(to_bytes(body, 4096).await.unwrap(), "中文".as_bytes());
}

#[tokio::test]
async fn encrypted_download_returns_original_filename_and_ciphertext_bytes() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("20240505211820-原始书名.org.gpg");
    let ciphertext = [0x85, 0x01, 0xf0, 0x00, 0xfe, 0x80];
    fs::write(&path, ciphertext).unwrap();
    let router = doc_router_with_ciphertext(Some(path));
    let request = || Request::get("/doc/encrypted/download").extension(crate::http::RemoteRequest);
    let response = router
        .clone()
        .oneshot(request().body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    assert_eq!(parts.status, StatusCode::OK);
    assert_eq!(
        parts.headers[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        parts.headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"document.org.gpg\"; filename*=UTF-8''20240505211820%2D%E5%8E%9F%E5%A7%8B%E4%B9%A6%E5%90%8D%2Eorg%2Egpg"
    );
    assert_eq!(to_bytes(body, 4096).await.unwrap().as_ref(), ciphertext);

    let response = router
        .clone()
        .oneshot(
            request()
                .header(header::RANGE, "bytes=2-4")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    assert_eq!(parts.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(parts.headers[header::CONTENT_RANGE], "bytes 2-4/6");
    assert_eq!(
        to_bytes(body, 4096).await.unwrap().as_ref(),
        &ciphertext[2..5]
    );

    let response = router
        .oneshot(
            Request::get("/doc/private/download")
                .extension(crate::http::RemoteRequest)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn large_download_uses_the_gateway_reply_file() {
    let response = doc_router()
        .oneshot(
            Request::get("/doc/large-article/download")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    assert_eq!(parts.status, StatusCode::OK);
    assert_eq!(
        parts.headers[header::CONTENT_LENGTH],
        LARGE_DOCUMENT_SIZE.to_string()
    );
    let body = to_bytes(body, LARGE_DOCUMENT_SIZE).await.unwrap();
    assert_eq!(body.len(), LARGE_DOCUMENT_SIZE);
    assert!(body.iter().all(|byte| *byte == b'x'));
}
