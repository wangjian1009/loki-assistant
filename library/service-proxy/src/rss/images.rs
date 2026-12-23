//! 阅读窗口内按需下载图标和缩略图。独立 HTTP 客户端不使用电脑绑定凭据。
use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{FutureExt, future::BoxFuture, stream::FuturesUnordered};
use reqwest::{Client, Url};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use tokio::sync::{Semaphore, oneshot};

use super::RssEntrySummary;

pub(super) type Reply = oneshot::Sender<Option<String>>;
const ICON_TTL: Duration = Duration::from_secs(7 * 86400);
const ICON_CACHE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    url: Url,
    icon: bool,
}

pub(super) struct Completed {
    key: Key,
    path: Option<String>,
    stale: bool,
}

enum Image {
    Pending(Vec<Reply>),
    Ready(Option<String>),
}

pub(super) struct Images {
    directory: Option<TempDir>,
    client: Option<Client>,
    slots: Arc<Semaphore>,
    icons: Option<PathBuf>,
    cache: HashMap<Key, Image>,
    pub jobs: FuturesUnordered<BoxFuture<'static, Completed>>,
}

fn address(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

pub(super) fn thumbnail(entry: &RssEntrySummary) -> Option<Url> {
    address(entry.thumbnail.as_deref()?)
}

pub(super) fn icon(entry: &RssEntrySummary) -> Option<Url> {
    let mut site = address(&entry.feed_id).or_else(|| address(entry.link.as_deref()?))?;
    site.set_path("/favicon.ico");
    site.set_query(None);
    site.set_fragment(None);
    Some(site)
}

impl Images {
    pub fn new(directory: Option<&Path>) -> Self {
        let icons = directory.map(|dir| dir.join("rss-icons"));
        if let Some(dir) = icons.clone() {
            tokio::task::spawn_blocking(move || trim_icons(&dir, ICON_CACHE_BYTES));
        }
        let tls = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::ring::default_provider().into(),
        )
        .with_safe_default_protocol_versions()
        .expect("支持默认 TLS 协议")
        .with_root_certificates(rustls::RootCertStore::from_iter(
            webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
        ))
        .with_no_client_auth();
        Self {
            icons,
            directory: tempfile::Builder::new()
                .prefix("rss-")
                .tempdir_in(
                    directory
                        .map(Path::to_owned)
                        .unwrap_or_else(std::env::temp_dir),
                )
                .ok(),
            client: Client::builder()
                .tls_backend_preconfigured(tls)
                .timeout(Duration::from_secs(12))
                .redirect(reqwest::redirect::Policy::limited(4))
                .referer(false)
                .build()
                .ok(),
            slots: Arc::new(Semaphore::new(4)),
            cache: HashMap::new(),
            jobs: FuturesUnordered::new(),
        }
    }

    pub fn request(&mut self, url: Url, icon: bool, reply: Reply) {
        let key = Key { url, icon };
        match self.cache.get_mut(&key) {
            Some(Image::Ready(path)) => {
                let _ = reply.send(path.clone());
            }
            Some(Image::Pending(waiting)) => waiting.push(reply),
            None => {
                self.cache.insert(key.clone(), Image::Pending(vec![reply]));
                self.load(key, false);
            }
        }
    }

    fn load(&mut self, key: Key, refresh: bool) {
        let Some(dir) = &self.directory else {
            self.cache.remove(&key);
            return;
        };
        let path = dir.path().join(uuid::Uuid::new_v4().to_string());
        let icon = self.icons.as_ref().filter(|_| key.icon).map(|dir| {
            let digest = Sha256::digest(key.url.as_str().as_bytes());
            dir.join(URL_SAFE_NO_PAD.encode(digest))
                .with_extension("cache")
        });
        let client = self.client.clone();
        let slots = self.slots.clone();
        self.jobs.push(
            async move {
                // 命中磁盘时无需等待网络下载名额。过期图标先交给界面，再异步更新。
                if !refresh && let Some(file) = icon.clone() {
                    let target = path.clone();
                    if let Ok(Some((local, stale))) =
                        tokio::task::spawn_blocking(move || cached_icon(&file, &target)).await
                    {
                        return Completed {
                            key,
                            path: Some(local),
                            stale,
                        };
                    }
                }
                let _slot = slots.acquire().await;
                let path = match client {
                    Some(client) => download(&client, &key.url, &path).await,
                    None => None,
                };
                if let (Some(file), Some(local)) = (icon, path.clone()) {
                    let _ =
                        tokio::task::spawn_blocking(move || save_icon(&file, Path::new(&local)))
                            .await;
                }
                Completed {
                    key,
                    path,
                    stale: false,
                }
            }
            .boxed(),
        );
    }

    pub fn finish(&mut self, Completed { key, path, stale }: Completed) {
        if let Some(image) = self.cache.get_mut(&key) {
            // 后台下载失败时保留已展示的旧图标。
            if matches!(image, Image::Ready(_)) && path.is_none() {
                return;
            }
            if let Image::Pending(waiting) = std::mem::replace(image, Image::Ready(path.clone())) {
                for reply in waiting {
                    let _ = reply.send(path.clone());
                }
            }
            if stale {
                self.load(key, true);
            }
        }
    }
}

// 每个窗口独立引用图片，磁盘缓存被替换或淘汰时不会影响已展示的路径。
fn cached_icon(file: &Path, target: &Path) -> Option<(String, bool)> {
    let mut input = fs::File::open(file).ok()?;
    let meta = input.metadata().ok()?;
    if meta.len() > MAX_BYTES as u64 {
        return None;
    }
    let mut header = [0; 12];
    let n = input.read(&mut header).ok()?;
    let local = target.with_extension(image_extension(&header[..n])?);
    if fs::hard_link(file, &local).is_err() {
        fs::copy(file, &local).ok()?;
    }
    let age = meta.modified().ok()?.elapsed().unwrap_or(ICON_TTL);
    Some((local.to_str()?.to_owned(), age >= ICON_TTL))
}

fn save_icon(file: &Path, local: &Path) -> io::Result<()> {
    let directory = file.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory)?;
    let mut temporary = NamedTempFile::new_in(directory)?;
    io::copy(&mut fs::File::open(local)?, &mut temporary)?;
    temporary.persist(file)?;
    Ok(())
}

// 打开阅读窗口时按写入时间淘汰最旧的缓存，只处理本模块的图标文件。
fn trim_icons(directory: &Path, budget: u64) {
    let Ok(files) = fs::read_dir(directory) else {
        return;
    };
    let mut icons = files
        .flatten()
        .filter_map(|file| {
            let path = file.path();
            if path.extension()? != "cache" {
                return None;
            }
            let meta = file.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), path))
        })
        .collect::<Vec<_>>();
    icons.sort_unstable_by_key(|(modified, ..)| std::cmp::Reverse(*modified));
    let mut used = 0;
    for (_, size, path) in icons {
        used += size;
        if used > budget {
            let _ = fs::remove_file(path);
        }
    }
}

async fn download(client: &Client, url: &Url, path: &Path) -> Option<String> {
    let mut response = client
        .get(url.clone())
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return None;
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if data.len() + chunk.len() > MAX_BYTES {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    let path = path.with_extension(image_extension(&data)?);
    tokio::fs::write(&path, data).await.ok()?;
    Some(path.to_str()?.to_owned())
}

fn image_extension(data: &[u8]) -> Option<&'static str> {
    Some(match data {
        [0xff, 0xd8, 0xff, ..] => "jpg",
        [0x89, b'P', b'N', b'G', ..] => "png",
        [0, 0, 1, 0, ..] => "ico",
        [b'G', b'I', b'F', b'8', ..] => "gif",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "webp",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[test]
    fn icon_keeps_only_the_site_and_never_uses_embedded_credentials() {
        let mut entry: RssEntrySummary = serde_json::from_value(serde_json::json!({
            "id": "1", "title": "新闻", "date": 1, "has_enclosures": false,
            "feed_id": "https://news.example:8443/private/rss?token=123#top",
            "link": "https://blog.example/42", "thumbnail": "file:///tmp/image"
        }))
        .unwrap();
        assert_eq!(
            icon(&entry).unwrap().as_str(),
            "https://news.example:8443/favicon.ico"
        );
        assert!(thumbnail(&entry).is_none());
        entry.feed_id = "https://user:password@example.org/feed".into();
        assert_eq!(
            icon(&entry).unwrap().as_str(),
            "https://blog.example/favicon.ico"
        );
        entry.link = None;
        assert!(icon(&entry).is_none());
    }

    #[tokio::test]
    async fn downloads_once_and_cleans_up_local_images() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!(
            "http://{}/photo.png",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = [0; 4096];
            let n = socket.read(&mut data).await.unwrap();
            let headers = String::from_utf8_lossy(&data[..n]).to_ascii_lowercase();
            assert!(!headers.contains("authorization:"));
            assert!(!headers.contains("cookie:"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n\x89PNG\r\n\x1a\n")
                .await
                .unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        let mut images = Images::new(Some(root.path()));
        let (a, result_a) = oneshot::channel();
        let (b, result_b) = oneshot::channel();
        images.request(url.clone(), false, a);
        images.request(url.clone(), false, b);
        assert_eq!(images.jobs.len(), 1);
        let done = images.jobs.next().await.unwrap();
        images.finish(done);
        let path = result_a.await.unwrap().unwrap();
        assert_eq!(result_b.await.unwrap().as_ref(), Some(&path));
        assert_eq!(std::fs::read(&path).unwrap(), b"\x89PNG\r\n\x1a\n");
        let (c, result_c) = oneshot::channel();
        images.request(url, false, c);
        assert_eq!(result_c.await.unwrap().as_ref(), Some(&path));
        assert!(images.jobs.is_empty());
        server.await.unwrap();
        drop(images);
        assert!(!Path::new(&path).exists());
        assert!(!root.path().join("rss-icons").exists());
    }

    async fn request_icon(images: &mut Images, url: &Url) -> String {
        let (tx, rx) = oneshot::channel();
        images.request(url.clone(), true, tx);
        if !images.jobs.is_empty() {
            let done = images.jobs.next().await.unwrap();
            images.finish(done);
        }
        rx.await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn icons_survive_reopen_and_refresh_without_invalidating_visible_files() {
        let root = tempfile::tempdir().unwrap();
        let open = || Images::new(Some(root.path()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!(
            "http://{}/favicon.ico",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = tokio::spawn(async move {
            for body in [b"\x89PNG", b"GIF8"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = BufReader::new(&mut socket).lines();
                assert_eq!(
                    request.next_line().await.unwrap().as_deref(),
                    Some("GET /favicon.ico HTTP/1.1")
                );
                while let Some(header) = request.next_line().await.unwrap() {
                    if header.is_empty() {
                        break;
                    }
                }
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                socket.write_all(body).await.unwrap();
            }
        });
        let mut first = open();
        let original = request_icon(&mut first, &url).await;
        drop(first);
        assert!(!Path::new(&original).exists());

        let mut offline = open();
        offline.client = None;
        let cached = request_icon(&mut offline, &url).await;
        assert_eq!(fs::read(&cached).unwrap(), b"\x89PNG");
        assert!(offline.jobs.is_empty());

        let file = fs::read_dir(root.path().join("rss-icons"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::File::open(&file)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        let mut stale = open();
        stale.client = None;
        let fallback = request_icon(&mut stale, &url).await;
        assert_eq!(stale.jobs.len(), 1);
        let failed = stale.jobs.next().await.unwrap();
        stale.finish(failed);
        assert_eq!(request_icon(&mut stale, &url).await, fallback);

        let mut online = open();
        let old = request_icon(&mut online, &url).await;
        assert_eq!(online.jobs.len(), 1);
        let refreshed = online.jobs.next().await.unwrap();
        online.finish(refreshed);
        server.await.unwrap();
        assert_eq!(fs::read(&old).unwrap(), b"\x89PNG");
        assert_eq!(
            fs::read(request_icon(&mut online, &url).await).unwrap(),
            b"GIF8"
        );
        assert_eq!(fs::read(&file).unwrap(), b"GIF8");
    }

    #[test]
    fn icon_budget_evicts_oldest_files_only() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("a.cache");
        let recent = root.path().join("b.cache");
        let other = root.path().join("c.tmp");
        for path in [&old, &recent, &other] {
            fs::write(path, b"1234").unwrap();
        }
        fs::File::open(&old)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        trim_icons(root.path(), 4);
        assert!(!old.exists());
        assert!(recent.exists());
        assert!(other.exists());
    }
}
