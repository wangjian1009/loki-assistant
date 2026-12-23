use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use iroh::{EndpointAddr, SecretKey};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{
    pairing::PairingService,
    protocol::{BindRequest, PairingStatus},
    tests::Fixture,
};

fn request(id: &str, token: &str) -> BindRequest {
    BindRequest {
        pairing_id: id.to_owned(),
        pairing_token: token.to_owned(),
        device_name: "我的手机".to_owned(),
        device_type: super::protocol::DeviceType::Mobile,
    }
}

#[tokio::test]
async fn services_png_decodes_to_the_exact_invitation_and_keeps_a_quiet_zone() {
    let fixture = Fixture::new();
    let manager = PairingService::new(fixture.stored_config());
    let created = manager
        .create(
            SecretKey::generate().public().to_string(),
            "https://relay.example:8443/".into(),
            "中继令牌+/=\"\\".into(),
        )
        .await
        .unwrap();
    let png = STANDARD.decode(&created.qr_code_png_base64).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(info.color_type, png::ColorType::Grayscale);
    assert_eq!(info.width, info.height);
    let width = info.width as usize;
    assert!(pixels[..width * 24].iter().all(|pixel| *pixel == 255));
    let mut decoder = quircs::Quirc::default();
    let decoded = decoder
        .identify(width, width, &pixels[..info.buffer_size()])
        .next()
        .unwrap()
        .unwrap()
        .decode()
        .unwrap();
    let value: Value = serde_json::from_slice(&decoded.payload).unwrap();
    assert_eq!(value, serde_json::to_value(&created.qr_payload).unwrap());
    let failed = manager
        .create(
            SecretKey::generate().public().to_string(),
            "https://relay.example/".into(),
            "x".repeat(4000),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(failed.code(), "pairing-qr-code-error");
    assert_eq!(
        manager
            .query(&created.pairing_id, false)
            .await
            .unwrap()
            .status,
        PairingStatus::Pending
    );
}

#[tokio::test]
async fn invitations_expire_refresh_cancel_and_reject_wrong_tokens() {
    let fixture = Fixture::new();
    let manager = Arc::new(PairingService::new(fixture.stored_config()));
    let server = SecretKey::generate().public().to_string();
    let first = manager
        .create(
            server.clone(),
            "https://relay.example".into(),
            "relay-secret".into(),
        )
        .await
        .unwrap();
    assert_eq!(first.qr_payload.pairing_token.len(), 64);
    assert!((299..=300).contains(&(first.qr_payload.expires_at - super::pairing::now())));
    let phone = SecretKey::generate().public();
    assert_eq!(
        manager
            .bind(phone, request(&first.pairing_id, &"0".repeat(64)))
            .await
            .unwrap_err()
            .code(),
        "invalid-pairing-token"
    );
    let second = manager
        .create(
            server,
            "https://relay.example".into(),
            "relay-secret".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        manager
            .query(&first.pairing_id, false)
            .await
            .unwrap()
            .status,
        PairingStatus::Cancelled
    );
    assert_eq!(
        manager
            .bind(
                phone,
                request(&first.pairing_id, &first.qr_payload.pairing_token)
            )
            .await
            .unwrap_err()
            .code(),
        "pairing-expired"
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(300)).await;
    assert_eq!(
        manager
            .query(&second.pairing_id, false)
            .await
            .unwrap()
            .status,
        PairingStatus::Expired
    );
    assert_eq!(
        manager
            .bind(
                phone,
                request(&second.pairing_id, &second.qr_payload.pairing_token)
            )
            .await
            .unwrap_err()
            .code(),
        "pairing-expired"
    );
}

#[tokio::test]
async fn concurrent_binding_consumes_invitation_and_later_attempts_expire() {
    let fixture = Fixture::new();
    let path = fixture.root.join("config.yml");
    let manager = Arc::new(PairingService::new(fixture.stored_config()));
    let created = manager
        .create(
            SecretKey::generate().public().to_string(),
            "https://relay.example".into(),
            "relay-secret".into(),
        )
        .await
        .unwrap();
    let first = SecretKey::generate().public();
    let second = SecretKey::generate().public();
    let bind = || request(&created.pairing_id, &created.qr_payload.pairing_token);
    let (a, b) = tokio::join!(manager.bind(first, bind()), manager.bind(second, bind()));
    assert_ne!(a.is_ok(), b.is_ok());
    let winner = if a.is_ok() { first } else { second };
    let loser = if a.is_ok() {
        b.unwrap_err()
    } else {
        a.unwrap_err()
    };
    assert_eq!(loser.code(), "pairing-expired");
    let progress = manager.query(&created.pairing_id, false).await.unwrap();
    assert_eq!(progress.status, PairingStatus::Completed);
    assert_eq!(progress.peer.unwrap().endpoint_id, winner.to_string());
    assert_eq!(
        manager.bind(winner, bind()).await.unwrap_err().code(),
        "pairing-expired"
    );
    assert_eq!(
        manager
            .query(&created.pairing_id, true)
            .await
            .unwrap_err()
            .code(),
        "pairing-completed"
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let stored = fs::read_to_string(&path).unwrap();
    assert!(!stored.contains("relay-secret"));
    assert!(!stored.contains(&created.qr_payload.pairing_token));
    let restarted = PairingService::new(fixture.stored_config());
    assert_eq!(
        restarted.list().await.unwrap()[0].endpoint_id,
        winner.to_string()
    );
    assert!(restarted.query(&created.pairing_id, false).await.is_err());
    manager.remove(winner, None).await.unwrap();
    assert!(manager.list().await.unwrap().is_empty());
    assert_eq!(
        manager.bind(winner, bind()).await.unwrap_err().code(),
        "pairing-expired"
    );
    assert_eq!(
        manager.remove(winner, None).await.unwrap_err().code(),
        "peer-not-found"
    );
}

#[tokio::test]
async fn storage_failure_keeps_invitation_available_and_corrupt_records_are_preserved() {
    let fixture = Fixture::new();
    let path = fixture.root.join("config.yml");
    let manager = Arc::new(PairingService::new(fixture.stored_config()));
    let created = manager
        .create(
            SecretKey::generate().public().to_string(),
            "https://relay.example".into(),
            "relay-secret".into(),
        )
        .await
        .unwrap();
    let phone = SecretKey::generate().public();
    fs::create_dir(&path).unwrap();
    assert_eq!(
        manager
            .bind(
                phone,
                request(&created.pairing_id, &created.qr_payload.pairing_token)
            )
            .await
            .unwrap_err()
            .code(),
        "peer-storage-error"
    );
    assert_eq!(
        manager
            .query(&created.pairing_id, false)
            .await
            .unwrap()
            .status,
        PairingStatus::Pending
    );
    fs::remove_dir(&path).unwrap();
    manager
        .bind(
            phone,
            request(&created.pairing_id, &created.qr_payload.pairing_token),
        )
        .await
        .unwrap();
    let backup = fixture.root.join("peers.backup");
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(
        manager.remove(phone, None).await.unwrap_err().code(),
        "peer-storage-error"
    );
    assert_eq!(manager.list().await.unwrap().len(), 1);
    fs::remove_dir(&path).unwrap();
    fs::rename(backup, &path).unwrap();
    let corrupt = "_system:\n  network_peers: 损坏的记录\n";
    fs::write(&path, corrupt).unwrap();
    assert!(
        PairingService::new(fixture.stored_config())
            .list()
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), corrupt);
}

async fn http(app: axum::Router, method: &str, path: &str) -> (u16, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let status = response.status().as_u16();
    let value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    (status, value)
}

#[tokio::test]
async fn http_lifecycle_uses_committed_settings_and_never_returns_tokens_in_queries() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let config = fixture.config(service.clone());
    let app = service.router();
    let (status, error) = http(app.clone(), "POST", "/network/pairings").await;
    assert_eq!(status, 503);
    assert_eq!(error["error"]["code"], "network-not-ready");
    config
        .replace("network", "relay_url", json!("https://relay.example"))
        .await
        .unwrap();
    config
        .replace("network", "relay_token", json!("relay-secret"))
        .await
        .unwrap();
    service.start().await.unwrap();
    let (status, created) = http(app.clone(), "POST", "/network/pairings").await;
    assert_eq!(status, 201);
    assert_eq!(created["qr_payload"]["relay_token"], "relay-secret");
    let path = format!(
        "/network/pairings/{}",
        created["pairing_id"].as_str().unwrap()
    );
    let (status, progress) = http(app.clone(), "GET", &path).await;
    assert_eq!(status, 200);
    assert_eq!(progress["status"], "pending");
    assert!(!progress.to_string().contains("token"));
    fixture
        .registrar
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    config
        .replace("network", "relay_token", json!("rejected-token"))
        .await
        .unwrap();
    assert!(service.start().await.is_err());
    assert_eq!(http(app.clone(), "GET", &path).await.1["status"], "pending");
    fixture
        .registrar
        .fail
        .store(false, std::sync::atomic::Ordering::SeqCst);
    config
        .replace("network", "relay_token", json!("new-token"))
        .await
        .unwrap();
    service.start().await.unwrap();
    assert_eq!(
        http(app.clone(), "GET", &path).await.1["status"],
        "cancelled"
    );
    assert_eq!(http(app.clone(), "DELETE", &path).await.0, 200);
    assert_eq!(
        http(app.clone(), "GET", "/network/peers").await.1["peers"],
        json!([])
    );
    assert_eq!(http(app.clone(), "PUT", "/network/peers").await.0, 405);
    assert_eq!(
        http(app.clone(), "GET", "/network/pairings/invalid")
            .await
            .0,
        400
    );
    service.shutdown().await;
}

#[tokio::test]
async fn services_mounts_network_apis_and_access_without_exposing_credentials() {
    let services = Arc::new(crate::Services::build());
    let app = services.router(Arc::new(crate::runtime::RuntimeState::new(
        services.clone(),
    )));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/discover/modules/network")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let metadata: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(metadata["apis"].as_array().unwrap().len(), 7);
    for api in metadata["apis"].as_array().unwrap() {
        let expected = match api["id"].as_str().unwrap() {
            "session" => "paired",
            "bindings" => "pairing",
            _ => "local",
        };
        assert_eq!(api["access"], expected);
    }
    assert!(!metadata.to_string().contains("relay_token"));
    assert_eq!(http(app, "POST", "/network/pairings").await.0, 503);
}

#[tokio::test]
async fn real_relay_handshake_authenticates_phone_identity_and_persists_binding() {
    use std::{
        io::{Read, Write},
        os::fd::BorrowedFd,
    };

    use super::{IrohRelayRegistrar, NetworkService, RelayRegistrar};
    use iroh_relay::server::{
        Access, AccessControl, ClientRequest, RelayConfig, Server, ServerConfig,
    };
    use loki_mobile_network::doc::{DocumentFormat, GpgDecryptor};
    #[derive(Debug)]
    struct TokenAccess(String);
    impl AccessControl for TokenAccess {
        async fn on_connect(&self, request: &ClientRequest) -> Access {
            if request.auth_token().as_deref() == Some(self.0.as_str()) {
                Access::Allow
            } else {
                Access::Deny {
                    reason: Some("令牌不匹配".into()),
                }
            }
        }
    }
    let fixture = Fixture::new();
    let token = uuid::Uuid::new_v4().to_string();
    let mut relay_config = RelayConfig::new("127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap());
    relay_config.access = Arc::new(TokenAccess(token.clone()));
    let mut server_config = ServerConfig::default();
    server_config.relay = Some(relay_config);
    let relay = Server::spawn(server_config).await.unwrap();
    let address = format!("http://{}", relay.http_addr().unwrap());
    let notification = Arc::new(
        crate::modules::notification::NotificationService::with_launcher(
            fixture.launcher.clone(),
            Duration::from_secs(1),
        ),
    );
    let downloads = crate::modules::download::DownloadService::new();
    let archive_root = fixture.root.join("archive");
    let archive = crate::modules::archive::Module::new(Some(archive_root.clone()));
    let dy_root = tempfile::tempdir().unwrap();
    let (dy, dy_segment, dy_upstream) =
        crate::modules::dy::DyService::playback_fixture(dy_root.path()).await;
    let service = Arc::new(NetworkService::new(
        fixture.stored_config(),
        Arc::new(IrohRelayRegistrar::new()),
        notification.clone(),
        Arc::new(crate::modules::alert::AlertService::new(
            fixture.status.clone(),
            notification.clone(),
        )),
        fixture.status.clone(),
        Duration::from_secs(10),
    ));
    let relay_settings = fixture.config(service.clone());
    let remote_fixture = Fixture::new();
    let remote_network = remote_fixture.service();
    let remote_config = crate::modules::config::Module::from_service(
        remote_network
            .config()
            .with_change_handler("network", remote_network),
    );
    let remote_config_service = remote_config.service();
    let original_book_name = "20240505211820-加密原名.org.gpg";
    let original_book = fixture.root.join(original_book_name);
    let plain_book = fixture.root.join("同步测试书.org");
    let plain_text = "#+TITLE: 同步测试书\n#+AUTHOR: 测试作者\n\n* 第一章\n这是第一段正文。\n";
    fs::write(&plain_book, plain_text).unwrap();
    let mut ciphertext = [0x85, 0xf0, 0x00, 0xfe].repeat(768 * 1024);
    ciphertext.extend_from_slice(&[0x80, 0xff, 0x01]);
    let ciphertext = Arc::new(ciphertext);
    fs::write(&original_book, ciphertext.as_slice()).unwrap();
    let emacs = crate::modules::emacs::Module::with_service(Arc::new(
        crate::modules::emacs::service::EmacsService::with_runner(
            crate::modules::emacs::config::EmacsConfig::new(remote_config_service.clone()),
            notification.clone(),
            fixture.status.clone(),
            Arc::new(AttachmentRunner {
                plain_book: plain_book.clone(),
                encrypted_book: original_book.clone(),
            }),
            Duration::from_secs(30),
        ),
    ));
    let password_store = tempfile::tempdir().unwrap();
    fs::create_dir_all(password_store.path().join("example.com")).unwrap();
    fs::write(
        password_store.path().join("example.com/alice.gpg"),
        b"cipher-alice",
    )
    .unwrap();
    fs::write(
        password_store.path().join(".gpg-id"),
        "recipient@example.org\n",
    )
    .unwrap();
    fs::create_dir_all(password_store.path().join("loki-assistant/network")).unwrap();
    fs::write(
        password_store
            .path()
            .join("loki-assistant/network/identity.gpg"),
        b"internal-secret",
    )
    .unwrap();
    let password_service = Arc::new(
        crate::modules::password::service::PasswordService::with_runner(
            Some(crate::modules::password::service::PasswordEnvironment::new(
                "/bin/echo".into(),
                password_store.path().to_path_buf(),
            )),
            Arc::new(PasswordKeyRunner),
            Duration::from_secs(30),
            notification,
        ),
    );
    let doc = crate::modules::doc::DocService::new(emacs.service());
    let routes = remote_config
        .router()
        .merge(crate::modules::discover::Module::new().router())
        .merge(archive.router())
        .merge(downloads.router())
        .merge(dy.router(downloads.clone()))
        .merge(fixture.status.router())
        .merge(crate::modules::mail::relay_test_sync_router())
        .merge(crate::modules::password::Module::with_service(password_service).router())
        .merge(emacs.router())
        .merge(doc.router())
        .merge(crate::modules::reading::router(doc));
    let weak = Arc::downgrade(&service);
    service.set_remote_dispatcher(Arc::new(super::remote::HttpDispatcher::new(move || {
        weak.upgrade().map(|service| {
            service
                .router()
                .merge(routes.clone())
                .merge(crate::http::mount_routes(
                    axum::Router::new(),
                    "network-test",
                ))
        })
    })));
    relay_settings
        .replace("network", "relay_url", json!(address))
        .await
        .unwrap();
    relay_settings
        .replace("network", "relay_token", json!(token))
        .await
        .unwrap();
    service.start().await.unwrap();
    let created = service.create_pairing().await.unwrap();
    let phone_key = SecretKey::generate();
    let phone_id = phone_key.public();
    let phone = IrohRelayRegistrar::new()
        .register(phone_key, address.clone(), token)
        .await
        .unwrap();
    let endpoint = phone.endpoint().unwrap();
    let remote = EndpointAddr::new(created.qr_payload.endpoint_id.parse().unwrap())
        .with_relay_url(address.parse().unwrap());
    // 手机端每请求新开一条双向流，完成一次真实 HTTP/1.1 交换。
    let exchange = |method: &'static str,
                    path: &'static str,
                    headers: Vec<(&'static str, String)>,
                    body: Vec<u8>| {
        let endpoint = endpoint.clone();
        let remote = remote.clone();
        async move {
            let request = phone_request(method, path, headers, body);
            tokio::time::timeout(
                Duration::from_secs(15),
                phone_http(&endpoint, &remote, request),
            )
            .await
            .expect("手机 HTTP 交换超时")
        }
    };
    let bind_body = |request: &BindRequest| serde_json::to_vec(request).unwrap();
    let error_code =
        |body: &[u8]| serde_json::from_slice::<Value>(body).unwrap()["error"]["code"].clone();

    // 未绑定设备直接请求业务接口，按身份拒绝。
    let (status, _, body) = exchange("GET", "/network/session", vec![], Vec::new()).await;
    assert_eq!(status, 403);
    assert_eq!(error_code(&body), "peer-not-bound");

    // 错误的一次性令牌绑定被拒。
    let (status, _, body) = exchange(
        "POST",
        "/network/bindings",
        vec![],
        bind_body(&request(&created.pairing_id, &"0".repeat(64))),
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(error_code(&body), "invalid-pairing-token");

    // 请求体出现未知字段（伪造 endpoint_id）时被 deny_unknown_fields 拒绝。
    let mut spoofed: Value = serde_json::from_slice(&bind_body(&request(
        &created.pairing_id,
        &created.qr_payload.pairing_token,
    )))
    .unwrap();
    spoofed["endpoint_id"] = json!(SecretKey::generate().public().to_string());
    let (status, _, body) = exchange(
        "POST",
        "/network/bindings",
        vec![],
        serde_json::to_vec(&spoofed).unwrap(),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid-request");

    // 伪造 x-loki-device 头被剥离，绑定身份仍取自 iroh 已认证连接。
    let (status, headers, body) = exchange(
        "POST",
        "/network/bindings",
        vec![("x-loki-device", SecretKey::generate().public().to_string())],
        bind_body(&request(
            &created.pairing_id,
            &created.qr_payload.pairing_token,
        )),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(headers["cache-control"], "no-store");
    let bound: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(bound["endpoint_id"], created.qr_payload.endpoint_id);
    let binding_token = bound["binding_token"].as_str().unwrap().to_owned();
    assert_eq!(binding_token.len(), 64);
    assert!(bound["bound_at"].as_u64().unwrap() > 0);
    assert_eq!(
        service.peers().await.unwrap()[0].endpoint_id,
        phone_id.to_string()
    );

    // 重复绑定命中已消费邀请。
    let (status, _, body) = exchange(
        "POST",
        "/network/bindings",
        vec![],
        bind_body(&request(
            &created.pairing_id,
            &created.qr_payload.pairing_token,
        )),
    )
    .await;
    assert_eq!(status, 410);
    assert_eq!(error_code(&body), "pairing-expired");

    assert_eq!(
        service.peers().await.unwrap()[0].device_type,
        super::protocol::DeviceType::Mobile
    );
    assert!(
        !serde_json::to_string(&service.peers().await.unwrap())
            .unwrap()
            .contains(&binding_token)
    );

    // 业务鉴权：缺失或不匹配的 Bearer 令牌均拒绝，凭据不透传给业务。
    let (status, _, body) = exchange("GET", "/network/session", vec![], Vec::new()).await;
    assert_eq!(status, 403);
    assert_eq!(error_code(&body), "invalid-binding-token");
    let (status, _, body) = exchange(
        "GET",
        "/network/session",
        vec![("authorization", format!("Bearer {}", "0".repeat(64)))],
        Vec::new(),
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(error_code(&body), "invalid-binding-token");
    let auth = vec![("authorization", format!("Bearer {binding_token}"))];
    let (status, _, body) = exchange("GET", "/network/session", auth.clone(), Vec::new()).await;
    assert_eq!(status, 200);
    let session: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(session["device_type"], "computer");
    assert!(!session["name"].as_str().unwrap().is_empty());

    // 请求体超过 4 MiB 由通道层拒绝。
    let oversize = serde_json::to_vec(&json!({"value": "x".repeat(4 * 1024 * 1024)})).unwrap();
    let (status, _, body) = exchange("POST", "/network-test/echo/phone", auth, oversize).await;
    assert_eq!(status, 413);
    assert_eq!(error_code(&body), "request-too-large");

    assert_eq!(
        service
            .pairing(&created.pairing_id, false)
            .await
            .unwrap()
            .status,
        PairingStatus::Completed
    );
    // 业务保存 Network 返回的完整配置，重建 Workspace 后显式设置恢复。
    let mobile_path = fixture.root.join("mobile");
    fs::create_dir(&mobile_path).unwrap();
    let directory = mobile_path.clone();
    let workspace = Arc::new(
        tokio::task::spawn_blocking(move || {
            loki_mobile_network::Workspace::open(loki_mobile_network::WorkspaceOptions::new(
                directory,
            ))
            .unwrap()
        })
        .await
        .unwrap(),
    );
    let shared_name = "离线分享 #.txt";
    let shared_text = "x".repeat(4 * 1024 * 1024) + "续传";
    let shared_at = 1_797_151_525;
    workspace
        .archive()
        .enqueue_text(shared_name.into(), shared_text.clone(), shared_at)
        .unwrap();
    assert_eq!(workspace.archive().pending().unwrap(), 1);
    assert!(!archive_root.exists());
    let invitation = service.create_pairing().await.unwrap();
    use loki_mobile_network::network::{
        BindingState, HeaderField, NetworkReason, QueryParameter, ResponsError, ServiceRequest,
    };
    let config = json!({"endpoint_id":invitation.qr_payload.endpoint_id,"relay_url":invitation.qr_payload.relay_url,"relay_token":invitation.qr_payload.relay_token,"binding":{"status":"unbound"},"auto_binding":{"invitation":invitation.qr_payload,"device_name":"测试手机"}});
    let mut wrong = config.clone();
    wrong["auto_binding"]["invitation"]["pairing_token"] = json!("0".repeat(64));
    assert_eq!(
        mobile_execute(workspace.clone(), "set_service", wrong.to_string()).await["ok"],
        true
    );
    tokio::time::timeout(Duration::from_secs(10),async {
        loop {
            let info=workspace.network().service().unwrap();
            if let BindingState::Failed{error}=info.binding {
                assert!(matches!(error,ResponsError::Services(error) if error.code == "invalid-pairing-token"));
                assert!(info.auto_binding.is_none());
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert!(matches!(
        channel_request(workspace.network(), ServiceRequest::get("/network/session"))
            .await
            .unwrap_err(),
        ResponsError::NotBound(_)
    ));
    assert_eq!(
        mobile_execute(workspace.clone(), "set_service", config.to_string()).await["ok"],
        true
    );
    let info = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let info = serde_json::to_value(workspace.network().service().unwrap()).unwrap();
            if info["binding"]["status"] == "bound" {
                break info;
            }
            assert_ne!(info["binding"]["status"], "failed", "自动绑定失败");
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(info.get("auto_binding").is_none());
    let token = info["binding"]["credential"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        mobile_execute(workspace.clone(), "bind", String::new()).await["ok"],
        false
    );
    let config = json!({"endpoint_id":info["endpoint_id"],"relay_url":info["relay_url"],"relay_token":info["relay_token"],"binding":info["binding"]});
    assert_eq!(
        mobile_execute(
            workspace.clone(),
            "save_state",
            json!({"service":config}).to_string()
        )
        .await["ok"],
        true
    );
    let phone_peer = service
        .peers()
        .await
        .unwrap()
        .into_iter()
        .find(|peer| peer.name == "测试手机")
        .unwrap();
    assert_eq!(phone_peer.device_type, super::protocol::DeviceType::Mobile);
    let mobile_id = phone_peer.endpoint_id;
    mobile_execute(workspace.clone(), "stop", String::new()).await;
    drop(workspace);
    let directory = mobile_path.clone();
    let workspace = Arc::new(
        tokio::task::spawn_blocking(move || {
            loki_mobile_network::Workspace::open(loki_mobile_network::WorkspaceOptions::new(
                directory,
            ))
            .unwrap()
        })
        .await
        .unwrap(),
    );
    assert!(!workspace.network().has_service());
    let saved = mobile_execute(workspace.clone(), "load_state", String::new()).await;
    assert_eq!(
        mobile_execute(
            workspace.clone(),
            "set_service",
            saved["state"]["service"].to_string()
        )
        .await["ok"],
        true
    );
    let network = workspace.network();
    // 同一身份与绑定凭据重新连接，无需新邀请；完整配置由应用保存。
    let restored = channel_request(network.clone(), ServiceRequest::get("/network/session"))
        .await
        .unwrap();
    assert_eq!(restored.data["status"], "online");
    assert_eq!(restored.data["device_type"], "computer");
    assert!(!restored.data["name"].as_str().unwrap().is_empty());
    assert!(!restored.data.to_string().contains(&token));
    tokio::time::timeout(Duration::from_secs(30), async {
        while workspace.archive().pending().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("手机绑定后应自动上传离线归档");
    let prefix = chrono::DateTime::from_timestamp(shared_at, 0)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%Y%m%d-%H%M%S");
    let archived = fs::read(archive_root.join(format!("{prefix}_{shared_name}"))).unwrap();
    assert!(archived == shared_text.as_bytes(), "归档原件内容不同");
    let archived_items = channel_request(network.clone(), ServiceRequest::get("/archive/items"))
        .await
        .unwrap();
    assert_eq!(
        archived_items.data["items"][0]["name"],
        format!("{prefix}_{shared_name}")
    );

    workspace.set_local_network_available(false);
    assert!(matches!(
        network.sync().await,
        Err(ResponsError::Network(error)) if error.reason == NetworkReason::ConnectionLost
    ));
    let offline_name = "已绑定手机离线分享.txt";
    let offline_text = "恢复联网后自动上传";
    let offline_file = archive_root.join(format!("{prefix}_{offline_name}"));
    workspace
        .archive()
        .enqueue_text(offline_name.into(), offline_text.into(), shared_at)
        .unwrap();
    assert_eq!(workspace.archive().pending().unwrap(), 1);
    assert!(!offline_file.exists());

    workspace.set_local_network_available(true);
    tokio::time::timeout(Duration::from_secs(10), async {
        while workspace.archive().pending().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("已绑定手机恢复联网后应自动上传归档");
    assert_eq!(fs::read_to_string(&offline_file).unwrap(), offline_text);
    let archive_endpoint = invitation.qr_payload.endpoint_id.to_string();
    check_background_archive(
        &workspace,
        &mobile_path,
        &archive_endpoint,
        &offline_file,
        offline_text,
    )
    .await;
    assert!(!offline_file.exists());

    check_bound_download(
        &downloads,
        &workspace,
        mobile_id.parse().unwrap(),
        &mobile_path,
    )
    .await;
    check_bound_dy_playback(&workspace, &restored.data, &dy_segment).await;
    dy_upstream.abort();
    let reader = workspace.reader();
    assert!(reader.list(String::new()).await.unwrap().is_empty());
    assert_eq!(reader.sync().await.unwrap().updated, 2);
    let books = reader.list(String::new()).await.unwrap();
    assert_eq!(books.len(), 2);
    assert!(reader.cached_books().await.unwrap().is_empty());
    let plain_id = "reading-fixture";
    let encrypted_id = "encrypted-reading-fixture";
    let decryptor = GpgDecryptor::new({
        let expected = ciphertext.clone();
        move |cipher_fd, plain_fd| {
            let expected = expected.clone();
            async move {
                // 解密请求结束前描述符有效；替身复制描述符后再读写。
                let cipher = unsafe { BorrowedFd::borrow_raw(cipher_fd) }
                    .try_clone_to_owned()
                    .unwrap();
                let plain = unsafe { BorrowedFd::borrow_raw(plain_fd) }
                    .try_clone_to_owned()
                    .unwrap();
                let mut input = Vec::new();
                fs::File::from(cipher).read_to_end(&mut input).unwrap();
                assert!(input.as_slice() == expected.as_slice());
                fs::File::from(plain)
                    .write_all("* 私密章节\n私密正文只进入内存。\n".as_bytes())
                    .unwrap();
                Ok(())
            }
        }
    });
    let book = reader
        .open(plain_id.into(), &decryptor, |_| {})
        .await
        .unwrap();
    assert_eq!(book.chapters[0].title, "第一章");
    assert_eq!(book.chapters[0].text, "这是第一段正文。");
    reader.position(plain_id.into(), 0, 3);

    let caller_path = mobile_path.join("doc-test/caller-selected.gpg");
    let gpg_format = DocumentFormat::Gpg {
        filename: original_book_name.into(),
    };
    let total = ciphertext.len() as u64;
    let mut progress = Vec::new();
    let downloaded = workspace
        .doc()
        .download(
            &archive_endpoint,
            encrypted_id,
            |format| {
                assert_eq!(format, &gpg_format);
                caller_path.clone()
            },
            |update| progress.push((update.received_bytes, update.total_bytes)),
        )
        .await
        .unwrap();
    assert_eq!(downloaded.path, caller_path);
    assert_eq!(downloaded.format, gpg_format);
    assert!(fs::read(&caller_path).unwrap().as_slice() == ciphertext.as_slice());
    assert!(
        progress
            .iter()
            .any(|&(received, size)| received > 0 && received < total && size == Some(total))
    );
    assert_eq!(progress.last(), Some(&(total, Some(total))));
    fs::remove_file(caller_path).unwrap();

    let book = reader
        .open(encrypted_id.into(), &decryptor, |_| {})
        .await
        .unwrap();
    assert_eq!(book.chapters[0].title, "私密章节");
    assert_eq!(book.chapters[0].text, "私密正文只进入内存。");
    assert_eq!(reader.sync().await.unwrap().updated, 0);
    assert_eq!(
        reader
            .open(plain_id.into(), &decryptor, |_| unreachable!(
                "缓存书籍无须下载"
            ))
            .await
            .unwrap()
            .offset,
        3
    );
    let encrypted = reader.list("密文测试书".into()).await.unwrap();
    assert_eq!(encrypted.len(), 1);
    assert_eq!(encrypted[0].id, encrypted_id);
    assert!(
        reader
            .cached_books()
            .await
            .unwrap()
            .contains(&encrypted_id.to_owned())
    );
    let cache = mobile_path.join("reader/books");
    let saved_plain = cache.join(format!("{plain_id}.org"));
    // 文件名、书名和字节数均保持不变，校验仍应发现电脑上的修改。
    let revised = plain_text.replace("第一段", "第二段");
    fs::write(&plain_book, &revised).unwrap();
    assert_eq!(reader.sync().await.unwrap().updated, 1);
    assert!(
        !reader
            .cached_books()
            .await
            .unwrap()
            .contains(&plain_id.to_owned())
    );
    let book = reader
        .open(plain_id.into(), &decryptor, |_| {})
        .await
        .unwrap();
    assert_eq!(book.chapters[0].text, "这是第二段正文。");
    assert_eq!(book.offset, 3);
    assert_eq!(fs::read_to_string(&saved_plain).unwrap(), revised);

    // 手机缓存损坏时，即使书目版本未变也应重新下载。
    fs::write(&saved_plain, plain_text).unwrap();
    let book = reader
        .open(plain_id.into(), &decryptor, |_| {})
        .await
        .unwrap();
    assert_eq!(book.chapters[0].text, "这是第二段正文。");
    assert_eq!(fs::read_to_string(&saved_plain).unwrap(), revised);

    // 书目同步后电脑再次修改文件，打开时自动刷新书目并重试下载。
    let latest = plain_text.replace("第一段", "第三段");
    fs::write(&plain_book, &latest).unwrap();
    fs::write(&saved_plain, b"broken").unwrap();
    let book = reader
        .open(plain_id.into(), &decryptor, |_| {})
        .await
        .unwrap();
    assert_eq!(book.chapters[0].text, "这是第三段正文。");
    assert_eq!(book.offset, 3);
    assert_eq!(fs::read_to_string(&saved_plain).unwrap(), latest);
    assert_eq!(reader.sync().await.unwrap().updated, 0);

    let saved_book = cache.join(format!("{encrypted_id}.org.gpg"));
    assert!(fs::read(&saved_book).unwrap().as_slice() == ciphertext.as_slice());
    assert!(!cache.join(format!("{encrypted_id}.org")).exists());

    fs::remove_file(original_book).unwrap();
    assert_eq!(reader.sync().await.unwrap().removed, 1);
    assert!(reader.list("密文测试书".into()).await.unwrap().is_empty());
    assert!(!saved_book.exists());
    let error = channel_request(
        network.clone(),
        ServiceRequest::get("/doc/private-fixture/download"),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, ResponsError::Services(error) if error.code == "document-not-found"));

    let debug_address = workspace.start_http_server(0).unwrap();
    let (status, body) = mobile_http(debug_address, "/service/network/session").await;
    assert_eq!(status, 200);
    assert_eq!(body, restored.data);
    let (status, body) = mobile_http(
        debug_address,
        "/service/network-test/echo/phone%20test?text=%E4%B8%AD+%26+%2B&text=second",
    )
    .await;
    assert_eq!(status, 202);
    assert_eq!(body["id"], "phone test");
    let query = body["query"].as_str().unwrap();
    assert_eq!(
        url::form_urlencoded::parse(query.as_bytes()).collect::<Vec<_>>(),
        [
            ("text".into(), "中 & +".into()),
            ("text".into(), "second".into())
        ]
    );
    let (status, body) = mobile_http(debug_address, "/service/network/peers").await;
    assert_eq!(status, 403);
    assert_eq!(body["status"], 403);
    assert_eq!(body["error"]["code"], "remote-api-forbidden");
    let (status, body) = mobile_http(debug_address, "/service/missing").await;
    assert_eq!(status, 404);
    assert_eq!(body["status"], 404);
    assert_eq!(body["error"]["code"], "api-not-found");
    assert_eq!(
        mobile_execute(workspace.clone(), "stop_http", String::new()).await["ok"],
        true
    );
    assert!(tokio::net::TcpStream::connect(debug_address).await.is_err());
    let mut request = ServiceRequest::get("/network-test/echo/phone%20test");
    request.method = axum::http::Method::POST;
    request.query = vec![
        QueryParameter {
            name: "text".into(),
            value: "中文 & +".into(),
        },
        QueryParameter {
            name: "text".into(),
            value: "second".into(),
        },
    ];
    request.body = Some(json!({"value":"手机请求"}));
    let echoed = channel_request(network.clone(), request.clone())
        .await
        .unwrap();
    assert_eq!(echoed.status.as_u16(), 202);
    assert_eq!(echoed.data["id"], "phone test");
    assert_eq!(echoed.data["device"], mobile_id);
    assert_eq!(echoed.data["remote_device"], mobile_id);
    assert_eq!(echoed.data["response_body_limit"], 4 * 1024 * 1024);
    let query = echoed.data["query"].as_str().unwrap();
    assert_eq!(
        url::form_urlencoded::parse(query.as_bytes()).collect::<Vec<_>>()[0].1,
        "中文 & +"
    );
    assert_eq!(
        serde_json::from_str::<Value>(echoed.data["body"].as_str().unwrap()).unwrap(),
        json!({"value":"手机请求"})
    );
    let encoded_buffer = "%2A%E4%B8%AD%E6%96%87%20%E4%BC%9A%E8%AF%9D%2F%22quoted%22%2E%2E%2A";
    let echoed_buffer = channel_request(
        network.clone(),
        ServiceRequest::get(format!("/network-test/echo/{encoded_buffer}")),
    )
    .await
    .unwrap();
    assert_eq!(echoed_buffer.data["id"], "*中文 会话/\"quoted\"..*");
    let response = channel_request(
        network.clone(),
        ServiceRequest::get(format!("/agent-shell/sessions/{encoded_buffer}/events")),
    )
    .await
    .unwrap_err();
    assert!(matches!(response, ResponsError::Services(error)
            if error.status == 406 && error.code == "agent-shell-stream-required"));
    let contents = vec![0u8; 2 * 1024 * 1024];
    let sha256 = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(&contents))
    };
    let upload = ServiceRequest {
        method: axum::http::Method::POST,
        path: format!("/agent-shell/sessions/{encoded_buffer}/attachments"),
        query: vec![],
        headers: vec![
            HeaderField {
                name: "content-type".into(),
                value: "application/octet-stream".into(),
            },
            HeaderField {
                name: "x-loki-filename".into(),
                value: "data.bin".into(),
            },
            HeaderField {
                name: "x-loki-sha256".into(),
                value: sha256.clone(),
            },
        ],
        body: Some(contents),
    };
    // 2 MiB 原始字节请求体应整体通过 4 MiB 通道限额并入库成功。
    let uploaded = channel_request(network.clone(), upload).await.unwrap();
    assert_eq!(uploaded.status.as_u16(), 200);
    assert!(uploaded.data.get("api_version").is_none());
    let scope_hash = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(mobile_id.as_bytes()))
    };
    assert_eq!(
        uploaded.data["source"],
        format!("file:./.loki-attachments/{scope_hash}/{sha256}/data.bin")
    );
    let uploaded_source = uploaded.data["source"].as_str().unwrap().to_owned();
    request.body = None;
    assert_eq!(
        channel_request(network.clone(), request.clone())
            .await
            .unwrap()
            .data["body"],
        ""
    );
    request.body = Some(Value::Null);
    assert_eq!(
        channel_request(network.clone(), request)
            .await
            .unwrap()
            .data["body"],
        "null"
    );
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let network = network.clone();
        calls.spawn(async move {
            channel_request(network, ServiceRequest::get("/network/session"))
                .await
                .unwrap()
        });
    }
    let mut ids = std::collections::HashSet::new();
    while let Some(response) = calls.join_next().await {
        let response = response.unwrap();
        assert_eq!(response.data["status"], "online");
        assert!(ids.insert(response.request_id));
    }
    for (method, path) in [
        ("GET", "/password/entries"),
        ("GET", "/password/entries/test/item.gpg"),
        ("GET", "/network-test/echo/local"),
        ("POST", "/network/pairings"),
        ("DELETE", "/network/peers/test"),
        ("GET", "/emacs/buffers"),
        ("POST", "/emacs/eval"),
    ] {
        let mut request = ServiceRequest::get(path);
        request.method = method.parse().unwrap();
        let forbidden = channel_request(network.clone(), request).await.unwrap_err();
        assert!(
            matches!(forbidden, ResponsError::Services(error) if error.status == 403 && error.code == "remote-api-forbidden"),
            "{method} {path}"
        );
    }
    check_remote_metadata_and_permissions(network.clone(), &fixture, &remote_config_service).await;
    check_bound_password(&endpoint, &remote, &binding_token, password_store.path()).await;
    check_service_proxy(
        network.clone(),
        &fixture,
        &relay_settings,
        &address,
        uploaded_source,
    )
    .await;
    check_remote_sse(&network).await;
    let missing = channel_request(network.clone(), ServiceRequest::get("/missing"))
        .await
        .unwrap_err();
    assert!(matches!(missing,ResponsError::Services(error) if error.status == 404));
    let mut wrong_method = ServiceRequest::get("/network/session");
    wrong_method.method = axum::http::Method::POST;
    let error = channel_request(network.clone(), wrong_method)
        .await
        .unwrap_err();
    assert!(matches!(error,ResponsError::Services(error) if error.status == 405));
    // 非 JSON 响应体无法按 JSON 解码，归为手机端协议错误。
    let error = channel_request(network.clone(), ServiceRequest::get("/network-test/bad"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ResponsError::Network(error) if error.reason == NetworkReason::InvalidResponse)
    );
    // 响应超过手机端 4 MiB 读取限额。
    let error = channel_request(network.clone(), ServiceRequest::get("/network-test/large"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ResponsError::Network(error) if error.reason == NetworkReason::ResponseTooLarge)
    );
    assert_eq!(
        http(service.router(), "GET", "/network/session").await.0,
        401
    );
    // 绑定接口只在远程通道有意义：loopback 缺少认证扩展返回 401。
    let (status, error) = http(service.router(), "POST", "/network/bindings").await;
    assert_eq!(status, 401);
    assert_eq!(error["error"]["code"], "peer-authentication-required");
    // 在保持连接的情况下解绑，后续请求不得继续进入业务路由。
    service
        .remove_peer(mobile_id.parse().unwrap())
        .await
        .unwrap();
    let denied = channel_request(network.clone(), ServiceRequest::get("/network/session"))
        .await
        .unwrap_err();
    assert!(matches!(
        denied,
        ResponsError::NotBound(_) | ResponsError::Network(_)
    ));
    // 新连接仍携带旧凭据，电脑必须按身份拒绝；Network 清除无效绑定数据。
    let denied = channel_request(network.clone(), ServiceRequest::get("/network/session"))
        .await
        .unwrap_err();
    assert!(matches!(denied, ResponsError::NotBound(_)));
    assert!(matches!(
        network.service().unwrap().binding,
        BindingState::Failed { .. }
    ));
    workspace.close().await;
    service.shutdown().await;
    phone.close().await.unwrap();
    relay.shutdown().await.unwrap();
}

async fn check_bound_dy_playback(
    workspace: &loki_mobile_network::Workspace,
    session: &Value,
    expected: &[u8],
) {
    use loki_mobile_network::network::ServiceRequest;

    let network = workspace.network();
    let endpoint = session["endpoint_id"].as_str().unwrap();
    let denied = channel_request(network.clone(), ServiceRequest::get("/dy/media/123/watch")).await;
    assert!(denied.is_err());

    let mut request = ServiceRequest::get("/dy/search");
    request
        .query
        .push(loki_mobile_network::network::QueryParameter {
            name: "q".into(),
            value: "测试".into(),
        });
    let search = channel_request(network.clone(), request).await.unwrap();
    assert!(search.data.get("api_version").is_none());
    let item = &search.data["items"][0];
    assert_eq!(item["id"], "123");
    assert!(item.get("thumbnail_url").is_none());
    assert!(item.get("download_path").is_none());
    // 缩略图对已配对设备返回原始图片字节，经 library 客户端校验。
    let video_id = item["id"].as_str().unwrap();
    let cover = workspace.dy().thumbnail(endpoint, video_id).await.unwrap();
    assert_eq!(cover, b"GIF89a");

    let playback = workspace
        .dy()
        .open_playback(endpoint, video_id)
        .await
        .unwrap();
    let url = url::Url::parse(playback.url()).unwrap();
    let client = reqwest::Client::new();
    let playlist = client
        .get(url.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let segment_path = playlist.lines().find(|line| line.ends_with(".ts")).unwrap();
    let segment_url = url.join(segment_path).unwrap();
    let segment = client
        .get(segment_url.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(segment.as_ref(), expected);

    let start = 37;
    let end = start + 512 * 1024 + 13;
    let range = client
        .get(segment_url)
        .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
        .send()
        .await
        .unwrap();
    assert_eq!(range.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range.headers()[reqwest::header::CONTENT_RANGE],
        format!("bytes {start}-{end}/{}", expected.len())
    );
    assert_eq!(
        range.bytes().await.unwrap().as_ref(),
        &expected[start..=end]
    );
    playback.close();
}

async fn check_background_archive(
    workspace: &loki_mobile_network::Workspace,
    mobile_path: &std::path::Path,
    endpoint: &str,
    original: &std::path::Path,
    contents: &str,
) {
    let cache = mobile_path.join("archive-cache");
    let name = original.file_name().unwrap().to_str().unwrap();
    let wait_for_change = |kind, preview: Option<String>| {
        let cache = cache.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(25), async {
                loop {
                    if let Some(snapshot) = fs::read(cache.join("list.json"))
                        .ok()
                        .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
                    {
                        let change_present =
                            snapshot["changes"].as_array().unwrap().iter().any(|event| {
                                event["kind"] == kind
                                    && event["name"] == name
                                    && event["source"] == "archived"
                                    && event["timestamp_ms"].as_u64().is_some_and(|time| time > 0)
                            });
                        let preview_present = preview.as_ref().is_none_or(|preview| {
                            fs::read_dir(cache.join("previews")).is_ok_and(|entries| {
                                entries.flatten().any(|entry| {
                                    fs::read(entry.path())
                                        .is_ok_and(|data| data == preview.as_bytes())
                                })
                            })
                        });
                        if change_present && preview_present {
                            return snapshot;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("归档后台未记录事件或缓存预览：{kind}"))
        }
    };
    // 分享上传成功后，应在没有界面订阅时同步列表和预览。
    let first = wait_for_change("added", Some(contents.to_owned())).await;
    let revision = |snapshot: Value| {
        snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .map(|item| item["revision"].clone())
            .unwrap()
    };
    let updated = contents.chars().rev().collect::<String>();
    assert_eq!(updated.len(), contents.len());
    fs::write(original, &updated).unwrap();
    let archive = workspace.archive();
    workspace.set_local_network_available(false);
    workspace.set_local_network_available(true);
    workspace.network().sync().await.unwrap();
    archive.resume();
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            wait_for_change("updated", Some(updated.clone())),
        )
        .await
        .is_err(),
        "重连和恢复上传任务不应触发列表同步"
    );
    archive.refresh();
    let second = wait_for_change("updated", Some(updated.clone())).await;
    assert_ne!(revision(first), revision(second));

    workspace.set_local_network_available(false);
    let mut progress = None;
    let bytes = archive
        .preview(endpoint, name, |received, total| {
            progress = Some((received, total));
        })
        .await
        .unwrap();
    assert_eq!(bytes, updated.as_bytes());
    assert_eq!(
        progress,
        Some((updated.len() as u64, Some(updated.len() as u64)))
    );
    workspace.set_local_network_available(true);

    fs::remove_file(original).unwrap();
    archive.refresh();
    let deleted = wait_for_change("deleted", None).await;
    assert!(
        deleted["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["name"] != name)
    );
    assert!(
        !fs::read_dir(cache.join("previews"))
            .unwrap()
            .flatten()
            .any(|entry| { fs::read(entry.path()).is_ok_and(|data| data == updated.as_bytes()) })
    );
    // 读取与删除使用同一归档入口，已不存在的条目仍可重试删除。
    archive.delete(endpoint, name).await.unwrap();
}

async fn check_bound_download(
    downloads: &crate::modules::download::DownloadService,
    workspace: &loki_mobile_network::Workspace,
    phone_id: iroh::EndpointId,
    directory: &std::path::Path,
) {
    use crate::modules::download::{DownloadOwner, DownloadSource};
    use loki_mobile_network::network::ServiceRequest;
    use tokio::io::AsyncWriteExt;

    let expected = Vec::from_iter((0..(512 * 1024 + 7)).map(|index| (index % 251) as u8));
    let produced = expected.clone();
    let download_id = downloads
        .start(
            DownloadOwner::Peer(phone_id),
            DownloadSource {
                key: "test:paired-download".to_owned(),
                filename: "测试视频.mp4".to_owned(),
                content_type: "video/mp4".to_owned(),
            },
            |mut stream| async move { stream.write_all(&produced).await },
        )
        .await
        .unwrap();
    let path = format!("/downloads/{download_id}");
    assert_eq!(http(downloads.router(), "GET", &path).await.0, 404);

    let destination = directory.join("测试视频.mp4");
    let (success, result) = tokio::sync::oneshot::channel();
    let (failure, errors) = tokio::sync::oneshot::channel();
    let _handle = workspace.download().download_to_file(
        download_id.to_string(),
        destination.clone(),
        |_| {},
        move |file| assert!(success.send(file).is_ok()),
        move |error| assert!(failure.send(error).is_ok()),
    );
    let file = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::select! {
            Ok(file) = result => file,
            Ok(error) = errors => panic!("配对手机下载失败：{error:?}"),
            else => panic!("配对手机下载未返回结果"),
        }
    })
    .await
    .unwrap();
    assert_eq!(file.path, destination);
    assert_eq!(file.bytes_written, expected.len() as u64);
    assert_eq!(fs::read(destination).unwrap(), expected);
    let status = channel_request(workspace.network(), ServiceRequest::get(path))
        .await
        .unwrap();
    assert_eq!(status.data["state"], "completed");
    assert_eq!(status.data["ack_through"], 1);
}

async fn check_service_proxy(
    network: Arc<loki_mobile_network::network::Network>,
    fixture: &Fixture,
    relay_settings: &crate::modules::config::service::ConfigService,
    relay_url: &str,
    attachment_source: String,
) {
    use loki_mobile_network::{
        mail::{Mail, MailActivity, MailStatus, MailSyncPhase},
        service_proxy::{
            ConfigBasicType, ConfigDataType, ConfigSource, ServiceProxy, StatusSchema,
        },
        slack::SlackStatus,
    };

    let proxy = ServiceProxy::new(network, tokio::runtime::Handle::current());
    let generation = proxy.snapshot().generation;
    let (api, config, status) = tokio::try_join!(
        proxy.api_metadata(generation, "mail"),
        proxy.config_metadata(generation),
        proxy.status_metadata(generation),
    )
    .unwrap();
    assert_eq!(api.apis.len(), 3);
    let sync = api
        .apis
        .iter()
        .find(|api| api.id == "create-sync-run")
        .unwrap();
    assert_eq!(sync.method, "POST");
    assert_eq!(sync.path, "/mail/sync-runs");
    assert!(sync.supports_sse);
    assert_eq!(sync.sse_events[0].event, "sync");
    assert_eq!(sync.sse_events[0].data_schema["type"], "object");
    assert!(
        sync.sse_events[0].data_schema["properties"]
            .get("api_version")
            .is_none()
    );
    for (id, method, path) in [
        ("message-read", "GET", "/mail/messages/{*message_id}"),
        ("message-action", "PATCH", "/mail/messages/{*message_id}"),
    ] {
        let endpoint = api.apis.iter().find(|api| api.id == id).unwrap();
        assert_eq!(endpoint.method, method);
        assert_eq!(endpoint.path, path);
    }

    // 真实通道读取 agent-shell 附件：原始字节 + 两个响应头。
    let agent_shell = loki_mobile_network::agent_shell::AgentShell::new(proxy.clone());
    let attachment = agent_shell
        .read_attachment(generation, "*中文 会话/\"quoted\"..*", attachment_source)
        .await
        .unwrap();
    assert_eq!(attachment.name, "data.bin");
    assert_eq!(attachment.mime, "application/octet-stream");
    assert_eq!(attachment.data, b"pairing-attachment-bytes");

    let network_config = config
        .modules
        .iter()
        .find(|module| module.id == "network")
        .unwrap();
    assert_eq!(network_config.items.len(), 1);
    assert_eq!(network_config.items[0].key, "relay_url");
    assert!(matches!(
        network_config.items[0].data_type,
        ConfigDataType::Basic(ConfigBasicType::String)
    ));
    assert_eq!(network_config.items[0].attributes["remote_access"], "read");
    assert!(
        proxy
            .cached_config(generation, "network")
            .unwrap()
            .is_none()
    );
    let values = proxy.refresh_config(generation, "network").await.unwrap();
    assert_eq!(values.values["relay_url"].value, "");
    assert!(matches!(
        values.values["relay_url"].source,
        ConfigSource::Default
    ));
    let cached = proxy.cached_config(generation, "network").unwrap().unwrap();
    assert_eq!(
        cached.values["relay_url"].value,
        values.values["relay_url"].value
    );

    let emacs_status = status
        .modules
        .iter()
        .find(|module| module.id == "emacs")
        .unwrap();
    assert_eq!(emacs_status.items.len(), 1);
    assert_eq!(emacs_status.items[0].key, "agent_shell");
    assert!(emacs_status.items[0].remote_access);
    let mail_status = status
        .modules
        .iter()
        .find(|module| module.id == "mail")
        .unwrap();
    let runs = mail_status
        .items
        .iter()
        .find(|item| item.key == "sync_runs")
        .unwrap();
    assert!(runs.remote_access);
    assert!(matches!(runs.schema, StatusSchema::Array { .. }));

    let (updates, mut received) = tokio::sync::mpsc::unbounded_channel();
    let listener = proxy.listen(
        |snapshot| {
            (
                MailStatus::from_snapshot(snapshot).zip(SlackStatus::from_snapshot(snapshot)),
                MailActivity::from_snapshot(snapshot),
                snapshot.error.is_some(),
            )
        },
        move |status| updates.send(status).is_ok(),
    );
    let (mail, slack) = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let (Some(status), _, false) = received.recv().await.unwrap() {
                break status;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(mail.unread_count, Some(3));
    assert_eq!(mail.unread_subjects, ["测试邮件"]);
    assert_eq!(slack.unread_previews[0].preview, "新消息");

    fixture
        .status
        .publish("mail", "unread_count", json!(4))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !matches!(received.recv().await.unwrap(), (Some((mail, _)), _, false)
            if mail.unread_count == Some(4))
        {}
    })
    .await
    .unwrap();

    relay_settings
        .replace("network", "relay_url", json!(""))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !received.recv().await.unwrap().2 {}
    })
    .await
    .unwrap();
    fixture
        .status
        .publish("mail", "unread_count", json!(5))
        .await
        .unwrap();
    relay_settings
        .replace("network", "relay_url", json!(relay_url))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !matches!(received.recv().await.unwrap(), (Some((mail, _)), _, false)
            if mail.unread_count == Some(5))
        {}
    })
    .await
    .unwrap();

    let target = proxy.snapshot().endpoint_id.unwrap();
    Mail::new(proxy).start_sync(&target).unwrap();
    let sync = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (_, activity, _) = received.recv().await.unwrap();
            if let Some(sync) = activity.and_then(|activity| activity.sync)
                && sync.progress.phase == MailSyncPhase::Completed
            {
                break sync;
            }
        }
    })
    .await
    .unwrap();
    listener.abort();
    assert_eq!(sync.messages, ["同步测试邮件。"]);
}

/// emacsclient gateway 替身，提供书目和 Agent Shell 附件。
#[derive(Debug)]
struct AttachmentRunner {
    plain_book: PathBuf,
    encrypted_book: PathBuf,
}

impl crate::modules::emacs::service::CommandRunner for AttachmentRunner {
    fn run<'a>(
        &'a self,
        _program: &'a str,
        args: &'a [String],
    ) -> crate::modules::emacs::service::ServiceFuture<
        'a,
        crate::modules::emacs::service::CommandOutput,
    > {
        Box::pin(async move {
            let script = &args[3];
            let encode = |reply: Value| {
                let result = serde_json::to_string(&STANDARD.encode(reply.to_string())).unwrap();
                let envelope =
                    serde_json::to_string(&json!({ "result": result }).to_string()).unwrap();
                crate::modules::emacs::service::CommandOutput {
                    success: true,
                    status: Some(0),
                    stdout: envelope,
                    stderr: String::new(),
                }
            };
            if script.contains("loki-assistant-doc-request") {
                use sha2::{Digest, Sha256};
                let pattern =
                    regex::Regex::new(r"base64-decode-string[^A-Za-z0-9+/=]+([A-Za-z0-9+/=]+)")
                        .unwrap();
                let captures = pattern.captures(script).unwrap();
                let path = String::from_utf8(STANDARD.decode(&captures[1]).unwrap()).unwrap();
                let request: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                let content = fs::read_to_string(&self.plain_book).unwrap();
                let mut book = json!({
                    "id":"reading-fixture", "title":"同步测试书", "kind":"reading", "domain":"general",
                    "node_type":"file", "tags":["阅读"], "date":null,
                    "revision": format!("{:x}", Sha256::digest(&content)),
                });
                let encrypted_book = || {
                    json!({
                        "id":"encrypted-reading-fixture", "title":"密文测试书", "kind":"reading", "domain":"general",
                        "node_type":"file", "tags":["阅读"], "date":null,
                        "revision": format!("{:x}", Sha256::digest(fs::read(&self.encrypted_book).unwrap())),
                    })
                };
                let reply = match request["operation"].as_str() {
                    Some("list_by_file_tag") => {
                        assert_eq!(request["tag"], "阅读");
                        let mut documents = vec![book];
                        if self.encrypted_book.is_file() {
                            documents.push(encrypted_book());
                        }
                        json!({"result":{"documents":documents}})
                    }
                    Some("download") => {
                        assert_eq!(request["required_file_tag"], "阅读");
                        match request["id"].as_str() {
                            Some("reading-fixture") => {
                                book["content"] = json!(content);
                                json!({"result":book})
                            }
                            Some("encrypted-reading-fixture") if self.encrypted_book.is_file() => {
                                let mut encrypted_book = encrypted_book();
                                encrypted_book["ciphertext_path"] = json!(self.encrypted_book);
                                encrypted_book["filename"] = json!(
                                    self.encrypted_book.file_name().unwrap().to_str().unwrap()
                                );
                                json!({"result":encrypted_book})
                            }
                            _ => json!({"error":"document-not-found"}),
                        }
                    }
                    _ => panic!("未识别的阅读请求"),
                };
                return Ok(encode(reply));
            }
            if script.contains("loki-assistant-agent-shell-read-attachment") {
                // 已上传附件的读取替身：返回一个真实存在的文件引用。
                let file = std::env::temp_dir().join(format!(
                    "loki-pairing-attachment-{}.bin",
                    std::process::id()
                ));
                fs::write(&file, b"pairing-attachment-bytes").unwrap();
                return Ok(encode(json!({
                    "name": "data.bin",
                    "mime": "application/octet-stream",
                    "path": file
                })));
            }
            let argument = |name: &str| -> String {
                // args[3] 里脚本被 JSON 字符串化，引号已转义为 \"。
                let pattern = regex::Regex::new(&format!(
                    r#"\({name} \(decode-coding-string \(base64-decode-string \\"([A-Za-z0-9+/=]+)\\""#
                ))
                .unwrap();
                String::from_utf8(
                    STANDARD
                        .decode(
                            &pattern
                                .captures(script)
                                .expect("gateway 脚本应内嵌 Base64 参数")[1],
                        )
                        .unwrap(),
                )
                .unwrap()
            };
            let scope = argument("scope");
            let scope_hash = {
                use sha2::{Digest, Sha256};
                format!("{:x}", Sha256::digest(scope.as_bytes()))
            };
            let payload: Value =
                serde_json::from_slice(&fs::read(argument("path")).unwrap()).unwrap();
            let data = STANDARD.decode(payload["data"].as_str().unwrap()).unwrap();
            let name = payload["name"].as_str().unwrap();
            let sha256 = payload["sha256"].as_str().unwrap();
            let reply = json!({
                "kind": "found",
                "id": "upload-phone",
                "path": "/private/attachments/data.bin",
                "source": format!("file:./.loki-attachments/{scope_hash}/{sha256}/{name}"),
                "name": name,
                "mime": payload["mime"],
                "bytes": data.len(),
                "sha256": sha256
            });
            Ok(encode(reply))
        })
    }
}

/// gpg 进程替身：只应答私钥定位与导出，不接触真实密钥。
#[derive(Debug)]
struct PasswordKeyRunner;

impl crate::modules::password::service::CommandRunner for PasswordKeyRunner {
    fn run<'a>(
        &'a self,
        _program: &'a str,
        args: &'a [String],
        _input: Option<&'a [u8]>,
    ) -> crate::modules::password::service::CommandFuture<'a> {
        use crate::modules::password::service::CommandOutput;
        Box::pin(async move {
            if args.iter().any(|arg| arg == "--list-secret-keys") {
                return Ok(CommandOutput {
                    status: Some(0),
                    stdout: b"fpr:::::::::0123456789abcdef0123456789abcdef01234567:\n".to_vec(),
                });
            }
            Ok(CommandOutput {
                status: Some(0),
                stdout: b"-----BEGIN PGP PRIVATE KEY BLOCK-----\nfake-armor\n".to_vec(),
            })
        })
    }
}

/// 绑定设备的密码同步与密钥导出：全部走真实 HTTP/1.1 over QUIC 通道，
/// 验证原始字节下载、条件头上传、强 ETag 与 412/400/404 语义。
async fn check_bound_password(
    endpoint: &iroh::Endpoint,
    remote: &EndpointAddr,
    token: &str,
    store: &std::path::Path,
) {
    use sha2::{Digest, Sha256};

    let hex = |data: &[u8]| {
        Sha256::digest(data)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let auth = vec![("authorization", format!("Bearer {token}"))];
    let exchange =
        |method: &str, path: &str, mut headers: Vec<(&'static str, String)>, body: Vec<u8>| {
            let endpoint = endpoint.clone();
            let remote = remote.clone();
            let (method, path) = (method.to_owned(), path.to_owned());
            headers.extend(auth.iter().cloned());
            async move {
                let request = phone_request(&method, &path, headers, body);
                tokio::time::timeout(
                    Duration::from_secs(15),
                    phone_http(&endpoint, &remote, request),
                )
                .await
                .expect("手机 HTTP 交换超时")
            }
        };
    let error_code =
        |body: &[u8]| serde_json::from_slice::<Value>(body).unwrap()["error"]["code"].clone();

    // 集合：内部前缀不下发，.gpg-id 与生效收件人随集合交付，无 api_version。
    let (status, _, body) = exchange("GET", "/password/sync/files", vec![], Vec::new()).await;
    assert_eq!(status, 200);
    let collection: Value = serde_json::from_slice(&body).unwrap();
    assert!(collection.get("api_version").is_none());
    assert!(collection["generated_at"].as_u64().unwrap() > 0);
    assert_eq!(collection["recipients"], json!(["recipient@example.org"]));
    let files = collection["files"].as_array().unwrap();
    let paths: Vec<&str> = files
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, [".gpg-id", "example.com/alice.gpg"]);
    assert_eq!(files[1]["etag"], hex(b"cipher-alice"));
    assert_eq!(files[1]["size"], 12);

    // 下载：200 原始密文字节 + 带引号强 ETag + octet-stream + no-store。
    let alice_etag = format!("\"{}\"", hex(b"cipher-alice"));
    let (status, headers, body) = exchange(
        "GET",
        "/password/sync/files/example.com/alice.gpg",
        vec![],
        Vec::new(),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, b"cipher-alice");
    assert_eq!(headers["etag"], alice_etag);
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(headers["cache-control"], "no-store");

    // HEAD：相同响应头、空响应体。
    let (status, headers, body) = exchange(
        "HEAD",
        "/password/sync/files/example.com/alice.gpg",
        vec![],
        Vec::new(),
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.is_empty());
    assert_eq!(headers["etag"], alice_etag);
    assert_eq!(headers["content-type"], "application/octet-stream");

    let upload = |condition: Vec<(&'static str, String)>, data: Vec<u8>| {
        exchange(
            "PUT",
            "/password/sync/files/mobile/new.gpg",
            condition,
            data,
        )
    };

    // If-None-Match: * 新建成功：200 + 新 ETag 头，响应体为空。
    let created_etag = format!("\"{}\"", hex(b"cipher-new"));
    let (status, headers, body) =
        upload(vec![("if-none-match", "*".into())], b"cipher-new".to_vec()).await;
    assert_eq!(status, 200);
    assert!(body.is_empty());
    assert_eq!(headers["etag"], created_etag);
    assert_eq!(
        fs::read(store.join("mobile/new.gpg")).unwrap(),
        b"cipher-new"
    );

    // 重复新建与错误摘要：412 password-sync-conflict（RFC 9110 语义）。
    let (status, _, body) =
        upload(vec![("if-none-match", "*".into())], b"cipher-new".to_vec()).await;
    assert_eq!(status, 412);
    assert_eq!(error_code(&body), "password-sync-conflict");
    let (status, _, body) = upload(
        vec![("if-match", format!("\"{}\"", "0".repeat(64)))],
        b"cipher-v2".to_vec(),
    )
    .await;
    assert_eq!(status, 412);
    assert_eq!(error_code(&body), "password-sync-conflict");

    // 缺失条件头：400 invalid-request。
    let (status, _, body) = upload(vec![], b"x".to_vec()).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid-request");

    // If-Match 命中当前摘要：覆盖成功并返回新 ETag。
    let (status, headers, _) = upload(
        vec![("if-match", created_etag.clone())],
        b"cipher-v2".to_vec(),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(headers["etag"], format!("\"{}\"", hex(b"cipher-v2")));
    assert_eq!(
        fs::read(store.join("mobile/new.gpg")).unwrap(),
        b"cipher-v2"
    );

    // 内部前缀：写入 400，读取按不存在处理。
    let (status, _, body) = exchange(
        "PUT",
        "/password/sync/files/loki-assistant/network/evil.gpg",
        vec![("if-none-match", "*".into())],
        b"x".to_vec(),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid-password-path");
    let (status, _, body) = exchange(
        "GET",
        "/password/sync/files/loki-assistant/network/identity.gpg",
        vec![],
        Vec::new(),
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(error_code(&body), "password-entry-not-found");

    // 私钥导出：GET /password/key 交付 armor 与指纹，无 api_version；口令头可选。
    let (status, _, body) = exchange("GET", "/password/key", vec![], Vec::new()).await;
    assert_eq!(status, 200);
    let keys: Value = serde_json::from_slice(&body).unwrap();
    assert!(keys.get("api_version").is_none());
    assert_eq!(
        keys["keys"][0]["fingerprint"],
        "0123456789ABCDEF0123456789ABCDEF01234567"
    );
    assert!(
        keys["keys"][0]["armor"]
            .as_str()
            .unwrap()
            .contains("fake-armor")
    );

    // 原只读查询接口保持 local，绑定设备仍被拒绝。
    for path in [
        "/password/entries",
        "/password/entries/example.com/alice.gpg",
    ] {
        let (status, _, body) = exchange("GET", path, vec![], Vec::new()).await;
        assert_eq!(status, 403, "{path}");
        assert_eq!(error_code(&body), "remote-api-forbidden");
    }
}

async fn check_remote_sse(network: &loki_mobile_network::network::Network) {
    use loki_mobile_network::network::{
        ResponsError, ServiceRequest, SseEvent, SseRequestOptions, SseUpdate,
    };

    let (updates, mut events) = tokio::sync::mpsc::unbounded_channel();
    let (end, completed) = tokio::sync::oneshot::channel();
    let _request = network.request_sse::<SseEvent<TestEvent>>(
        ServiceRequest::get("/network-test/events"),
        SseRequestOptions::default(),
        move |update| updates.send(update).unwrap(),
        move |result| end.send(result).unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        let SseUpdate::Opened(head) = events.recv().await.unwrap() else {
            panic!("首帧应是响应头");
        };
        assert_eq!(head.status.as_u16(), 200);
        for text in ["同步开始", "已完成"] {
            let SseUpdate::Event(event) = events.recv().await.unwrap() else {
                panic!("响应头之后应收到事件");
            };
            assert_eq!(event.event, "test");
            assert_eq!(event.data.text, text);
        }
        completed.await.unwrap().unwrap();
        assert!(events.recv().await.is_none());
    })
    .await
    .unwrap();

    for (path, status, code) in [
        ("/network/session", 406, "sse-not-supported"),
        ("/network/peers", 403, "remote-api-forbidden"),
    ] {
        let (end, completed) = tokio::sync::oneshot::channel();
        let _request = network.request_sse::<SseEvent<TestEvent>>(
            ServiceRequest::get(path),
            SseRequestOptions::default(),
            |_| panic!("失败响应不应回调事件"),
            move |result| end.send(result).unwrap(),
        );
        let error = tokio::time::timeout(Duration::from_secs(10), completed)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, ResponsError::Services(error) if error.status == status && error.code == code)
        );
    }
}

async fn check_remote_metadata_and_permissions(
    network: Arc<loki_mobile_network::network::Network>,
    fixture: &Fixture,
    config: &crate::modules::config::service::ConfigService,
) {
    use loki_mobile_network::network::{ResponsError, ServiceRequest};

    config
        .replace("network", "relay_token", json!("本机配置"))
        .await
        .unwrap();
    fixture
        .status
        .publish("emacs", "runtime", json!({"pid":123}))
        .await
        .unwrap();
    let agent_shell = json!([{"id":"session-1","title":"整理会话列表","phase":"waiting_input"}]);
    fixture
        .status
        .publish("emacs", "agent_shell", agent_shell.clone())
        .await
        .unwrap();
    fixture
        .status
        .publish("custom", "private", json!(true))
        .await
        .unwrap();
    fixture
        .status
        .publish("slack", "connections", json!([{"session_id":"本机会话"}]))
        .await
        .unwrap();
    fixture
        .status
        .publish("service", "name", json!("测试电脑"))
        .await
        .unwrap();
    fixture
        .status
        .publish("service", "device_type", json!("computer"))
        .await
        .unwrap();
    fixture
        .status
        .publish("mail", "unread_count", json!(3))
        .await
        .unwrap();
    fixture
        .status
        .publish("mail", "unread_subjects", json!(["测试邮件"]))
        .await
        .unwrap();
    fixture.status.publish("slack", "unread_previews", json!([{
        "id":"TTEST.CROOM", "title":"测试会话", "team_name":"测试工作区", "unread_count":1, "preview":"新消息"
    }])).await.unwrap();
    let get = |path: &'static str| channel_request(network.clone(), ServiceRequest::get(path));
    let catalog = get("/discover").await.unwrap().data;
    let modules = catalog["modules"].as_array().unwrap();
    for module in modules {
        let apis = module["apis"].as_array().unwrap();
        assert!(!apis.is_empty());
        assert!(apis.iter().all(|api| api["access"] == "paired"));
    }
    let summaries = get("/discover/modules").await.unwrap().data;
    let summaries = summaries["modules"].as_array().unwrap();
    assert!(
        summaries
            .iter()
            .map(|module| &module["id"])
            .eq(modules.iter().map(|module| &module["id"]))
    );
    let doc = get("/discover/modules/doc").await.unwrap().data;
    let apis = doc["apis"].as_array().unwrap();
    assert_eq!(apis.len(), 2);
    for path in ["/doc/read-later/entries", "/doc/{id}/download"] {
        assert!(apis.iter().any(|api| {
            api["method"] == "GET" && api["path"] == path && api["supports_sse"] == false
        }));
    }
    let reading = get("/discover/modules/reading").await.unwrap().data;
    let reading_apis = reading["apis"].as_array().unwrap();
    assert_eq!(reading_apis.len(), 1);
    assert_eq!(reading_apis[0]["path"], "/reading/books");
    // password 开放 paired 同步/导出后进入远端目录，只读查询仍不下发。
    let password = get("/discover/modules/password").await.unwrap().data;
    let password_apis = password["apis"].as_array().unwrap();
    assert_eq!(password_apis.len(), 5);
    assert!(password_apis.iter().all(|api| api["access"] == "paired"));
    assert!(
        password_apis
            .iter()
            .all(|api| api["path"].as_str().unwrap() != "/password/entries")
    );
    assert_eq!(
        get("/data/network").await.unwrap().data["values"],
        json!({"relay_url":{"value":"","source":"default"}})
    );
    let metadata = get("/meta/network").await.unwrap().data;
    assert_eq!(metadata["items"].as_array().unwrap().len(), 1);
    assert_eq!(metadata["items"][0]["key"], "relay_url");
    assert_eq!(metadata["items"][0]["remote_access"], "read");
    assert_eq!(
        get("/data/control-center/center_auto_start")
            .await
            .unwrap()
            .data["value"],
        false
    );
    assert_eq!(
        get("/status/service/name").await.unwrap().data["value"],
        "测试电脑"
    );
    assert_eq!(
        get("/status/network/my/status").await.unwrap().data["value"],
        "connected"
    );
    assert_eq!(
        get("/status/mail/unread_count").await.unwrap().data["value"],
        3
    );
    let snapshot = get("/status").await.unwrap().data;
    assert_eq!(
        snapshot["status"]["mail"],
        json!({"unread_count": 3, "unread_subjects":["测试邮件"]})
    );
    assert_eq!(
        snapshot["status"]["emacs"],
        json!({"agent_shell":agent_shell})
    );
    assert_eq!(
        get("/status/emacs/agent_shell").await.unwrap().data["value"],
        agent_shell
    );
    assert!(snapshot["status"].get("custom").is_none());
    assert_eq!(
        snapshot["status"]["slack"]["unread_previews"][0]["preview"],
        "新消息"
    );
    assert!(snapshot["status"]["slack"].get("connections").is_none());
    let metadata = get("/stats/meta").await.unwrap().data;
    let emacs_status = metadata["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|module| module["id"] == "emacs")
        .unwrap();
    let emacs_items = emacs_status["items"].as_array().unwrap();
    assert_eq!(emacs_items.len(), 1);
    assert_eq!(emacs_items[0]["key"], "agent_shell");

    for (method, path, body, code) in [
        (
            "GET",
            "/data/network/relay_token",
            None,
            "remote-config-forbidden",
        ),
        (
            "PUT",
            "/editing/network/relay_url",
            Some(json!("其他地址")),
            "remote-config-forbidden",
        ),
        (
            "POST",
            "/editing/network/relay_token",
            Some(json!("其他令牌")),
            "remote-config-forbidden",
        ),
        (
            "PUT",
            "/editing/control-center/center_auto_start",
            Some(json!(true)),
            "remote-config-forbidden",
        ),
        (
            "PATCH",
            "/editing/control-center/center_auto_start",
            Some(json!(true)),
            "remote-config-forbidden",
        ),
        (
            "POST",
            "/config/validations",
            Some(json!({"module_id":"network","key":"relay_token","value":"其他令牌"})),
            "remote-config-forbidden",
        ),
        (
            "GET",
            "/status/emacs/runtime",
            None,
            "remote-status-forbidden",
        ),
        (
            "GET",
            "/status/emacs/runtime/pid",
            None,
            "remote-status-forbidden",
        ),
        (
            "GET",
            "/status/custom/private",
            None,
            "remote-status-forbidden",
        ),
        (
            "GET",
            "/status/slack/connections/0/session_id",
            None,
            "remote-status-forbidden",
        ),
        (
            "POST",
            "/emacs/receiver/status",
            Some(json!({"service":{"name":"禁止提交的名称"},"emacs":{"agent_shell":[]}})),
            "remote-api-forbidden",
        ),
    ] {
        let mut request = ServiceRequest::get(path);
        request.method = method.parse().unwrap();
        request.body = body;
        let error = channel_request(network.clone(), request).await.unwrap_err();
        assert!(
            matches!(error, ResponsError::Services(error) if error.status == 403 && error.code == code),
            "{method} {path}"
        );
    }
    assert_eq!(
        fixture.status.value("service", "name").await.unwrap().value,
        "测试电脑"
    );

    assert_eq!(
        config
            .value("control-center", "center_auto_start")
            .await
            .unwrap()
            .value,
        false
    );
    assert_eq!(
        config.value("network", "relay_token").await.unwrap().value,
        true
    );
    assert_eq!(
        fixture
            .status
            .value("emacs", "runtime")
            .await
            .unwrap()
            .value["pid"],
        123
    );
}

#[loki_services_macros::loki_api(
    module = "network-test",
    mount = "()",
    id = "echo",
    method = "POST",
    path = "/network-test/echo/{id}",
    access = "paired",
    summary = "测试通用 HTTP 通道",
    description = "仅测试时编译，验证路径、查询与请求体透传。"
)]
async fn echo_channel(
    axum::extract::Path(id): axum::extract::Path<String>,
    query: axum::extract::RawQuery,
    headers: axum::http::HeaderMap,
    limit: Option<axum::Extension<crate::http::ResponseBodyLimit>>,
    body: axum::body::Bytes,
) -> impl axum::response::IntoResponse {
    (
        axum::http::StatusCode::ACCEPTED,
        axum::Json(
            json!({"id":id,"query":query.0,"body":String::from_utf8(body.to_vec()).unwrap(),
                "device":headers.get("x-loki-device").and_then(|value| value.to_str().ok()),
                "remote_device":headers.get("x-loki-remote-devices").and_then(|value| value.to_str().ok()),
                "response_body_limit":limit.map(|axum::Extension(limit)| limit.bytes())}),
        ),
    )
}

#[loki_services_macros::loki_api(
    module = "network-test",
    mount = "()",
    id = "query",
    method = "GET",
    path = "/network-test/echo/{id}",
    access = "paired",
    summary = "测试手机 HTTP 查询",
    description = "仅测试时编译，验证路径和重复查询参数。"
)]
async fn query_channel(
    id: axum::extract::Path<String>,
    query: axum::extract::RawQuery,
    headers: axum::http::HeaderMap,
    limit: Option<axum::Extension<crate::http::ResponseBodyLimit>>,
) -> impl axum::response::IntoResponse {
    echo_channel(id, query, headers, limit, axum::body::Bytes::new()).await
}

#[derive(Debug, schemars::JsonSchema, serde::Serialize, serde::Deserialize)]
struct TestEvent {
    text: String,
}

impl crate::http::sse::SseEvent for TestEvent {
    const EVENT: &'static str = "test";
}

#[loki_services_macros::loki_api(
    module = "network-test",
    mount = "()",
    id = "events",
    method = "GET",
    path = "/network-test/events",
    access = "paired",
    sse_event = TestEvent,
    summary = "测试流式 HTTP 通道",
    description = "验证编码后的 SSE 事件可由手机恢复为对象。"
)]
async fn event_channel() -> axum::response::Response {
    let events = futures_util::stream::iter(
        ["同步开始", "已完成"].map(|text| TestEvent { text: text.into() }),
    );
    crate::http::sse::response(events)
}

#[loki_services_macros::loki_api(
    module = "network-test",
    mount = "()",
    id = "local",
    method = "GET",
    path = "/network-test/echo/local",
    summary = "测试本机路由",
    description = "验证固定本机路径优先于带参数的远端路由。"
)]
async fn local_channel() -> &'static str {
    "本机"
}

#[loki_services_macros::loki_api(
    module = "network-test",
    mount = "()",
    id = "bad",
    method = "GET",
    path = "/network-test/bad",
    access = "paired",
    summary = "测试无效响应",
    description = "仅测试时编译。"
)]
async fn bad_channel() -> &'static str {
    "not json"
}

#[loki_services_macros::loki_api(
    module = "network-test",
    mount = "()",
    id = "large",
    method = "GET",
    path = "/network-test/large",
    access = "paired",
    summary = "测试超限响应",
    description = "仅测试时编译。"
)]
async fn large_channel() -> axum::Json<Value> {
    axum::Json(json!({"data":"x".repeat(4_200_000)}))
}

/// 把 iroh 双向流的收发两半合并为 hyper 客户端可驱动的单个 IO 对象。
struct TestStreamIo {
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
}

impl tokio::io::AsyncRead for TestStreamIo {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        // noq 流有同名固有方法，显式走 tokio trait 实现。
        tokio::io::AsyncRead::poll_read(std::pin::Pin::new(&mut self.recv), cx, buf)
    }
}

impl tokio::io::AsyncWrite for TestStreamIo {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(std::pin::Pin::new(&mut self.send), cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(std::pin::Pin::new(&mut self.send), cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_shutdown(std::pin::Pin::new(&mut self.send), cx)
    }
}

/// 构造带合成 Host 与 Connection: close 的单次 HTTP/1.1 请求。
fn phone_request(
    method: &str,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Vec<u8>,
) -> axum::http::Request<http_body_util::Full<axum::body::Bytes>> {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("host", "services.local")
        .header("connection", "close");
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder
        .body(http_body_util::Full::from(axum::body::Bytes::from(body)))
        .unwrap()
}

/// 对电脑新开一条双向流并完成一次 HTTP/1.1 交换，返回状态、响应头与完整响应体。
async fn phone_http(
    endpoint: &iroh::Endpoint,
    remote: &EndpointAddr,
    request: axum::http::Request<http_body_util::Full<axum::body::Bytes>>,
) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    use http_body_util::BodyExt;
    use hyper_util::rt::TokioIo;

    let connection = endpoint
        .connect(remote.clone(), super::protocol::SERVICES_ALPN)
        .await
        .unwrap();
    let (send, recv) = connection.open_bi().await.unwrap();
    let (mut sender, driver) =
        hyper::client::conn::http1::handshake(TokioIo::new(TestStreamIo { send, recv }))
            .await
            .unwrap();
    let driver = tokio::spawn(async move { driver.await });
    let response = sender.send_request(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let body = body.collect().await.unwrap().to_bytes().to_vec();
    driver.abort();
    (parts.status.as_u16(), parts.headers, body)
}

async fn channel_request<B>(
    network: Arc<loki_mobile_network::network::Network>,
    request: loki_mobile_network::network::ServiceRequest<B>,
) -> Result<
    loki_mobile_network::network::ServiceResponse<Value>,
    loki_mobile_network::network::ResponsError,
>
where
    B: Into<loki_mobile_network::network::RequestBody> + Clone + Send + Sync + 'static,
{
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let sender = Arc::new(std::sync::Mutex::new(Some(sender)));
    let error_sender = sender.clone();
    network.request(
        request,
        Default::default(),
        move |response| {
            if let Some(sender) = sender.lock().unwrap().take() {
                let _ = sender.send(Ok(response));
            }
        },
        move |error| {
            if let Some(sender) = error_sender.lock().unwrap().take() {
                let _ = sender.send(Err(error));
            }
        },
    );
    receiver.await.unwrap()
}

async fn mobile_execute(
    workspace: Arc<loki_mobile_network::Workspace>,
    operation: &'static str,
    payload: String,
) -> Value {
    tokio::task::spawn_blocking(move || workspace.execute(operation, &payload))
        .await
        .unwrap()
}

async fn mobile_http(address: std::net::SocketAddr, path: &str) -> (u16, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    connection.read_to_string(&mut response).await.unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, serde_json::from_str(body).unwrap())
}

#[tokio::test]
async fn binding_credentials_are_persistent_peer_scoped_and_revoked_on_rebinding() {
    let fixture = Fixture::new();
    let manager = Arc::new(PairingService::new(fixture.stored_config()));
    let server = SecretKey::generate().public().to_string();
    let phone = SecretKey::generate().public();
    let other = SecretKey::generate().public();
    let invitation = manager
        .create(
            server.clone(),
            "https://relay.example/".into(),
            "relay".into(),
        )
        .await
        .unwrap();
    let bound = manager
        .bind(
            phone,
            request(&invitation.pairing_id, &invitation.qr_payload.pairing_token),
        )
        .await
        .unwrap();
    let token = bound.binding_token.0.clone();
    assert_eq!(token.len(), 64);
    manager.authenticate(phone, &token).await.unwrap();
    assert_eq!(
        manager
            .authenticate(other, &token)
            .await
            .unwrap_err()
            .code(),
        "peer-not-bound"
    );
    assert_eq!(
        manager.authenticate(phone, "").await.unwrap_err().code(),
        "invalid-binding-token"
    );
    assert_eq!(
        manager
            .authenticate(phone, &"0".repeat(64))
            .await
            .unwrap_err()
            .code(),
        "invalid-binding-token"
    );
    assert!(!format!("{bound:?}").contains(&token));
    assert!(
        !serde_json::to_string(&manager.list().await.unwrap())
            .unwrap()
            .contains(&token)
    );
    let restarted = PairingService::new(fixture.stored_config());
    restarted.authenticate(phone, &token).await.unwrap();
    let next = manager
        .create(server, "https://relay.example/".into(), "relay".into())
        .await
        .unwrap();
    let rebound = manager
        .bind(
            phone,
            request(&next.pairing_id, &next.qr_payload.pairing_token),
        )
        .await
        .unwrap();
    assert_ne!(rebound.binding_token.0, token);
    assert_eq!(
        manager
            .authenticate(phone, &token)
            .await
            .unwrap_err()
            .code(),
        "invalid-binding-token"
    );
    manager
        .authenticate(phone, &rebound.binding_token.0)
        .await
        .unwrap();
    assert_eq!(
        manager
            .bind(
                phone,
                request(&invitation.pairing_id, &invitation.qr_payload.pairing_token)
            )
            .await
            .unwrap_err()
            .code(),
        "pairing-expired"
    );
    manager.remove(phone, None).await.unwrap();
    assert_eq!(
        manager
            .authenticate(phone, &rebound.binding_token.0)
            .await
            .unwrap_err()
            .code(),
        "peer-not-bound"
    );
}
