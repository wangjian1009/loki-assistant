use std::{future::pending, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    sync::oneshot,
    time::{advance, timeout},
};
use tower::ServiceExt;

use super::*;

fn source(key: &str) -> DownloadSource {
    DownloadSource {
        key: key.to_owned(),
        filename: "视频.mp4".to_owned(),
        content_type: "video/mp4".to_owned(),
    }
}

async fn block_count(service: &DownloadService, id: Uuid) -> usize {
    service
        .registry
        .call(move |registry| registry.active(id).unwrap().blocks.len())
        .await
}

async fn wait_for_blocks(service: &DownloadService, id: Uuid, count: usize) {
    timeout(Duration::from_secs(5), async {
        while block_count(service, id).await != count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn confirms_only_sent_blocks_and_releases_them_while_next_block_is_pending() {
    let service = DownloadService::new();
    let (release_next, wait_next) = oneshot::channel();
    let id = service
        .start(
            DownloadOwner::Local,
            source("dy:video"),
            |mut stream| async move {
                stream.write_all(&vec![b'a'; BLOCK_SIZE]).await?;
                wait_next.await.unwrap();
                stream.write_all("尾块".as_bytes()).await
            },
        )
        .await
        .unwrap();

    wait_for_blocks(&service, id, 1).await;
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 1, Some(0)).await,
        Err(DownloadError::BlockConflict)
    ));
    assert_eq!(block_count(&service, id).await, 1);

    let first = service
        .block(DownloadOwner::Local, id, 0, None)
        .await
        .unwrap();
    assert!(matches!(&first, Block::Data { bytes, .. } if bytes.len() == BLOCK_SIZE));
    let replay = service
        .block(DownloadOwner::Local, id, 0, None)
        .await
        .unwrap();
    assert!(
        matches!((&first, &replay), (Block::Data { bytes: a, .. }, Block::Data { bytes: b, .. }) if Arc::ptr_eq(a, b))
    );
    drop(first);
    drop(replay);

    for _ in 0..2 {
        assert!(matches!(
            service.block(DownloadOwner::Local, id, 1, Some(0)).await,
            Ok(Block::Pending {
                ack_through: Some(0)
            })
        ));
        assert_eq!(block_count(&service, id).await, 0);
    }
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 0, None).await,
        Err(DownloadError::BlockConflict)
    ));

    release_next.send(()).unwrap();
    wait_for_blocks(&service, id, 1).await;
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 1, Some(0)).await,
        Ok(Block::Data { bytes, .. }) if bytes.as_slice() == "尾块".as_bytes()
    ));
    let finished = timeout(Duration::from_secs(5), async {
        loop {
            match service
                .block(DownloadOwner::Local, id, 2, Some(1))
                .await
                .unwrap()
            {
                Block::Pending { .. } => tokio::task::yield_now().await,
                response => break response,
            }
        }
    })
    .await
    .unwrap();
    assert!(
        matches!(finished, Block::Completed { total_bytes, .. } if total_bytes == BLOCK_SIZE as u64 + "尾块".len() as u64)
    );
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 2, Some(1)).await,
        Ok(Block::Completed {
            ack_through: Some(1),
            ..
        })
    ));
}

#[tokio::test(start_paused = true)]
async fn pending_block_refreshes_idle_deadline_and_status_does_not() {
    let service = DownloadService::new();
    let id = service
        .start(DownloadOwner::Local, source("idle"), |_| pending())
        .await
        .unwrap();
    advance(Duration::from_secs(100)).await;
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 0, None).await,
        Ok(Block::Pending { .. })
    ));
    advance(Duration::from_secs(100)).await;
    assert_eq!(
        service
            .status(DownloadOwner::Local, id)
            .await
            .unwrap()
            .state,
        "transferring"
    );
    advance(Duration::from_secs(21)).await;
    timeout(Duration::from_secs(5), async {
        while service
            .registry
            .call(move |registry| registry.entries.contains_key(&id))
            .await
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        service.status(DownloadOwner::Local, id).await,
        Err(DownloadError::NotFound)
    ));
}

#[tokio::test]
async fn maintains_small_buffer_global_capacity_and_owner_boundaries() {
    let service = DownloadService::new();
    let peer = iroh::SecretKey::generate().public();
    let owner = DownloadOwner::Peer(peer);
    let id = service
        .start(owner, source("dy:video"), |mut stream| async move {
            stream.write_all(&vec![0; BLOCK_SIZE * 6]).await
        })
        .await
        .unwrap();
    assert_eq!(
        service
            .start(owner, source("dy:video"), |_| pending())
            .await,
        Ok(id)
    );
    wait_for_blocks(&service, id, BUFFER_BLOCKS).await;
    let other = service
        .start(DownloadOwner::Local, source("dy:video"), |_| pending())
        .await
        .unwrap();
    assert_ne!(id, other);
    assert_eq!(
        service
            .start(owner, source("dy:other"), |_| pending())
            .await,
        Err(DownloadError::ConcurrencyLimit)
    );
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 0, None).await,
        Err(DownloadError::NotFound)
    ));
    service.cancel_peer(peer).await;
    assert!(matches!(
        service.status(owner, id).await,
        Err(DownloadError::NotFound)
    ));
    assert!(
        service
            .start(owner, source("dy:other"), |_| pending())
            .await
            .is_ok()
    );
    service.stop().await;
    assert!(matches!(
        service.status(DownloadOwner::Local, other).await,
        Err(DownloadError::NotFound)
    ));
}

#[tokio::test]
async fn routes_return_base64_metadata_and_terminal_status() {
    let service = DownloadService::new();
    let id = service
        .start(
            DownloadOwner::Local,
            source("dy:short"),
            |mut stream| async move { stream.write_all(b"video").await },
        )
        .await
        .unwrap();
    wait_for_blocks(&service, id, 1).await;
    let router = service.router();
    let status_request = Request::builder()
        .uri(format!("/downloads/{id}"))
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(status_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(data["filename"], "视频.mp4");
    assert_eq!(data["content_type"], "video/mp4");
    assert_eq!(data["api_version"], "1");

    let block_request = |body: Value| {
        Request::builder()
            .method("POST")
            .uri(format!("/downloads/{id}/blocks"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let response = router
        .clone()
        .oneshot(block_request(json!({"block_index":0})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(data["byte_count"], 5);
    assert_eq!(
        STANDARD
            .decode(data["data_base64"].as_str().unwrap())
            .unwrap(),
        b"video"
    );

    let response = timeout(Duration::from_secs(5), async {
        loop {
            let response = router
                .clone()
                .oneshot(block_request(json!({"block_index":1,"ack_through":0})))
                .await
                .unwrap();
            if response.status() != StatusCode::ACCEPTED {
                break response;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(data["state"], "completed");
    assert_eq!(data["total_bytes"], 5);
}
