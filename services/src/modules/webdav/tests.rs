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

fn configured_fixture(fixture: &std::path::Path) -> (Module, Arc<Router>, Arc<StatusService>) {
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
    ));
    let config_path = fixture.join("config.yml");
    let config = Module::from_service(
        ConfigService::load(&config_path)
            .unwrap()
            .with_password_service(passwords),
    );
    let status = Arc::new(StatusService::new());
    let notifications = Arc::new(super::config::notification_router((
        config.service(),
        status.clone(),
    )));
    config.service().attach_notifications(&notifications);
    (config, notifications, status)
}

#[tokio::test]
async fn creating_server_configuration_exports_the_bound_identity() {
    let fixture = tempfile::tempdir().unwrap();
    let private = super::deployment::private_root().await.unwrap();
    let export = tempfile::tempdir_in(private).unwrap();
    let path = export.path().join("deployment.json");
    let (config, _notifications, status) = configured_fixture(fixture.path());
    let app = config.router().merge(status.router());
    let uri = "/editing/webdav/WebDAVServer";
    let read = "/data/webdav/WebDAVServer";
    let (status, body) = request(&app, "GET", read, Body::empty()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = request(&app, "PUT", uri, Body::from(r#"{"server":"loki-hub"}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let settings = json!({"deployment_file": path});
    let (status, body) = request(&app, "PUT", uri, Body::from(settings.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bytes = fs::read(&path).unwrap();
    let deploy: loki_webdav_protocol::DeployConfig = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let node_id = loki_webdav_protocol::decode_secret(&deploy.secret_key)
        .unwrap()
        .public()
        .to_string();
    let (status, body) = request(&app, "GET", "/status/webdav/node_id", Body::empty()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let state: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(state["value"], node_id);
    let (status, body) = request(&app, "GET", read, Body::empty()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let saved: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["value"], settings);
    assert!(
        !fs::read_to_string(fixture.path().join("config.yml"))
            .unwrap()
            .contains(&deploy.secret_key)
    );
    let (status, body) = request(&app, "DELETE", uri, Body::empty()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = request(&app, "GET", read, Body::empty()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let (status, body) = request(&app, "PUT", uri, Body::from(settings.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(fs::read(path).unwrap(), bytes);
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
async fn only_the_bound_iroh_node_can_receive_directory_configuration() {
    use iroh::{Endpoint, EndpointAddr, RelayMode, endpoint::presets};
    use loki_webdav_protocol::{ALPN, ConnectionInfo, Request, Response, read_frame, write_frame};

    async fn endpoint() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .unwrap()
    }

    async fn report(
        endpoint: &Endpoint,
        target: EndpointAddr,
        port: u16,
    ) -> anyhow::Result<Response> {
        let connection = endpoint.connect(target, ALPN).await?;
        let (mut send, mut recv) = connection.open_bi().await?;
        write_frame(
            &mut send,
            &Request::Report(ConnectionInfo {
                public_ip: None,
                port,
            }),
        )
        .await?;
        send.finish()?;
        read_frame(&mut recv).await
    }

    let fixture = tempfile::tempdir().unwrap();
    let (config, _notifications, status) = configured_fixture(fixture.path());
    let local = fixture.path().join("notes");
    fs::create_dir(&local).unwrap();
    let (saved, body) = request(
        &config.router(),
        "PUT",
        "/editing/webdav/directories/notes",
        Body::from(json!({"local_path": local}).to_string()),
    )
    .await;
    assert_eq!(saved, StatusCode::OK, "{body}");
    let service = Arc::new(super::WebDav {
        config: config.service(),
        alert: Arc::new(crate::modules::alert::AlertService::new(
            Arc::clone(&status),
            Arc::new(crate::modules::notification::NotificationService::new()),
        )),
        status: Arc::clone(&status),
        stopping: tokio::sync::Notify::new(),
    });
    let controller = endpoint().await;
    let node = endpoint().await;
    let untrusted = endpoint().await;
    let listener =
        tokio::spawn(Arc::clone(&service).receive_reports(controller.clone(), node.id()));
    let denied = tokio::time::timeout(
        Duration::from_secs(5),
        report(&untrusted, controller.addr(), 9),
    )
    .await
    .expect("应在认证失败后拒绝请求");
    assert!(denied.is_err());
    assert!(status.value("webdav", "connection").await.is_err());

    let response = tokio::time::timeout(
        Duration::from_secs(5),
        report(&node, controller.addr(), 47322),
    )
    .await
    .unwrap()
    .unwrap();
    let Response::Configuration(directories) = response else {
        panic!("应收到目录配置");
    };
    assert_eq!(directories.len(), 1);
    assert_eq!(directories[0].name, "notes");
    let [password] = config
        .service()
        .read_record_passwords("webdav", "directories", "notes", ["password"])
        .await
        .unwrap();
    assert_eq!(password.as_deref(), Some(directories[0].password.as_str()));
    assert_eq!(
        status.value("webdav", "connection").await.unwrap().value,
        json!({"public_ip": null, "port": 47322})
    );
    assert!(
        status
            .value_for("webdav", "connection", true)
            .await
            .is_err()
    );
    listener.abort();
}
