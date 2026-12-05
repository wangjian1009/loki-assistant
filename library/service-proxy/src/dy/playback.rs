use std::{collections::HashSet, convert::Infallible, net::Ipv4Addr, sync::Arc, time::Duration};

use futures_util::stream;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    body::{Bytes, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::{
    fs,
    io::AsyncReadExt,
    net::TcpListener,
    task::{JoinHandle, JoinSet},
};
use uuid::Uuid;

use crate::{
    actor::Actor,
    error::{InvalidRequestReason, NetworkReason, ResponsError},
    network::{HeaderField, ServiceRequest},
    service_proxy::ServiceProxy,
};

use super::{Dy, cache::PlaybackCacheLease, parse_video_id};

const CHUNK_LIMIT: usize = 512 * 1024;
const SEGMENT_LIMIT: usize = 16 * 1024 * 1024;
type Body = UnsyncBoxBody<Bytes, ResponsError>;

pub struct Playback {
    url: String,
    control: Option<PlaybackControl>,
    task: Option<JoinHandle<()>>,
}

impl Playback {
    pub(super) fn local(path: PathBuf) -> Self {
        Self {
            url: path.to_string_lossy().into_owned(),
            control: None,
            task: None,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn server_error(&self) -> Option<String> {
        self.control
            .as_ref()
            .and_then(PlaybackControl::latest_error)
    }

    pub(super) fn set_cache_lease(&self, lease: Option<PlaybackCacheLease>) {
        if let Some(control) = &self.control {
            control.0.call(move |state| state.cache_lease = lease);
        }
    }

    pub fn close(&self) {
        if let Some(task) = &self.task {
            task.abort();
        }
        if let Some(control) = &self.control {
            drop(control.0.call(|state| state.cache_lease.take()));
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.close();
    }
}

struct PlaybackPriority(Arc<ServiceProxy>);

impl PlaybackPriority {
    fn start(proxy: &Arc<ServiceProxy>) -> Self {
        proxy.start_playback();
        Self(proxy.clone())
    }
}

impl Drop for PlaybackPriority {
    fn drop(&mut self) {
        self.0.end_playback();
    }
}

/// POST /dy/media/{id}/sessions 的 201 响应：新建播放会话的资源标识。
#[derive(Deserialize)]
struct SessionCreated {
    session_id: Uuid,
}

struct SegmentError {
    index: usize,
    offset: usize,
    message: String,
}

#[derive(Default)]
struct PlaybackState {
    errors: Vec<SegmentError>,
    cache_lease: Option<PlaybackCacheLease>,
}

#[derive(Clone)]
struct PlaybackControl(Actor<PlaybackState>);

impl Default for PlaybackControl {
    fn default() -> Self {
        Self(Actor::start(PlaybackState::default(), "loki-dy-playback"))
    }
}

impl PlaybackControl {
    fn latest_error(&self) -> Option<String> {
        self.0
            .call(|state| state.errors.last().map(|error| error.message.clone()))
    }

    fn update(&self, index: usize, offset: usize, result: Result<(), &ResponsError>) {
        let message = match result {
            Ok(()) => None,
            Err(ResponsError::Services(error)) => Some(error.message.clone()),
            Err(_) => return,
        };
        self.0.post(move |state| {
            state
                .errors
                .retain(|error| error.index != index || error.offset != offset);
            if let Some(message) = message {
                state.errors.push(SegmentError {
                    index,
                    offset,
                    message,
                });
            }
        });
    }
}

struct Stream {
    proxy: Arc<ServiceProxy>,
    generation: u64,
    secret: Uuid,
    playlist: Bytes,
    remote_segments: String,
    segments: HashSet<usize>,
    cache: Option<PlaybackCache>,
    control: PlaybackControl,
}

impl Dy {
    pub async fn open_playback(&self, endpoint: &str, id: &str) -> Result<Playback, ResponsError> {
        self.open_cached_playback(endpoint, id, None).await
    }

    pub async fn open_cached_playback(
        &self,
        endpoint: &str,
        id: &str,
        directory: Option<&Path>,
    ) -> Result<Playback, ResponsError> {
        let video = parse_video_id(id).ok_or(InvalidRequestReason::InvalidPath)?;
        let generation = self.proxy.bound_generation(endpoint)?;
        let priority = PlaybackPriority::start(&self.proxy);
        let path = format!("/dy/media/{video}");
        // 会话资源化：先显式创建播放会话（201），再读取该会话下的 m3u8 原始文本。
        let create = ServiceRequest::<serde_json::Value> {
            method: Method::POST,
            path: format!("{path}/sessions"),
            query: vec![],
            headers: vec![],
            body: None,
        };
        let created = self
            .proxy
            .request::<SessionCreated>(generation, create)
            .await?;
        if created.status != StatusCode::CREATED {
            return Err(NetworkReason::InvalidResponse.into());
        }
        let session = created.data.session_id;
        let response = self
            .proxy
            .request_raw(
                generation,
                ServiceRequest::get(format!("{path}/sessions/{session}/index.m3u8")),
            )
            .await?;
        let manifest =
            String::from_utf8(response.data).map_err(|_| NetworkReason::InvalidResponse)?;
        let (playlist, remote_segments, segments) = local_manifest(&path, &session, &manifest)?;
        let cache = directory.map(|directory| PlaybackCache::new(directory, endpoint, &playlist));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| NetworkReason::ConnectFailed)?;
        let port = listener
            .local_addr()
            .map_err(|_| NetworkReason::ConnectFailed)?
            .port();
        let secret = Uuid::new_v4();
        let control = PlaybackControl::default();
        let stream = Arc::new(Stream {
            proxy: self.proxy.clone(),
            generation,
            secret,
            playlist,
            remote_segments,
            segments,
            cache,
            control: control.clone(),
        });
        let task = tokio::spawn(async move {
            let _priority = priority;
            serve(listener, stream).await;
        });
        Ok(Playback {
            url: format!("http://127.0.0.1:{port}/{secret}/index.m3u8"),
            control: Some(control),
            task: Some(task),
        })
    }
}

fn local_manifest(
    path: &str,
    session: &Uuid,
    manifest: &str,
) -> Result<(Bytes, String, HashSet<usize>), ResponsError> {
    if !manifest.starts_with("#EXTM3U\n") && !manifest.starts_with("#EXTM3U\r\n") {
        return Err(NetworkReason::InvalidResponse.into());
    }
    let prefix = format!("{path}/sessions/");
    let mut playlist = String::with_capacity(manifest.len());
    let mut segments = HashSet::new();
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty()
            || matches!(
                line,
                "#EXTM3U"
                    | "#EXT-X-ENDLIST"
                    | "#EXT-X-DISCONTINUITY"
                    | "#EXT-X-INDEPENDENT-SEGMENTS"
                    | "#EXT-X-PLAYLIST-TYPE:VOD"
            )
            || [
                "#EXT-X-VERSION:",
                "#EXT-X-TARGETDURATION:",
                "#EXT-X-MEDIA-SEQUENCE:",
                "#EXTINF:",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        {
            playlist.push_str(line);
        } else {
            let (current, resource) = line
                .strip_prefix(&prefix)
                .and_then(|line| line.split_once("/segments/"))
                .ok_or(NetworkReason::InvalidResponse)?;
            // 段行只允许引用刚创建的会话，防止播放列表指向他人会话
            if Uuid::parse_str(current).ok().as_ref() != Some(session) {
                return Err(NetworkReason::InvalidResponse.into());
            }
            let index = segment_index(resource).ok_or(NetworkReason::InvalidResponse)?;
            segments.insert(index);
            playlist.push_str(&format!("segments/{index}.ts"));
        }
        playlist.push('\n');
    }
    if segments.is_empty() {
        return Err(NetworkReason::InvalidResponse.into());
    }
    Ok((
        Bytes::from(playlist),
        format!("{prefix}{session}/segments"),
        segments,
    ))
}

fn segment_index(resource: &str) -> Option<usize> {
    let index = resource.strip_suffix(".ts")?;
    index
        .parse::<usize>()
        .ok()
        .filter(|value| value.to_string() == index)
}

async fn serve(listener: TcpListener, stream: Arc<Stream>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept(), if connections.len() < 4 => {
                let Ok((socket, _)) = accepted else { break };
                let stream = stream.clone();
                connections.spawn(async move {
                    let handler = service_fn(move |request| {
                        let stream = stream.clone();
                        async move { Ok::<_, Infallible>(stream.respond(request).await) }
                    });
                    let _ = http1::Builder::new()
                        .keep_alive(false)
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5))
                        .serve_connection(TokioIo::new(socket), handler)
                        .await;
                });
            }
        }
    }
}

impl Stream {
    async fn respond(self: Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        let response = |status| reply(status, "text/plain", Bytes::new());
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return response(StatusCode::METHOD_NOT_ALLOWED);
        }
        let Some(resource) = request
            .uri()
            .path()
            .strip_prefix('/')
            .and_then(|path| path.split_once('/'))
            .filter(|(secret, _)| Uuid::parse_str(secret).ok() == Some(self.secret))
            .map(|(_, resource)| resource)
        else {
            return response(StatusCode::NOT_FOUND);
        };
        let head = request.method() == Method::HEAD;
        if resource == "index.m3u8" {
            let body = if head {
                Bytes::new()
            } else {
                self.playlist.clone()
            };
            let mut result = reply(StatusCode::OK, "application/vnd.apple.mpegurl", body);
            result
                .headers_mut()
                .insert(header::CONTENT_LENGTH, self.playlist.len().into());
            return result;
        }
        let Some(index) = resource
            .strip_prefix("segments/")
            .and_then(segment_index)
            .filter(|index| self.segments.contains(index))
        else {
            return response(StatusCode::NOT_FOUND);
        };
        let range = request.headers().get(header::RANGE);
        let first = match self
            .chunk(
                index,
                0,
                if head || range.is_some() {
                    1
                } else {
                    CHUNK_LIMIT
                },
            )
            .await
        {
            Ok(value) => value,
            Err(_) => return response(StatusCode::BAD_GATEWAY),
        };
        let total = first.0;
        let Some((start, end)) = requested_range(range, total) else {
            let mut result = response(StatusCode::RANGE_NOT_SATISFIABLE);
            result.headers_mut().insert(
                header::CONTENT_RANGE,
                format!("bytes */{total}").parse().unwrap(),
            );
            return result;
        };
        let status = if range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };
        let body = if head {
            full(Bytes::new())
        } else {
            let first = (start == 0).then(|| {
                let bytes = Bytes::from(first.1);
                bytes.slice(..bytes.len().min(end))
            });
            self.segment_body(index, start..end, total, first)
        };
        let mut result = reply(status, "video/mp2t", Bytes::new());
        *result.body_mut() = body;
        let headers = result.headers_mut();
        headers.insert(
            header::ACCEPT_RANGES,
            header::HeaderValue::from_static("bytes"),
        );
        headers.insert(header::CONTENT_LENGTH, (end - start).into());
        if range.is_some() {
            headers.insert(
                header::CONTENT_RANGE,
                format!("bytes {start}-{}/{total}", end - 1)
                    .parse()
                    .unwrap(),
            );
        }
        result
    }

    fn segment_body(
        self: Arc<Self>,
        index: usize,
        range: std::ops::Range<usize>,
        total: usize,
        first: Option<Bytes>,
    ) -> Body {
        let data = stream::try_unfold(
            (self, range.start, first),
            move |(stream, offset, first)| {
                let end = range.end;
                async move {
                    if offset == end {
                        return Ok(None);
                    }
                    let bytes = match first {
                        Some(bytes) => bytes,
                        None => {
                            let (size, chunk) = stream
                                .chunk(index, offset, (end - offset).min(CHUNK_LIMIT))
                                .await?;
                            if size != total {
                                return Err(NetworkReason::InvalidResponse.into());
                            }
                            Bytes::from(chunk)
                        }
                    };
                    let next = offset + bytes.len();
                    Ok(Some((Frame::data(bytes), (stream, next, None))))
                }
            },
        );
        StreamBody::new(data).boxed_unsync()
    }

    async fn chunk(
        &self,
        index: usize,
        offset: usize,
        length: usize,
    ) -> Result<(usize, Vec<u8>), ResponsError> {
        let Some(cache) = &self.cache else {
            return self.remote_chunk(index, offset, length).await;
        };
        let base = offset / CHUNK_LIMIT * CHUNK_LIMIT;
        let (total, bytes) = match cache.read(index, base).await {
            Some(block) => block,
            None => {
                let (total, bytes) = self.remote_chunk(index, base, CHUNK_LIMIT).await?;
                cache.write(index, base, total, &bytes).await;
                (total, bytes)
            }
        };
        let start = offset - base;
        let end = (start + length).min(bytes.len());
        let part = bytes
            .get(start..end)
            .filter(|part| !part.is_empty())
            .ok_or(NetworkReason::InvalidResponse)?;
        Ok((total, part.to_vec()))
    }

    /// 分片按标准 HTTP Range 拉取原始字节：206 + Content-Range 给出分片总长。
    async fn remote_chunk(
        &self,
        index: usize,
        offset: usize,
        length: usize,
    ) -> Result<(usize, Vec<u8>), ResponsError> {
        let mut request = ServiceRequest::get(format!("{}/{index}.ts", self.remote_segments));
        request.headers.push(HeaderField {
            name: "range".into(),
            value: format!("bytes={offset}-{}", offset + length - 1),
        });
        let response = self
            .proxy
            .request_raw(self.generation, request)
            .await
            .inspect_err(|error| self.control.update(index, offset, Err(error)))?;
        if response.status != StatusCode::PARTIAL_CONTENT {
            return Err(NetworkReason::InvalidResponse.into());
        }
        let (start, end, total) =
            content_range(&response.headers).ok_or(NetworkReason::InvalidResponse)?;
        if start != offset
            || end < start
            || total <= offset
            || total > SEGMENT_LIMIT
            || response.data.len() != end + 1 - start
            || response.data.len() != length.min(total - offset)
        {
            return Err(NetworkReason::InvalidResponse.into());
        }
        self.control.update(index, offset, Ok(()));
        Ok((total, response.data))
    }
}

/// 解析 206 响应的 `Content-Range: bytes {start}-{end}/{total}` 头。
fn content_range(headers: &[HeaderField]) -> Option<(usize, usize, usize)> {
    let value = headers
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case("content-range"))?
        .value
        .trim();
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((
        start.trim().parse().ok()?,
        end.trim().parse().ok()?,
        total.trim().parse().ok()?,
    ))
}

struct PlaybackCache {
    directory: PathBuf,
    namespace: String,
}

impl PlaybackCache {
    fn new(directory: &Path, endpoint: &str, playlist: &[u8]) -> Self {
        let mut digest = Sha256::new();
        digest.update(endpoint.as_bytes());
        digest.update([0]);
        digest.update(playlist);
        Self {
            directory: directory.to_owned(),
            namespace: digest
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        }
    }

    fn block_path(&self, index: usize, offset: usize) -> PathBuf {
        self.directory
            .join(format!("hls-{}-{index}-{offset}", self.namespace))
    }

    async fn read(&self, index: usize, offset: usize) -> Option<(usize, Vec<u8>)> {
        let file = fs::File::open(self.block_path(index, offset)).await.ok()?;
        let mut block = Vec::new();
        file.take((CHUNK_LIMIT + 9) as u64)
            .read_to_end(&mut block)
            .await
            .ok()?;
        let (size, content) = block.split_at_checked(8)?;
        let total = usize::try_from(u64::from_be_bytes(size.try_into().ok()?)).ok()?;
        if total <= offset
            || total > SEGMENT_LIMIT
            || content.len() != CHUNK_LIMIT.min(total - offset)
        {
            return None;
        }
        Some((total, content.to_vec()))
    }

    async fn write(&self, index: usize, offset: usize, total: usize, bytes: &[u8]) {
        let directory = self.directory.clone();
        let destination = self.block_path(index, offset);
        let mut block = Vec::with_capacity(8 + bytes.len());
        block.extend_from_slice(&(total as u64).to_be_bytes());
        block.extend_from_slice(bytes);
        let _ = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            use std::io::Write;
            let mut temp = tempfile::NamedTempFile::new_in(directory)?;
            temp.write_all(&block)?;
            temp.persist(destination)?;
            Ok(())
        })
        .await;
    }
}

fn requested_range(range: Option<&header::HeaderValue>, total: usize) -> Option<(usize, usize)> {
    let Some(range) = range else {
        return Some((0, total));
    };
    let (start, end) = range
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?
        .split_once('-')?;
    if start.is_empty() {
        let count = end.parse::<usize>().ok()?.min(total);
        return (count != 0).then_some((total - count, total));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        total
    } else {
        end.parse::<usize>().ok()?.saturating_add(1).min(total)
    };
    (start < end).then_some((start, end))
}

fn full(bytes: Bytes) -> Body {
    Full::new(bytes)
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn reply(status: StatusCode, kind: &'static str, bytes: Bytes) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, kind)
        .header(header::CACHE_CONTROL, "no-store")
        .body(full(bytes))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_keeps_the_latest_unresolved_server_error() {
        let server_error = |message: &str| {
            ResponsError::api(
                &serde_json::json!({
                    "status": 502,
                    "error": {"source": "business", "code": "dy-upstream-error", "message": message}
                }),
                502,
            )
            .unwrap()
        };
        let first = server_error("Dy 上游请求失败，请稍后重试。");
        let second = server_error("视频分片暂不可用。");
        let network: ResponsError = NetworkReason::ReceiveFailed.into();
        let errors = PlaybackControl::default();

        errors.update(0, 0, Err(&network));
        assert_eq!(errors.latest_error(), None);
        errors.update(0, 0, Err(&first));
        errors.update(0, CHUNK_LIMIT, Err(&second));
        errors.update(1, 0, Ok(()));
        assert_eq!(errors.latest_error().as_deref(), Some(second.message()));
        errors.update(0, CHUNK_LIMIT, Ok(()));
        assert_eq!(errors.latest_error().as_deref(), Some(first.message()));
        errors.update(0, 0, Ok(()));
        assert_eq!(errors.latest_error(), None);
    }

    #[test]
    fn local_playlist_can_only_reference_its_video_session() {
        let session = Uuid::new_v4();
        let path = "/dy/media/18";
        let source = format!(
            "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:1,\n{path}/sessions/{session}/segments/0.ts\n#EXT-X-ENDLIST\n"
        );
        let (local, remote, segments) = local_manifest(path, &session, &source).unwrap();
        assert!(
            std::str::from_utf8(&local)
                .unwrap()
                .contains("\nsegments/0.ts\n")
        );
        assert_eq!(remote, format!("{path}/sessions/{session}/segments"));
        assert_eq!(segments, HashSet::from([0]));
        assert!(local_manifest("/dy/media/19", &session, &source).is_err());
        // 段行引用其他会话（包括刚创建会话之外的任何 uuid）一律拒绝
        let foreign = source.replace(&session.to_string(), &Uuid::new_v4().to_string());
        assert!(local_manifest(path, &session, &foreign).is_err());
        let key = source.replace(
            "#EXTINF",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"https://example.org/key\"\n#EXTINF",
        );
        assert!(local_manifest(path, &session, &key).is_err());
    }

    #[test]
    fn content_range_header_parsing() {
        let headers = |value: &str| {
            vec![HeaderField {
                name: "Content-Range".into(),
                value: value.into(),
            }]
        };
        assert_eq!(
            content_range(&headers("bytes 0-1023/5000")),
            Some((0, 1023, 5000))
        );
        assert_eq!(
            content_range(&headers("bytes 512-999/1000")),
            Some((512, 999, 1000))
        );
        // 终态形式与畸形头不解析
        assert_eq!(content_range(&headers("bytes */1000")), None);
        assert_eq!(content_range(&headers("chunks 0-1/2")), None);
        assert_eq!(content_range(&[]), None);
    }

    #[test]
    fn byte_ranges_are_bounded_by_the_segment() {
        let parse = |value| {
            let header = header::HeaderValue::from_static(value);
            requested_range(Some(&header), 10)
        };
        assert_eq!(requested_range(None, 10), Some((0, 10)));
        assert_eq!(parse("bytes=4-"), Some((4, 10)));
        assert_eq!(parse("bytes=-3"), Some((7, 10)));
        assert_eq!(parse("bytes=9-99"), Some((9, 10)));
        assert_eq!(parse("bytes=10-"), None);
        assert_eq!(parse("bytes=0-1,3-4"), None);
    }

    #[tokio::test]
    async fn segment_range_crosses_cached_block_boundary() {
        let directory = tempfile::tempdir().unwrap();
        let playlist = Bytes::from_static(b"#EXTM3U\n");
        let cache = PlaybackCache::new(directory.path(), "endpoint", &playlist);
        let total = CHUNK_LIMIT + 4;
        cache.write(0, 0, total, &vec![b'a'; CHUNK_LIMIT]).await;
        cache.write(0, CHUNK_LIMIT, total, b"bcde").await;
        let stream = Arc::new(Stream {
            proxy: ServiceProxy::new(
                Arc::new(crate::network::Network::new()),
                tokio::runtime::Handle::current(),
            ),
            generation: 0,
            secret: Uuid::new_v4(),
            playlist,
            remote_segments: String::new(),
            segments: HashSet::from([0]),
            cache: Some(cache),
            control: PlaybackControl::default(),
        });
        let body = stream
            .segment_body(0, (CHUNK_LIMIT - 2)..(CHUNK_LIMIT + 2), total, None)
            .collect()
            .await
            .unwrap();
        assert_eq!(body.to_bytes(), Bytes::from_static(b"aabc"));
    }
}
