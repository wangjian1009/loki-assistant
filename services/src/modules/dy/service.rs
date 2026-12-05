use std::{
    collections::VecDeque,
    future::Future,
    io,
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::body::Bytes;
use iroh::EndpointId;
use reqwest::Url;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncWriteExt, DuplexStream},
    process::Command,
    sync::Semaphore,
    time::{timeout, timeout_at},
};
use uuid::Uuid;

use super::{
    config,
    playback::Playback,
    protocol::{Error, SearchPage},
    upstream::{Session, Upstream},
};
use crate::{modules::config::service::ConfigService, process::Process};

const THUMBNAIL_TTL: Duration = Duration::from_secs(30 * 60);
const THUMBNAIL_LIMIT: usize = 512;
const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(9);
const PLAYBACK_CREDENTIAL_REFRESH: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub(crate) struct DyService {
    config: Arc<ConfigService>,
    account: Process<Account>,
    image_jobs: Arc<Semaphore>,
    upstream: Upstream,
    playback: Playback,
}

#[derive(Default)]
struct Account {
    fingerprint: Option<[u8; 32]>,
    credentials_checked: Option<Instant>,
    session: Option<Arc<Session>>,
    last_login_failure: Option<(Instant, Error)>,
    epoch: u64,
    thumbnails: VecDeque<Thumbnail>,
}

struct Thumbnail {
    video_id: u64,
    peer: Option<EndpointId>,
    expires: Instant,
    sources: Vec<Url>,
}

pub(super) struct Image {
    pub data: Vec<u8>,
    pub content_type: &'static str,
}

impl DyService {
    #[cfg(test)]
    pub(crate) async fn playback_fixture(
        root: &std::path::Path,
    ) -> (Self, Vec<u8>, tokio::task::JoinHandle<()>) {
        let mut service = Self::new(Arc::new(config::tests::account_fixture(root)));
        let (router, expected) = super::upstream::tests::playback_fixture();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        service.upstream = Upstream::fixture(format!("http://{}", listener.local_addr().unwrap()));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (service, expected, task)
    }

    pub(crate) fn new(config: Arc<ConfigService>) -> Self {
        Self {
            config,
            account: Process::start(Account::default()),
            image_jobs: Arc::new(Semaphore::new(8)),
            upstream: Upstream::new(),
            playback: Playback::new(),
        }
    }

    async fn session(&self, rejected: Option<Arc<Session>>) -> Result<(Arc<Session>, u64), Error> {
        let config = Arc::clone(&self.config);
        let upstream = self.upstream.clone();
        let requested_at = Instant::now();
        self.account
            .with(move |state| {
                Box::pin(async move {
                    let credentials = config::credentials(&config).await;
                    state.update_fingerprint(
                        credentials
                            .as_ref()
                            .ok()
                            .map(|(username, password)| credential_fingerprint(username, password)),
                    );
                    let (username, password) = credentials?;
                    if let Some(session) = &state.session
                        && !rejected
                            .as_ref()
                            .is_some_and(|previous| Arc::ptr_eq(previous, session))
                    {
                        return Ok((Arc::clone(session), state.epoch));
                    }
                    // 等待同一轮登录的请求共享失败结果，后续新请求仍可发起登录。
                    if let Some((finished, error)) = state.last_login_failure
                        && requested_at < finished
                    {
                        return Err(error);
                    }
                    state.session = None;
                    let session = match upstream.login(&username, &password).await {
                        Ok(session) => Arc::new(session),
                        Err(error) => {
                            state.last_login_failure = Some((Instant::now(), error));
                            return Err(error);
                        }
                    };
                    state.last_login_failure = None;
                    state.session = Some(Arc::clone(&session));
                    Ok((session, state.epoch))
                })
            })
            .await
    }

    async fn authorized<T, F>(
        &self,
        operation: impl Fn(Upstream, Arc<Session>) -> F,
    ) -> Result<(T, u64), Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        let (session, epoch) = self.session(None).await?;
        match operation(self.upstream.clone(), Arc::clone(&session)).await {
            Ok(value) => Ok((value, epoch)),
            Err(Error::AuthRequired) => {
                let (session, epoch) = self.session(Some(session)).await?;
                let result = operation(self.upstream.clone(), Arc::clone(&session)).await;
                if result
                    .as_ref()
                    .is_err_and(|error| *error == Error::AuthRequired)
                {
                    self.account
                        .call(move |state| {
                            if state
                                .session
                                .as_ref()
                                .is_some_and(|current| Arc::ptr_eq(current, &session))
                            {
                                state.session = None;
                            }
                        })
                        .await;
                }
                Ok((result?, epoch))
            }
            Err(error) => Err(error),
        }
    }

    pub(super) async fn search(
        &self,
        peer: Option<EndpointId>,
        keyword: String,
        page: u32,
    ) -> Result<SearchPage, Error> {
        let (result, epoch) = self
            .authorized(|upstream, session| {
                let keyword = keyword.clone();
                async move { upstream.search(&session, &keyword, page).await }
            })
            .await?;
        Ok(self.cache_list_thumbnails(peer, result, epoch).await)
    }

    pub(super) async fn author_videos(
        &self,
        peer: Option<EndpointId>,
        author_id: u64,
        page: u32,
    ) -> Result<SearchPage, Error> {
        let (result, epoch) = self
            .authorized(|upstream, session| async move {
                upstream.author_videos(&session, author_id, page).await
            })
            .await?;
        Ok(self.cache_list_thumbnails(peer, result, epoch).await)
    }

    async fn cache_list_thumbnails(
        &self,
        peer: Option<EndpointId>,
        mut result: SearchPage,
        epoch: u64,
    ) -> SearchPage {
        self.account
            .call(move |state| {
                for item in &mut result.items {
                    let sources = std::mem::take(&mut item.thumbnail_sources);
                    if state.epoch == epoch
                        && !sources.is_empty()
                        && let Ok(id) = item.id.parse()
                    {
                        state.insert_thumbnail(peer, id, sources);
                    }
                }
                result
            })
            .await
    }

    pub(super) async fn media(&self, id: u64) -> Result<Url, Error> {
        self.authorized_media(id).await.map(|(url, _)| url)
    }

    pub(super) async fn produce_mp4(
        &self,
        url: Url,
        mut destination: DuplexStream,
    ) -> io::Result<()> {
        let mut child = Command::new("ffmpeg")
            .env("PATH", ffmpeg_path())
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-protocol_whitelist",
                "pipe",
                "-f",
                "mpegts",
                "-i",
                "pipe:0",
                "-map",
                "0:v:0",
                "-map",
                "0:a:0?",
                "-c",
                "copy",
                "-bsf:a",
                "aac_adtstoasc",
                "-movflags",
                "+frag_keyframe+empty_moov+default_base_moof",
                "-f",
                "mp4",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("无法写入视频管道"))?;
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("无法读取视频管道"))?;
        let (_, count) = tokio::try_join!(
            self.playback.write_transport(&self.upstream, &url, input),
            tokio::io::copy(&mut output, &mut destination),
        )?;
        if !child.wait().await?.success() || count == 0 {
            return Err(io::Error::other("视频流封装失败"));
        }
        Ok(())
    }

    async fn authorized_media(&self, id: u64) -> Result<(Url, u64), Error> {
        self.authorized(|upstream, session| async move { upstream.media(&session, id).await })
            .await
    }

    pub(super) async fn create_session(
        &self,
        peer: Option<EndpointId>,
        id: u64,
    ) -> Result<Uuid, Error> {
        let (url, epoch) = self.authorized_media(id).await?;
        self.playback
            .create_session(&self.upstream, url, peer, epoch, id)
            .await
    }

    pub(super) async fn playlist(
        &self,
        peer: Option<EndpointId>,
        video_id: u64,
        session_id: Uuid,
    ) -> Result<String, Error> {
        let epoch = self
            .account_lookup(Some(PLAYBACK_CREDENTIAL_REFRESH), |state| state.epoch)
            .await;
        self.playback
            .playlist(peer, epoch, video_id, session_id)
            .await
    }

    pub(super) async fn segment(
        &self,
        peer: Option<EndpointId>,
        video_id: u64,
        session_id: Uuid,
        index: usize,
    ) -> Result<Bytes, Error> {
        let epoch = self
            .account_lookup(Some(PLAYBACK_CREDENTIAL_REFRESH), |state| state.epoch)
            .await;
        self.playback
            .segment(&self.upstream, peer, epoch, video_id, session_id, index)
            .await
    }

    pub(super) async fn thumbnail(
        &self,
        peer: Option<EndpointId>,
        id: u64,
    ) -> Result<Image, Error> {
        let deadline = tokio::time::Instant::now() + THUMBNAIL_TIMEOUT;
        let cached = self
            .account_lookup(None, move |state| state.thumbnail(peer, id))
            .await;
        let sources = if let Some(cached) = cached {
            cached
        } else {
            let (sources, epoch) = self
                .authorized(
                    |upstream, session| async move { upstream.thumbnail(&session, id).await },
                )
                .await?;
            let cached = sources.clone();
            self.account
                .call(move |state| {
                    if state.epoch == epoch {
                        state.insert_thumbnail(peer, id, cached);
                    }
                })
                .await;
            sources
        };
        let _permit = timeout(Duration::from_secs(5), self.image_jobs.acquire())
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::ThumbnailUpstream)?;
        match self.upstream.first_image(&sources).await {
            Ok((data, content_type)) => Ok(Image { data, content_type }),
            Err(error) => timeout_at(deadline, self.video_thumbnail(id))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or(error),
        }
    }

    async fn video_thumbnail(&self, id: u64) -> Result<Image, Error> {
        let (url, _) = self.authorized_media(id).await?;
        let segment = self.playback.first_segment(&self.upstream, &url).await?;
        let data = frame_jpeg(segment)
            .await
            .map_err(|_| Error::ThumbnailUpstream)?;
        Ok(Image {
            data,
            content_type: "image/jpeg",
        })
    }

    async fn account_lookup<T: Send + 'static>(
        &self,
        reuse_for: Option<Duration>,
        read: impl FnOnce(&mut Account) -> T + Send + 'static,
    ) -> T {
        let config = Arc::clone(&self.config);
        self.account
            .with(move |state| {
                Box::pin(async move {
                    if !reuse_for.is_some_and(|reuse_for| {
                        state
                            .credentials_checked
                            .is_some_and(|checked| checked.elapsed() < reuse_for)
                    }) {
                        let fingerprint =
                            config::credentials(&config)
                                .await
                                .ok()
                                .map(|(username, password)| {
                                    credential_fingerprint(&username, &password)
                                });
                        state.update_fingerprint(fingerprint);
                    }
                    read(state)
                })
            })
            .await
    }
}

fn credential_fingerprint(username: &str, password: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(username.len().to_be_bytes());
    hash.update(username.as_bytes());
    hash.update(password.as_bytes());
    hash.finalize().into()
}

impl Account {
    fn update_fingerprint(&mut self, fingerprint: Option<[u8; 32]>) {
        self.credentials_checked = Some(Instant::now());
        if self.fingerprint != fingerprint {
            self.fingerprint = fingerprint;
            self.session = None;
            self.last_login_failure = None;
            self.epoch = self.epoch.wrapping_add(1);
            self.thumbnails.clear();
        }
    }

    fn prune(&mut self, now: Instant) {
        while self
            .thumbnails
            .front()
            .is_some_and(|entry| entry.expires <= now)
        {
            self.thumbnails.pop_front();
        }
    }

    fn insert_thumbnail(&mut self, peer: Option<EndpointId>, video_id: u64, sources: Vec<Url>) {
        let now = Instant::now();
        self.prune(now);
        self.thumbnails
            .retain(|entry| entry.peer != peer || entry.video_id != video_id);
        if self.thumbnails.len() >= THUMBNAIL_LIMIT {
            self.thumbnails.pop_front();
        }
        self.thumbnails.push_back(Thumbnail {
            video_id,
            peer,
            expires: now + THUMBNAIL_TTL,
            sources,
        });
    }

    fn thumbnail(&mut self, peer: Option<EndpointId>, id: u64) -> Option<Vec<Url>> {
        self.prune(Instant::now());
        self.thumbnails
            .iter()
            .find(|entry| entry.video_id == id && entry.peer == peer)
            .map(|entry| entry.sources.clone())
    }
}

async fn frame_jpeg(segment: Vec<u8>) -> io::Result<Vec<u8>> {
    let mut child = Command::new("ffmpeg")
        .env("PATH", ffmpeg_path())
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "pipe",
            "-probesize",
            "1048576",
            "-analyzeduration",
            "1000000",
            "-threads",
            "1",
            "-f",
            "mpegts",
            "-i",
            "pipe:0",
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-filter_threads",
            "1",
            "-vf",
            "scale=360:360:force_original_aspect_ratio=decrease",
            "-c:v",
            "mjpeg",
            "-threads",
            "1",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("无法写入视频分片"))?;
    // 首帧生成后 FFmpeg 可能提前关闭输入管道，以输出校验为准。
    let (_, output) = tokio::join!(
        async move { input.write_all(&segment).await },
        child.wait_with_output()
    );
    let output = output?;
    if !output.status.success()
        || !matches!(
            image::guess_format(&output.stdout),
            Ok(image::ImageFormat::Jpeg)
        )
    {
        return Err(io::Error::other("无法生成 Dy 视频缩略图"));
    }
    Ok(output.stdout)
}

fn ffmpeg_path() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let directories = std::env::split_paths(&path)
        .filter(|path| path.is_absolute())
        .chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    std::env::join_paths(directories).unwrap_or_else(|_| "/usr/bin:/bin".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn download_transport_writes_decrypted_mpeg_ts() {
        let root = tempfile::tempdir().unwrap();
        let (service, expected, server) = DyService::playback_fixture(root.path()).await;
        let url = service.media(123).await.unwrap();
        let mut output = Vec::new();
        service
            .playback
            .write_transport(&service.upstream, &url, &mut output)
            .await
            .unwrap();
        assert_eq!(output, expected);
        server.abort();
    }

    #[test]
    fn thumbnail_references_are_partitioned_and_cleared_after_a_credential_change() {
        let mut account = Account::default();
        account.update_fingerprint(Some(credential_fingerprint("test", "first")));
        let peer = iroh::SecretKey::generate().public();
        let url = Url::parse("https://new2.qnlycc.cn/360.webp").unwrap();
        let id = 123;
        account.insert_thumbnail(Some(peer), id, vec![url.clone()]);
        assert_eq!(account.thumbnail(Some(peer), id), Some(vec![url]));
        assert!(account.thumbnail(None, id).is_none());
        account.update_fingerprint(Some(credential_fingerprint("test", "second")));
        assert!(account.thumbnail(Some(peer), id).is_none());
    }

    #[tokio::test]
    async fn missing_account_is_reported_on_the_first_request() {
        use axum::{
            body::{Body, to_bytes},
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;

        let fixture = tempfile::tempdir().unwrap();
        let service = DyService::new(Arc::new(config::tests::fixture_config(fixture.path())));
        let router = service.router(crate::modules::download::DownloadService::new());
        let response = router
            .oneshot(
                Request::get("/dy/search?q=travel")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["code"], "dy-config-required");
    }
}
