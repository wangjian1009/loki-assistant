use std::{collections::BTreeSet, fs, io, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use cap_std::fs::{Dir, OpenOptions};
use loki_webdav_protocol::{
    Client, Entry, Inventory, Request, digest, inventory, open_dir, valid_path,
};
use notify::{RecursiveMode, Watcher};
use tokio::{io::AsyncWriteExt, sync::watch, time::timeout};

struct Sync<'a> {
    client: &'a Client,
    name: &'a str,
    password: &'a str,
    root: Arc<Dir>,
    on_file_synced: &'a (dyn Fn(&str, &str) + Send + std::marker::Sync),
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
    fn request(&self, method: &str, path: &str, before: Option<&Entry>) -> Request {
        Request::Dav {
            name: self.name.into(),
            password: self.password.into(),
            method: method.into(),
            path: path.into(),
            if_match: file_tag(before),
            if_none_match: (method == "PUT" && before.is_none()).then(|| "*".into()),
            only_empty_directory: method == "DELETE" && before == Some(&Entry::Directory),
        }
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
        let (status, _) = self
            .client
            .dav(self.request(method, path, before), content)
            .await?;
        ensure!(
            (200..300).contains(&status),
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
            let (status, mut body) = self
                .client
                .dav(self.request("GET", path, after), None)
                .await?;
            ensure!(status == 200, "WebDAV GET {path} 返回 {status}");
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
            timeout(
                Duration::from_secs(300),
                tokio::io::copy(&mut body, &mut file),
            )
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

pub async fn run(
    client: &Client,
    name: &str,
    password: &str,
    local: &Path,
    state: &Path,
    on_file_synced: impl Fn(&str, &str) + Send + std::marker::Sync,
    ready: impl std::future::Future<Output = ()> + Send,
) -> Result<()> {
    let sync = Sync {
        client,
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
    let mut remote = None;
    let mut ready = Some(ready);
    loop {
        let since = remote
            .as_ref()
            .map(|(revision, _): &(String, Inventory)| revision.clone());
        let trigger = if since.is_none() {
            client.watch(name, password, None).await?
        } else {
            tokio::select! {
                result = client.watch(name, password, since) => result?,
                _ = events.changed() => client.watch(name, password, None).await?,
            }
        };
        if let Some(snapshot) = trigger {
            remote = Some(snapshot);
        }
        let (_, entries) = remote.as_ref().context("服务器未返回初始目录")?;
        sync.sync(entries, &read_state(state)?, state).await?;
        if let Some(ready) = ready.take() {
            ready.await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}
