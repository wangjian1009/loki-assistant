use std::{fs, io::Cursor, os::unix::fs::symlink};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode},
};
use image::{DynamicImage, ImageFormat};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use crate::modules::network::remote::{
    DispatchRequest, HttpDispatcher, QueryParameter, RequestContext, RequestDispatcher,
};

use super::Module;

async fn request(
    router: &Router,
    method: Method,
    uri: &str,
    bytes: impl Into<Body>,
) -> (StatusCode, HeaderMap, Bytes) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(bytes.into())
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, usize::MAX).await.unwrap(),
    )
}

fn json_body(body: &Bytes) -> Value {
    serde_json::from_slice(body).unwrap()
}

#[tokio::test]
async fn rest_upload_is_restart_safe_and_publishes_only_complete_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let base = "/archive/items/20261213-143025_%E5%A4%87%E5%BF%98%20%23.txt";
    let sha256 = hex::encode(Sha256::digest(b"abcdefghij"));
    let put = |offset| format!("{base}/chunks/{offset}?size=10&sha256={sha256}");
    let router = Module::new(Some(archive.clone())).router();
    for (offset, bytes, received) in [(0, "abc", 3), (3, "def", 6)] {
        let (status, _, body) = request(&router, Method::PUT, &put(offset), bytes).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(
            json_body(&body),
            json!({"api_version":"1","received":received,"complete":false})
        );
    }
    let (status, _, body) = request(&router, Method::GET, "/archive/items", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["items"], json!([]));
    assert_eq!(
        request(&router, Method::GET, base, "").await.0,
        StatusCode::NOT_FOUND
    );
    drop(router);

    let router = Module::new(Some(archive.clone())).router();
    for (offset, bytes, received, complete) in [
        (0, "abc", 6, false),
        (4, "efgh", 8, false),
        (8, "ij", 10, true),
        (0, "abc", 10, true),
    ] {
        let (status, _, body) = request(&router, Method::PUT, &put(offset), bytes).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(
            json_body(&body),
            json!({"api_version":"1","received":received,"complete":complete})
        );
    }
    for invalid in [
        "missing-prefix.txt",
        "20260229-143025_invalid_date.txt",
        "20261213-243025_invalid_hour.txt",
        "20261213-143060_invalid_second.txt",
        "20261213-143025_..%2Fescape.txt",
        "20261213-143025_",
    ] {
        let uri = format!("/archive/items/{invalid}/chunks/0?size=10&sha256={sha256}");
        assert_eq!(
            request(&router, Method::PUT, &uri, "abcdefghij").await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let (status, _, body) = request(&router, Method::PUT, &put(0), "abd").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(json_body(&body)["error"]["code"], "archive-upload-conflict");

    let (status, headers, body) = request(&router, Method::GET, base, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(headers["content-length"], "10");
    assert_eq!(body, "abcdefghij");
    let (status, headers, body) =
        request(&router, Method::GET, &format!("{base}/preview"), "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(body, "abcdefghij");
    assert_eq!(
        fs::read(archive.join("20261213-143025_备忘 #.txt")).unwrap(),
        b"abcdefghij"
    );
    assert_eq!(fs::read_dir(&archive).unwrap().count(), 2);
    let other_sha256 = hex::encode(Sha256::digest(b"1234567890"));
    let (_, _, body) = request(
        &router,
        Method::PUT,
        &format!("{base}/chunks/0?size=10&sha256={other_sha256}"),
        "1234567890",
    )
    .await;
    assert_eq!(json_body(&body)["error"]["code"], "archive-name-conflict");
    let (status, _, body) = request(
        &router,
        Method::PUT,
        &format!("/archive/items/20261213-143025_digest.txt/chunks/0?size=10&sha256={sha256}"),
        "1234567890",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json_body(&body)["error"]["code"], "archive-digest-mismatch");
    assert!(!archive.join("20261213-143025_digest.txt").exists());
    assert_eq!(fs::read_dir(archive.join(".incoming")).unwrap().count(), 0);
    let (_, _, body) = request(&router, Method::GET, "/archive/items?kind=text", "").await;
    let list = json_body(&body);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let item = &list["items"][0];
    assert_eq!(item["name"], "20261213-143025_备忘 #.txt");
    assert_eq!(item["kind"], "text");
    assert_eq!(item["size"], 10);
    assert_eq!(item["preview"], "text");
    assert!(item["modified_at"].as_u64().unwrap() > 0);
    assert!(!item["revision"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn list_cursor_preview_and_symlink_boundaries_follow_archive_layout() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    fs::create_dir_all(&archive).unwrap();
    let text = "a".repeat(16 * 1024 - 1) + "中文";
    fs::write(archive.join("20261213-143025_a.txt"), text).unwrap();
    let mut png = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(800, 400)
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    fs::write(archive.join("20261213-143024_b.png"), png.into_inner()).unwrap();
    fs::write(archive.join("20261212-000000_c.pdf"), b"pdf").unwrap();
    fs::write(temp.path().join("outside.txt"), b"private").unwrap();
    symlink(
        temp.path().join("outside.txt"),
        archive.join("20261213-143025_z.txt"),
    )
    .unwrap();
    fs::create_dir(archive.join("20261213-143025_ignored")).unwrap();
    let router = Module::new(Some(archive)).router();

    let (_, _, first) = request(&router, Method::GET, "/archive/items?limit=1", "").await;
    let first = json_body(&first);
    assert_eq!(first["items"][0]["name"], "20261213-143025_a.txt");
    assert_eq!(first["has_more"], true);
    let (_, _, second) = request(
        &router,
        Method::GET,
        "/archive/items?before=20261213-143025_a.txt",
        "",
    )
    .await;
    let second = json_body(&second);
    assert_eq!(second["items"].as_array().unwrap().len(), 2);
    assert_eq!(second["items"][0]["kind"], "image");
    assert_eq!(second["items"][1]["kind"], "document");
    assert_eq!(second["has_more"], false);

    let base = "/archive/items";
    let (status, _, body) = request(
        &router,
        Method::GET,
        &format!("{base}/20261213-143025_a.txt/preview"),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.len(), 16 * 1024 - 1);
    let (status, headers, body) = request(
        &router,
        Method::GET,
        &format!("{base}/20261213-143024_b.png/preview"),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(headers["content-length"], body.len().to_string());
    let thumbnail = image::load_from_memory(&body).unwrap();
    assert_eq!((thumbnail.width(), thumbnail.height()), (640, 320));
    assert_eq!(
        request(
            &router,
            Method::GET,
            &format!("{base}/20261213-143025_z.txt"),
            ""
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &router,
            Method::GET,
            "/archive/items/20261213-143025_ignored",
            ""
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &router,
            Method::GET,
            &format!("{base}/..%2F20261213-143025_z.txt"),
            ""
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &router,
            Method::GET,
            "/archive/items/20261212-000000_c.pdf/preview",
            ""
        )
        .await
        .0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
}

#[tokio::test]
async fn conflicting_names_are_refused_without_replacing_the_original() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    let router = Module::new(Some(archive.clone())).router();
    let first = hex::encode(Sha256::digest(b"old"));
    let second = hex::encode(Sha256::digest(b"new"));
    let upload = |name, digest| format!("/archive/items/{name}/chunks/0?size=3&sha256={digest}");
    assert_eq!(
        request(
            &router,
            Method::PUT,
            &upload("20261213-143025_Note.txt", &first),
            "old"
        )
        .await
        .0,
        StatusCode::OK
    );
    let name = if archive.join("20261213-143025_note.txt").exists() {
        "20261213-143025_note.txt"
    } else {
        "20261213-143025_Note.txt"
    };
    let (status, _, body) = request(&router, Method::PUT, &upload(name, &second), "new").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(json_body(&body)["error"]["code"], "archive-name-conflict");
    assert_eq!(
        request(&router, Method::PUT, &upload(name, &first), "old")
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        fs::read(archive.join("20261213-143025_Note.txt")).unwrap(),
        b"old"
    );
    assert_eq!(fs::read_dir(&archive).unwrap().count(), 2);
}

#[tokio::test]
async fn paired_dispatch_accepts_upload_list_preview_and_delete() {
    let temp = tempfile::tempdir().unwrap();
    let router = Module::new(Some(temp.path().join("archive"))).router();
    let dispatcher = HttpDispatcher::new(move || Some(router.clone()));
    let peer_id = iroh::SecretKey::generate().public();
    let item = "/archive/items/20261213-143025_note.txt";
    let content = "归档文字".as_bytes();
    let dispatch = async |method, path: &str, query, body| {
        dispatcher
            .dispatch(
                RequestContext {
                    request_id: uuid::Uuid::new_v4(),
                    peer_id,
                },
                DispatchRequest {
                    method,
                    path: path.into(),
                    query,
                    headers: HeaderMap::new(),
                    body,
                },
            )
            .await
    };
    let upload = dispatch(
        Method::PUT,
        &format!("{item}/chunks/0"),
        vec![
            QueryParameter {
                name: "size".into(),
                value: content.len().to_string(),
            },
            QueryParameter {
                name: "sha256".into(),
                value: hex::encode(Sha256::digest(content)),
            },
        ],
        content.to_vec(),
    )
    .await;
    assert_eq!(upload.status(), StatusCode::OK);

    let list = dispatch(Method::GET, "/archive/items", vec![], vec![]).await;
    assert_eq!(list.status(), StatusCode::OK);
    let body = to_bytes(list.into_body(), 4 * 1024 * 1024).await.unwrap();
    assert_eq!(
        json_body(&body)["items"][0]["name"],
        "20261213-143025_note.txt"
    );

    let preview = dispatch(Method::GET, &format!("{item}/preview"), vec![], vec![]).await;
    assert_eq!(preview.status(), StatusCode::OK);
    assert_eq!(
        preview.headers()["content-type"],
        "text/plain; charset=utf-8"
    );
    let body = to_bytes(preview.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(body, content);

    let original = dispatch(Method::GET, item, vec![], vec![]).await;
    assert_eq!(original.status(), StatusCode::FORBIDDEN);

    for _ in 0..2 {
        let deleted = dispatch(Method::DELETE, item, vec![], vec![]).await;
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        assert!(to_bytes(deleted.into_body(), 1).await.unwrap().is_empty());
    }
    let preview = dispatch(Method::GET, &format!("{item}/preview"), vec![], vec![]).await;
    assert_eq!(preview.status(), StatusCode::NOT_FOUND);
    let list = dispatch(Method::GET, "/archive/items", vec![], vec![]).await;
    let body = to_bytes(list.into_body(), 4 * 1024 * 1024).await.unwrap();
    assert_eq!(json_body(&body)["items"], json!([]));
}
