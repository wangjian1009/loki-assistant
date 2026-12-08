use std::{
    collections::VecDeque,
    fs,
    io::{self, ErrorKind},
    net::IpAddr,
    path::{Path, PathBuf},
};

use reqwest::Url;
use serde::{Deserialize, Serialize};

use super::upstream::media_url;
use crate::{http::public_dns::blocked_ip, process::Process};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MediaKind {
    Cover,
    Playlist,
    Key,
    Segment,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct MediaEndpoint {
    kind: MediaKind,
    pub(super) host: String,
    pub(super) ips: Vec<IpAddr>,
}

pub(super) struct MediaCache {
    path: Option<PathBuf>,
    entries: VecDeque<MediaEndpoint>,
    dirty: bool,
}

impl MediaCache {
    pub(super) fn start(path: Option<PathBuf>) -> Process<Self> {
        let cache = Process::start(Self {
            path,
            entries: VecDeque::new(),
            dirty: false,
        });
        cache.post_async(|mut state| async move {
            if let Some(path) = state.path.clone() {
                match tokio::task::spawn_blocking(move || read(&path)).await {
                    Ok(Ok(entries)) => state.entries = entries,
                    Ok(Err(error)) => log::warn!("无法读取 Dy 媒体域名缓存：{error}"),
                    Err(error) => log::warn!("Dy 媒体域名缓存读取任务失败：{error}"),
                }
            }
            state
        });
        cache
    }

    pub(super) fn candidates(
        &self,
        kind: MediaKind,
        host: &str,
        allow_other_hosts: bool,
    ) -> (Vec<IpAddr>, Vec<MediaEndpoint>) {
        let mut ips = Vec::new();
        let mut mirrors = Vec::new();
        for endpoint in &self.entries {
            if endpoint.host == host {
                for ip in &endpoint.ips {
                    if !ips.contains(ip) {
                        ips.push(*ip);
                    }
                }
            } else if allow_other_hosts && endpoint.kind == kind {
                mirrors.push(endpoint.clone());
            }
        }
        (ips, mirrors)
    }

    pub(super) fn record(cache: &Process<Self>, kind: MediaKind, url: &Url, ip: Option<IpAddr>) {
        let Some(host) = url.domain().map(str::to_owned) else {
            return;
        };
        let ip = ip.filter(|ip| !blocked_ip(ip));
        cache.post_async(move |mut state| async move {
            state.remember(kind, host, ip);
            if state.dirty
                && let Some(path) = state.path.clone()
            {
                state = tokio::task::spawn_blocking(move || {
                    match write(&path, &state.entries) {
                        Ok(()) => state.dirty = false,
                        Err(error) => log::warn!("无法写入 Dy 媒体域名缓存：{error}"),
                    }
                    state
                })
                .await
                .expect("Dy 媒体域名缓存写入任务异常退出");
            }
            state
        });
    }

    fn remember(&mut self, kind: MediaKind, host: String, ip: Option<IpAddr>) {
        let position = self
            .entries
            .iter()
            .position(|entry| entry.kind == kind && entry.host == host);
        let mut entry = position
            .and_then(|index| self.entries.remove(index))
            .unwrap_or(MediaEndpoint {
                kind,
                host,
                ips: Vec::new(),
            });
        if let Some(ip) = ip
            && entry.ips.first() != Some(&ip)
        {
            self.dirty |= !entry.ips.contains(&ip);
            entry.ips.retain(|known| *known != ip);
            entry.ips.insert(0, ip);
        }
        self.entries.push_front(entry);
        self.dirty |= position.is_none();
    }
}

fn read(path: &Path) -> io::Result<VecDeque<MediaEndpoint>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(VecDeque::new()),
        Err(error) => return Err(error),
    };
    let mut entries: VecDeque<MediaEndpoint> = serde_json::from_reader(io::BufReader::new(file))?;
    entries.retain_mut(|entry| {
        entry.ips.retain(|ip| !blocked_ip(ip));
        media_url(&format!("https://{}/", entry.host))
            .is_some_and(|url| url.domain() == Some(entry.host.as_str()))
    });
    Ok(entries)
}

fn write(path: &Path, entries: &VecDeque<MediaEndpoint>) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Dy 媒体域名缓存路径缺少父目录"))?;
    fs::create_dir_all(parent)?;
    let file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(file.as_file(), entries)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn restores_successful_domains_and_public_addresses() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("media-endpoints.json");
        let cache = MediaCache::start(Some(path.clone()));
        let url = Url::parse("https://old.example.com/segment.ts?token=fixture").unwrap();
        for ip in ["1.1.1.1", "8.8.8.8", "127.0.0.1"] {
            MediaCache::record(&cache, MediaKind::Segment, &url, Some(ip.parse().unwrap()));
        }
        cache.call(|_| ()).await;
        assert!(!fs::read_to_string(&path).unwrap().contains("token"));

        let restored = MediaCache::start(Some(path));
        let (ips, mirrors) = restored
            .call(|cache| cache.candidates(MediaKind::Segment, "old.example.com", true))
            .await;
        assert_eq!(
            ips,
            ["8.8.8.8", "1.1.1.1"].map(|ip| ip.parse::<IpAddr>().unwrap())
        );
        assert!(mirrors.is_empty());
        let (_, mirrors) = restored
            .call(|cache| cache.candidates(MediaKind::Segment, "new.example.com", true))
            .await;
        assert_eq!(mirrors.len(), 1);
        assert_eq!(mirrors[0].host, "old.example.com");
        assert_eq!(mirrors[0].ips, ips);
        let (_, mirrors) = restored
            .call(|cache| cache.candidates(MediaKind::Cover, "new.example.com", true))
            .await;
        assert!(mirrors.is_empty());
    }
}
