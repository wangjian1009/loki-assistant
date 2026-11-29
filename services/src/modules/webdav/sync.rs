use std::{collections::BTreeSet, fs, io, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use cap_std::fs::{Dir, OpenOptions};
use loki_webdav_protocol::{Entry, Inventory, digest, inventory, open_dir, valid_path};
use notify::{RecursiveMode, Watcher};
use percent_encoding::percent_decode_str;
use reqwest::{Client, Method, Response, StatusCode, Url, header};
use serde::Deserialize;
use tokio::{
    io::AsyncWriteExt,
    sync::{broadcast, watch},
    time::timeout,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

struct Sync<'a> {
    client: &'a Client,
    url: &'a Url,
    name: &'a str,
    password: &'a str,
    root: Arc<Dir>,
    on_file_synced: &'a (dyn Fn(&str, &str) + Send + std::marker::Sync),
}

#[derive(Deserialize)]
#[serde(rename = "multistatus")]
struct Multistatus {
    #[serde(rename = "response", default)]
    entries: Vec<DavEntry>,
}

#[derive(Deserialize)]
struct DavEntry {
    href: String,
    status: Option<String>,
    #[serde(default)]
    propstat: Vec<DavProperties>,
}

#[derive(Deserialize)]
struct DavProperties {
    status: String,
    prop: DavPropertyValues,
}

#[derive(Deserialize)]
struct DavPropertyValues {
    resourcetype: Option<DavResourceType>,
    getetag: Option<String>,
}

#[derive(Deserialize)]
struct DavResourceType {
    collection: Option<serde::de::IgnoredAny>,
}

fn successful_status(status: &str) -> bool {
    status
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code))
}

async fn listing(mut response: Response, base: &Url, directory: &str) -> Result<Inventory> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= 16 * 1024 * 1024,
            "WebDAV 目录列表过大"
        );
        body.extend_from_slice(&chunk);
    }
    let result: Multistatus = quick_xml::de::from_reader(body.as_slice())?;
    let mut root_seen = false;
    let mut entries = Inventory::new();
    for entry in result.entries {
        ensure!(
            entry.status.as_deref().is_none_or(successful_status),
            "WebDAV 返回失败的目录项"
        );
        let href = base.join(&entry.href)?;
        ensure!(
            href.origin() == base.origin() && href.query().is_none() && href.fragment().is_none(),
            "WebDAV 返回目录之外的地址"
        );
        let path = href
            .path()
            .strip_prefix(base.path())
            .context("WebDAV 返回目录之外的路径")?;
        let path = percent_decode_str(path).decode_utf8()?;
        let path = path.strip_suffix('/').unwrap_or(&path);
        let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
        let successful = || {
            entry
                .propstat
                .iter()
                .filter(|entry| successful_status(&entry.status))
        };
        let kind = successful()
            .find_map(|entry| entry.prop.resourcetype.as_ref())
            .context("WebDAV 目录项缺少资源类型")?;
        if path == directory {
            ensure!(
                kind.collection.is_some() && !root_seen,
                "WebDAV 返回无效的查询目录"
            );
            root_seen = true;
            continue;
        }
        ensure!(
            valid_path(path) && parent == directory,
            "WebDAV 返回超出查询深度的路径"
        );
        let value = if kind.collection.is_some() {
            Entry::Directory
        } else {
            let tag = successful()
                .find_map(|entry| entry.prop.getetag.as_deref())
                .and_then(|tag| tag.trim().strip_prefix('"')?.strip_suffix('"'))
                .filter(|tag| tag.len() == 64 && tag.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .context("WebDAV 文件缺少 SHA-256 ETag")?;
            Entry::File(tag.to_ascii_lowercase())
        };
        ensure!(
            entries.insert(path.to_owned(), value).is_none(),
            "WebDAV 返回重复路径"
        );
    }
    ensure!(root_seen, "WebDAV 返回不完整的目录列表");
    Ok(entries)
}

fn file_tag(entry: Option<&Entry>) -> Option<String> {
    match entry {
        Some(Entry::File(tag)) => Some(format!("\"{tag}\"")),
        _ => None,
    }
}

fn save_state(path: &Path, state: &Inventory) -> Result<()> {
    let parent = path.parent().context("同步状态缺少父目录")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, state)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn read_state(path: &Path) -> Result<Inventory> {
    let state = match fs::File::open(path) {
        Ok(file) => serde_json::from_reader(file)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Inventory::new(),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        state.keys().all(|path| valid_path(path)),
        "同步状态包含无效路径"
    );
    Ok(state)
}

fn current(root: &Dir, path: &str) -> Result<Option<Entry>> {
    match root.symlink_metadata(path) {
        Ok(stats) if stats.is_dir() => Ok(Some(Entry::Directory)),
        Ok(stats) if stats.is_file() => Ok(Some(Entry::File(digest(root.open(path)?)?))),
        Ok(_) => bail!("同步路径不是普通文件或目录"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

struct Temp<'a> {
    root: &'a Dir,
    name: String,
}

impl Drop for Temp<'_> {
    fn drop(&mut self) {
        let _ = self.root.remove_file(&self.name);
    }
}

impl Sync<'_> {
    fn request(&self, method: Method, path: &str) -> Result<reqwest::RequestBuilder> {
        let mut url = self.url.clone();
        if !path.is_empty() {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| anyhow::anyhow!("WebDAV URL 无效"))?;
            segments.pop_if_empty().extend(path.split('/'));
        }
        Ok(self
            .client
            .request(method, url)
            .basic_auth(self.name, Some(self.password)))
    }

    async fn remote_inventory(&self) -> Result<Inventory> {
        let mut inventory = Inventory::new();
        let mut directories = vec![String::new()];
        let method = Method::from_bytes(b"PROPFIND")?;
        while let Some(directory) = directories.pop() {
            let path = if directory.is_empty() {
                String::new()
            } else {
                format!("{directory}/")
            };
            let response = self.request(method.clone(), &path)?
                .timeout(REQUEST_TIMEOUT)
                .header("Depth", "1")
                .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
                .body(r#"<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:getetag/></D:prop></D:propfind>"#)
                .send().await?;
            ensure!(
                response.status() == StatusCode::MULTI_STATUS,
                "WebDAV PROPFIND 返回 {}",
                response.status()
            );
            let entries = listing(response, self.url, &directory).await?;
            for (path, entry) in entries {
                if entry == Entry::Directory {
                    directories.push(path.clone());
                }
                ensure!(
                    inventory.insert(path, entry).is_none(),
                    "WebDAV 返回重复路径"
                );
            }
        }
        Ok(inventory)
    }

    async fn to_remote(
        &self,
        path: &str,
        before: Option<&Entry>,
        after: Option<&Entry>,
    ) -> Result<()> {
        let (method, content) = match after {
            Some(Entry::Directory) => ("MKCOL", None),
            Some(Entry::File(expected)) => {
                let root = self.root.clone();
                let source = path.to_owned();
                let expected = expected.clone();
                let file = tokio::task::spawn_blocking(move || -> Result<_> {
                    use std::io::Seek;
                    let mut file = tempfile::tempfile()?;
                    io::copy(&mut root.open(source)?, &mut file)?;
                    file.rewind()?;
                    ensure!(digest(&mut file)? == expected, "文件在上传前发生变化");
                    file.rewind()?;
                    Ok(tokio::fs::File::from_std(file))
                })
                .await??;
                ("PUT", Some(file))
            }
            None => ("DELETE", None),
        };
        let mut request = self
            .request(Method::from_bytes(method.as_bytes())?, path)?
            .timeout(REQUEST_TIMEOUT);
        if let Some(tag) = file_tag(before) {
            request = request.header(header::IF_MATCH, tag);
        } else if method == "PUT" {
            request = request.header(header::IF_NONE_MATCH, "*");
        } else if method == "DELETE" && before == Some(&Entry::Directory) {
            request = request.header("X-Loki-Only-Empty-Directory", "1");
        }
        if let Some(file) = content {
            let length = file.metadata().await?.len();
            request = request.header(header::CONTENT_LENGTH, length).body(file);
        }
        let status = request.send().await?.status();
        ensure!(
            status.is_success() && status != StatusCode::MULTI_STATUS,
            "WebDAV {method} {path} 返回 {status}"
        );
        match (before, after) {
            (_, Some(Entry::File(_))) => (self.on_file_synced)("上传", path),
            (Some(Entry::File(_)), None) => (self.on_file_synced)("删除远端", path),
            _ => {}
        }
        Ok(())
    }

    async fn to_local(
        &self,
        path: &str,
        before: Option<&Entry>,
        after: Option<&Entry>,
    ) -> Result<()> {
        if let Some(Entry::File(expected)) = after {
            let mut response = self
                .request(Method::GET, path)?
                .timeout(REQUEST_TIMEOUT)
                .header(header::IF_MATCH, format!("\"{expected}\""))
                .send()
                .await?;
            let status = response.status();
            ensure!(status == StatusCode::OK, "WebDAV GET {path} 返回 {status}");
            let id = uuid::Uuid::new_v4();
            let temporary = Temp {
                root: &self.root,
                name: match path.rsplit_once('/') {
                    Some((parent, _)) => format!("{parent}/.loki-webdav-{id}"),
                    None => format!(".loki-webdav-{id}"),
                },
            };
            let created = self.root.open_with(
                &temporary.name,
                OpenOptions::new().write(true).create_new(true),
            )?;
            let mut file = tokio::fs::File::from_std(created.into_std());
            timeout(Duration::from_secs(300), async {
                while let Some(chunk) = response.chunk().await? {
                    file.write_all(&chunk).await?;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await??;
            file.flush().await?;
            file.sync_all().await?;
            drop(file);
            let root = self.root.clone();
            let name = temporary.name.clone();
            let actual = tokio::task::spawn_blocking(move || digest(root.open(name)?)).await??;
            ensure!(actual == *expected, "文件在下载期间发生变化");
            ensure!(
                current(&self.root, path)?.as_ref() == before,
                "文件在下载期间被本机修改"
            );
            self.root.rename(&temporary.name, &self.root, path)?;
            (self.on_file_synced)("下载", path);
        } else {
            ensure!(
                current(&self.root, path)?.as_ref() == before,
                "本机文件发生变化"
            );
            match (before, after) {
                (_, Some(Entry::Directory)) => self.root.create_dir(path)?,
                (Some(Entry::Directory), None) => self.root.remove_dir(path)?,
                (Some(Entry::File(_)), None) => {
                    self.root.remove_file(path)?;
                    (self.on_file_synced)("删除本机", path);
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn reconcile(
        &self,
        path: &str,
        local: Option<&Entry>,
        remote: Option<&Entry>,
        baseline: Option<&Entry>,
    ) -> Result<Option<Entry>> {
        if local == remote {
            return Ok(local.cloned());
        }
        if matches!(
            (local, remote),
            (Some(Entry::Directory), Some(Entry::File(_)))
                | (Some(Entry::File(_)), Some(Entry::Directory))
        ) {
            bail!("文件与目录类型冲突 {path}");
        }
        if local == baseline {
            self.to_local(path, local, remote).await?;
            return Ok(remote.cloned());
        }
        if remote == baseline {
            self.to_remote(path, remote, local).await?;
            return Ok(local.cloned());
        }
        bail!("本机和服务端同时修改了 {path}，请保留需要的版本后重试");
    }

    async fn sync(
        &self,
        remote: &Inventory,
        baseline: &Inventory,
        state_path: &Path,
    ) -> Result<()> {
        let root = self.root.clone();
        let local = tokio::task::spawn_blocking(move || inventory(&root)).await??;
        let paths: BTreeSet<&str> = local
            .keys()
            .chain(remote.keys())
            .chain(baseline.keys())
            .map(String::as_str)
            .collect();
        // 删除按从子到父执行，创建按从父到子执行。
        let deleting = |path: &&str| {
            baseline.contains_key(*path)
                && !(local.contains_key(*path) && remote.contains_key(*path))
        };
        let mut updated = baseline.clone();
        let mut first_error = None;
        for path in paths
            .iter()
            .rev()
            .filter(|path| deleting(path))
            .chain(paths.iter().filter(|path| !deleting(path)))
        {
            ensure!(valid_path(path), "服务端文件路径无效");
            let local_entry = local.get(*path);
            let remote_entry = remote.get(*path);
            match self
                .reconcile(path, local_entry, remote_entry, baseline.get(*path))
                .await
            {
                Ok(Some(entry)) => {
                    updated.insert((*path).to_owned(), entry);
                }
                Ok(None) => {
                    updated.remove(*path);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        if &updated != baseline {
            save_state(state_path, &updated)?;
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }
}

async fn wait_for_remote_change(
    name: &str,
    events: &mut broadcast::Receiver<Arc<str>>,
) -> Result<()> {
    loop {
        match events.recv().await {
            Ok(directory) if directory.as_ref() == name => return Ok(()),
            Ok(_) => {}
            // 通知积压时重新比对目录，补齐接收端未读到的变化。
            Err(broadcast::error::RecvError::Lagged(_)) => return Ok(()),
            Err(broadcast::error::RecvError::Closed) => bail!("WebDAV 节点通知通道已关闭"),
        }
    }
}

pub async fn run(
    client: &Client,
    url: &Url,
    name: &str,
    password: &str,
    local: &Path,
    state: &Path,
    mut remote_events: broadcast::Receiver<Arc<str>>,
    on_file_synced: impl Fn(&str, &str) + Send + std::marker::Sync,
    ready: impl std::future::Future<Output = ()> + Send,
) -> Result<()> {
    let sync = Sync {
        client,
        url,
        name,
        password,
        root: Arc::new(open_dir(local)?),
        on_file_synced: &on_file_synced,
    };
    let (changed, mut events) = watch::channel(());
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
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
    })?;
    watcher.watch(local, RecursiveMode::Recursive)?;
    let mut ready = Some(ready);
    loop {
        let remote = sync.remote_inventory().await?;
        sync.sync(&remote, &read_state(state)?, state).await?;
        if let Some(ready) = ready.take() {
            ready.await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        tokio::select! {
            result = wait_for_remote_change(name, &mut remote_events) => result?,
            result = events.changed() => result?,
        }
    }
}
