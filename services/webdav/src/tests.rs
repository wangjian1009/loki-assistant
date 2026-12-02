use super::*;
use axum::body::to_bytes;
use loki_webdav_protocol::Client;

fn fixture(directory: &Path) -> Arc<Server> {
    Arc::new(Server::new(
        open_dir(directory).unwrap(),
        directory.to_path_buf(),
    ))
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
    assert_eq!(
        tag,
        "\"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824\""
    );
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
    let credentials = format!("Basic {}", STANDARD.encode("notes:one"));
    let conflicting_upload = HttpRequest::builder()
        .method(Method::PUT)
        .uri(target)
        .header(header::AUTHORIZATION, &credentials)
        .header(header::IF_NONE_MATCH, "*")
        .header(header::CONTENT_LENGTH, "5")
        .body(Body::from("other"))
        .unwrap();
    assert_eq!(
        http_dav(State(server.clone()), conflicting_upload)
            .await
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    let conflicting_delete = HttpRequest::builder()
        .method(Method::DELETE)
        .uri(target)
        .header(header::AUTHORIZATION, &credentials)
        .header(header::IF_MATCH, "\"outdated-tag\"")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        http_dav(State(server.clone()), conflicting_delete)
            .await
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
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
        server
            .lookup("notes")
            .await
            .unwrap()
            .hash
            .starts_with("$argon2id$")
    );
    assert!(!temp.path().join("directories.json").exists());
    assert!(temp.path().join("work").is_dir());
}

#[tokio::test]
async fn queued_writes_recheck_credentials_without_blocking_other_directories() {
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

    let (entered, writing) = oneshot::channel();
    let (release, resume) = oneshot::channel();
    let body = Body::from_stream(futures_util::stream::once(async move {
        entered.send(()).unwrap();
        resume.await.unwrap();
        Ok::<_, io::Error>(bytes::Bytes::from_static(b"one"))
    }));
    let upload = |path: &str, body: Body| {
        HttpRequest::builder()
            .method(Method::PUT)
            .uri(path)
            .header(header::CONTENT_LENGTH, "3")
            .body(body)
            .unwrap()
    };
    let notes = server.lookup("notes").await.unwrap();
    let first = tokio::spawn(serve_dav(
        server.clone(),
        "notes".into(),
        notes.clone(),
        upload("/dav/notes/first", body),
    ));
    timeout(Duration::from_secs(5), writing)
        .await
        .unwrap()
        .unwrap();

    let queued = serve_dav(
        server.clone(),
        "notes".into(),
        notes,
        upload("/dav/notes/queued", Body::from("two")),
    );
    tokio::pin!(queued);
    assert!(futures_util::poll!(&mut queued).is_pending());
    let work = server.lookup("work").await.unwrap();
    let independent = serve_dav(
        server.clone(),
        "work".into(),
        work,
        upload("/dav/work/independent", Body::from("two")),
    );
    assert_eq!(
        timeout(Duration::from_secs(5), independent)
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    server
        .update_directory(
            Directory {
                name: "notes".into(),
                password: "new".into(),
            },
            false,
        )
        .await
        .unwrap();
    release.send(()).unwrap();
    assert_eq!(first.await.unwrap().status(), StatusCode::CREATED);
    assert_eq!(queued.await.status(), StatusCode::UNAUTHORIZED);
    assert!(!temp.path().join("notes/queued").exists());
}

#[tokio::test]
async fn dav_locks_are_visible_to_later_requests() {
    let temp = tempfile::tempdir().unwrap();
    let server = fixture(temp.path());
    server
        .configure(vec![Directory {
            name: "notes".into(),
            password: "test".into(),
        }])
        .await
        .unwrap();
    let path = "/dav/notes/example.txt";
    assert_eq!(
        request(&server, "PUT", path, "notes", "test", "first")
            .await
            .status(),
        StatusCode::CREATED
    );
    let lock = request(
        &server,
        "LOCK",
        path,
        "notes",
        "test",
        "<lockinfo xmlns=\"DAV:\"><lockscope><exclusive/></lockscope><locktype><write/></locktype></lockinfo>",
    ).await;
    assert_eq!(lock.status(), StatusCode::OK);
    let token = lock.headers().get("lock-token").unwrap();
    assert_eq!(
        request(&server, "PUT", path, "notes", "test", "second")
            .await
            .status(),
        StatusCode::LOCKED
    );
    let unlock = HttpRequest::builder()
        .method("UNLOCK")
        .uri(path)
        .header(
            header::AUTHORIZATION,
            format!("Basic {}", STANDARD.encode("notes:test")),
        )
        .header("lock-token", token)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        http_dav(State(server.clone()), unlock).await.status(),
        StatusCode::NO_CONTENT
    );
    assert!(
        request(&server, "PUT", path, "notes", "test", "second")
            .await
            .status()
            .is_success()
    );
}

#[tokio::test]
async fn webdav_lists_each_level_and_deletes_only_empty_directories_on_request() {
    let temp = tempfile::tempdir().unwrap();
    let server = fixture(temp.path());
    server
        .configure(vec![Directory {
            name: "notes".into(),
            password: "test".into(),
        }])
        .await
        .unwrap();
    let folder = temp.path().join("notes/folder");
    fs::create_dir(&folder).unwrap();
    let child = folder.join("child.txt");
    fs::write(&child, "hello").unwrap();
    let list = async |path: &str| {
        let response = request(&server, "PROPFIND", path, "notes", "test", "").await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        String::from_utf8(
            to_bytes(response.into_body(), 65536)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    let root = list("/dav/notes/").await;
    assert!(root.contains("/dav/notes/folder/"));
    assert!(!root.contains("child.txt"));
    let nested = list("/dav/notes/folder/").await;
    assert!(nested.contains("/dav/notes/folder/child.txt"));
    assert!(nested.contains("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"));

    let delete = async |uri: &str, empty_only: &str| {
        let request = HttpRequest::builder()
            .method(Method::DELETE)
            .uri(uri)
            .header(
                header::AUTHORIZATION,
                format!("Basic {}", STANDARD.encode("notes:test")),
            )
            .header("x-loki-only-empty-directory", empty_only)
            .body(Body::empty())
            .unwrap();
        http_dav(State(server.clone()), request).await.status()
    };
    assert!(!delete("/dav/notes/folder/", "1").await.is_success());
    assert_eq!(
        delete("/dav/notes/folder/", "0").await,
        StatusCode::BAD_REQUEST
    );
    assert!(
        !delete("/dav/notes/folder/child.txt", "1")
            .await
            .is_success()
    );
    assert_eq!(fs::read_to_string(&child).unwrap(), "hello");
    fs::remove_file(child).unwrap();
    assert!(delete("/dav/notes/folder/", "1").await.is_success());
    assert!(!folder.exists());
}

#[tokio::test]
async fn iroh_configures_node_and_reports_http_and_disk_changes() {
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
    let (outbound, announcements) = outbound.await.unwrap();
    let listener = tokio::spawn(connection(server.clone(), outbound, announcements));
    let client = Client::new(remote);
    let directory = |password: &str| Directory {
        name: "notes".into(),
        password: password.into(),
    };
    client.create_directory(directory("initial")).await.unwrap();
    client.set_password(directory("test")).await.unwrap();
    client
        .configure(vec![
            directory("test"),
            Directory {
                name: "other".into(),
                password: "other".into(),
            },
        ])
        .await
        .unwrap();

    let notes = temp.path().join("notes");
    fs::create_dir(notes.join("folder")).unwrap();
    fs::write(notes.join("folder/external.txt"), "external").unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            let from_disk: DirectoryChanged = read_frame(&mut recv).await.unwrap();
            if from_disk.name == "notes" {
                break;
            }
            assert_eq!(from_disk.name, "other");
        }
    })
    .await
    .unwrap();
    assert_eq!(
        request(
            &server,
            "GET",
            "/dav/notes/folder/external.txt",
            "notes",
            "initial",
            ""
        )
        .await
        .status(),
        401
    );
    let response = request(
        &server,
        "GET",
        "/dav/notes/folder/external.txt",
        "notes",
        "test",
        "",
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        to_bytes(response.into_body(), 1024).await.unwrap(),
        "external"
    );
    assert!(
        request(
            &server,
            "PUT",
            "/dav/other/file.txt",
            "other",
            "other",
            "webdav"
        )
        .await
        .status()
        .is_success()
    );
    timeout(Duration::from_secs(5), async {
        loop {
            let report: DirectoryChanged = read_frame(&mut recv).await.unwrap();
            if report.name == "other" {
                break;
            }
            assert_eq!(report.name, "notes");
        }
    })
    .await
    .unwrap();
    assert!(
        !request(
            &server,
            "GET",
            "/dav/other/.loki-webdav-events",
            "other",
            "other",
            ""
        )
        .await
        .status()
        .is_success()
    );
    controller.close().await;
    listener.await.unwrap();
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
