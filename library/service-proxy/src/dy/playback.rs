use std::{collections::HashSet, convert::Infallible, net::Ipv4Addr, sync::Arc, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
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
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
};
use uuid::Uuid;

use crate::{
    error::{InvalidRequestReason, NetworkReason, ResponsError},
    network::{QueryParameter, ServiceRequest},
    service_proxy::ServiceProxy,
};

use super::{Dy, parse_video_id};

const CHUNK_LIMIT: usize = 512 * 1024;
const SEGMENT_LIMIT: usize = 16 * 1024 * 1024;
type Body = UnsyncBoxBody<Bytes, ResponsError>;

pub struct Playback {
    url: String,
    task: JoinHandle<()>,
}

impl Playback {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn close(&self) {
        self.task.abort();
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Deserialize)]
struct Manifest {
    playlist: String,
}

#[derive(Deserialize)]
struct Chunk {
    offset: usize,
    total_bytes: usize,
    data_base64: String,
}

struct Stream {
    proxy: Arc<ServiceProxy>,
    generation: u64,
    secret: Uuid,
    playlist: Bytes,
    remote_segments: String,
    segments: HashSet<usize>,
}

impl Dy {
    pub async fn open_playback(&self, endpoint: &str, id: &str) -> Result<Playback, ResponsError> {
        let video = parse_video_id(id).ok_or(InvalidRequestReason::InvalidPath)?;
        let generation = self.proxy.bound_generation(endpoint)?;
        let path = format!("/dy/media/{video}");
        let request = ServiceRequest::get(format!("{path}/index.m3u8"));
        let manifest = self
            .proxy
            .request::<Manifest>(generation, request)
            .await?
            .data;
        let (playlist, remote_segments, segments) = local_manifest(&path, &manifest.playlist)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| NetworkReason::ConnectFailed)?;
        let port = listener
            .local_addr()
            .map_err(|_| NetworkReason::ConnectFailed)?
            .port();
        let secret = Uuid::new_v4();
        let stream = Arc::new(Stream {
            proxy: self.proxy.clone(),
            generation,
            secret,
            playlist,
            remote_segments,
            segments,
        });
        let task = tokio::spawn(serve(listener, stream));
        Ok(Playback {
            url: format!("http://127.0.0.1:{port}/{secret}/index.m3u8"),
            task,
        })
    }
}

fn local_manifest(
    path: &str,
    manifest: &str,
) -> Result<(Bytes, String, HashSet<usize>), ResponsError> {
    if !manifest.starts_with("#EXTM3U\n") && !manifest.starts_with("#EXTM3U\r\n") {
        return Err(NetworkReason::InvalidResponse.into());
    }
    let prefix = format!("{path}/sessions/");
    let mut playlist = String::with_capacity(manifest.len());
    let mut session = None;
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
            let current = Uuid::parse_str(current).map_err(|_| NetworkReason::InvalidResponse)?;
            if *session.get_or_insert(current) != current {
                return Err(NetworkReason::InvalidResponse.into());
            }
            let index = segment_index(resource).ok_or(NetworkReason::InvalidResponse)?;
            segments.insert(index);
            playlist.push_str(&format!("segments/{index}.ts"));
        }
        playlist.push('\n');
    }
    let session = session.ok_or(NetworkReason::InvalidResponse)?;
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
        let mut request = ServiceRequest::get(format!("{}/{index}.ts", self.remote_segments));
        request.query = vec![
            QueryParameter {
                name: "offset".into(),
                value: offset.to_string(),
            },
            QueryParameter {
                name: "length".into(),
                value: length.to_string(),
            },
        ];
        let chunk = self
            .proxy
            .request::<Chunk>(self.generation, request)
            .await?
            .data;
        if chunk.offset != offset
            || chunk.total_bytes <= offset
            || chunk.total_bytes > SEGMENT_LIMIT
        {
            return Err(NetworkReason::InvalidResponse.into());
        }
        let bytes = STANDARD
            .decode(chunk.data_base64)
            .map_err(|_| NetworkReason::InvalidResponse)?;
        if bytes.len() != length.min(chunk.total_bytes - offset) {
            return Err(NetworkReason::InvalidResponse.into());
        }
        Ok((chunk.total_bytes, bytes))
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
    fn local_playlist_can_only_reference_its_video_session() {
        let session = Uuid::new_v4();
        let path = "/dy/media/18";
        let source = format!(
            "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:1,\n{path}/sessions/{session}/segments/0.ts\n#EXT-X-ENDLIST\n"
        );
        let (local, remote, segments) = local_manifest(path, &source).unwrap();
        assert!(
            std::str::from_utf8(&local)
                .unwrap()
                .contains("\nsegments/0.ts\n")
        );
        assert_eq!(remote, format!("{path}/sessions/{session}/segments"));
        assert_eq!(segments, HashSet::from([0]));
        assert!(local_manifest("/dy/media/19", &source).is_err());
        let multiple = format!("{source}{path}/sessions/{}/segments/1.ts\n", Uuid::new_v4());
        assert!(local_manifest(path, &multiple).is_err());
        let key = source.replace(
            "#EXTINF",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"https://example.org/key\"\n#EXTINF",
        );
        assert!(local_manifest(path, &key).is_err());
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
}
