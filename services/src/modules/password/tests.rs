use std::{
    collections::VecDeque,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    Services,
    modules::notification::NotificationService,
    platform::macos::notification::{
        NotificationContent, NotificationFuture, NotificationLauncher,
    },
    runtime::RuntimeState,
};

use super::{
    export::EXPORT_CACHE_TTL,
    routes,
    service::{
        CommandFuture, CommandOutput, CommandRunner, PasswordEnvironment, PasswordError,
        PasswordService, ProcessCommandRunner, SYNC_UPLOAD_LIMIT, store_path,
    },
};

const CONTENTS: &str = "测试密码\r\nlogin: alice\r\nurl: https://example.com\r\notp: TEST\r\n\r\n";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("loki-password-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(std::fs::canonicalize(path).unwrap())
    }

    fn entry(&self, file: &str) {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "测试替身，不是真实密码").unwrap();
    }

    fn executable(&self, script: &str) -> String {
        let path = self.0.join("fake-gpg");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path.to_str().unwrap().to_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Default)]
struct FakeRunner {
    calls: Mutex<Vec<Vec<String>>>,
    outputs: Mutex<VecDeque<(Option<i32>, Vec<u8>)>>,
    pending: bool,
    /// 模拟慢导出：应答 `--export-secret-keys` 前睡眠，如等待 pinentry 人工输入口令。
    export_delay: Duration,
}

impl FakeRunner {
    fn output(&self, status: Option<i32>, stdout: impl AsRef<[u8]>) {
        self.outputs
            .lock()
            .unwrap()
            .push_back((status, stdout.as_ref().to_vec()));
    }
}

impl CommandRunner for FakeRunner {
    fn run<'a>(
        &'a self,
        _program: &'a str,
        args: &'a [String],
        _input: Option<&'a [u8]>,
    ) -> CommandFuture<'a> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(args.to_vec());
            if self.pending {
                return std::future::pending().await;
            }
            if !self.export_delay.is_zero() && args.iter().any(|arg| arg == "--export-secret-keys")
            {
                tokio::time::sleep(self.export_delay).await;
            }
            if args.iter().any(|arg| arg == "--show-only-session-key") {
                return Ok(CommandOutput {
                    status: Some(0),
                    stdout: b"[GNUPG:] SESSION_KEY 9:1111\n".to_vec(),
                });
            }
            let (status, stdout) = self
                .outputs
                .lock()
                .unwrap()
                .pop_front()
                .expect("应预先提供进程输出");
            Ok(CommandOutput { status, stdout })
        })
    }
}

/// 通知测试替身：记录通知内容供断言；生产链路为菜单栏应用的系统通知。
#[derive(Debug, Default)]
struct RecordingLauncher {
    contents: Mutex<Vec<NotificationContent>>,
}

impl NotificationLauncher for RecordingLauncher {
    fn launch(&self, content: NotificationContent) -> NotificationFuture<'_> {
        self.contents.lock().unwrap().push(content);
        Box::pin(async { Ok(()) })
    }
}

/// 构造带记录型发送器的共享通知服务。
fn recording_notification() -> (Arc<NotificationService>, Arc<RecordingLauncher>) {
    let launcher = Arc::new(RecordingLauncher::default());
    let notification = Arc::new(NotificationService::with_launcher(
        Arc::clone(&launcher) as Arc<dyn NotificationLauncher>,
        Duration::from_secs(1),
    ));
    (notification, launcher)
}

/// 等待后台提交（trigger）的通知落到发送器。
async fn wait_for_notifications(
    launcher: &RecordingLauncher,
    count: usize,
) -> Vec<NotificationContent> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let contents = launcher.contents.lock().unwrap().clone();
            if contents.len() >= count {
                return contents;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("通知应在超时前提交到发送器")
}

fn configured(fixture: &Fixture, runner: Arc<FakeRunner>) -> Arc<PasswordService> {
    Arc::new(PasswordService::with_fixture_runner(
        Some(PasswordEnvironment::new(
            "/bin/echo".into(),
            fixture.0.clone(),
        )),
        runner,
        Duration::from_secs(30),
        // 不断言通知的用例使用静默替身，不触发真实系统通知。
        NotificationService::silent(),
    ))
}

async fn request(app: Router, method: &str, uri: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

fn entry_uri(file: &str) -> String {
    format!(
        "/password/entries/{}",
        percent_encoding::utf8_percent_encode(file, percent_encoding::NON_ALPHANUMERIC)
    )
}

#[tokio::test]
async fn lists_nested_entries_without_decrypting_and_filters_paths() {
    let fixture = Fixture::new();
    fixture.entry("Example.COM/alice.gpg");
    fixture.entry("中文 网站/账号.gpg");
    fixture.entry("double.gpg.gpg");
    fixture.entry("directory.gpg/nested.gpg");
    fixture.entry("directory/first.gpg");
    fixture.entry("name -> text.gpg");
    std::fs::create_dir(fixture.0.join("empty")).unwrap();
    std::fs::write(fixture.0.join("notes.txt"), "不是密码条目").unwrap();
    fixture.entry(".hidden/secret.gpg");
    let runner = Arc::new(FakeRunner::default());
    let service = configured(&fixture, Arc::clone(&runner));
    assert_eq!(
        service.entries("").await.unwrap(),
        vec![
            "Example.COM/alice.gpg",
            "directory.gpg/nested.gpg",
            "directory/first.gpg",
            "double.gpg.gpg",
            "name -> text.gpg",
            "中文 网站/账号.gpg"
        ]
    );
    let (status, body) = request(
        routes::router(service),
        "GET",
        "/password/entries?query=example.com",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"api_version":"1", "files":["Example.COM/alice.gpg"]})
    );
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fetches_raw_contents_and_passes_a_checked_absolute_path_to_gpg() {
    let fixture = Fixture::new();
    fixture.entry("-c.gpg");
    let runner = Arc::new(FakeRunner::default());
    runner.output(Some(0), CONTENTS);
    let service = configured(&fixture, Arc::clone(&runner));
    let (status, body) = request(routes::router(service), "GET", "/password/entries/-c.gpg").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"api_version":"1", "file":"-c.gpg", "contents":CONTENTS})
    );
    let calls = runner.calls.lock().unwrap();
    assert_eq!(
        &calls[0][3..8],
        [
            "--status-fd",
            "1",
            "--show-only-session-key",
            "--decrypt",
            "--"
        ]
    );
    assert_eq!(calls[0].last(), calls[1].last());
    let snapshot = Path::new(calls[1].last().unwrap());
    assert!(snapshot.is_absolute());
    assert_eq!(snapshot.file_name().unwrap(), "entry.gpg");
    assert!(calls[1].iter().any(|arg| arg == "--decrypt"));
    assert!(!snapshot.exists());
}

#[tokio::test]
async fn reads_nested_and_percent_encoded_resource_paths_without_a_request_body() {
    let fixture = Fixture::new();
    fixture.entry("example.com/alice.gpg");
    fixture.entry("中文 网站/a#?%.gpg");
    std::fs::write(fixture.0.join("中文 网站/a#?%.gpg"), "另一份密文").unwrap();
    let runner = Arc::new(FakeRunner::default());
    runner.output(Some(0), CONTENTS);
    runner.output(Some(0), CONTENTS);
    let service = configured(&fixture, Arc::clone(&runner));
    for (file, uri) in [
        (
            "example.com/alice.gpg",
            "/password/entries/example.com/alice.gpg".to_owned(),
        ),
        ("中文 网站/a#?%.gpg", entry_uri("中文 网站/a#?%.gpg")),
    ] {
        let (status, body) = request(routes::router(Arc::clone(&service)), "GET", &uri).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["file"], file);
        assert_eq!(body["contents"], CONTENTS);
    }
    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].last(), calls[1].last());
    assert_eq!(calls[2].last(), calls[3].last());
    assert_ne!(calls[0].last(), calls[2].last());
}

#[tokio::test]
async fn decrypts_openpgp_in_rust_and_reuses_the_cached_session_key() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Default)]
    struct Agent(AtomicUsize);

    impl CommandRunner for Agent {
        fn run<'a>(
            &'a self,
            _: &'a str,
            args: &'a [String],
            _: Option<&'a [u8]>,
        ) -> CommandFuture<'a> {
            Box::pin(async move {
                assert!(args.iter().any(|arg| arg == "--show-only-session-key"));
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(CommandOutput {
                    status: Some(0),
                    stdout: b"[GNUPG:] SESSION_KEY 9.2:B9B7DE7BD4ADCA47DF9E7C7BF37829E910AFB6F14E799B67D0C268D1331C9464\n".to_vec(),
                })
            })
        }
    }

    // 用一次性密钥生成的压缩 OpenPGP 密文。
    let ciphertext = STANDARD.decode("hQEMA469UUVI/69EAQf/fu7nwhRSpK6ZyHn12o9cnAmgKQzC/9C1jtFU372yu6j1Tx2hafqRtMDMh0EVKc2C9L1lG7E18kTYoWIWjKHyek+dR/BF26bKPGS2G9VmmtyO8DPolFq12WS/erLMgJmjHczXhjeU5B5+33JLFm/4ZdXXZOivNHCgU/4Xo1MzxFTuIk/XhKw6B1e6pQcjnlxtbV0tdlz/+stJm5jiRdVhJ1vAFGl7r8P5jCAqiyW6XNWGtclAiMv7PXtFRIM0zs+lgdEjrpwhL7sUrWt+3wHyJehbWZ69X5jnx5KjdIPp1wkWVeMVYOzqURSXDraPko2AygfcjXsmrw/U0Q6wjxgm4NRNAQkCEGqpWLdOQ/n3UAFrjhxGMO3C+iaUAMo/h8wdSgX4ZozcS4zBMK2t59gidSMn4ctpNlT4wbIS+MNpEznFfnr9KsHuzjFYVsna5T8=").unwrap();
    let fixture = Fixture::new();
    std::fs::write(fixture.0.join("entry.gpg"), &ciphertext).unwrap();
    let agent = Arc::new(Agent::default());
    let service = PasswordService::with_runner(
        Some(PasswordEnvironment::new(
            "/bin/echo".into(),
            fixture.0.clone(),
        )),
        agent.clone(),
        Duration::from_secs(1),
        NotificationService::silent(),
    );
    let (left, right) = tokio::join!(service.fetch("entry.gpg"), service.fetch("entry.gpg"));
    assert_eq!(left.unwrap(), "fixture\n");
    assert_eq!(right.unwrap(), "fixture\n");
    assert_eq!(agent.0.load(Ordering::SeqCst), 1);

    let mut corrupt = ciphertext;
    *corrupt.last_mut().unwrap() ^= 1;
    std::fs::write(fixture.0.join("entry.gpg"), corrupt).unwrap();
    assert!(matches!(
        service.fetch("entry.gpg").await,
        Err(PasswordError::InvalidOutput)
    ));
    assert_eq!(agent.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn rejects_traversal_options_hidden_paths_and_missing_files_before_running_gpg() {
    let fixture = Fixture::new();
    let runner = Arc::new(FakeRunner::default());
    let service = configured(&fixture, Arc::clone(&runner));
    assert!(matches!(
        service.fetch("").await,
        Err(PasswordError::InvalidPath)
    ));
    for file in [
        "/tmp/file.gpg",
        "../file.gpg",
        "a/../file.gpg",
        "a/./file.gpg",
        "a//file.gpg",
        "a\\file.gpg",
        "a\n.gpg",
        "a\0.gpg",
        ".git/config.gpg",
        "plain.txt",
        "directory/",
    ] {
        let (status, body) = request(
            routes::router(Arc::clone(&service)),
            "GET",
            &entry_uri(file),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{file:?}");
        assert_eq!(body["error"]["code"], "invalid-password-path");
    }
    let (status, body) = request(
        routes::router(service),
        "GET",
        "/password/entries/missing.gpg",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "password-entry-not-found");
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn excludes_and_rejects_symlinks_outside_the_configured_store() {
    let fixture = Fixture::new();
    let outside = Fixture::new();
    outside.entry("secret.gpg");
    symlink(outside.0.join("secret.gpg"), fixture.0.join("linked.gpg")).unwrap();
    symlink(&outside.0, fixture.0.join("external")).unwrap();
    let runner = Arc::new(FakeRunner::default());
    let service = configured(&fixture, Arc::clone(&runner));
    assert!(service.entries("").await.unwrap().is_empty());
    for file in ["linked.gpg", "external/secret.gpg"] {
        assert!(matches!(
            service.fetch(file).await,
            Err(PasswordError::InvalidPath)
        ));
    }
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[test]
fn uses_the_password_store_environment() {
    let fixture = Fixture::new();
    let home = fixture.0.as_os_str().to_owned();
    let custom = fixture.0.join("custom-store");
    let store = store_path(Some(custom.clone().into_os_string()), Some(home.clone())).unwrap();
    assert_eq!(store, custom);
    for unset in [None, Some(std::ffi::OsString::new())] {
        assert_eq!(
            store_path(unset, Some(home.clone())).unwrap(),
            fixture.0.join(".password-store")
        );
    }
}

#[tokio::test]
async fn stores_gpg_output_using_the_nearest_recipients_and_keeps_old_ciphertext_on_failure() {
    let fixture = Fixture::new();
    fixture.entry("team/nested/entry.gpg");
    std::fs::write(fixture.0.join(".gpg-id"), "root@example.org\n").unwrap();
    std::fs::write(
        fixture.0.join("team/.gpg-id"),
        "# 团队收件人\nteam@example.org # 注释\n",
    )
    .unwrap();
    let runner = Arc::new(FakeRunner::default());
    runner.output(Some(0), b"test-ciphertext");
    runner.output(Some(1), b"partial-ciphertext");
    let service = configured(&fixture, Arc::clone(&runner));
    let file = "team/nested/entry.gpg";
    service.save(file, "测试密码").await.unwrap();
    assert!(matches!(
        service.save(file, "测试新密码").await,
        Err(PasswordError::CommandFailed { .. })
    ));
    assert_eq!(
        std::fs::read(fixture.0.join(file)).unwrap(),
        b"test-ciphertext"
    );
    assert_eq!(
        std::fs::metadata(fixture.0.join(file))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let calls = runner.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .all(|args| args.ends_with(&["--recipient".into(), "team@example.org".into()]))
    );
}

#[tokio::test]
async fn hides_internal_credentials_and_their_aliases_from_http() {
    let fixture = Fixture::new();
    let entries = [
        ("loki-assistant/network/identity.gpg", "network-alias.gpg"),
        (
            "loki-assistant/webdav/directories/notes.gpg",
            "webdav-alias.gpg",
        ),
    ];
    for (entry, alias) in entries {
        fixture.entry(entry);
        symlink(fixture.0.join(entry), fixture.0.join(alias)).unwrap();
    }
    let runner = Arc::new(FakeRunner::default());
    let service = configured(&fixture, Arc::clone(&runner));
    let app = routes::router(service);
    assert_eq!(
        request(app.clone(), "GET", "/password/entries").await.1["files"],
        json!([])
    );
    for file in entries
        .into_iter()
        .flat_map(|(entry, alias)| [entry, alias])
        .chain(["loki-assistant/WEBDAV/directories/notes.gpg"])
    {
        assert_eq!(
            request(app.clone(), "GET", &entry_uri(file)).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reports_missing_configuration_and_unavailable_store_without_running_gpg() {
    let runner = Arc::new(FakeRunner::default());
    let service = Arc::new(PasswordService::with_fixture_runner(
        None,
        runner.clone(),
        Duration::from_secs(1),
        NotificationService::silent(),
    ));
    let (status, body) = request(routes::router(service), "GET", "/password/entries").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "password-not-configured");
    let fixture = Fixture::new();
    let service = configured(&fixture, Arc::clone(&runner));
    std::fs::remove_dir_all(&fixture.0).unwrap();
    assert!(matches!(
        service.entries("").await,
        Err(PasswordError::StoreUnavailable)
    ));
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn converts_exit_status_and_invalid_outputs_without_echoing_secrets() {
    let fixture = Fixture::new();
    fixture.entry("entry.gpg");
    let runner = Arc::new(FakeRunner::default());
    runner.output(Some(2), CONTENTS);
    runner.output(Some(0), [0xff]);
    let service = configured(&fixture, runner);
    let (status, body) = request(
        routes::router(Arc::clone(&service)),
        "GET",
        "/password/entries/entry.gpg",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["status"], 502);
    assert_eq!(body["error"]["source"], "services");
    assert_eq!(body["error"]["code"], "pass-command-failed");
    assert!(!body.to_string().contains("测试密码"));
    assert!(matches!(
        service.fetch("entry.gpg").await,
        Err(PasswordError::InvalidOutput)
    ));
}

#[tokio::test(start_paused = true)]
async fn times_out_gpg_decryption() {
    let fixture = Fixture::new();
    fixture.entry("entry.gpg");
    let runner = Arc::new(FakeRunner {
        pending: true,
        ..Default::default()
    });
    let service = configured(&fixture, runner);
    let (status, body) = request(
        routes::router(service),
        "GET",
        "/password/entries/entry.gpg",
    )
    .await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(body["error"]["code"], "pass-timeout");
}

#[tokio::test]
async fn rejects_invalid_requests_and_write_routes_without_invoking_gpg() {
    let fixture = Fixture::new();
    let runner = Arc::new(FakeRunner::default());
    let service = configured(&fixture, Arc::clone(&runner));
    for uri in [
        "/password/entries?query=%00",
        "/password/entries?store_dir=/tmp",
        "/password/entries/%FF.gpg",
    ] {
        let (status, response) = request(routes::router(Arc::clone(&service)), "GET", uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(response["error"]["message"].is_string());
    }
    for uri in ["/password/entries", "/password/entries/entry.gpg"] {
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            let (status, response) =
                request(routes::router(Arc::clone(&service)), method, uri).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response["error"]["code"], "method-not-allowed");
        }
    }
    let response = routes::router(service)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/password/fetch")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn process_runner_preserves_stdout_and_pipes_input() {
    let fixture = Fixture::new();
    let program = fixture
        .executable("#!/bin/sh\n[ \"$LC_ALL\" = C ] || exit 1\ncat\nprintf '敏感诊断内容' >&2\n");
    let output = ProcessCommandRunner
        .run(&program, &[], Some(b"secret\r\nlogin: user\n\n"))
        .await
        .unwrap();
    assert_eq!(output.status, Some(0));
    assert_eq!(output.stdout, b"secret\r\nlogin: user\n\n");
    let error = ProcessCommandRunner
        .run("/不存在的程序", &[], None)
        .await
        .err()
        .unwrap();
    assert!(matches!(error, PasswordError::Process));
}

#[tokio::test]
async fn registers_discovery_and_routes_without_password_configuration() {
    let services = Arc::new(Services::build());
    let app = services.router(Arc::new(RuntimeState::new(Arc::clone(&services))));
    for path in ["/meta/password", "/discover/modules/password"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        if path.starts_with("/meta") {
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            continue;
        }
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let apis = body["apis"].as_array().unwrap();
        assert_eq!(apis.len(), 7);
        // 两条本机只读查询保持 local；同步集合、GET/HEAD 下载、上传与导出
        // 共五条对已绑定设备开放。
        assert_eq!(
            apis.iter().filter(|api| api["access"] == "local").count(),
            2
        );
        assert_eq!(
            apis.iter().filter(|api| api["access"] == "paired").count(),
            5
        );
        let entry = body["apis"]
            .as_array()
            .unwrap()
            .iter()
            .find(|api| api["path"] == "/password/entries/{*file}")
            .unwrap();
        assert_eq!(entry["parameters"][0]["name"], "file");
        assert_eq!(entry["parameters"][0]["location"], "path");
        assert_eq!(entry["parameters"][0]["required"], true);
    }
    let (status, body) = request(app, "GET", "/password/entries").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "password-not-configured");
}

#[tokio::test]
async fn syncs_ciphertext_with_conditional_writes_and_rejects_internal_prefixes() {
    let fixture = Fixture::new();
    fixture.entry("example.com/alice.gpg");
    fixture.entry("loki-assistant/network/identity.gpg");
    fixture.entry("loki-assistant/WEBDAV/directories/notes.gpg");
    fixture.entry(".hidden/secret.gpg");
    std::fs::write(fixture.0.join(".gpg-id"), "recipient@example.org\n").unwrap();
    let runner = Arc::new(FakeRunner::default());
    let service = configured(&fixture, Arc::clone(&runner));

    // 集合包含普通条目与收件人文件，排除内部前缀（含大小写变体）和隐藏目录。
    let collection = service.sync_files().await.unwrap();
    assert_eq!(collection.recipients, ["recipient@example.org"]);
    assert!(collection.generated_at > 0);
    let paths: Vec<&str> = collection
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(paths, [".gpg-id", "example.com/alice.gpg"]);
    let data = std::fs::read(fixture.0.join("example.com/alice.gpg")).unwrap();
    assert_eq!(collection.files[1].size, data.len() as u64);
    assert_eq!(collection.files[1].sha256.len(), 64);

    // 下载返回原始密文字节与摘要；内部前缀按不存在处理。
    let file = service.sync_read("example.com/alice.gpg").await.unwrap();
    assert_eq!(file.data, data);
    assert_eq!(file.sha256, collection.files[1].sha256);
    for internal in [
        "loki-assistant/network/identity.gpg",
        "loki-assistant/WEBDAV/directories/notes.gpg",
    ] {
        assert!(
            matches!(
                service.sync_read(internal).await,
                Err(PasswordError::EntryNotFound)
            ),
            "{internal}"
        );
    }

    // 条件新建成功后，重复新建或按错误摘要覆盖都冲突；正确摘要可覆盖。
    let created = service
        .sync_write("mobile/new.gpg", b"cipher-new", true, None)
        .await
        .unwrap();
    assert!(created.created);
    assert_eq!(
        std::fs::read(fixture.0.join("mobile/new.gpg")).unwrap(),
        b"cipher-new"
    );
    assert_eq!(
        std::fs::metadata(fixture.0.join("mobile/new.gpg"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(matches!(
        service.sync_write("mobile/new.gpg", b"x", true, None).await,
        Err(PasswordError::SyncConflict)
    ));
    assert!(matches!(
        service
            .sync_write("mobile/new.gpg", b"x", false, Some(&"0".repeat(64)))
            .await,
        Err(PasswordError::SyncConflict)
    ));
    // 目标不存在时 if_match 同样冲突，防止把新建当成覆盖。
    assert!(matches!(
        service
            .sync_write("mobile/absent.gpg", b"x", false, Some(&created.sha256))
            .await,
        Err(PasswordError::SyncConflict)
    ));
    let updated = service
        .sync_write("mobile/new.gpg", b"cipher-v2", false, Some(&created.sha256))
        .await
        .unwrap();
    assert!(!updated.created);
    assert_ne!(updated.sha256, created.sha256);
    assert_eq!(
        std::fs::read(fixture.0.join("mobile/new.gpg")).unwrap(),
        b"cipher-v2"
    );

    // 拒绝内部前缀、无条件请求、非法摘要与超限密文。
    assert!(matches!(
        service
            .sync_write("loki-assistant/network/evil.gpg", b"x", true, None)
            .await,
        Err(PasswordError::InvalidPath)
    ));
    assert!(matches!(
        service
            .sync_write("mobile/other.gpg", b"x", false, None)
            .await,
        Err(PasswordError::InvalidRequest)
    ));
    assert!(matches!(
        service
            .sync_write("mobile/other.gpg", b"x", false, Some("不是摘要"))
            .await,
        Err(PasswordError::InvalidRequest)
    ));
    // 超过单条业务上限返回专用错误，路由层映射为 413。
    assert!(matches!(
        service
            .sync_write(
                "mobile/other.gpg",
                &vec![0; SYNC_UPLOAD_LIMIT + 1],
                true,
                None
            )
            .await,
        Err(PasswordError::EntryTooLarge)
    ));
    assert!(runner.calls.lock().unwrap().is_empty());
}

/// 完整响应视图：状态、头部与原始响应体字节。
async fn raw_response(response: axum::response::Response) -> (StatusCode, Value, Vec<u8>) {
    assert_eq!(response.headers()["cache-control"], "no-store");
    let status = response.status();
    let headers = serde_json::to_value(
        response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), value.to_str().unwrap().to_owned()))
            .collect::<std::collections::BTreeMap<_, _>>(),
    )
    .unwrap();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

/// 原始密文字节的 sha256 hex（小写 64 位）。
fn hex_sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[tokio::test]
async fn serves_sync_and_key_export_routes_with_precondition_and_not_found_codes() {
    let fixture = Fixture::new();
    std::fs::write(fixture.0.join(".gpg-id"), "recipient@example.org\n").unwrap();
    let runner = Arc::new(FakeRunner::default());
    runner.output(Some(2), "");
    let service = configured(&fixture, Arc::clone(&runner));
    let app = routes::router(service);

    let upload = |headers: Vec<(&str, &str)>, body: Vec<u8>| {
        let mut builder = Request::builder()
            .method("PUT")
            .uri("/password/sync/files/mobile/new.gpg");
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        app.clone().oneshot(builder.body(Body::from(body)).unwrap())
    };
    let error_body = |response: axum::response::Response| async {
        let (status, _, body) = raw_response(response).await;
        (status, serde_json::from_slice::<Value>(&body).unwrap())
    };

    // If-None-Match: * 新建成功：200 + 带引号强 ETag 响应头，响应体为空。
    let (status, headers, body) = raw_response(
        upload(vec![("if-none-match", "*")], b"cipher".to_vec())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let created_etag = format!("\"{}\"", hex_sha256(b"cipher"));
    assert_eq!(headers["etag"], created_etag);
    assert!(body.is_empty());

    // 目标已存在时重复新建：412 password-sync-conflict（决策4：RFC 9110 语义）。
    let (status, conflict) = error_body(
        upload(vec![("if-none-match", "*")], b"cipher".to_vec())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(conflict["status"], 412);
    assert_eq!(conflict["error"]["code"], "password-sync-conflict");
    assert_eq!(conflict["error"]["source"], "business");

    // If-Match 摘要不符：同样 412。
    let (status, stale) = error_body(
        upload(
            vec![("if-match", &format!("\"{}\"", "0".repeat(64)))],
            b"cipher-v2".to_vec(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(stale["error"]["code"], "password-sync-conflict");

    // If-Match 命中当前摘要：覆盖成功并返回新 ETag。
    let (status, headers, body) = raw_response(
        upload(vec![("if-match", &created_etag)], b"cipher-v2".to_vec())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated_etag = format!("\"{}\"", hex_sha256(b"cipher-v2"));
    assert_eq!(headers["etag"], updated_etag);
    assert!(body.is_empty());
    assert_eq!(
        std::fs::read(fixture.0.join("mobile/new.gpg")).unwrap(),
        b"cipher-v2"
    );

    // 缺失条件、双条件并存、If-None-Match 非 *、If-Match 未加引号或摘要非法：
    // 全部在进入密码库前按 400 invalid-request 拒绝。
    for headers in [
        vec![],
        vec![("if-none-match", "*"), ("if-match", created_etag.as_str())],
        vec![("if-none-match", created_etag.as_str())],
        vec![("if-match", hex_sha256(b"cipher-v2").as_str())],
        vec![("if-match", "\"不是摘要\"")],
    ] {
        let label = format!("{headers:?}");
        let (status, error) = error_body(upload(headers, b"x".to_vec()).await.unwrap()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}");
        assert_eq!(error["error"]["code"], "invalid-request");
    }

    // 超过 64 KiB 单条业务上限：413 password-entry-too-large。
    let (status, error) = error_body(
        upload(
            vec![("if-match", &updated_etag)],
            vec![0; SYNC_UPLOAD_LIMIT + 1],
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error["status"], 413);
    assert_eq!(error["error"]["code"], "password-entry-too-large");
    assert_eq!(error["error"]["source"], "business");

    // 私钥导出改为 GET /password/key，口令走 X-Loki-Passphrase 请求头。
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/password/key")
                .header("x-loki-passphrase", "秘密口令")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, error) = error_body(response).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error"]["code"], "password-key-not-found");
    // 错误回显不包含口令。
    assert!(!error.to_string().contains("秘密口令"));

    // 集合枚举：generated_at、recipients 与 files[{path,etag,size}]，无 api_version。
    let (status, collection) = request(app.clone(), "GET", "/password/sync/files").await;
    assert_eq!(status, StatusCode::OK);
    assert!(collection.get("api_version").is_none());
    assert!(collection["generated_at"].as_u64().unwrap() > 0);
    assert_eq!(collection["recipients"], json!(["recipient@example.org"]));
    let files = collection["files"].as_array().unwrap();
    assert_eq!(
        files
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [".gpg-id", "mobile/new.gpg"]
    );
    assert_eq!(files[1]["etag"], hex_sha256(b"cipher-v2"));
    assert_eq!(files[1]["size"], 9);
    assert!(files[1].get("sha256").is_none());

    // 下载：200 原始密文字节 + 强 ETag + octet-stream，无 JSON 壳。
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/password/sync/files/mobile/new.gpg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = raw_response(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"cipher-v2");
    assert_eq!(headers["etag"], updated_etag);
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(headers["content-length"], "9");

    // HEAD：相同响应头、空响应体。
    let response = app
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/password/sync/files/mobile/new.gpg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = raw_response(response).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
    assert_eq!(headers["etag"], updated_etag);
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(headers["content-length"], "9");
}

/// 决策7：锁定 axum 路由匹配优先级——精确段 `files` 命中集合接口，
/// 更深的 `files/{*file}` 命中通配单文件接口；HEAD 同样遵循该优先级。
#[tokio::test]
async fn sync_files_collection_route_takes_priority_over_the_file_wildcard() {
    let fixture = Fixture::new();
    fixture.entry("example.com/alice.gpg");
    std::fs::write(fixture.0.join(".gpg-id"), "recipient@example.org\n").unwrap();
    let runner = Arc::new(FakeRunner::default());
    let service = configured(&fixture, Arc::clone(&runner));
    let app = routes::router(service);

    // GET /password/sync/files 命中集合接口：JSON 集合而非通配接口的错误。
    let (status, collection) = request(app.clone(), "GET", "/password/sync/files").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(collection["recipients"], json!(["recipient@example.org"]));

    // HEAD /password/sync/files 回退到集合 GET 并剥除响应体：仍是 JSON 资源。
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/password/sync/files")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = raw_response(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/json");
    assert!(body.is_empty());

    // GET /password/sync/files/{*file} 命中通配接口：原始密文字节。
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/password/sync/files/example.com/alice.gpg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = raw_response(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(
        headers["etag"],
        format!("\"{}\"", hex_sha256("测试替身，不是真实密码".as_bytes()))
    );
    assert_eq!(body, "测试替身，不是真实密码".as_bytes());

    // 通配段的 HEAD 命中显式 HEAD handler：octet-stream 头、空响应体。
    let response = app
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/password/sync/files/example.com/alice.gpg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = raw_response(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert!(body.is_empty());
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn exports_secret_keys_through_the_agent_or_a_loopback_passphrase() {
    use zeroize::Zeroizing;

    let fixture = Fixture::new();
    std::fs::write(fixture.0.join(".gpg-id"), "recipient@example.org\n").unwrap();
    let runner = Arc::new(FakeRunner::default());
    let listing = "sec:u:4096:1:DEADBEEFDEADBEEF:1700000000:::u:::sc::::::23::0:\n\
                   fpr:::::::::0123456789abcdef0123456789abcdef01234567:\n";
    // 无口令导出：list-secret-keys 定位指纹后走 agent 缓存导出 armor。
    runner.output(Some(0), listing);
    runner.output(
        Some(0),
        "-----BEGIN PGP PRIVATE KEY BLOCK-----\nfake-armor\n",
    );
    // 口令导出：loopback pinentry 经 stdin 收到口令。
    runner.output(Some(0), listing);
    runner.output(
        Some(0),
        "-----BEGIN PGP PRIVATE KEY BLOCK-----\nwith-pass\n",
    );
    // 私钥缺失：list-secret-keys 非零退出映射为 KeyNotFound。
    runner.output(Some(2), "");
    let service = configured(&fixture, Arc::clone(&runner));

    let keys = service.export_keys(None).await.unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(
        keys[0].fingerprint,
        "0123456789ABCDEF0123456789ABCDEF01234567"
    );
    assert!(keys[0].armor.contains("fake-armor"));
    let keys = service
        .export_keys(Some(Zeroizing::new("口令".to_owned())))
        .await
        .unwrap();
    assert!(keys[0].armor.contains("with-pass"));
    assert!(matches!(
        service.export_keys(None).await,
        Err(PasswordError::KeyNotFound)
    ));

    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 5);
    for index in [0, 1] {
        let list = &calls[index * 2];
        assert!(list.iter().any(|arg| arg == "--list-secret-keys"));
        assert_eq!(list.last().unwrap(), "recipient@example.org");
        let export = &calls[index * 2 + 1];
        assert!(export.iter().any(|arg| arg == "--export-secret-keys"));
        assert!(export.iter().any(|arg| arg == "--armor"));
        // 仅口令路径附加 loopback pinentry；口令走 stdin，不出现在参数中。
        assert_eq!(
            export.iter().any(|arg| arg == "--pinentry-mode"),
            index == 1
        );
        assert!(export.iter().all(|arg| arg != "口令"));
    }
    assert!(calls[4].iter().any(|arg| arg == "--list-secret-keys"));
}

const EXPORT_LISTING: &str = "sec:u:4096:1:DEADBEEFDEADBEEF:1700000000:::u:::sc::::::23::0:\n\
                              fpr:::::::::0123456789abcdef0123456789abcdef01234567:\n";
const EXPORT_ARMOR: &str = "-----BEGIN PGP PRIVATE KEY BLOCK-----\nfake-armor\n";

/// 建立带 .gpg-id 的密码库与可选慢导出的进程替身。
fn export_setup(export_delay: Duration) -> (Fixture, Arc<FakeRunner>, Arc<PasswordService>) {
    let (fixture, runner, service, _) = export_setup_recording(export_delay);
    (fixture, runner, service)
}

/// 同 `export_setup`，但返回记录型通知发送器供断言通知内容。
fn export_setup_recording(
    export_delay: Duration,
) -> (
    Fixture,
    Arc<FakeRunner>,
    Arc<PasswordService>,
    Arc<RecordingLauncher>,
) {
    let fixture = Fixture::new();
    std::fs::write(fixture.0.join(".gpg-id"), "recipient@example.org\n").unwrap();
    let runner = Arc::new(FakeRunner {
        export_delay,
        ..Default::default()
    });
    let (notification, launcher) = recording_notification();
    let service = Arc::new(PasswordService::with_fixture_runner(
        Some(PasswordEnvironment::new(
            "/bin/echo".into(),
            fixture.0.clone(),
        )),
        runner.clone(),
        Duration::from_secs(30),
        notification,
    ));
    (fixture, runner, service, launcher)
}

#[tokio::test(start_paused = true)]
async fn serves_repeat_key_exports_from_the_in_memory_cache() {
    let (_fixture, runner, service) = export_setup(Duration::ZERO);
    runner.output(Some(0), EXPORT_LISTING);
    runner.output(Some(0), EXPORT_ARMOR);

    let keys = service.acquire_keys(None, "test-device").await.unwrap();
    assert_eq!(keys.len(), 1);
    assert!(keys[0].armor.contains("fake-armor"));
    // 缓存命中：立即返回且不再触发 gpg。
    let cached = service.acquire_keys(None, "test-device").await.unwrap();
    assert!(cached[0].armor.contains("fake-armor"));
    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].iter().any(|arg| arg == "--list-secret-keys"));
    assert!(calls[1].iter().any(|arg| arg == "--export-secret-keys"));
}

#[tokio::test(start_paused = true)]
async fn key_export_waits_one_second_then_the_background_task_outlives_the_request() {
    let (_fixture, runner, service) = export_setup(Duration::from_secs(5));
    runner.output(Some(0), EXPORT_LISTING);
    runner.output(Some(0), EXPORT_ARMOR);

    // 1 秒内无结果：返回「导出中」，请求 future 就此结束并被丢弃。
    assert!(matches!(
        service.acquire_keys(None, "test-device").await,
        Err(PasswordError::ExportInProgress)
    ));

    // 后台任务脱离请求生命周期：请求返回后继续运行直至成功并写入缓存。
    tokio::time::sleep(Duration::from_secs(10)).await;
    let keys = service.acquire_keys(None, "test-device").await.unwrap();
    assert!(keys[0].armor.contains("fake-armor"));
    // 全程只发起过一次导出：list + export 共两次调用。
    assert_eq!(runner.calls.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn concurrent_key_exports_share_one_background_task() {
    let (_fixture, runner, service) = export_setup(Duration::from_millis(500));
    runner.output(Some(0), EXPORT_LISTING);
    runner.output(Some(0), EXPORT_ARMOR);

    // 两个并发请求都在 1 秒窗口内共享同一个后台任务的结果。
    let (first, second) = tokio::join!(
        service.acquire_keys(None, "test-device"),
        service.acquire_keys(None, "test-device")
    );
    for keys in [first.unwrap(), second.unwrap()] {
        assert!(keys[0].armor.contains("fake-armor"));
    }
    // 并发去重：只发起过一次导出。
    assert_eq!(runner.calls.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn cached_key_export_expires_by_the_actor_timer_and_relaunches() {
    let (_fixture, runner, service) = export_setup(Duration::ZERO);
    for _ in 0..2 {
        runner.output(Some(0), EXPORT_LISTING);
        runner.output(Some(0), EXPORT_ARMOR);
    }

    let keys = service.acquire_keys(None, "test-device").await.unwrap();
    assert!(keys[0].armor.contains("fake-armor"));

    // 推进超过缓存 TTL：actor select 循环内的到期定时器自行清除缓存。
    tokio::time::sleep(EXPORT_CACHE_TTL + Duration::from_secs(1)).await;

    let renewed = service.acquire_keys(None, "test-device").await.unwrap();
    assert!(renewed[0].armor.contains("fake-armor"));
    // 缓存已清除：第二轮重新发起了导出，共四次调用。
    assert_eq!(runner.calls.lock().unwrap().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn failed_key_export_reports_error_and_retry_relaunches_the_task() {
    let (_fixture, runner, service) = export_setup(Duration::ZERO);
    // 私钥定位失败：1 秒窗口内完成的任务把失败原样交给请求。
    runner.output(Some(2), "");
    assert!(matches!(
        service.acquire_keys(None, "test-device").await,
        Err(PasswordError::KeyNotFound)
    ));

    // 失败已清除进行中标志：重试重新发起任务并成功。
    runner.output(Some(0), EXPORT_LISTING);
    runner.output(Some(0), EXPORT_ARMOR);
    let keys = service.acquire_keys(None, "test-device").await.unwrap();
    assert!(keys[0].armor.contains("fake-armor"));
}

#[tokio::test(start_paused = true)]
async fn key_export_route_reports_exporting_conflict_then_serves_the_cache() {
    let (_fixture, runner, service) = export_setup(Duration::from_secs(5));
    runner.output(Some(0), EXPORT_LISTING);
    runner.output(Some(0), EXPORT_ARMOR);
    let app = routes::router(service);
    let get = || {
        Request::builder()
            .method("GET")
            .uri("/password/key")
            .header("x-loki-passphrase", "秘密口令")
            .body(Body::empty())
            .unwrap()
    };

    // 后台任务未决：1 秒后返回 409 password-key-exporting。
    let response = app.clone().oneshot(get()).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["status"], 409);
    assert_eq!(body["error"]["source"], "business");
    assert_eq!(body["error"]["code"], "password-key-exporting");
    // 错误回显不包含口令。
    assert!(!body.to_string().contains("秘密口令"));

    // 后台任务完成后的重试直接命中缓存；响应无 api_version。
    tokio::time::sleep(Duration::from_secs(10)).await;
    let response = app.oneshot(get()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(body.get("api_version").is_none());
    assert_eq!(
        body["keys"][0]["fingerprint"],
        "0123456789ABCDEF0123456789ABCDEF01234567"
    );
    assert!(
        body["keys"][0]["armor"]
            .as_str()
            .unwrap()
            .contains("fake-armor")
    );
    // 全程只发起过一次导出。
    assert_eq!(runner.calls.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn new_task_and_cache_hit_key_export_requests_notify_the_user_with_device_and_time() {
    let (_fixture, runner, service, launcher) = export_setup_recording(Duration::ZERO);
    runner.output(Some(0), EXPORT_LISTING);
    runner.output(Some(0), EXPORT_ARMOR);
    let app = routes::router(service);
    let get = |passphrase: Option<&str>| {
        let mut builder = Request::builder()
            .method("GET")
            .uri("/password/key")
            .header("x-loki-device", "phone-endpoint-id");
        if let Some(passphrase) = passphrase {
            builder = builder.header("x-loki-passphrase", passphrase);
        }
        builder.body(Body::empty()).unwrap()
    };

    // 首次请求携带口令头发起新后台任务并在 1 秒内成功；第二次不带头命中缓存。
    for passphrase in [Some("秘密口令"), None] {
        let response = app.clone().oneshot(get(passphrase)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    // 发起新任务与命中缓存的请求到达都发送危险操作感知通知。
    let contents = wait_for_notifications(&launcher, 2).await;
    for content in &contents {
        assert_eq!(content.title, "密码密钥导出请求");
        let body = content.body.as_deref().unwrap();
        assert!(body.contains("危险操作"));
        assert!(body.contains("phone-endpoint-id"));
        assert!(body.contains("时间："));
        // 通知不含口令与私钥 armor。
        assert!(!body.contains("秘密口令"));
        assert!(!body.contains("fake-armor"));
    }
}

#[tokio::test(start_paused = true)]
async fn repeat_requests_while_key_export_in_flight_do_not_notify_again() {
    let (_fixture, runner, service, launcher) = export_setup_recording(Duration::from_secs(5));
    runner.output(Some(0), EXPORT_LISTING);
    runner.output(Some(0), EXPORT_ARMOR);

    // 首次请求发起后台任务：发送到达通知，1 秒未决返回「导出中」。
    assert!(matches!(
        service.acquire_keys(None, "phone-endpoint-id").await,
        Err(PasswordError::ExportInProgress)
    ));
    wait_for_notifications(&launcher, 1).await;

    // 任务未决期间的重复请求（客户端自动重试场景）：仍返回「导出中」，
    // 但不再发送通知。
    for _ in 0..3 {
        assert!(matches!(
            service.acquire_keys(None, "phone-endpoint-id").await,
            Err(PasswordError::ExportInProgress)
        ));
    }

    // 后台任务完成写入缓存后，命中缓存的请求到达仍发送通知。
    tokio::time::sleep(Duration::from_secs(10)).await;
    service
        .acquire_keys(None, "phone-endpoint-id")
        .await
        .unwrap();
    let contents = wait_for_notifications(&launcher, 2).await;

    // 全程只有两条到达通知：未决期间的重复请求没有产生任何新通知。
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(launcher.contents.lock().unwrap().len(), 2);
    assert!(contents.iter().all(|c| c.title == "密码密钥导出请求"));
}

#[tokio::test(start_paused = true)]
async fn failed_key_export_notifies_the_user_with_a_chinese_reason() {
    use zeroize::Zeroizing;

    let (_fixture, runner, service, launcher) = export_setup_recording(Duration::ZERO);
    // 私钥定位失败：1 秒窗口内任务失败，请求原样收到错误。
    runner.output(Some(2), "");
    assert!(matches!(
        service
            .acquire_keys(
                Some(Zeroizing::new("秘密口令".to_owned())),
                "phone-endpoint-id"
            )
            .await,
        Err(PasswordError::KeyNotFound)
    ));

    // 两条通知：请求到达 + 失败原因（中文类别），均不含口令与私钥。
    let contents = wait_for_notifications(&launcher, 2).await;
    assert_eq!(contents[0].title, "密码密钥导出请求");
    assert_eq!(contents[1].title, "密码密钥导出失败");
    let body = contents[1].body.as_deref().unwrap();
    assert!(body.contains("私钥不存在"));
    assert!(body.contains("时间："));
    for content in &contents {
        let body = content.body.as_deref().unwrap();
        assert!(!body.contains("秘密口令"));
        assert!(!body.contains("fake-armor"));
    }
}

#[tokio::test(start_paused = true)]
async fn timed_out_key_export_notifies_the_user_with_the_timeout_reason() {
    use super::export::EXPORT_TASK_TIMEOUT;

    // 导出命令超过任务总超时：后台任务以超时失败并发送失败通知。
    let (_fixture, runner, service, launcher) =
        export_setup_recording(EXPORT_TASK_TIMEOUT + Duration::from_secs(1));
    runner.output(Some(0), EXPORT_LISTING);
    runner.output(Some(0), EXPORT_ARMOR);
    assert!(matches!(
        service.acquire_keys(None, "phone-endpoint-id").await,
        Err(PasswordError::ExportInProgress)
    ));

    tokio::time::sleep(EXPORT_TASK_TIMEOUT + Duration::from_secs(2)).await;
    let contents = wait_for_notifications(&launcher, 2).await;
    assert_eq!(contents[1].title, "密码密钥导出失败");
    let body = contents[1].body.as_deref().unwrap();
    assert!(body.contains("超时"));
    assert!(body.contains("时间："));
}
