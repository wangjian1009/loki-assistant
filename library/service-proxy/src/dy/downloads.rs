use std::{fs, path::Path, sync::Mutex};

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
}

#[derive(Serialize)]
pub struct OfflineLibrary {
    videos: Vec<LocalVideo>,
    tasks: Vec<OfflineTask>,
    error: Option<String>,
}

pub(super) struct Downloads(Mutex<Queue>);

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
        Self(Mutex::new(queue))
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
        let queue = self.inner().downloads.0.lock().unwrap();
        let endpoint = self.inner().endpoint();
        OfflineLibrary {
            videos: self.inner().cache.offline(),
            tasks: queue
                .tasks
                .iter()
                .map(|task| OfflineTask {
                    task: task.clone(),
                    waiting_for_connection: endpoint.as_deref() != Some(&task.endpoint),
                })
                .collect(),
            error: queue.error.clone(),
        }
    }

    pub fn import_downloads(&self, contents: &str) -> Result<(), String> {
        let library = self.inner();
        let mut queue = library.downloads.0.lock().unwrap();
        if queue.migrated {
            return Ok(());
        }
        if library.cache.root.join(QUEUE_FILE).exists() {
            return Err("无法读取下载记录".into());
        }
        let tasks = serde_json::from_str(contents).map_err(|_| "无法读取旧下载记录")?;
        queue.tasks = recover(&library.cache, tasks);
        queue.save(&library.cache.root)?;
        drop(queue);
        library.publish();
        self.run_downloads();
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
        let task = self
            .inner()
            .downloads
            .0
            .lock()
            .unwrap()
            .tasks
            .iter()
            .find(|task| task.video.id == id && task.status == Status::Failed)
            .cloned();
        if let Some(task) = task {
            self.enqueue(task.video, task.endpoint)?;
        }
        Ok(())
    }

    fn enqueue(&self, video: Video, endpoint: String) -> Result<(), String> {
        let library = self.inner();
        let mut queue = library.downloads.0.lock().unwrap();
        if queue.tasks.iter().any(|task| {
            task.video.id == video.id && !matches!(task.status, Status::Completed | Status::Failed)
        }) {
            return Ok(());
        }
        let previous = queue.tasks.clone();
        queue.tasks.retain(|task| task.video.id != video.id);
        queue.tasks.push(Task {
            video,
            endpoint,
            status: Status::Queued,
            received: 0,
            total: None,
            error: None,
        });
        if let Err(error) = queue.save(&library.cache.root) {
            queue.tasks = previous;
            library.publish();
            return Err(error);
        }
        drop(queue);
        library.publish();
        self.run_downloads();
        Ok(())
    }

    pub fn cancel_download(&self, id: &str) {
        let mut queue = self.inner().downloads.0.lock().unwrap();
        if queue.active.as_deref() == Some(id)
            && let Some(handle) = queue.handle.as_mut()
        {
            handle.cancel();
        }
    }

    pub fn delete_download(&self, id: &str) -> Result<(), String> {
        let library = self.inner();
        let mut queue = library.downloads.0.lock().unwrap();
        if queue.active.as_deref() == Some(id) {
            return Ok(());
        }
        library.cache.delete(id).map_err(|_| "无法删除本地视频")?;
        queue.tasks.retain(|task| task.video.id != id);
        let saved = queue.save(&library.cache.root);
        drop(queue);
        library.update_downloaded(id, false);
        library.publish();
        saved
    }

    pub(super) fn run_downloads(&self) {
        let library = self.inner();
        let Some(endpoint) = library.endpoint() else {
            return;
        };
        let mut queue = library.downloads.0.lock().unwrap();
        if queue.active.is_some() || *library.dy.proxy.active_playbacks.borrow() != 0 {
            return;
        }
        let Some(task) = queue
            .tasks
            .iter_mut()
            .find(|task| task.status == Status::Queued && task.endpoint == endpoint)
        else {
            return;
        };
        task.status = Status::Starting;
        let task = task.clone();
        queue.active = Some(task.video.id.clone());
        let _ = queue.save(&library.cache.root);
        drop(queue);
        library.publish();
        let this = self.clone();
        library.dy.proxy.spawn(async move {
            let result = this.run_download(&task).await;
            let library = this.inner();
            {
                let mut queue = library.downloads.0.lock().unwrap();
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
                let _ = queue.save(&library.cache.root);
            }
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
        let sender = std::sync::Arc::new(Mutex::new(Some(sender)));
        let failure = sender.clone();
        let this = self.clone();
        let video_id = id.clone();
        {
            let mut queue = library.downloads.0.lock().unwrap();
            let handle = Download::new(library.dy.proxy.clone()).download_to_file(
                ticket.download_id.to_string(),
                stage.path().join("video.mp4"),
                move |progress| {
                    this.update_download(
                        &video_id,
                        Status::Downloading,
                        progress.received_bytes,
                        progress.total_bytes,
                    )
                },
                move |file| {
                    if let Some(sender) = sender.lock().unwrap().take() {
                        let _ = sender.send(Ok(file));
                    }
                },
                move |error| {
                    if let Some(sender) = failure.lock().unwrap().take() {
                        let _ = sender.send(Err(error));
                    }
                },
            );
            queue.handle = Some(handle);
            if let Some(current) = queue
                .tasks
                .iter_mut()
                .find(|current| current.video.id == *id)
            {
                current.status = Status::Downloading;
            }
        }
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
        let mut queue = library.downloads.0.lock().unwrap();
        if let Some(task) = queue.tasks.iter_mut().find(|task| task.video.id == id) {
            task.status = status;
            task.received = received;
            task.total = total;
        }
        drop(queue);
        library.publish();
    }
}
