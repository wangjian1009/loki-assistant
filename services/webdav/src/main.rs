mod storage;

use std::{
    collections::BTreeMap,
    fs, io,
    io::Write,
    net::{IpAddr, SocketAddr},
    os::unix::fs::PermissionsExt,
    path::Path,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Router,
    body::Body,
    extract::{Request as HttpRequest, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response as HttpResponse},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use cap_std::fs::Dir;
use dav_server::{DavHandler, memls::MemLs};
use http_body_util::BodyExt;
use iroh::{Endpoint, EndpointAddr, RelayUrl, SecretKey, endpoint::Connection};
use loki_webdav_protocol::{
    ALPN, Announcement, ConnectionInfo, Directory, Node, Request, Response, SERVICE_TYPE,
    controller_key, endpoint, inventory, open_dir, read_frame, revision, valid_name, valid_path,
    write_frame,
};
use notify::{RecursiveMode, Watcher};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use storage::Storage;
use tokio::{
    net::TcpListener,
    sync::{RwLock, Semaphore, watch},
    time::{Instant, timeout},
};
use tokio_util::io::ReaderStream;

#[derive(Clone)]
struct Collection {
    root: Arc<Dir>,
    hash: String,
    locks: Box<MemLs>,
    writes: Arc<tokio::sync::Mutex<()>>,
}

type Collections = BTreeMap<String, Collection>;

struct Server {
    root: Arc<Dir>,
    collections: RwLock<Collections>,
    changed: watch::Sender<()>,
    authentication: Semaphore,
    ready: AtomicBool,
}

fn password_hash(password: &str) -> Result<String> {
    let mut salt = [0; 16];
    getrandom::fill(&mut salt).map_err(io::Error::other)?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| anyhow::anyhow!("无法生成密码盐"))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| anyhow::anyhow!("无法处理目录密码"))
}

fn matches_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

fn collection(root: &Dir, name: &str, hash: String) -> Result<Collection> {
    ensure!(valid_name(name), "目录名无效");
    match root.create_dir(name) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    ensure!(root.symlink_metadata(name)?.is_dir(), "目录类型无效");
    Ok(Collection {
        root: Arc::new(root.open_dir(name)?),
        hash,
        locks: MemLs::new(),
        writes: Arc::new(tokio::sync::Mutex::new(())),
    })
}

impl Server {
    async fn configure(&self, directories: Vec<Directory>) -> Result<()> {
        ensure!(directories.len() <= 256, "目录数量超过上限");
        let mut names = std::collections::HashSet::new();
        for directory in &directories {
            ensure!(
                valid_name(&directory.name) && names.insert(&directory.name),
                "目录名无效或重复"
            );
            ensure!(
                (1..=1024).contains(&directory.password.len()),
                "目录密码长度无效"
            );
        }
        let mut state = self.collections.write().await;
        let previous = state.clone();
        let next = tokio::task::spawn_blocking({
            let root = self.root.clone();
            move || -> Result<_> {
                let mut next = Collections::new();
                for directory in directories {
                    let name = directory.name;
                    let item = match previous.get(&name) {
                        Some(item) => {
                            let mut item = item.clone();
                            if !matches_password(&item.hash, &directory.password) {
                                item.hash = password_hash(&directory.password)?;
                            }
                            item
                        }
                        None => collection(&root, &name, password_hash(&directory.password)?)?,
                    };
                    next.insert(name, item);
                }
                Ok(next)
            }
        })
        .await??;
        let changed = next.len() != state.len()
            || next
                .iter()
                .any(|(name, item)| state.get(name).is_none_or(|prior| prior.hash != item.hash));
        *state = next;
        self.ready.store(true, Ordering::Release);
        if changed {
            self.changed.send_replace(());
        }
        Ok(())
    }

    async fn update_directory(&self, directory: Directory, create: bool) -> Result<Response> {
        ensure!(
            valid_name(&directory.name) && (1..=1024).contains(&directory.password.len()),
            "目录名或密码长度无效"
        );
        let mut state = self.collections.write().await;
        let existing = state.get(&directory.name).cloned();
        if create {
            ensure!(existing.is_some() || state.len() < 256, "目录数量超过上限");
        } else {
            ensure!(existing.is_some(), "目录不存在");
        }
        let root = self.root.clone();
        let name = directory.name.clone();
        let item = tokio::task::spawn_blocking(move || {
            if let Some(mut item) = existing {
                if create {
                    ensure!(
                        matches_password(&item.hash, &directory.password),
                        "目录已存在"
                    );
                } else {
                    item.hash = password_hash(&directory.password)?;
                }
                Ok(item)
            } else {
                collection(&root, &name, password_hash(&directory.password)?)
            }
        })
        .await??;
        state.insert(directory.name, item);
        self.ready.store(true, Ordering::Release);
        self.changed.send_replace(());
        Ok(Response::Configured)
    }

    async fn authenticate(&self, name: &str, password: &str) -> Option<Collection> {
        if !self.ready.load(Ordering::Acquire) || password.is_empty() || password.len() > 1024 {
            return None;
        }
        let _permit = self.authentication.acquire().await.ok()?;
        let item = self.collections.read().await.get(name)?.clone();
        let candidate = password.to_owned();
        let hash = item.hash.clone();
        let valid = tokio::task::spawn_blocking(move || matches_password(&hash, &candidate))
            .await
            .ok()?;
        if !valid {
            return None;
        }
        self.current(name, &item).await.then_some(item)
    }

    async fn current(&self, name: &str, item: &Collection) -> bool {
        self.collections
            .read()
            .await
            .get(name)
            .is_some_and(|current| {
                Arc::ptr_eq(&current.root, &item.root) && current.hash == item.hash
            })
    }

    async fn watch(&self, name: &str, password: &str, since: Option<&str>) -> Result<Response> {
        let item = self
            .authenticate(name, password)
            .await
            .context("目录不存在或密码错误")?;
        let mut changes = self.changed.subscribe();
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            changes.borrow_and_update();
            ensure!(self.current(name, &item).await, "目录访问权限已变更");
            let root = item.root.clone();
            let entries = tokio::task::spawn_blocking(move || inventory(&root)).await??;
            let revision = revision(&entries)?;
            if Some(revision.as_str()) != since {
                ensure!(self.current(name, &item).await, "目录访问权限已变更");
                return Ok(Response::Snapshot { revision, entries });
            }
            if timeout(
                deadline.saturating_duration_since(Instant::now()),
                changes.changed(),
            )
            .await
            .is_err()
            {
                return Ok(Response::Unchanged);
            }
        }
    }
}

fn challenge() -> HttpResponse {
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            "Basic realm=\"Loki WebDAV\", charset=\"UTF-8\"",
        )],
    )
        .into_response()
}

async fn http_dav(State(server): State<Arc<Server>>, request: HttpRequest) -> HttpResponse {
    let Some(path) = request.uri().path().strip_prefix("/dav/") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let name = path.split('/').next().unwrap_or_default().to_owned();
    if !server.ready.load(Ordering::Acquire) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if !valid_name(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(authorization) = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
        .and_then(|(_, password)| STANDARD.decode(password).ok())
        .and_then(|data| String::from_utf8(data).ok())
    else {
        return challenge();
    };
    let Some((username, password)) = authorization.split_once(':') else {
        return challenge();
    };
    if username != name {
        return challenge();
    }
    let Some(item) = server.authenticate(&name, password).await else {
        return challenge();
    };
    serve_dav(&server, &name, &item, request).await
}

#[derive(Clone)]
struct EmptyDirectory;

async fn serve_dav(
    server: &Server,
    name: &str,
    item: &Collection,
    request: HttpRequest,
) -> HttpResponse {
    let method = request.method().as_str();
    if !matches!(
        method,
        "OPTIONS"
            | "PROPFIND"
            | "GET"
            | "HEAD"
            | "PUT"
            | "MKCOL"
            | "DELETE"
            | "COPY"
            | "MOVE"
            | "LOCK"
            | "UNLOCK"
    ) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if matches!(method, "DELETE" | "MOVE" | "COPY")
        && matches!(
            request.uri().path().strip_prefix(&format!("/dav/{name}")),
            Some("" | "/")
        )
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let write = !matches!(method, "OPTIONS" | "PROPFIND" | "GET" | "HEAD");
    let _guard = if write {
        Some(item.writes.lock().await)
    } else {
        None
    };
    if !server.current(name, item).await {
        return challenge();
    }

    let staged = Arc::new(Mutex::new(Vec::new()));
    let handler = DavHandler::builder()
        .strip_prefix(format!("/dav/{name}"))
        .filesystem(Box::new(Storage {
            root: item.root.clone(),
            atomic_put: request.method() == Method::PUT,
            empty_delete: request.extensions().get::<EmptyDirectory>().is_some(),
            staged: staged.clone(),
        }))
        .locksystem(item.locks.clone())
        .principal(name)
        .build_handler();
    let mut response = handler.handle(request).await;
    if response.status().is_success() && write {
        let pending = std::mem::take(&mut *staged.lock().expect("暂存锁应为可用状态"));
        let commit = tokio::task::spawn_blocking(move || {
            let mut etag = None;
            for entry in pending {
                etag = Some(entry.etag()?);
                entry.commit()?;
            }
            Ok::<_, io::Error>(etag)
        })
        .await;
        match commit {
            Ok(Ok(Some(etag))) => {
                response.headers_mut().insert(
                    header::ETAG,
                    header::HeaderValue::from_str(&etag).expect("SHA-256 ETag 只使用 ASCII"),
                );
                response.headers_mut().remove(header::LAST_MODIFIED);
            }
            Ok(Ok(None)) => {}
            _ => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
    if write {
        server.changed.send_replace(());
    }
    response.map(Body::new)
}

async fn stream(
    server: Arc<Server>,
    mut send: iroh::endpoint::SendStream,
    mut recv: iroh::endpoint::RecvStream,
) -> Result<()> {
    let request = timeout(Duration::from_secs(10), read_frame(&mut recv)).await??;
    let result = match request {
        Request::Configure(directories) => server
            .configure(directories)
            .await
            .map(|()| Response::Configured),
        Request::CreateDirectory(directory) => server.update_directory(directory, true).await,
        Request::SetPassword(directory) => server.update_directory(directory, false).await,
        Request::Watch {
            name,
            password,
            since,
        } => tokio::select! {
            result = server.watch(&name, &password, since.as_deref()) => result,
            _ = send.stopped() => return Ok(()),
        },
        Request::Dav {
            name,
            password,
            method,
            path,
            if_match,
            if_none_match,
            only_empty_directory,
        } => {
            let item = server.authenticate(&name, &password).await;
            if let Some(item) = item.filter(|_| {
                valid_path(&path) && matches!(method.as_str(), "GET" | "PUT" | "MKCOL" | "DELETE")
            }) {
                let empty_directory = only_empty_directory && method == "DELETE";
                let path = path
                    .split('/')
                    .map(|part| utf8_percent_encode(part, NON_ALPHANUMERIC).to_string())
                    .collect::<Vec<_>>()
                    .join("/");
                let mut builder = HttpRequest::builder()
                    .method(method.as_str())
                    .uri(format!("/dav/{name}/{path}"));
                if let Some(value) = if_match {
                    builder = builder.header(header::IF_MATCH, value);
                }
                if let Some(value) = if_none_match {
                    builder = builder.header(header::IF_NONE_MATCH, value);
                }
                if empty_directory {
                    builder = builder.extension(EmptyDirectory);
                }
                let request = builder.body(Body::from_stream(ReaderStream::new(recv)))?;
                let response = serve_dav(&server, &name, &item, request).await;
                write_frame(
                    &mut send,
                    &Response::Dav {
                        status: response.status().as_u16(),
                    },
                )
                .await?;
                let mut body = response.into_body();
                while let Some(frame) = body.frame().await {
                    if let Ok(data) = frame?.into_data() {
                        send.write_all(&data).await?;
                    }
                }
                send.finish()?;
                return Ok(());
            }
            bail_frame(&mut send, "目录、密码或文件请求无效").await?;
            return Ok(());
        }
    };
    let response = result.unwrap_or_else(|error| Response::Rejected {
        reason: error.to_string(),
    });
    write_frame(&mut send, &response).await?;
    send.finish()?;
    Ok(())
}

async fn bail_frame(send: &mut iroh::endpoint::SendStream, message: &str) -> Result<()> {
    write_frame(
        send,
        &Response::Rejected {
            reason: message.into(),
        },
    )
    .await?;
    send.finish()?;
    Ok(())
}

async fn connection(server: Arc<Server>, remote: Connection) {
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = tasks.join_next(), if !tasks.is_empty() => {}
            streams = remote.accept_bi(), if tasks.len() < 32 => {
                let Ok((send, recv)) = streams else { break; };
                tasks.spawn(stream(server.clone(), send, recv));
            }
        }
    }
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            a != 0
                && a < 224
                && !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !(a == 100 && (64..=127).contains(&b))
                && !(a == 198 && (b == 18 || b == 19))
                && !(a == 192 && b == 0 && c == 0)
        }
        IpAddr::V6(ip) => {
            ip.segments()[0] & 0xe000 == 0x2000
                && !(ip.segments()[0] == 0x2001 && ip.segments()[1] == 0x0db8)
        }
    }
}

async fn announce(
    endpoint: &Endpoint,
    controller: &EndpointAddr,
    token: &str,
    info: ConnectionInfo,
) -> Result<Connection> {
    let remote = endpoint.connect(controller.clone(), ALPN).await?;
    let (mut send, mut recv) = remote.open_bi().await?;
    let announcement = Announcement::new(
        &remote,
        token,
        Node {
            service_type: SERVICE_TYPE.to_owned(),
            node_id: endpoint.id(),
            connection: info,
        },
    )?;
    write_frame(&mut send, &announcement).await?;
    send.finish()?;
    ensure!(
        matches!(read_frame(&mut recv).await?, Response::Announced),
        "services 拒绝 WebDAV 上线声明"
    );
    Ok(remote)
}

async fn report_online(
    server: Arc<Server>,
    endpoint: Endpoint,
    controller: EndpointAddr,
    token: String,
    info: ConnectionInfo,
) {
    loop {
        if let Ok(Ok(remote)) = timeout(
            Duration::from_secs(15),
            announce(&endpoint, &controller, &token, info.clone()),
        )
        .await
        {
            eprintln!("已向 services 声明 WebDAV 节点上线");
            connection(server.clone(), remote).await;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn private_file(path: &Path) -> Result<fs::File> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "WebDAV 配置或身份必须是仅供服务账号读取的普通文件"
    );
    Ok(fs::File::open(path)?)
}

fn node_identity(store: &Path) -> Result<SecretKey> {
    let path = store.join("node.key");
    match private_file(&path) {
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            let key = SecretKey::generate();
            let mut staged = tempfile::NamedTempFile::new_in(store)?;
            staged.write_all(&key.to_bytes())?;
            staged.as_file().sync_all()?;
            match staged.persist_noclobber(&path) {
                Ok(_) => {
                    fs::File::open(store)?.sync_all()?;
                    Ok(key)
                }
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    read_identity(private_file(&path)?)
                }
                Err(error) => Err(error.into()),
            }
        }
        result => read_identity(result?),
    }
}

fn read_identity(mut file: fs::File) -> Result<SecretKey> {
    use io::Read;
    let mut key = [0; 32];
    file.read_exact(&mut key)?;
    ensure!(file.read(&mut [0])? == 0, "WebDAV 节点身份格式无效");
    Ok(SecretKey::from_bytes(&key))
}

fn read_relay(path: &Path) -> Result<(RelayUrl, String)> {
    use io::Read;
    let mut config = String::new();
    private_file(path)?
        .take(16 * 1024)
        .read_to_string(&mut config)?;
    let mut lines = config.lines();
    let relay = lines.next().context("缺少中转地址")?;
    let relay: RelayUrl = relay.parse().map_err(|_| anyhow::anyhow!("中转地址无效"))?;
    let token = lines.next().context("缺少中转令牌")?;
    ensure!(
        !token.trim().is_empty() && lines.next().is_none(),
        "中转配置格式无效"
    );
    Ok((relay, token.to_owned()))
}

fn watch_files(files: &Path, changed: watch::Sender<()>) -> Result<notify::RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher({
        move |event: notify::Result<notify::Event>| {
            use notify::event::{AccessKind, AccessMode, EventKind};
            let relevant = match event {
                Ok(event) => {
                    event.need_rescan()
                        || match event.kind {
                            EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
                            EventKind::Access(_) => false,
                            _ => true,
                        }
                }
                Err(_) => true,
            };
            if relevant {
                changed.send_replace(());
            }
        }
    })?;
    watcher.watch(files, RecursiveMode::Recursive)?;
    Ok(watcher)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let [config, store, address, extra @ ..] = args.as_slice() else {
        bail!("用法为 loki-webdav <中转配置文件> <数据目录> <回环监听地址> [公网 IP]");
    };
    ensure!(extra.len() <= 1, "公网 IP 最多指定一次");
    let advertised_ip = extra
        .first()
        .map(|value| -> Result<IpAddr> {
            let ip = value.to_str().context("公网 IP 无效")?.parse()?;
            ensure!(public_ip(ip), "请填写可路由的公网 IP");
            Ok(ip)
        })
        .transpose()?;
    let (relay, token) = read_relay(Path::new(config))?;
    let controller =
        EndpointAddr::new(controller_key(&relay, &token).public()).with_relay_url(relay.clone());
    let address: SocketAddr = address.to_str().context("监听地址无效")?.parse()?;
    ensure!(address.ip().is_loopback(), "WebDAV 必须监听回环地址");
    let store = PathBuf::from(store);
    let files = store.join("files");
    fs::create_dir_all(&files)?;
    let secret = node_identity(&store)?;
    let root = open_dir(&files)?;
    let changed = watch::channel(()).0;
    let _watcher = watch_files(&files, changed.clone())?;
    let server = Arc::new(Server {
        root: Arc::new(root),
        collections: RwLock::new(BTreeMap::new()),
        changed,
        authentication: Semaphore::new(4),
        ready: AtomicBool::new(false),
    });
    let endpoint = endpoint(secret, relay, &token, false).await?;
    let listener = TcpListener::bind(address).await?;
    let local_address = listener.local_addr()?;
    eprintln!("WebDAV 节点 {}，HTTP 监听 {}", endpoint.id(), local_address);
    let reporting = tokio::spawn(report_online(
        server.clone(),
        endpoint.clone(),
        controller,
        token,
        ConnectionInfo {
            public_ip: advertised_ip,
            port: local_address.port(),
        },
    ));
    let app = Router::new()
        .route(
            "/healthz",
            axum::routing::get(|| async { StatusCode::NO_CONTENT }),
        )
        .fallback(http_dav)
        .with_state(server);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let mut terminate =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("注册进程退出信号");
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
            endpoint.close().await;
        })
        .await?;
    reporting.abort();
    Ok(())
}

#[cfg(test)]
mod tests;
