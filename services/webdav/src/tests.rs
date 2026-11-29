use super::*;
use axum::body::to_bytes;
use loki_webdav_protocol::{Client, Entry};

fn fixture(directory: &Path) -> Arc<Server> {
    Arc::new(Server {
        root: Arc::new(open_dir(directory).unwrap()),
        collections: RwLock::new(BTreeMap::new()),
        changed: watch::channel(()).0,
        authentication: Semaphore::new(4),
        ready: AtomicBool::new(false),
    })
}

async fn request(
    server: &Arc<Server>,
    method: &str,
    uri: &str,
    user: &str,
    password: &str,
    body: &'static str,
) -> HttpResponse {
    let mut request = HttpRequest::builder().method(method).uri(uri).header(
        header::AUTHORIZATION,
        format!("Basic {}", STANDARD.encode(format!("{user}:{password}"))),
    );
    if method == "PROPFIND" {
        request = request.header("Depth", "1");
    }
    if method == "PUT" {
        request = request.header(header::CONTENT_LENGTH, body.len());
    }
    http_dav(
        State(server.clone()),
        request.body(Body::from(body)).unwrap(),
    )
    .await
}

#[tokio::test]
async fn runtime_directories_password_rotation_and_conditional_upload() {
    let temp = tempfile::tempdir().unwrap();
    let server = fixture(temp.path());
    server
        .configure(vec![
            Directory {
                name: "notes".into(),
                password: "one".into(),
            },
            Directory {
                name: "work".into(),
                password: "two".into(),
            },
        ])
        .await
        .unwrap();

    let target = "/dav/notes/%E7%AC%94%E8%AE%B0.txt";
    assert_eq!(
        request(&server, "PUT", target, "notes", "one", "hello")
            .await
            .status(),
        201
    );
    let body = request(&server, "GET", target, "notes", "one", "").await;
    assert_eq!(body.status(), 200);
    let tag = body.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(to_bytes(body.into_body(), 1024).await.unwrap(), "hello");

    let propfind = request(&server, "PROPFIND", "/dav/notes/", "notes", "one", "").await;
    assert_eq!(propfind.status(), 207);
    let listing = to_bytes(propfind.into_body(), 65536).await.unwrap();
    assert!(
        std::str::from_utf8(&listing)
            .unwrap()
            .contains(tag.trim_matches('"'))
    );
    assert_eq!(
        request(&server, "GET", target, "notes", "two", "")
            .await
            .status(),
        401
    );

    let short = HttpRequest::builder()
        .method("PUT")
        .uri(target)
        .header(
            header::AUTHORIZATION,
            format!("Basic {}", STANDARD.encode("notes:one")),
        )
        .header(header::CONTENT_LENGTH, "9")
        .header(header::IF_MATCH, tag)
        .body(Body::from("short"))
        .unwrap();
    assert_eq!(http_dav(State(server.clone()), short).await.status(), 400);
    assert_eq!(
        fs::read_to_string(temp.path().join("notes/笔记.txt")).unwrap(),
        "hello"
    );

    server
        .configure(vec![Directory {
            name: "notes".into(),
            password: "new".into(),
        }])
        .await
        .unwrap();
    assert_eq!(
        request(&server, "GET", target, "notes", "one", "")
            .await
            .status(),
        401
    );
    assert_eq!(
        request(&server, "GET", target, "notes", "new", "")
            .await
            .status(),
        200
    );
    assert_eq!(
        request(&server, "PROPFIND", "/dav/work/", "work", "two", "")
            .await
            .status(),
        401
    );
    assert!(
        server.collections.read().await["notes"]
            .hash
            .starts_with("$argon2id$")
    );
    assert!(!temp.path().join("directories.json").exists());
    assert!(temp.path().join("work").is_dir());
}

#[tokio::test]
async fn iroh_controls_node_and_reports_external_changes() {
    let temp = tempfile::tempdir().unwrap();
    let server = fixture(temp.path());
    let controller = Endpoint::builder(iroh::endpoint::presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let node = Endpoint::builder(iroh::endpoint::presets::Minimal)
        .bind()
        .await
        .unwrap();
    assert_eq!(
        request(&server, "GET", "/dav/notes/a", "notes", "test", "")
            .await
            .status(),
        503
    );
    let token = "test-relay-token";
    let socket = controller
        .bound_sockets()
        .into_iter()
        .find(|socket| socket.ip().is_loopback())
        .unwrap();
    let addr = EndpointAddr::new(controller.id()).with_ip_addr(socket);
    let test_node = node.clone();
    let outbound = tokio::spawn(async move {
        announce(
            &test_node,
            &addr,
            token,
            ConnectionInfo {
                public_ip: Some("8.8.8.8".parse().unwrap()),
                port: 47322,
            },
        )
        .await
        .unwrap()
    });
    let remote = timeout(Duration::from_secs(8), async {
        controller.accept().await.unwrap().await.unwrap()
    })
    .await
    .unwrap();
    let (mut send, mut recv) = remote.accept_bi().await.unwrap();
    let declaration: Announcement = read_frame(&mut recv).await.unwrap();
    assert!(announcement_mac_rejects_wrong_token(&remote, &declaration));
    let declaration = declaration.verify(&remote, token).unwrap();
    assert_eq!(declaration.connection.port, 47322);
    assert_eq!(declaration.node_id, remote.remote_id());
    write_frame(&mut send, &Response::Announced).await.unwrap();
    send.finish().unwrap();
    let outbound = outbound.await.unwrap();
    let listener = tokio::spawn(connection(server.clone(), outbound));
    let client = Client::new(remote);
    let directory = |password: &str| Directory {
        name: "notes".into(),
        password: password.into(),
    };
    client.create_directory(directory("initial")).await.unwrap();
    client.set_password(directory("test")).await.unwrap();
    assert!(client.watch("notes", "initial", None).await.is_err());
    client.configure(vec![directory("test")]).await.unwrap();

    let (revision, entries) = client.watch("notes", "test", None).await.unwrap().unwrap();
    assert!(entries.is_empty());
    let _watcher = watch_files(temp.path(), server.changed.clone()).unwrap();
    let (updated, ()) = tokio::join!(client.watch("notes", "test", Some(revision)), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        fs::write(temp.path().join("notes/external.txt"), "external").unwrap();
    },);
    let (_, entries) = updated.unwrap().unwrap();
    let Some(Entry::File(digest)) = entries.get("external.txt") else {
        panic!("缺少外部文件");
    };
    let (status, mut body) = client
        .dav(
            Request::Dav {
                name: "notes".into(),
                password: "test".into(),
                method: "GET".into(),
                path: "external.txt".into(),
                if_match: Some(format!("\"{digest}\"")),
                if_none_match: None,
                only_empty_directory: false,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(status, 200);
    let data = body.read_to_end(1024).await.unwrap();
    assert_eq!(data, b"external");
    controller.close().await;
    listener.abort();
}

fn announcement_mac_rejects_wrong_token(
    connection: &Connection,
    announcement: &Announcement,
) -> bool {
    Announcement {
        node: announcement.node.clone(),
        proof: announcement.proof,
    }
    .verify(connection, "wrong-token")
    .is_err()
}

#[test]
fn node_uses_the_same_private_identity_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let first = node_identity(directory.path()).unwrap().public();
    let next = node_identity(directory.path()).unwrap().public();
    assert_eq!(first, next);
    assert_eq!(
        fs::metadata(directory.path().join("node.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600,
    );
}
