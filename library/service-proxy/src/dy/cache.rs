use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::actor::Actor;

use super::{Video, parse_video_id};

const TTL: Duration = Duration::from_secs(30 * 60);

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

pub(super) fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    write_atomic(path, &serde_json::to_vec(value)?)
}

fn file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|info| info.is_file() && info.len() > 0)
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn directory_thumbnail(directory: &Path) -> Option<PathBuf> {
    ["thumbnail", "thumbnail.jpg"]
        .map(|name| directory.join(name))
        .into_iter()
        .find(|path| file(path))
}

fn fresh(time: SystemTime) -> bool {
    time.elapsed().unwrap_or_default() < TTL
}

#[derive(Deserialize, Serialize)]
struct Info {
    #[serde(flatten)]
    video: Video,
    #[serde(default)]
    cached_at: u64,
    #[serde(default)]
    playback_at: u64,
    #[serde(default)]
    downloaded_at: u64,
}

impl Info {
    fn read(directory: &Path, id: &str) -> Option<Self> {
        let info: Self =
            serde_json::from_slice(&fs::read(directory.join("info.json")).ok()?).ok()?;
        (info.video.id == id).then_some(info)
    }

    fn write(&self, directory: &Path) -> io::Result<()> {
        write_json(&directory.join("info.json"), self)
    }
}

#[derive(Clone, Serialize)]
pub struct LocalVideo {
    pub video: Video,
    pub path: PathBuf,
    pub thumbnail_path: Option<PathBuf>,
    pub downloaded_at: u64,
}

#[derive(Default)]
struct Retention {
    pinned: HashSet<String>,
    viewed: HashSet<String>,
    playing: HashMap<String, usize>,
}

pub(super) struct Cache {
    pub root: PathBuf,
    state: Actor<CacheState>,
}

struct CacheState {
    root: PathBuf,
    retention: Retention,
}

impl Cache {
    pub fn new(root: PathBuf) -> Self {
        let state = CacheState {
            root: root.clone(),
            retention: Retention::default(),
        };
        state.recover_downloads();
        Self {
            root,
            state: Actor::start(state, "loki-dy-cache"),
        }
    }

    pub fn pin(&self, ids: HashSet<String>) {
        self.state.call(move |cache| cache.retention.pinned = ids);
    }

    pub fn view<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let ids: Vec<_> = ids.into_iter().map(str::to_owned).collect();
        self.state
            .call(move |cache| cache.retention.viewed.extend(ids));
    }

    pub fn thumbnail(&self, id: &str) -> Option<PathBuf> {
        let id = id.to_owned();
        self.state.call(move |cache| cache.thumbnail(&id))
    }

    pub fn thumbnails(&self, ids: Vec<String>) -> Vec<Option<PathBuf>> {
        self.state
            .call(move |cache| ids.iter().map(|id| cache.thumbnail(id)).collect())
    }

    pub fn store_thumbnail(&self, video: &Video, bytes: &[u8]) -> io::Result<()> {
        let video = video.clone();
        let bytes = bytes.to_vec();
        self.state
            .call(move |cache| cache.store_thumbnail(&video, &bytes))
    }

    pub fn prepare(&self, video: &Video) {
        let video = video.clone();
        self.state.call(move |cache| cache.prepare(&video));
    }

    pub fn begin(&self, video: &Video) -> io::Result<PlaybackCacheLease> {
        let id = video.id.clone();
        let video = video.clone();
        let path = self.state.call(move |cache| cache.begin(&video))?;
        Ok(PlaybackCacheLease {
            state: self.state.clone(),
            id,
            path,
        })
    }

    pub fn collect(&self) {
        self.state.call(|cache| cache.collect());
    }

    pub fn local(&self, id: &str) -> Option<LocalVideo> {
        let id = id.to_owned();
        self.state.call(move |cache| cache.local(&id))
    }

    pub fn downloaded_ids(&self, ids: Vec<String>) -> Vec<String> {
        self.state.call(move |cache| {
            ids.into_iter()
                .filter(|id| cache.local(id).is_some())
                .collect()
        })
    }

    pub fn offline(&self) -> Vec<LocalVideo> {
        self.state.call(|cache| cache.offline())
    }

    pub fn delete(&self, id: &str) -> io::Result<()> {
        let id = id.to_owned();
        self.state.call(move |cache| cache.delete(&id))
    }

    pub fn complete(&self, stage: &Path, video: &Video) -> io::Result<()> {
        let stage = stage.to_owned();
        let video = video.clone();
        self.state.call(move |cache| cache.complete(&stage, &video))
    }
}

impl CacheState {
    fn recover_downloads(&self) {
        let data = self.root.join("data");
        for entry in fs::read_dir(&data).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(".pending-") {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        for entry in fs::read_dir(self.root.join("cache"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let id = entry.file_name();
            let Some(id) = id.to_str().filter(|id| parse_video_id(id).is_some()) else {
                continue;
            };
            if Self::read_local(&entry.path(), id).is_some() && !data.join(id).exists() {
                let _ = fs::create_dir_all(&data)
                    .and_then(|()| fs::rename(entry.path(), data.join(id)));
            }
        }
        // 旧版本平铺在根目录的 {id}.mp4 迁入 data/<id>/ 目录布局
        for entry in fs::read_dir(&self.root).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".mp4"))
                .filter(|id| parse_video_id(id).is_some())
            else {
                continue;
            };
            let directory = data.join(id);
            if Self::read_local(&directory, id).is_some() {
                let _ = fs::remove_file(entry.path());
                continue;
            }
            let downloaded_at = modified(&entry.path())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or_else(now_ms, |duration| duration.as_millis() as u64);
            let _ = fs::create_dir_all(&directory)
                .and_then(|()| fs::rename(entry.path(), directory.join("video.mp4")))
                .and_then(|()| {
                    Info {
                        video: Video {
                            id: id.to_owned(),
                            title: String::new(),
                            author: None,
                            author_id: None,
                            duration_seconds: None,
                            category: None,
                            play_count: None,
                            download_path: None,
                        },
                        cached_at: 0,
                        playback_at: 0,
                        downloaded_at,
                    }
                    .write(&directory)
                });
        }
    }

    fn thumbnail(&self, id: &str) -> Option<PathBuf> {
        parse_video_id(id)?;
        let retention = &self.retention;
        let path = self.root.join("cache").join(id).join("thumbnail");
        if file(&path)
            && (retention.pinned.contains(id)
                || retention.viewed.contains(id)
                || modified(&path).is_some_and(fresh))
        {
            return Some(path);
        }
        // 视频目录的固定规则：缩略图与视频同放 data/<id>/ 下，不依赖下载完成。
        directory_thumbnail(&self.root.join("data").join(id))
    }

    fn store_thumbnail(&self, video: &Video, bytes: &[u8]) -> io::Result<()> {
        parse_video_id(&video.id).ok_or(io::ErrorKind::InvalidInput)?;
        let directory = self.root.join("cache").join(&video.id);
        fs::create_dir_all(&directory)?;
        let old = Info::read(&directory, &video.id);
        Info {
            video: video.clone(),
            cached_at: now_ms(),
            playback_at: old.map_or(0, |info| info.playback_at),
            downloaded_at: 0,
        }
        .write(&directory)?;
        write_atomic(&directory.join("thumbnail"), bytes)
    }

    /// 建立下载任务时按 id 建目录，并把已缓存的预览缩略图移动进去。
    fn prepare(&self, video: &Video) {
        if parse_video_id(&video.id).is_none() {
            return;
        }
        let directory = self.root.join("data").join(&video.id);
        if fs::create_dir_all(&directory).is_err() || directory_thumbnail(&directory).is_some() {
            return;
        }
        let preview = self.root.join("cache").join(&video.id).join("thumbnail");
        let _ = fs::rename(preview, directory.join("thumbnail"));
    }

    fn begin(&mut self, video: &Video) -> io::Result<PathBuf> {
        parse_video_id(&video.id).ok_or(io::ErrorKind::InvalidInput)?;
        let directory = self.root.join("cache").join(&video.id);
        let path = directory.join("playback");
        fs::create_dir_all(&path)?;
        let now = now_ms();
        Info {
            video: video.clone(),
            cached_at: Info::read(&directory, &video.id).map_or(now, |old| old.cached_at),
            playback_at: now,
            downloaded_at: 0,
        }
        .write(&directory)?;
        *self.retention.playing.entry(video.id.clone()).or_default() += 1;
        Ok(path)
    }

    fn collect(&self) {
        let retention = &self.retention;
        for entry in fs::read_dir(self.root.join("cache"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name();
            let Some(id) = name.to_str() else { continue };
            let directory = entry.path();
            if id.starts_with(".pending-") {
                let _ = fs::remove_dir_all(directory);
                continue;
            }
            if parse_video_id(id).is_none() || retention.playing.contains_key(id) {
                continue;
            }
            let retained = retention.pinned.contains(id) || retention.viewed.contains(id);
            let thumbnail = directory.join("thumbnail");
            let preview_fresh = modified(&thumbnail).is_some_and(fresh);
            if !retained && !preview_fresh {
                let _ = fs::remove_file(thumbnail);
            }
            let playback = directory.join("playback");
            let info = Info::read(&directory, id);
            let playback_fresh = modified(&playback).is_some_and(|mtime| {
                fresh(mtime.max(
                    UNIX_EPOCH
                        + Duration::from_millis(info.as_ref().map_or(0, |info| info.playback_at)),
                ))
            });
            if !playback_fresh {
                let _ = fs::remove_dir_all(playback);
            }
            if !retained
                && !preview_fresh
                && !playback_fresh
                && !modified(&directory.join("info.json"))
                    .or_else(|| modified(&directory))
                    .is_some_and(fresh)
            {
                let _ = fs::remove_dir_all(directory);
            }
        }
    }

    fn read_local(directory: &Path, id: &str) -> Option<LocalVideo> {
        let path = directory.join("video.mp4");
        let info = Info::read(directory, id)?;
        (info.downloaded_at > 0 && file(&path)).then(|| LocalVideo {
            video: info.video,
            path,
            downloaded_at: info.downloaded_at,
            thumbnail_path: directory_thumbnail(directory),
        })
    }

    fn local(&self, id: &str) -> Option<LocalVideo> {
        parse_video_id(id)?;
        Self::read_local(&self.root.join("data").join(id), id)
    }

    fn offline(&self) -> Vec<LocalVideo> {
        let mut videos: Vec<_> = fs::read_dir(self.root.join("data"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let id = entry.file_name();
                Self::read_local(&entry.path(), id.to_str()?)
            })
            .collect();
        videos.sort_unstable_by_key(|video| std::cmp::Reverse(video.downloaded_at));
        videos
    }

    fn delete(&self, id: &str) -> io::Result<()> {
        parse_video_id(id).ok_or(io::ErrorKind::InvalidInput)?;
        ignore_missing(fs::remove_dir_all(self.root.join("data").join(id)))
    }

    fn complete(&self, stage: &Path, video: &Video) -> io::Result<()> {
        parse_video_id(&video.id).ok_or(io::ErrorKind::InvalidInput)?;
        let directory = self.root.join("data").join(&video.id);
        fs::create_dir_all(&directory)?;
        fs::rename(stage.join("video.mp4"), directory.join("video.mp4"))?;
        if directory_thumbnail(&directory).is_none() {
            let copied = self
                .thumbnail(&video.id)
                .is_some_and(|path| fs::copy(path, directory.join("thumbnail")).is_ok());
            if !copied {
                #[cfg(target_env = "ohos")]
                let _ = super::cache_ohos::extract_thumbnail(
                    &directory.join("video.mp4"),
                    &directory.join("thumbnail.jpg"),
                );
            }
        }
        let saved = Info {
            video: video.clone(),
            cached_at: 0,
            playback_at: 0,
            downloaded_at: now_ms(),
        }
        .write(&directory);
        ignore_missing(fs::remove_dir_all(stage))?;
        saved
    }
}

pub(super) fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) struct PlaybackCacheLease {
    state: Actor<CacheState>,
    id: String,
    pub path: PathBuf,
}

impl Drop for PlaybackCacheLease {
    fn drop(&mut self) {
        let id = std::mem::take(&mut self.id);
        self.state.call(move |cache| {
            if let Some(count) = cache.retention.playing.get_mut(&id) {
                *count -= 1;
                if *count == 0 {
                    let directory = cache.root.join("cache").join(&id);
                    if let Some(mut info) = Info::read(&directory, &id) {
                        info.playback_at = now_ms();
                        let _ = info.write(&directory);
                    } else {
                        let marker = directory.join("playback");
                        if let Ok(directory) = fs::File::open(marker) {
                            let _ = directory.set_modified(SystemTime::now());
                        }
                    }
                    cache.retention.playing.remove(&id);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_downloads_survive_cache_cleanup_and_interrupted_staging_is_removed() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().to_path_buf());
        let video: Video = serde_json::from_value(serde_json::json!({
            "id": "7", "title": "示例", "author": "博主", "duration_seconds": 24
        }))
        .unwrap();
        cache.store_thumbnail(&video, b"preview").unwrap();
        let stage = root.path().join("data/.pending-active");
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("video.mp4"), b"video").unwrap();
        cache.complete(&stage, &video).unwrap();
        let interrupted = root.path().join("data/.pending-interrupted");
        fs::create_dir_all(&interrupted).unwrap();

        let reopened = Cache::new(root.path().to_path_buf());
        assert!(!interrupted.exists());
        let local = reopened.local(&video.id).unwrap();
        let preview = local.thumbnail_path.unwrap();
        reopened.collect();
        assert_eq!(fs::read(&local.path).unwrap(), b"video");
        assert_eq!(fs::read(preview).unwrap(), b"preview");
        reopened.delete(&video.id).unwrap();
        assert!(reopened.local(&video.id).is_none());
    }

    #[test]
    fn preparing_a_download_moves_the_preview_into_the_video_directory() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().to_path_buf());
        let video: Video = serde_json::from_value(serde_json::json!({
            "id": "7", "title": "示例", "author": "博主", "duration_seconds": 24
        }))
        .unwrap();
        cache.store_thumbnail(&video, b"preview").unwrap();
        cache.prepare(&video);
        assert!(
            !root
                .path()
                .join("cache")
                .join("7")
                .join("thumbnail")
                .exists()
        );
        let expected = root.path().join("data").join("7").join("thumbnail");
        assert_eq!(cache.thumbnail("7"), Some(expected.clone()));
        assert_eq!(fs::read(&expected).unwrap(), b"preview");

        let stage = root.path().join("data").join(".pending-active");
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("video.mp4"), b"video").unwrap();
        cache.complete(&stage, &video).unwrap();
        assert!(!stage.exists());
        let local = cache.local("7").unwrap();
        assert_eq!(fs::read(local.path).unwrap(), b"video");
        assert_eq!(local.thumbnail_path, Some(expected));
        assert_eq!(cache.offline().len(), 1);
    }

    #[test]
    fn legacy_flat_videos_migrate_into_id_directories() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("7.mp4"), b"video").unwrap();
        let cache = Cache::new(root.path().to_path_buf());
        assert!(!root.path().join("7.mp4").exists());
        let local = cache.local("7").unwrap();
        assert_eq!(local.video.id, "7");
        assert_eq!(fs::read(&local.path).unwrap(), b"video");
        assert!(local.downloaded_at > 0);
        assert!(local.thumbnail_path.is_none());
        assert_eq!(cache.offline().len(), 1);
        cache.delete("7").unwrap();
        assert!(cache.local("7").is_none());
    }

    #[test]
    fn collection_pins_only_preserve_the_preview_when_playback_cache_expires() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().to_path_buf());
        let video = Video {
            id: "7".into(),
            title: "示例".into(),
            author: None,
            author_id: None,
            duration_seconds: None,
            category: None,
            play_count: None,
            download_path: None,
        };
        cache.store_thumbnail(&video, b"preview").unwrap();
        let lease = cache.begin(&video).unwrap();
        let blocks = lease.path.clone();
        let directory = blocks.parent().unwrap();
        let mut info = Info::read(directory, &video.id).unwrap();
        info.playback_at = 1;
        info.write(directory).unwrap();
        fs::File::open(&blocks)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        cache.collect();
        assert!(blocks.exists());

        drop(lease);
        let mut info = Info::read(directory, &video.id).unwrap();
        assert!(info.playback_at > 1);
        info.playback_at = 1;
        info.write(directory).unwrap();
        fs::File::open(directory.join("thumbnail"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        cache.pin(HashSet::from([video.id.clone()]));
        cache.collect();
        assert!(!blocks.exists());
        assert!(cache.thumbnail(&video.id).is_some());
        cache.pin(HashSet::new());
        cache.collect();
        assert!(!directory.join("thumbnail").exists());
    }
}
