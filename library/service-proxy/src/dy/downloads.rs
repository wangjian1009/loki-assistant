use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::actor::Actor;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::download::{Download, DownloadError, DownloadHandle};

use super::{
    DyLibrary, LocalVideo, Video,
    cache::{Cache, write_json},
    parse_video_id,
};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Queued,
    Starting,
    Downloading,
    Saving,
    Completed,
    Failed,
}

#[derive(Clone, Deserialize, Serialize)]
struct Task {
    video: Video,
    endpoint: String,
    status: Status,
    received: u64,
    total: Option<u64>,
    error: Option<String>,
}

#[derive(Serialize)]
struct OfflineTask {
    #[serde(flatten)]
    task: Task,
    waiting_for_connection: bool,
    thumbnail_path: Option<PathBuf>,
}

#[derive(Serialize)]
pub struct OfflineLibrary {
    videos: Vec<LocalVideo>,
    tasks: Vec<OfflineTask>,
    error: Option<String>,
}

pub(super) struct Downloads(Actor<Queue>);

#[derive(Default)]
struct Queue {
    tasks: Vec<Task>,
    active: Option<String>,
    handle: Option<DownloadHandle>,
    error: Option<String>,
    migrated: bool,
}

const QUEUE_FILE: &str = "download-queue.json";

impl Downloads {
    pub fn new(cache: &Cache) -> Self {
        let path = cache.root.join(QUEUE_FILE);
        let mut queue = Queue::default();
        match fs::read(path) {
            Ok(contents) => match serde_json::from_slice::<Vec<Task>>(&contents) {
                Ok(tasks) => {
                    queue.tasks = recover(cache, tasks);
                    queue.migrated = true;
                }
                Err(_) => queue.error = Some("无法读取下载记录".into()),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => queue.error = Some("无法读取下载记录".into()),
        }
        Self(Actor::start(queue, "loki-dy-downloads"))
    }
}

fn recover(cache: &Cache, mut tasks: Vec<Task>) -> Vec<Task> {
    tasks.retain(|task| parse_video_id(&task.video.id).is_some() && !task.endpoint.is_empty());
    for task in &mut tasks {
        if matches!(
            task.status,
            Status::Starting | Status::Downloading | Status::Saving
        ) {
            if cache.local(&task.video.id).is_some() {
                task.status = Status::Completed;
            } else {
                task.status = Status::Failed;
                task.received = 0;
                task.total = None;
                task.error = Some("上次下载已中断，点击重试".into());
            }
        }
    }
    tasks
}

impl Queue {
    fn save(&mut self, root: &Path) -> Result<(), String> {
        match write_json(&root.join(QUEUE_FILE), &self.tasks) {
            Ok(()) => {
                self.error = None;
                self.migrated = true;
                Ok(())
            }
            Err(_) => {
                let message = "无法保存下载记录".to_owned();
                self.error = Some(message.clone());
                Err(message)
            }
        }
    }
}

impl DyLibrary {
    pub fn offline_videos(&self) -> OfflineLibrary {
        let library = self.inner();
        let endpoint = library.endpoint();
        let cache = library.cache.clone();
        library.downloads.0.call(move |queue| {
            let thumbnails = cache.thumbnails(
                queue
                    .tasks
                    .iter()
                    .map(|task| task.video.id.clone())
                    .collect(),
            );
            OfflineLibrary {
                videos: cache.offline(),
                tasks: queue
                    .tasks
                    .iter()
                    .zip(thumbnails)
                    .map(|(task, thumbnail_path)| OfflineTask {
                        task: task.clone(),
                        waiting_for_connection: endpoint.as_deref() != Some(&task.endpoint),
                        thumbnail_path,
                    })
                    .collect(),
                error: queue.error.clone(),
            }
        })
    }

    pub fn import_downloads(&self, contents: &str) -> Result<(), String> {
        let library = self.inner();
        let cache = library.cache.clone();
        let contents = contents.to_owned();
        let imported = library.downloads.0.call(move |queue| {
            if queue.migrated {
                return Ok::<_, String>(false);
            }
            if cache.root.join(QUEUE_FILE).exists() {
                return Err("无法读取下载记录".into());
            }
            let tasks = serde_json::from_str(&contents).map_err(|_| "无法读取旧下载记录")?;
            queue.tasks = recover(&cache, tasks);
            queue.save(&cache.root)?;
            Ok(true)
        })?;
        if imported {
            library.publish();
            self.run_downloads();
        }
        Ok(())
    }

    pub fn download(&self, id: &str) -> Result<(), String> {
        let library = self.inner();
        if library.cache.local(id).is_some() {
            return Ok(());
        }
        let endpoint = library.endpoint().ok_or("请连接电脑后下载")?;
        let video = self.video(id).ok_or("视频不存在")?;
        self.enqueue(video, endpoint)
    }

    pub fn retry_download(&self, id: &str) -> Result<(), String> {
        let id = id.to_owned();
        let task = self.inner().downloads.0.call(move |queue| {
            queue
                .tasks
                .iter()
                .find(|task| task.video.id == id && task.status == Status::Failed)
                .cloned()
        });
        if let Some(task) = task {
            self.enqueue(task.video, task.endpoint)?;
        }
        Ok(())
    }

    fn enqueue(&self, video: Video, endpoint: String) -> Result<(), String> {
        let library = self.inner();
        let cache = library.cache.clone();
        let queued = library.downloads.0.call(move |queue| {
            if queue.tasks.iter().any(|task| {
                task.video.id == video.id
                    && !matches!(task.status, Status::Completed | Status::Failed)
            }) {
                return Ok(false);
            }
            let previous = queue.tasks.clone();
            // 建立任务时按 id 建目录并移入已缓存的缩略图
            cache.prepare(&video);
            queue.tasks.retain(|task| task.video.id != video.id);
            queue.tasks.push(Task {
                video,
                endpoint,
                status: Status::Queued,
                received: 0,
                total: None,
                error: None,
            });
            if let Err(error) = queue.save(&cache.root) {
                queue.tasks = previous;
                return Err(error);
            }
            Ok(true)
        });
        if !matches!(queued, Ok(false)) {
            library.publish();
        }
        if queued? {
            self.run_downloads();
        }
        Ok(())
    }

    pub fn cancel_download(&self, id: &str) {
        let id = id.to_owned();
        self.inner().downloads.0.call(move |queue| {
            if queue.active.as_deref() == Some(&id)
                && let Some(handle) = queue.handle.as_mut()
            {
                handle.cancel();
            }
        });
    }

    pub fn delete_download(&self, id: &str) -> Result<(), String> {
        let library = self.inner();
        let cache = library.cache.clone();
        let video_id = id.to_owned();
        let saved = library.downloads.0.call(move |queue| {
            if queue.active.as_deref() == Some(&video_id) {
                return Ok::<_, String>(None);
            }
            cache.delete(&video_id).map_err(|_| "无法删除本地视频")?;
            queue.tasks.retain(|task| task.video.id != video_id);
            Ok(Some(queue.save(&cache.root)))
        })?;
        if let Some(saved) = saved {
            library.update_downloaded(id, false);
            library.publish();
            saved?;
        }
        Ok(())
    }

    pub(super) fn run_downloads(&self) {
        let library = self.inner();
        let Some(endpoint) = library.endpoint() else {
            return;
        };
        let playbacks = library.dy.proxy.playback_updates();
        let root = library.cache.root.clone();
        let task = library.downloads.0.call(move |queue| {
            if queue.active.is_some() || *playbacks.borrow() != 0 {
                return None;
            }
            let task = queue
                .tasks
                .iter_mut()
                .find(|task| task.status == Status::Queued && task.endpoint == endpoint)?;
            task.status = Status::Starting;
            let task = task.clone();
            queue.active = Some(task.video.id.clone());
            let _ = queue.save(&root);
            Some(task)
        });
        let Some(task) = task else { return };
        library.publish();
        let this = self.clone();
        library.dy.proxy.spawn(async move {
            let result = this.run_download(&task).await;
            let library = this.inner();
            let root = library.cache.root.clone();
            library.downloads.0.call(move |queue| {
                if let Some(current) = queue
                    .tasks
                    .iter_mut()
                    .find(|current| current.video.id == task.video.id)
                {
                    match result {
                        Ok(()) => current.status = Status::Completed,
                        Err(message) => {
                            current.status = Status::Failed;
                            current.error = Some(message);
                        }
                    }
                }
                queue.handle = None;
                queue.active = None;
                let _ = queue.save(&root);
            });
            library.publish();
            this.run_downloads();
        });
    }

    async fn run_download(&self, task: &Task) -> Result<(), String> {
        let library = self.inner();
        let id = &task.video.id;
        if library.cache.local(id).is_some() {
            return Ok(());
        }
        let path = task
            .video
            .download_path
            .as_deref()
            .unwrap_or("/dy/download");
        let ticket = library
            .dy
            .start_download(&task.endpoint, path, id)
            .await
            .map_err(|error| error.to_string())?;
        if library.endpoint().as_deref() != Some(&task.endpoint) {
            return Err("当前电脑已切换".into());
        }
        let data = library.cache.root.join("data");
        fs::create_dir_all(&data).map_err(|_| "无法创建视频下载目录")?;
        let stage = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(data)
            .map_err(|_| "无法创建视频下载目录")?;
        let (sender, receiver) = oneshot::channel();
        let this = self.clone();
        let video_id = id.clone();
        let destination = stage.path().join("video.mp4");
        let download = Download::new(library.dy.proxy.clone());
        library.downloads.0.call(move |queue| {
            let current_id = video_id.clone();
            let handle = download.download_with_result(
                ticket.download_id.to_string(),
                destination,
                move |progress| {
                    this.update_download(
                        &video_id,
                        Status::Downloading,
                        progress.received_bytes,
                        progress.total_bytes,
                    )
                },
                move |result| {
                    let _ = sender.send(result);
                },
            );
            queue.handle = Some(handle);
            if let Some(current) = queue
                .tasks
                .iter_mut()
                .find(|current| current.video.id == current_id)
            {
                current.status = Status::Downloading;
            }
        });
        library.publish();
        let file = receiver
            .await
            .map_err(|_| "下载已中断")?
            .map_err(|error| match error {
                DownloadError::Request(error) => error.to_string(),
                DownloadError::File(_) => "无法保存视频，请检查手机可用空间".into(),
            })?;
        self.update_download(
            id,
            Status::Saving,
            file.bytes_written,
            Some(file.bytes_written),
        );
        let cache = library.cache.clone();
        let video = task.video.clone();
        tokio::task::spawn_blocking(move || cache.complete(stage.path(), &video))
            .await
            .map_err(|_| "无法保存下载的视频")?
            .map_err(|_| "无法保存下载的视频")?;
        library.update_downloaded(id, true);
        Ok(())
    }

    fn update_download(&self, id: &str, status: Status, received: u64, total: Option<u64>) {
        let library = self.inner();
        let id = id.to_owned();
        library.downloads.0.call(move |queue| {
            if let Some(task) = queue.tasks.iter_mut().find(|task| task.video.id == id) {
                task.status = status;
                task.received = received;
                task.total = total;
            }
        });
        library.publish();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::service_proxy::ServiceProxy;

    use super::*;

    #[tokio::test]
    async fn offline_tasks_locate_the_thumbnail_moved_into_the_video_directory() {
        let root = tempfile::tempdir().unwrap();
        let proxy = ServiceProxy::new(
            Arc::new(crate::network::Network::new()),
            tokio::runtime::Handle::current(),
        );
        let library = DyLibrary::new(proxy, root.path().to_path_buf());
        let video: Video = serde_json::from_value(serde_json::json!({
            "id": "7", "title": "示例", "author": "博主", "duration_seconds": 24
        }))
        .unwrap();
        let cache = &library.inner().cache;
        cache.store_thumbnail(&video, b"preview").unwrap();
        cache.prepare(&video);
        library
            .import_downloads(
                &serde_json::json!([{
                    "video": video, "endpoint": "peer", "status": "queued",
                    "received": 0, "total": null, "error": null
                }])
                .to_string(),
            )
            .unwrap();
        let offline = library.offline_videos();
        assert_eq!(offline.tasks.len(), 1);
        let expected = root.path().join("data").join("7").join("thumbnail");
        assert_eq!(offline.tasks[0].thumbnail_path, Some(expected.clone()));
        assert_eq!(fs::read(expected).unwrap(), b"preview");
    }
}
