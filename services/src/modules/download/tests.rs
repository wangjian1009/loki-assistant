use std::{future::pending, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use serde_json::Value;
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
    // 尚未发出的块不能确认，跳过下一块的读取被拒绝。
    assert!(matches!(
        service.ack(DownloadOwner::Local, id, 0).await,
        Err(DownloadError::BlockConflict)
    ));
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 1).await,
        Err(DownloadError::BlockConflict)
    ));
    assert_eq!(block_count(&service, id).await, 1);

    let first = service.block(DownloadOwner::Local, id, 0).await.unwrap();
    assert!(matches!(&first, Block::Data { bytes } if bytes.len() == BLOCK_SIZE));
    // 未确认前重读同一块返回相同数据。
    let replay = service.block(DownloadOwner::Local, id, 0).await.unwrap();
    assert!(
        matches!((&first, &replay), (Block::Data { bytes: a }, Block::Data { bytes: b }) if a == b)
    );
    drop(first);
    drop(replay);

    // 确认释放缓存，重复确认幂等，已释放块再取返回冲突。
    service.ack(DownloadOwner::Local, id, 0).await.unwrap();
    assert_eq!(block_count(&service, id).await, 0);
    service.ack(DownloadOwner::Local, id, 0).await.unwrap();
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 0).await,
        Err(DownloadError::BlockConflict)
    ));

    for _ in 0..2 {
        assert!(matches!(
            service.block(DownloadOwner::Local, id, 1).await,
            Ok(Block::Pending)
        ));
        assert_eq!(block_count(&service, id).await, 0);
    }

    release_next.send(()).unwrap();
    wait_for_blocks(&service, id, 1).await;
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 1).await,
        Ok(Block::Data { bytes }) if bytes.as_ref() == "尾块".as_bytes()
    ));
    service.ack(DownloadOwner::Local, id, 1).await.unwrap();
    let finished = timeout(Duration::from_secs(5), async {
        loop {
            match service.block(DownloadOwner::Local, id, 2).await.unwrap() {
                Block::Pending => tokio::task::yield_now().await,
                response => break response,
            }
        }
    })
    .await
    .unwrap();
    assert!(
        matches!(finished, Block::Completed { total_bytes } if total_bytes == BLOCK_SIZE as u64 + "尾块".len() as u64)
    );
    // 完成终态：重放 next_index 仍返回 Completed；确认不回退、不能超过已记录位置。
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 2).await,
        Ok(Block::Completed { .. })
    ));
    service.ack(DownloadOwner::Local, id, 1).await.unwrap();
    assert!(matches!(
        service.ack(DownloadOwner::Local, id, 2).await,
        Err(DownloadError::BlockConflict)
    ));
    assert!(matches!(
        service.block(DownloadOwner::Local, id, 3).await,
        Err(DownloadError::BlockConflict)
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
        service.block(DownloadOwner::Local, id, 0).await,
        Ok(Block::Pending)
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
        service.block(DownloadOwner::Local, id, 0).await,
        Err(DownloadError::NotFound)
    ));
    assert!(matches!(
        service.ack(DownloadOwner::Local, id, 0).await,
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
async fn block_route_returns_202_while_producer_is_idle() {
    let service = DownloadService::new();
    let id = service
        .start(DownloadOwner::Local, source("dy:idle-http"), |_| pending())
        .await
        .unwrap();
    let router = service.router();
    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/downloads/{id}/blocks/0"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        to_bytes(response.into_body(), 16).await.unwrap().len(),
        0,
        "202 未就绪响应应为空 body"
    );

    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/downloads/{id}/blocks/abc"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = router
        .clone()
        .oneshot(
            Request::put(format!("/downloads/{}/ack-through/0", Uuid::new_v4()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // 旧的 POST 取块路由已删除。
    let response = router
        .oneshot(
            Request::post(format!("/downloads/{id}/blocks"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"block_index":0}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn routes_serve_raw_blocks_cumulative_acks_and_terminal_status() {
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

    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/downloads/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(data["filename"], "视频.mp4");
    assert_eq!(data["content_type"], "video/mp4");
    assert_eq!(data["block_size"], BLOCK_SIZE);
    assert!(data.get("api_version").is_none());

    // 跳过下一块的读取返回 409。
    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/downloads/{id}/blocks/1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);

    // 取块返回原始字节。
    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/downloads/{id}/blocks/0"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .as_ref(),
        b"video"
    );

    // 确认返回 204 空 body，重复确认幂等。
    for _ in 0..2 {
        let response = router
            .clone()
            .oneshot(
                Request::put(format!("/downloads/{id}/ack-through/0"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(to_bytes(response.into_body(), 16).await.unwrap().len(), 0);
    }

    // 超过已发送块号的确认返回 409，已释放块再取也返回 409。
    let response = router
        .clone()
        .oneshot(
            Request::put(format!("/downloads/{id}/ack-through/1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/downloads/{id}/blocks/0"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);

    // 越过文件末尾的索引返回 416 与 Content-Range 总字节数。
    let response = timeout(Duration::from_secs(5), async {
        loop {
            let response = router
                .clone()
                .oneshot(
                    Request::get(format!("/downloads/{id}/blocks/1"))
                        .body(Body::empty())
                        .unwrap(),
                )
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
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes */5");
    assert_eq!(to_bytes(response.into_body(), 16).await.unwrap().len(), 0);

    // 终态确认幂等，重放 next_index 仍返回 416。
    let response = router
        .clone()
        .oneshot(
            Request::put(format!("/downloads/{id}/ack-through/0"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/downloads/{id}/blocks/1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/downloads/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(data["state"], "completed");
    assert_eq!(data["total_bytes"], 5);
    assert_eq!(data["ack_through"], 0);
}
