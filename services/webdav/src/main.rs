mod locks;
mod protocol;
mod storage;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    io::Write,
    net::{IpAddr, SocketAddr},
    os::unix::fs::PermissionsExt,
    path::Path,
    path::PathBuf,
    sync::Arc,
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
use dav_server::DavHandler;
use futures_util::{StreamExt, stream::unfold};
use iroh::{
    Endpoint, EndpointAddr, RelayUrl, SecretKey,
    endpoint::{Connection, SendStream},
};
use locks::Locks;
use notify::{RecursiveMode, Watcher};
use protocol::{
    ALPN, Announcement, ConnectionInfo, Directory, DirectoryChanged, Node, Request, Response,
    SERVICE_TYPE, controller_key, endpoint, open_dir, read_frame, valid_name, write_frame,
};
use storage::{Staged, Storage};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, mpsc, oneshot, watch},
    time::timeout,
};

#[derive(Clone)]
struct Collection {
    root: Arc<Dir>,
    hash: String,
    locks: Locks,
    writes: mpsc::Sender<WriteRequest>,
    _watcher: Arc<notify::RecommendedWatcher>,
}

enum ChangeRequest {
    Changed(String),
    Take(oneshot::Sender<BTreeSet<String>>),
}

fn queue_change(changes: &mpsc::UnboundedSender<ChangeRequest>, name: &str) {
    let _ = changes.send(ChangeRequest::Changed(name.to_owned()));
}

async fn collect_changes(
    mut requests: mpsc::UnboundedReceiver<ChangeRequest>,
    changed: watch::Sender<()>,
) {
    let mut pending = BTreeSet::new();
    while let Some(request) = requests.recv().await {
        match request {
            ChangeRequest::Changed(name) => {
                if pending.insert(name) {
                    changed.send_replace(());
                }
            }
            ChangeRequest::Take(reply) => {
                if let Err(names) = reply.send(std::mem::take(&mut pending)) {
                    pending = names;
                }
            }
        }
    }
}

fn watch_directory(
    path: &Path,
    name: &str,
    changed: mpsc::UnboundedSender<ChangeRequest>,
) -> Result<notify::RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher({
        let name = name.to_owned();
        move |event: notify::Result<notify::Event>| {
            use notify::event::{AccessKind, AccessMode, EventKind, MetadataKind, ModifyKind};
            let relevant = match event {
                Ok(event) => {
                    event.need_rescan()
                        || (match event.kind {
                            EventKind::Access(kind) => kind == AccessKind::Close(AccessMode::Write),
                            EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)) => {
                                false
                            }
                            _ => true,
                        } && (event.paths.is_empty()
                            || event.paths.iter().any(|path| {
                                path.file_name().is_none_or(|name| {
                                    !name.to_string_lossy().starts_with(".loki-webdav-")
                                })
                            })))
                }
                Err(_) => true,
            };
            if relevant {
                queue_change(&changed, &name);
            }
        }
    })?;
    watcher.watch(path, RecursiveMode::Recursive)?;
    Ok(watcher)
}

type Collections = BTreeMap<String, Collection>;

struct Server {
    collections: mpsc::Sender<CollectionRequest>,
    authentication: Semaphore,
    ready: watch::Receiver<bool>,
    changes: mpsc::UnboundedSender<ChangeRequest>,
    changed: watch::Receiver<()>,
}

struct Registry {
    root: Arc<Dir>,
    files: PathBuf,
    collections: Collections,
    writers: BTreeMap<String, mpsc::WeakSender<WriteRequest>>,
    changes: mpsc::UnboundedSender<ChangeRequest>,
}

enum CollectionRequest {
    Configure(Vec<Directory>, oneshot::Sender<Result<()>>),
    Update(Directory, bool, oneshot::Sender<Result<Response>>),
    Lookup(String, oneshot::Sender<Option<Collection>>),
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

fn collection(
    root: &Dir,
    files: &Path,
    name: &str,
    hash: String,
    changes: mpsc::UnboundedSender<ChangeRequest>,
    writes: Option<mpsc::Sender<WriteRequest>>,
) -> Result<Collection> {
    ensure!(valid_name(name), "目录名无效");
    match root.create_dir(name) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    ensure!(root.symlink_metadata(name)?.is_dir(), "目录类型无效");
    let watcher = watch_directory(&files.join(name), name, changes)?;
    Ok(Collection {
        root: Arc::new(root.open_dir(name)?),
        hash,
        locks: Locks::start(),
        writes: writes.unwrap_or_else(start_writer),
        _watcher: Arc::new(watcher),
    })
}

fn start_writer() -> mpsc::Sender<WriteRequest> {
    let (writes, mut requests) = mpsc::channel::<WriteRequest>(32);
    tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            request.run().await;
        }
    });
    writes
}

impl Registry {
    async fn run(
        mut self,
        mut requests: mpsc::Receiver<CollectionRequest>,
        ready: watch::Sender<bool>,
    ) {
        while let Some(request) = requests.recv().await {
            match request {
                CollectionRequest::Configure(directories, reply) => {
                    let result = self.configure(directories).await;
                    if result.is_ok() {
                        ready.send_replace(true);
                    }
                    let _ = reply.send(result);
                }
                CollectionRequest::Update(directory, create, reply) => {
                    let result = self.update_directory(directory, create).await;
                    if result.is_ok() {
                        ready.send_replace(true);
                    }
                    let _ = reply.send(result);
                }
                CollectionRequest::Lookup(name, reply) => {
                    let _ = reply.send(self.collections.get(&name).cloned());
                }
            }
        }
    }

    async fn configure(&mut self, directories: Vec<Directory>) -> Result<()> {
        let previous = self.collections.clone();
        let writers = self.writers.clone();
        let next = tokio::task::spawn_blocking({
            let root = self.root.clone();
            let files = self.files.clone();
            let changes = self.changes.clone();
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
                        None => collection(
                            &root,
                            &files,
                            &name,
                            password_hash(&directory.password)?,
                            changes.clone(),
                            writers.get(&name).and_then(mpsc::WeakSender::upgrade),
                        )?,
                    };
                    next.insert(name, item);
                }
                Ok(next)
            }
        })
        .await??;
        self.collections = next;
        self.writers.retain(|_, writes| writes.strong_count() > 0);
        self.writers.extend(
            self.collections
                .iter()
                .map(|(name, item)| (name.clone(), item.writes.downgrade())),
        );
        Ok(())
    }

    async fn update_directory(&mut self, directory: Directory, create: bool) -> Result<Response> {
        let existing = self.collections.get(&directory.name).cloned();
        if create {
            ensure!(
                existing.is_some() || self.collections.len() < 256,
                "目录数量超过上限"
            );
        } else {
            ensure!(existing.is_some(), "目录不存在");
        }
        let root = self.root.clone();
        let files = self.files.clone();
        let changes = self.changes.clone();
        let name = directory.name.clone();
        let writes = self.writers.get(&name).and_then(mpsc::WeakSender::upgrade);
        let item = tokio::task::spawn_blocking(move || {
            if let Some(mut item) = existing {
                if create {
                    ensure!(
                        matches_password(&item.hash, &directory.password),
                        "目录已存在"
                    );
                } else if !matches_password(&item.hash, &directory.password) {
                    item.hash = password_hash(&directory.password)?;
                }
                Ok(item)
            } else {
                collection(
                    &root,
                    &files,
                    &name,
                    password_hash(&directory.password)?,
                    changes,
                    writes,
                )
            }
        })
        .await??;
        self.writers.retain(|_, writes| writes.strong_count() > 0);
        self.writers
            .insert(directory.name.clone(), item.writes.downgrade());
        self.collections.insert(directory.name, item);
        Ok(Response::Configured)
    }
}

impl Server {
    fn new(root: Dir, files: PathBuf) -> Self {
        let (changes, change_requests) = mpsc::unbounded_channel();
        let (wake, changed) = watch::channel(());
        tokio::spawn(collect_changes(change_requests, wake));

        let (collections, requests) = mpsc::channel(32);
        let (publish_ready, ready) = watch::channel(false);
        let registry = Registry {
            root: Arc::new(root),
            files,
            collections: BTreeMap::new(),
            writers: BTreeMap::new(),
            changes: changes.clone(),
        };
        tokio::spawn(registry.run(requests, publish_ready));
        Self {
            collections,
            authentication: Semaphore::new(4),
            ready,
            changes,
            changed,
        }
    }

    async fn configure(&self, directories: Vec<Directory>) -> Result<()> {
        ensure!(directories.len() <= 256, "目录数量超过上限");
        let mut names = BTreeSet::new();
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
        let (reply, result) = oneshot::channel();
        self.collections
            .send(CollectionRequest::Configure(directories, reply))
            .await
            .map_err(|_| anyhow::anyhow!("目录配置任务已停止"))?;
        result.await.context("目录配置任务已停止")?
    }

    async fn update_directory(&self, directory: Directory, create: bool) -> Result<Response> {
        ensure!(
            valid_name(&directory.name) && (1..=1024).contains(&directory.password.len()),
            "目录名或密码长度无效"
        );
        let (reply, result) = oneshot::channel();
        self.collections
            .send(CollectionRequest::Update(directory, create, reply))
            .await
            .map_err(|_| anyhow::anyhow!("目录配置任务已停止"))?;
        result.await.context("目录配置任务已停止")?
    }

    async fn lookup(&self, name: &str) -> Option<Collection> {
        let (reply, result) = oneshot::channel();
        self.collections
            .send(CollectionRequest::Lookup(name.to_owned(), reply))
            .await
            .ok()?;
        result.await.ok()?
    }

    async fn authenticate(&self, name: &str, password: &str) -> Option<Collection> {
        if !*self.ready.borrow() || password.is_empty() || password.len() > 1024 {
            return None;
        }
        let _permit = self.authentication.acquire().await.ok()?;
        let item = self.lookup(name).await?;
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
        self.lookup(name).await.is_some_and(|current| {
            Arc::ptr_eq(&current.root, &item.root) && current.hash == item.hash
        })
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
    if !*server.ready.borrow() {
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
    serve_dav(server, name, item, request).await
}

async fn serve_dav(
    server: Arc<Server>,
    name: String,
    item: Collection,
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
    let empty_delete = match request.headers().get("x-loki-only-empty-directory") {
        Some(value) if method == "DELETE" && value == "1" => true,
        Some(_) => return StatusCode::BAD_REQUEST.into_response(),
        None => false,
    };
    if matches!(method, "DELETE" | "MOVE" | "COPY")
        && matches!(
            request.uri().path().strip_prefix(&format!("/dav/{name}")),
            Some("" | "/")
        )
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let write = !matches!(method, "OPTIONS" | "PROPFIND" | "GET" | "HEAD");
    let changes_files = matches!(method, "PUT" | "MKCOL" | "DELETE" | "COPY" | "MOVE");
    if write {
        let writes = item.writes.clone();
        let (reply, response) = oneshot::channel();
        if writes
            .send(WriteRequest {
                server,
                name,
                item,
                request,
                empty_delete,
                changes_files,
                reply,
            })
            .await
            .is_err()
        {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return response
            .await
            .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response());
    }
    prepare_dav(&server, &name, &item, request, empty_delete)
        .await
        .0
}

async fn prepare_dav(
    server: &Server,
    name: &str,
    item: &Collection,
    request: HttpRequest,
    empty_delete: bool,
) -> (HttpResponse, mpsc::UnboundedReceiver<Staged>) {
    let (staged, pending) = mpsc::unbounded_channel();
    if !server.current(name, item).await {
        return (challenge(), pending);
    }
    let handler = DavHandler::builder()
        .strip_prefix(format!("/dav/{name}"))
        .filesystem(Box::new(Storage {
            root: item.root.clone(),
            atomic_put: request.method() == Method::PUT,
            empty_delete,
            staged,
        }))
        .locksystem(Box::new(item.locks.clone()))
        .principal(name)
        .build_handler();
    (handler.handle(request).await.map(Body::new), pending)
}

struct WriteRequest {
    server: Arc<Server>,
    name: String,
    item: Collection,
    request: HttpRequest,
    empty_delete: bool,
    changes_files: bool,
    reply: oneshot::Sender<HttpResponse>,
}

impl WriteRequest {
    async fn run(mut self) {
        let (response, pending) = tokio::select! {
            biased;
            _ = self.reply.closed() => return,
            response = prepare_dav(&self.server, &self.name, &self.item, self.request, self.empty_delete) => response,
        };
        if !response.status().is_success() {
            let _ = self.reply.send(response);
            return;
        }
        let response = commit_upload(response, pending).await;
        let changed = self.changes_files && response.status().is_success();
        if response.status() == StatusCode::MULTI_STATUS {
            // 递归操作会在生成多状态响应体时继续修改文件。
            send_multistatus(response, self.reply).await;
            if changed {
                queue_change(&self.server.changes, &self.name);
            }
        } else {
            if changed {
                queue_change(&self.server.changes, &self.name);
            }
            let _ = self.reply.send(response);
        }
    }
}

async fn send_multistatus(response: HttpResponse, reply: oneshot::Sender<HttpResponse>) {
    let (head, body) = response.into_parts();
    let (chunks, received) = mpsc::channel(1);
    let forwarded = Body::from_stream(unfold(received, |mut received| async {
        received.recv().await.map(|chunk| (chunk, received))
    }));
    if reply
        .send(HttpResponse::from_parts(head, forwarded))
        .is_err()
    {
        return;
    }
    let mut body = body.into_data_stream();
    loop {
        let chunk = tokio::select! {
            biased;
            _ = chunks.closed() => return,
            chunk = body.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        if chunks.send(chunk).await.is_err() {
            break;
        }
    }
}

async fn commit_upload(
    mut response: HttpResponse,
    mut staged: mpsc::UnboundedReceiver<Staged>,
) -> HttpResponse {
    let mut pending = Vec::new();
    while let Ok(entry) = staged.try_recv() {
        pending.push(entry);
    }
    if !pending.is_empty() {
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
    response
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
    };
    let response = result.unwrap_or_else(|error| Response::Rejected {
        reason: error.to_string(),
    });
    write_frame(&mut send, &response).await?;
    send.finish()?;
    Ok(())
}

async fn report_changes(server: &Server, mut send: SendStream) -> Result<()> {
    let mut changes = server.changed.clone();
    loop {
        let (reply, pending) = oneshot::channel();
        server
            .changes
            .send(ChangeRequest::Take(reply))
            .map_err(|_| anyhow::anyhow!("变更通知任务已停止"))?;
        for name in pending.await? {
            if server.lookup(&name).await.is_some() {
                let report = DirectoryChanged { name };
                timeout(Duration::from_secs(10), write_frame(&mut send, &report)).await??;
            }
        }
        tokio::select! {
            closed = send.stopped() => {
                closed?;
                bail!("WebDAV 节点上报流已结束");
            }
            changed = changes.changed() => changed?,
        }
    }
}

async fn connection(server: Arc<Server>, remote: Connection, announcements: SendStream) {
    let mut tasks = tokio::task::JoinSet::new();
    let reports = report_changes(&server, announcements);
    tokio::pin!(reports);
    loop {
        tokio::select! {
            _ = &mut reports => {
                remote.close(0_u32.into(), b"announcement stream ended");
                break;
            }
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
) -> Result<(Connection, SendStream)> {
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
    ensure!(
        matches!(read_frame(&mut recv).await?, Response::Announced),
        "services 拒绝 WebDAV 上线声明"
    );
    Ok((remote, send))
}

async fn report_online(
    server: Arc<Server>,
    endpoint: Endpoint,
    controller: EndpointAddr,
    token: String,
    info: ConnectionInfo,
) {
    loop {
        if let Ok(Ok((remote, announcements))) = timeout(
            Duration::from_secs(15),
            announce(&endpoint, &controller, &token, info.clone()),
        )
        .await
        {
            eprintln!("已向 services 声明 WebDAV 节点上线");
            connection(server.clone(), remote, announcements).await;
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
    let server = Arc::new(Server::new(root, files));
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
