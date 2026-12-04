use std::{fs, os::unix::fs::PermissionsExt, sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::json;
use tower::ServiceExt;

use crate::modules::{
    config::{Module, service::ConfigService},
    password::service::{PasswordEnvironment, PasswordService, ProcessCommandRunner},
    status::StatusService,
};

#[derive(Debug)]
struct TestLauncher;

impl crate::platform::macos::notification::NotificationLauncher for TestLauncher {
    fn launch(
        &self,
        _: crate::platform::macos::notification::NotificationContent,
    ) -> crate::platform::macos::notification::NotificationFuture<'_> {
        Box::pin(async { Ok(()) })
    }
}

async fn request(app: &Router, method: &str, uri: &str, body: Body) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn configured_fixture(
    fixture: &std::path::Path,
) -> (Module, Arc<Router>, Arc<tokio::sync::Notify>) {
    let program = fixture.join("gpg");
    fs::write(
        &program,
        r#"#!/bin/sh
set -eu
agent_only=
for argument do
    case "$argument" in
        --show-only-session-key) agent_only=1 ;;
        --decrypt) operation=decrypt ;;
        --encrypt) operation=encrypt ;;
    esac
    last="$argument"
done
case "$operation" in
    decrypt)
        if [ -n "$agent_only" ]; then
            printf '[GNUPG:] SESSION_KEY 9:1111\n'
        else
            cat "$last"
        fi ;;
    encrypt) cat ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let store = fixture.join("passwords");
    fs::create_dir(&store).unwrap();
    let mut environment = PasswordEnvironment::new(program.to_str().unwrap().to_owned(), store);
    environment.recipients = vec!["test-recipient".into()];
    let passwords = Arc::new(PasswordService::with_fixture_runner(
        Some(environment),
        Arc::new(ProcessCommandRunner),
        Duration::from_secs(15),
        crate::modules::notification::NotificationService::silent(),
    ));
    let config_path = fixture.join("config.yml");
    let config = Module::from_service(
        ConfigService::load(&config_path)
            .unwrap()
            .with_password_service(passwords),
    );
    let rejected = Arc::new(tokio::sync::Notify::new());
    let notifications = Arc::new(super::config::notification_router((
        config.service(),
        rejected.clone(),
    )));
    config.service().attach_notifications(&notifications);
    (config, notifications, rejected)
}

#[tokio::test]
async fn directory_passwords_use_the_monitored_config_edit_flow() {
    let fixture = tempfile::tempdir().unwrap();
    let (config, _notifications, _) = configured_fixture(fixture.path());
    let config_path = fixture.path().join("config.yml");
    let local = fixture.path().join("notes");
    fs::create_dir(&local).unwrap();
    let nested = local.join("nested");
    fs::create_dir(&nested).unwrap();
    let app = config.router();
    let uri = "/editing/webdav/directories/notes";
    let (status, body) = request(
        &app,
        "PUT",
        uri,
        Body::from(json!({"local_path": local}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let [generated] = config
        .service()
        .read_record_passwords("webdav", "directories", "notes", ["password"])
        .await
        .unwrap();
    let generated = generated.unwrap();
    assert_eq!(generated.len(), 43);
    assert!(!body.contains(&generated));
    assert!(
        !fs::read_to_string(&config_path)
            .unwrap()
            .contains(&generated)
    );

    let (status, body) = request(
        &app,
        "PUT",
        "/editing/webdav/directories/nested",
        Body::from(json!({"local_path": nested}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("重叠"));

    let (status, body) = request(
        &app,
        "PATCH",
        uri,
        Body::from(json!({"password": "rotated-notes"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("rotated-notes"));
    let [password] = config
        .service()
        .read_record_passwords("webdav", "directories", "notes", ["password"])
        .await
        .unwrap();
    assert_eq!(password.as_deref(), Some("rotated-notes"));

    let (status, body) = request(
        &app,
        "PATCH",
        uri,
        Body::from(json!({"password": null}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let [password] = config
        .service()
        .read_record_passwords("webdav", "directories", "notes", ["password"])
        .await
        .unwrap();
    assert_eq!(password.as_deref(), Some("rotated-notes"));

    let (status, _) = request(&app, "DELETE", uri, Body::empty()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        config
            .service()
            .value("webdav", "directories")
            .await
            .unwrap()
            .value,
        json!([])
    );

    let chosen = "custom-directory-password";
    let (status, body) = request(
        &app,
        "PUT",
        "/editing/webdav/directories/private",
        Body::from(json!({"local_path": nested, "password": chosen}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains(chosen));
    assert!(!fs::read_to_string(&config_path).unwrap().contains(chosen));
    let [password] = config
        .service()
        .read_record_passwords("webdav", "directories", "private", ["password"])
        .await
        .unwrap();
    assert_eq!(password.as_deref(), Some(chosen));
}

#[tokio::test(start_paused = true)]
async fn a_failed_directory_retries_while_other_work_continues() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let failed = AtomicUsize::new(0);
    let retrying = super::retry_directory(
        || async { anyhow::bail!("目录存在冲突") },
        |_| async {
            failed.fetch_add(1, Ordering::Relaxed);
        },
    );
    tokio::select! {
        _ = retrying => panic!("单目录失败不应结束调度"),
        _ = tokio::time::sleep(super::RETRY_DELAY * 2 + Duration::from_secs(1)) => {
            assert_eq!(failed.load(Ordering::Relaxed), 3);
        }
    }
}

#[tokio::test]
async fn missing_local_directory_alerts_cover_failed_edits_and_saved_paths() {
    use crate::modules::{alert::AlertService, notification::NotificationService};

    let fixture = tempfile::tempdir().unwrap();
    let (config, _notifications, directory_rejected) = configured_fixture(fixture.path());
    let status = Arc::new(StatusService::new());
    let saved = fixture.path().join("saved");
    let draft = fixture.path().join("draft");
    fs::create_dir(&saved).unwrap();
    let router = config.router();
    for (name, path, expected) in [
        ("saved", &saved, StatusCode::OK),
        ("draft", &draft, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let (code, body) = request(
            &router,
            "PUT",
            &format!("/editing/webdav/directories/{name}"),
            Body::from(json!({ "local_path": path }).to_string()),
        )
        .await;
        assert_eq!(code, expected, "{body}");
        if name == "draft" {
            assert!(body.contains("本机同步目录不存在"), "{body}");
        }
    }
    fs::remove_dir(&saved).unwrap();

    let notification = Arc::new(NotificationService::with_launcher(
        Arc::new(TestLauncher),
        Duration::from_secs(1),
    ));
    let service = super::WebDav {
        config: config.service(),
        alert: Arc::new(AlertService::new(status.clone(), notification.clone())),
        notification,
        status: status.clone(),
        stopping: tokio::sync::Notify::new(),
        directory_rejected,
        blocked_directories: tokio::sync::watch::Sender::new(Default::default()),
    };
    let monitor =
        tokio::spawn(async move { service.monitor_local_directories(Default::default()).await });
    let alerts_with_count = async |count| {
        loop {
            let alerts = status.value("alert", "active").await.unwrap().value;
            if alerts.as_array().unwrap().len() == count {
                break alerts;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let alerts = tokio::time::timeout(super::RETRY_DELAY / 2, alerts_with_count(2))
        .await
        .expect("启动时应检查两条目录记录");
    for (alert, name, source, path) in [
        (&alerts[0], "draft", "待确认配置", &draft),
        (&alerts[1], "saved", "已生效配置", &saved),
    ] {
        assert_eq!(alert["id"], format!("webdav.local-directory.{name}"));
        assert_eq!(
            alert["body"],
            format!(
                "目录 {name} 的{source}中的本机路径 {} 不存在。",
                path.display()
            )
        );
    }

    let repaired = fixture.path().join("repaired");
    fs::create_dir(&repaired).unwrap();
    tokio::time::timeout(super::RETRY_DELAY / 2, async {
        let (code, body) = request(
            &router,
            "PATCH",
            "/editing/webdav/directories/draft",
            Body::from(json!({ "local_path": repaired }).to_string()),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        let alerts = alerts_with_count(1).await;
        assert_eq!(alerts[0]["id"], "webdav.local-directory.saved");

        let (code, body) = request(
            &router,
            "DELETE",
            "/editing/webdav/directories/saved",
            Body::empty(),
        )
        .await;
        assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
        alerts_with_count(0).await;
    })
    .await
    .expect("配置提交事件应在下一次定时检查前更新告警");
    monitor.abort();
}

#[tokio::test]
async fn remote_events_trigger_download_and_local_changes_upload() {
    use super::protocol::digest;
    use axum::{
        extract::State,
        http::header,
        response::{IntoResponse, Response},
        routing::any,
    };
    use tokio::sync::{Mutex, broadcast, mpsc};

    type Upload = (Option<String>, Vec<u8>);
    struct Fixture {
        content: Mutex<Option<Vec<u8>>>,
        uploads: mpsc::UnboundedSender<Upload>,
    }

    async fn webdav(State(fixture): State<Arc<Fixture>>, request: Request<Body>) -> Response {
        assert_eq!(
            request.headers()[header::AUTHORIZATION],
            "Basic bm90ZXM6dGVzdA=="
        );
        match request.method().as_str() {
            "PROPFIND" => {
                assert_eq!(request.headers()["Depth"], "1");
                let file = fixture.content.lock().await.as_deref().map_or(String::new(), |file| {
                    let tag = digest(file).unwrap();
                    format!(r#"<D:response><D:href>/dav/notes/notes.txt</D:href><D:propstat><D:prop><D:resourcetype/><D:getetag>&quot;{tag}&quot;</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"#)
                });
                let xml = format!(
                    r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/notes/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>{file}</D:multistatus>"#
                );
                (StatusCode::MULTI_STATUS, xml).into_response()
            }
            "GET" => {
                assert_eq!(request.uri().path(), "/dav/notes/notes.txt");
                let content = fixture.content.lock().await.clone().unwrap();
                let tag = digest(content.as_slice()).unwrap();
                assert_eq!(request.headers()[header::IF_MATCH], format!("\"{tag}\""));
                (StatusCode::OK, content).into_response()
            }
            "PUT" => {
                assert_eq!(request.uri().path(), "/dav/notes/notes.txt");
                let tag = request
                    .headers()
                    .get(header::IF_MATCH)
                    .map(|value| value.to_str().unwrap().to_owned());
                if tag.is_none() {
                    assert_eq!(request.headers()[header::IF_NONE_MATCH], "*");
                }
                let body = to_bytes(request.into_body(), 1024).await.unwrap().to_vec();
                *fixture.content.lock().await = Some(body.clone());
                fixture.uploads.send((tag, body)).unwrap();
                StatusCode::CREATED.into_response()
            }
            method => panic!("收到非预期的 WebDAV 方法 {method}"),
        }
    }

    let files = tempfile::tempdir().unwrap();
    let local = files.path().join("local");
    fs::create_dir(&local).unwrap();
    let state = files.path().join("state.json");
    let (uploads, mut received) = mpsc::unbounded_channel();
    let fixture = Arc::new(Fixture {
        content: Mutex::new(None),
        uploads,
    });
    let server = Router::new()
        .fallback(any(webdav))
        .with_state(fixture.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote = url::Url::parse(&format!(
        "http://{}/dav/notes/",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let http = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let path = local.join("notes.txt");
    let (reported, mut reports) = mpsc::unbounded_channel();
    let (remote_changes, changes) = broadcast::channel(8);
    let sync = tokio::spawn({
        let path = path.clone();
        async move {
            let _ = rustls::crypto::ring::default_provider().install_default();
            super::sync::run(
                &reqwest::Client::new(),
                &remote,
                "notes",
                "test",
                &local,
                &state,
                changes,
                |action, file| reported.send((action.to_owned(), file.to_owned())).unwrap(),
                async move {
                    fs::write(path, "first").unwrap();
                    // 让文件事件在首轮同步结束前送达。
                    tokio::time::sleep(Duration::from_secs(2)).await;
                },
            )
            .await
        }
    });
    let next_upload = async |received: &mut mpsc::UnboundedReceiver<Upload>| {
        tokio::time::timeout(Duration::from_secs(6), received.recv())
            .await
            .expect("本地改动未触发 WebDAV 上传")
            .unwrap()
    };
    assert_eq!(next_upload(&mut received).await, (None, b"first".to_vec()));
    fs::write(&path, "second").unwrap();
    let previous = digest(b"first".as_slice()).unwrap();
    assert_eq!(
        next_upload(&mut received).await,
        (Some(format!("\"{previous}\"")), b"second".to_vec())
    );
    for _ in 0..2 {
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), reports.recv())
                .await
                .unwrap(),
            Some(("上传".into(), "notes.txt".into())),
        );
    }
    *fixture.content.lock().await = Some(b"remote edit".to_vec());
    remote_changes.send("other-directory".into()).unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(350), reports.recv())
            .await
            .is_err()
    );
    remote_changes.send("notes".into()).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(6), reports.recv())
            .await
            .expect("远端通知未触发下载"),
        Some(("下载".into(), "notes.txt".into()))
    );
    assert_eq!(fs::read(path).unwrap(), b"remote edit");
    sync.abort();
    http.abort();
}

#[tokio::test]
async fn online_nodes_register_reconnect_clear_conflicts_and_switch() {
    use super::protocol::{
        ALPN, Announcement, ConnectionInfo, Directory, Node, Request, Response, SERVICE_TYPE,
        controller_key, endpoint, read_frame, write_frame,
    };
    use iroh::{
        EndpointAddr, RelayUrl, SecretKey,
        endpoint::{Connection, SendStream},
    };
    use iroh_relay::server::{RelayConfig, Server, ServerConfig};

    async fn wait_for(mut check: impl AsyncFnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(12), async {
            while !check().await {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("节点状态未及时更新");
    }

    async fn announce(
        node: &iroh::Endpoint,
        controller: &EndpointAddr,
        token: &str,
        public_ip: Option<std::net::IpAddr>,
        port: u16,
    ) -> anyhow::Result<(Connection, SendStream)> {
        let connection = node.connect(controller.clone(), ALPN).await?;
        let (mut send, mut recv) = connection.open_bi().await?;
        let announcement = Announcement::new(
            &connection,
            token,
            Node {
                service_type: SERVICE_TYPE.into(),
                node_id: node.id(),
                connection: ConnectionInfo { public_ip, port },
            },
        )?;
        write_frame(&mut send, &announcement).await?;
        anyhow::ensure!(matches!(read_frame(&mut recv).await?, Response::Announced));
        Ok((connection, send))
    }

    async fn configure(connection: &Connection) -> Vec<Directory> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (mut send, mut recv) = connection.accept_bi().await.unwrap();
                if let Request::Configure(directories) = read_frame(&mut recv).await.unwrap() {
                    write_frame(&mut send, &Response::Configured).await.unwrap();
                    send.finish().unwrap();
                    break directories;
                }
            }
        })
        .await
        .expect("节点未收到目录配置")
    }

    let fixture = tempfile::tempdir().unwrap();
    let (config, _notifications, directory_rejected) = configured_fixture(fixture.path());
    let status = Arc::new(StatusService::new());
    let local = fixture.path().join("notes");
    fs::create_dir(&local).unwrap();
    let (saved, body) = request(
        &config.router(),
        "PUT",
        "/editing/webdav/directories/notes",
        Body::from(json!({ "local_path": local }).to_string()),
    )
    .await;
    assert_eq!(saved, StatusCode::OK, "{body}");
    let notification = Arc::new(
        crate::modules::notification::NotificationService::with_launcher(
            Arc::new(TestLauncher),
            Duration::from_secs(1),
        ),
    );
    let service = Arc::new(super::WebDav {
        config: config.service(),
        alert: Arc::new(crate::modules::alert::AlertService::new(
            Arc::clone(&status),
            Arc::clone(&notification),
        )),
        notification,
        status: Arc::clone(&status),
        stopping: tokio::sync::Notify::new(),
        directory_rejected,
        blocked_directories: tokio::sync::watch::Sender::new(Default::default()),
    });
    let offline_url = async |candidate: &str| {
        config
            .service()
            .update_read_only_record_field(
                "webdav",
                "directories",
                "url",
                [("notes".to_owned(), Some(json!(candidate)))].into(),
            )
            .await
            .unwrap();
        service.clear_loopback_directory_urls().await.unwrap();
        config
            .service()
            .value("webdav", "directories")
            .await
            .unwrap()
            .value[0]["url"]
            .clone()
    };
    assert_eq!(
        offline_url("http://localhost:47322/dav/notes/").await,
        json!(null)
    );
    assert_eq!(
        offline_url("http://127.0.0.1:47322/dav/notes/").await,
        json!(null)
    );
    assert_eq!(
        offline_url("http://[::1]:47322/dav/notes/").await,
        json!(null)
    );
    assert_eq!(
        offline_url("https://192.0.2.9/dav/notes/").await,
        "https://192.0.2.9/dav/notes/"
    );
    let monitor = tokio::spawn({
        let service = service.clone();
        async move { service.monitor_local_directories(Default::default()).await }
    });
    let mut relay_config = ServerConfig::default();
    relay_config.relay = Some(RelayConfig::new(
        "127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let relay = Server::spawn(relay_config).await.unwrap();
    let url: RelayUrl = format!("http://{}", relay.http_addr().unwrap())
        .parse()
        .unwrap();
    let token = "webdav-test-token";
    let key = controller_key(&url, token);
    let address = EndpointAddr::new(key.public()).with_relay_url(url.clone());
    let controller = endpoint(key, url.clone(), token, true).await.unwrap();
    let first = endpoint(SecretKey::generate(), url.clone(), token, false)
        .await
        .unwrap();
    let second = endpoint(SecretKey::generate(), url, token, false)
        .await
        .unwrap();
    let listener = tokio::spawn({
        let service = service.clone();
        async move {
            service
                .receive_nodes(controller, token.to_owned(), &mut Default::default())
                .await
        }
    });
    assert!(
        tokio::time::timeout(
            Duration::from_secs(8),
            announce(&first, &address, "wrong-token", None, 47322)
        )
        .await
        .unwrap()
        .is_err()
    );

    let public_ip = "192.0.2.1".parse().unwrap();
    let (primary, _primary_notifications) =
        announce(&first, &address, token, Some(public_ip), 47322)
            .await
            .unwrap();
    let directories = configure(&primary).await;
    assert_eq!(directories.len(), 1);
    assert_eq!(directories[0].name, "notes");
    let has_url = async |expected: Option<&str>| {
        config
            .service()
            .value("webdav", "directories")
            .await
            .is_ok_and(|directories| directories.value[0]["url"].as_str() == expected)
    };
    let notes_url = "https://192.0.2.1/dav/notes/";
    wait_for(async || has_url(Some(notes_url)).await).await;
    let router = config.router();
    let (code, body) = request(&router, "GET", "/data/webdav/directories", Body::empty()).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["value"][0]["url"],
        notes_url
    );
    let persisted = ConfigService::load(fixture.path().join("config.yml")).unwrap();
    assert_eq!(
        persisted
            .value("webdav", "directories")
            .await
            .unwrap()
            .value[0]["url"],
        notes_url
    );
    let (code, body) = request(
        &status.router(),
        "GET",
        "/status/webdav/exports",
        Body::empty(),
    )
    .await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{body}");
    let [password] = config
        .service()
        .read_record_passwords("webdav", "directories", "notes", ["password"])
        .await
        .unwrap();
    assert_eq!(password.as_deref(), Some(directories[0].password.as_str()));
    let route = "/editing/webdav/directories/notes";
    let (code, body) = request(
        &router,
        "PATCH",
        route,
        Body::from(json!({"url": "http://example.invalid/"}).to_string()),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert!(has_url(Some(notes_url)).await);
    let missing = fixture.path().join("missing");
    let pending_password = "updated-notes-password";
    let (code, body) = request(
        &router,
        "PATCH",
        route,
        Body::from(json!({"local_path": missing, "password": pending_password}).to_string()),
    )
    .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(configure(&primary).await.is_empty());
    wait_for(async || has_url(None).await).await;
    let candidate = config.service().editing_snapshot("webdav").await.unwrap();
    let candidate = &candidate["data"]["directories"][0];
    assert_eq!(candidate["local_path"], json!(missing));
    assert_eq!(candidate["password"], json!({"configured": true}));
    assert!(candidate.get("url").is_none());
    let directory_alert = async || {
        status
            .value("alert", "active")
            .await
            .unwrap()
            .value
            .as_array()
            .unwrap()
            .iter()
            .any(|alert| alert["id"] == "webdav.local-directory.notes")
    };
    assert!(directory_alert().await);

    let repaired = fixture.path().join("repaired");
    fs::create_dir(&repaired).unwrap();
    let (code, body) = request(
        &router,
        "PATCH",
        route,
        Body::from(json!({"local_path": repaired}).to_string()),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let directories = configure(&primary).await;
            if let Some(directory) = directories.first() {
                assert_eq!(directory.name, "notes");
                assert_eq!(directory.password, pending_password);
                break;
            }
        }
    })
    .await
    .expect("修复路径后应恢复导出");
    assert!(!directory_alert().await);
    wait_for(async || has_url(Some(notes_url)).await).await;

    let saved_node = config
        .service()
        .value("webdav", "WebDAVServer")
        .await
        .unwrap();
    assert_eq!(
        saved_node.value,
        json!({ "node_id": first.id(), "public_ip": public_ip })
    );
    let connection = status.value("webdav", "connection").await.unwrap();
    assert_eq!(connection.value["port"], 47322);

    let has_node = async |id| {
        config
            .service()
            .value("webdav", "WebDAVServer")
            .await
            .is_ok_and(|config| config.value["node_id"] == json!(id))
    };
    let has_conflict = async || {
        status
            .value("alert", "active")
            .await
            .ok()
            .and_then(|value| value.value.as_array().cloned())
            .is_some_and(|alerts| {
                alerts
                    .iter()
                    .any(|alert| alert["id"] == format!("webdav.node-conflict.{}", second.id()))
            })
    };
    wait_for(async || has_node(first.id()).await).await;
    primary.close(0u32.into(), b"restart");
    let (reconnected, _reconnected_notifications) =
        announce(&first, &address, token, Some(public_ip), 47322)
            .await
            .unwrap();
    let has_registered_ip = async || {
        config
            .service()
            .value("webdav", "WebDAVServer")
            .await
            .is_ok_and(|config| {
                config.value == json!({ "node_id": first.id(), "public_ip": public_ip })
            })
    };
    wait_for(has_registered_ip).await;

    let (competing, _competing_notifications) = announce(&second, &address, token, None, 48123)
        .await
        .unwrap();
    wait_for(has_conflict).await;
    assert!(has_node(first.id()).await);

    reconnected.close(0u32.into(), b"registered node offline");
    wait_for(async || !has_conflict().await).await;
    assert!(has_url(Some(notes_url)).await);
    assert!(has_node(first.id()).await);
    let (reconnected, _reconnected_notifications) = announce(&first, &address, token, None, 47322)
        .await
        .unwrap();
    assert_eq!(configure(&reconnected).await[0].name, "notes");
    wait_for(async || has_url(None).await).await;
    wait_for(has_conflict).await;
    assert!(has_registered_ip().await);

    competing.close(0u32.into(), b"offline");
    wait_for(async || !has_conflict().await).await;
    assert!(has_node(first.id()).await);

    let replacement_ip = "2001:db8::32".parse().unwrap();
    let (replacement, _replacement_notifications) =
        announce(&second, &address, token, Some(replacement_ip), 48123)
            .await
            .unwrap();
    wait_for(has_conflict).await;
    config
        .service()
        .notify_write("webdav".into(), "WebDAVServer".into(), None, None, false)
        .await
        .unwrap();
    wait_for(async || has_node(second.id()).await && !has_conflict().await).await;
    assert_eq!(configure(&replacement).await[0].name, "notes");
    wait_for(async || has_url(Some("https://[2001:db8::32]/dav/notes/")).await).await;

    replacement.close(0u32.into(), b"test ended");
    reconnected.close(0u32.into(), b"test ended");
    listener.abort();
    monitor.abort();
}
