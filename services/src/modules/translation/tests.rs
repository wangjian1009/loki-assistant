use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, Uri, header},
    response::Response,
    routing::post,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};
use tower::ServiceExt;

use super::{ServiceExtension, TranslationModule, TranslationService, routes::Request as Article};
use crate::{http::sse::test_util::parse_sse_frames, runtime::RuntimeState};

const URL: &str = "/translation/translations";

fn article() -> Value {
    json!({"source_language":"auto","target_language":"zh-CN",
           "segments":[{"id":"0","kind":"title","text":"Hello"}]})
}

async fn call(app: &Router, method: &str, path: &str, value: Value) -> Response {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::ACCEPT, "text/event-stream")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(value.to_string()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap()
}

async fn events(app: &Router, article: Value) -> Vec<Value> {
    let response = call(app, "POST", URL, article).await;
    let status = response.status();
    let body = tokio::time::timeout(
        Duration::from_secs(8),
        to_bytes(response.into_body(), 1024 * 1024),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    parse_sse_frames(&body)
        .into_iter()
        .map(|(event, data)| {
            assert_eq!(event, "translation");
            data
        })
        .collect()
}

async fn listen(app: Router) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, handle)
}

fn model_stream(endpoint: &str, text: &str) -> String {
    let frames = match endpoint {
        "/v1/responses" => vec![
            json!({"type":"response.created","response":{"id":"resp_1"}}),
            json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":text}),
            json!({"type":"response.completed","response":{"status":"completed","output":[],"usage":{"input_tokens":11,"output_tokens":7}}}),
        ],
        "/v1/chat/completions" => vec![
            json!({"id":"chat_1","choices":[{"index":0,"delta":{"role":"assistant","content":text}}]}),
            json!({"id":"chat_1","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        ],
        "/v1/messages" => vec![
            json!({"type":"message_start","message":{"id":"msg_1","role":"assistant","usage":{"input_tokens":11,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}),
            json!({"type":"message_stop"}),
        ],
        _ => panic!("错误的模型路径"),
    };
    let mut out = String::new();
    for frame in frames {
        if let Some(name) = frame["type"].as_str() {
            out.push_str(&format!("event: {name}\n"));
        }
        out.push_str(&format!("data: {frame}\n\n"));
    }
    if endpoint == "/v1/chat/completions" {
        out.push_str("data: [DONE]\n\n");
    }
    out
}

#[tokio::test]
async fn actual_proxy_stream_is_validated_deduplicated_and_cached() {
    let (tx, mut calls) = mpsc::unbounded_channel();
    let upstream = Router::new().route(
        "/v1/{*protocol}",
        post(
            move |uri: Uri, headers: HeaderMap, Json(req): Json<Value>| {
                let tx = tx.clone();
                async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    assert!(!headers.contains_key("x-api-key"));
                    assert_eq!(req["stream"], true);
                    assert_eq!(req["model"], "test-model");
                    assert!(req.to_string().contains("Hello"));
                    tx.send(uri.path().to_string()).unwrap();
                    let text = json!({"segments":[{"id":"0","text":"你好"}]}).to_string();
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        model_stream(uri.path(), &text),
                    )
                }
            },
        ),
    );
    let (address, upstream_task) = listen(upstream).await;
    let runtime = Arc::new(RuntimeState::default());
    let config = runtime.services().config.service();
    let app = crate::http::router(runtime);
    assert_eq!(
        call(
            &app,
            "PUT",
            "/editing/llm/providers/test",
            json!({"codex_uri":format!("http://{address}/v1"),"claude_uri":format!("http://{address}/v1")})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/llm/clients",
            json!({"name":"translation","upstream":"test"})
        )
        .await
        .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            "/editing/translation/model",
            json!("test-model")
        )
        .await
        .status(),
        StatusCode::OK
    );
    let (proxy, proxy_task) = listen(app.clone()).await;
    let directory = tempfile::tempdir().unwrap();
    let translation = || {
        let service = Arc::new(TranslationService::new(
            config.clone(),
            Some(directory.path().to_owned()),
        ));
        service.address.set(proxy).unwrap();
        TranslationModule(service).router()
    };
    let router = translation();
    let (one, two) = tokio::join!(events(&router, article()), events(&router, article()));
    assert_eq!(
        one,
        vec![
            json!({"kind":"started","total":1}),
            json!({"kind":"segment","id":"0","text":"你好"}),
            json!({"kind":"completed"})
        ]
    );
    assert_eq!(one, two);
    calls.try_recv().unwrap();
    assert!(calls.try_recv().is_err());
    drop(router);
    assert_eq!(events(&translation(), article()).await, one);
    assert!(calls.try_recv().is_err());

    let mut different = article();
    different["segments"][0]["id"] = json!("1");
    let failed = events(&translation(), different).await;
    assert_eq!(failed.len(), 2);
    assert_eq!(failed[1]["kind"], "failed");
    calls.try_recv().unwrap();
    for (protocol, endpoint) in [
        ("chat-completions", "/v1/chat/completions"),
        ("anthropic", "/v1/messages"),
    ] {
        assert_eq!(
            call(
                &app,
                "PUT",
                "/editing/translation/protocol",
                json!(protocol)
            )
            .await
            .status(),
            StatusCode::OK
        );
        assert_eq!(events(&translation(), article()).await, one, "{protocol}");
        assert_eq!(calls.try_recv().unwrap(), endpoint);
    }
    proxy_task.abort();
    upstream_task.abort();
}

#[tokio::test]
async fn invalid_input_and_missing_configuration_fail_before_opening_stream() {
    let app = crate::http::router(Arc::new(RuntimeState::default()));
    let mut invalid = article();
    invalid["segments"][0]["text"] = json!(" ");
    assert_eq!(
        call(&app, "POST", URL, invalid).await.status(),
        StatusCode::BAD_REQUEST
    );
    let mut duplicate = article();
    let same = duplicate["segments"][0].clone();
    duplicate["segments"].as_array_mut().unwrap().push(same);
    assert_eq!(
        call(&app, "POST", URL, duplicate).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&app, "POST", URL, article()).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            "/editing/translation/protocol",
            json!("invalid")
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            "/editing/translation/model",
            json!("test-model")
        )
        .await
        .status(),
        StatusCode::OK
    );
    let missing_client = call(&app, "POST", URL, article()).await;
    assert_eq!(missing_client.status(), StatusCode::SERVICE_UNAVAILABLE);
    let bytes = to_bytes(missing_client.into_body(), 2048).await.unwrap();
    let error: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error["error"]["code"], "translation-not-configured");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("translation")
    );
}

#[test]
fn article_preserves_order_and_reuses_title_context() {
    let mut data = article();
    for i in 1..=28 {
        data["segments"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"paragraph","id":i.to_string(),"text":"example"}));
    }
    let article: Article = serde_json::from_value(data).unwrap();
    let batches = article.batches();
    assert_eq!(
        batches.iter().map(|b| b.segments.len()).collect::<Vec<_>>(),
        [3, 24, 2]
    );
    assert!(batches.iter().all(|b| b.title == "Hello"));
    assert_eq!(batches[2].segments[0].id, "27");
}
