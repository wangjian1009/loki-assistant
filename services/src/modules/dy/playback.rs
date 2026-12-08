use std::{
    collections::{HashMap, VecDeque},
    fmt::Write as _,
    sync::Arc,
    time::Duration,
};

use aes::Aes128;
use axum::body::Bytes;
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use iroh::EndpointId;
use reqwest::Url;
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::{OnceCell, Semaphore, SemaphorePermit, oneshot},
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    media_cache::MediaKind,
    protocol::Error,
    upstream::{MediaTransfer, Upstream, media_url},
};
use crate::process::Process;

const IDLE: Duration = Duration::from_secs(120);
const MAX_SESSIONS: usize = 32;
const MAX_PLAYLIST: usize = 512 * 1024;
const MAX_SEGMENTS: usize = 4096;
const MAX_SEGMENT: usize = 16 * 1024 * 1024;
const MAX_CACHE: usize = 48 * 1024 * 1024;
const SEGMENT_TIMEOUT: Duration = Duration::from_secs(12);
const TS_PACKET_SIZE: usize = 188;

#[derive(Clone, Debug)]
pub(super) struct Playback {
    registry: Process<Registry>,
    jobs: Arc<Semaphore>,
}

#[derive(Default)]
struct Registry {
    sessions: HashMap<Uuid, ActiveSession>,
    cache: VecDeque<((Uuid, usize), Bytes)>,
    cached_bytes: usize,
}

struct ActiveSession {
    owner: Option<EndpointId>,
    epoch: u64,
    video_id: u64,
    expires: Instant,
    media: Arc<Media>,
    playlist: String,
    fill: Process<()>,
}

struct Media {
    target_duration: u32,
    independent: bool,
    segments: Vec<Segment>,
}

struct Segment {
    duration: String,
    discontinuity: bool,
    url: Url,
    encryption: Option<Encryption>,
}

type Key = Zeroizing<[u8; 16]>;

#[derive(Clone)]
struct Encryption {
    url: Url,
    key: Arc<OnceCell<Key>>,
    iv: Option<[u8; 16]>,
}

impl Playback {
    pub(super) fn new() -> Self {
        Self {
            registry: Process::start(Registry::default()),
            jobs: Arc::new(Semaphore::new(4)),
        }
    }

    async fn permit(&self) -> Result<SemaphorePermit<'_>, Error> {
        timeout(Duration::from_secs(3), self.jobs.acquire())
            .await
            .map_err(|_| Error::PlaybackBusy)?
            .map_err(|_| Error::PlaybackBusy)
    }

    async fn load_media(
        &self,
        upstream: &Upstream,
        url: &Url,
        transfer: MediaTransfer,
    ) -> Result<Media, Error> {
        let _permit = self.permit().await?;
        upstream
            .fetch_media(
                url,
                MAX_PLAYLIST,
                transfer,
                MediaKind::Playlist,
                |source, url| Media::parse(url, &source),
            )
            .await
    }

    async fn load_segment(&self, upstream: &Upstream, segment: &Segment) -> Result<Vec<u8>, Error> {
        let _permit = self.permit().await?;
        timeout(
            SEGMENT_TIMEOUT,
            segment.load(upstream, MediaTransfer::Playback),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }

    pub(super) async fn first_segment(
        &self,
        upstream: &Upstream,
        url: &Url,
    ) -> Result<Vec<u8>, Error> {
        let media = self
            .load_media(upstream, url, MediaTransfer::Playback)
            .await?;
        self.load_segment(upstream, &media.segments[0]).await
    }

    pub(super) async fn write_transport(
        &self,
        upstream: &Upstream,
        url: &Url,
        mut destination: impl AsyncWrite + Unpin,
    ) -> std::io::Result<()> {
        let map_error = |error| std::io::Error::other(format!("读取 Dy HLS 数据失败（{error:?}）"));
        let transfer = MediaTransfer::Download;
        let media = self
            .load_media(upstream, url, transfer)
            .await
            .map_err(map_error)?;
        for segment in &media.segments {
            let data = {
                let _permit = self.permit().await.map_err(map_error)?;
                segment.load(upstream, transfer).await
            }
            .map_err(map_error)?;
            destination.write_all(&data).await?;
        }
        destination.shutdown().await
    }

    pub(super) async fn create_session(
        &self,
        upstream: &Upstream,
        url: Url,
        owner: Option<EndpointId>,
        epoch: u64,
        video_id: u64,
    ) -> Result<Uuid, Error> {
        let media = Arc::new(
            self.load_media(upstream, &url, MediaTransfer::Playback)
                .await?,
        );
        let id = Uuid::new_v4();
        let playlist = media.playlist(video_id, id);
        let expires = Instant::now() + IDLE;
        self.registry
            .call(move |state| {
                state.prune();
                if state.sessions.len() >= MAX_SESSIONS {
                    return Err(Error::PlaybackBusy);
                }
                state.sessions.insert(
                    id,
                    ActiveSession {
                        owner,
                        epoch,
                        video_id,
                        expires,
                        media,
                        playlist,
                        fill: Process::start(()),
                    },
                );
                Ok(())
            })
            .await?;

        let registry = self.registry.downgrade();
        tokio::spawn(async move {
            let mut deadline = expires;
            loop {
                sleep_until(deadline).await;
                let Some(registry) = registry.upgrade() else {
                    break;
                };
                let next = registry
                    .call(move |state| {
                        state.prune();
                        state.sessions.get(&id).map(|session| session.expires)
                    })
                    .await;
                let Some(next) = next else { break };
                deadline = next;
            }
        });
        Ok(id)
    }

    pub(super) async fn playlist(
        &self,
        owner: Option<EndpointId>,
        epoch: u64,
        video_id: u64,
        id: Uuid,
    ) -> Result<String, Error> {
        self.registry
            .call(move |state| {
                state.prune();
                let session = state
                    .sessions
                    .get_mut(&id)
                    .filter(|session| {
                        session.owner == owner
                            && session.epoch == epoch
                            && session.video_id == video_id
                    })
                    .ok_or(Error::PlaybackMissing)?;
                session.expires = Instant::now() + IDLE;
                Ok(session.playlist.clone())
            })
            .await
    }

    pub(super) async fn segment(
        &self,
        upstream: &Upstream,
        owner: Option<EndpointId>,
        epoch: u64,
        video_id: u64,
        id: Uuid,
        index: usize,
    ) -> Result<Bytes, Error> {
        let (media, fill, cached) = self
            .registry
            .call(move |state| {
                state.prune();
                let session = state
                    .sessions
                    .get_mut(&id)
                    .filter(|session| {
                        session.owner == owner
                            && session.epoch == epoch
                            && session.video_id == video_id
                            && index < session.media.segments.len()
                    })
                    .ok_or(Error::PlaybackMissing)?;
                session.expires = Instant::now() + IDLE;
                let media = Arc::clone(&session.media);
                let fill = session.fill.clone();
                Ok((media, fill, state.cached((id, index))))
            })
            .await?;
        if let Some(cached) = cached {
            return Ok(cached);
        }

        // 同一播放会话按顺序填充缓存，让同一 CDN 主机复用已建立的连接。
        let (begin, started) = oneshot::channel();
        let (mut reply, result) = oneshot::channel();
        let playback = self.clone();
        let upstream = upstream.clone();
        fill.post_async(move |()| async move {
            if begin.send(()).is_ok() {
                let result = tokio::select! {
                    _ = reply.closed() => return,
                    result = playback.fill_segment(&upstream, &media, id, index) => result,
                };
                let _ = reply.send(result);
            }
        });
        timeout(SEGMENT_TIMEOUT, started)
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(Error::PlaybackBusy)?;
        result.await.map_err(|_| Error::PlaybackBusy)?
    }

    async fn fill_segment(
        &self,
        upstream: &Upstream,
        media: &Media,
        id: Uuid,
        index: usize,
    ) -> Result<Bytes, Error> {
        if let Some(cached) = self
            .registry
            .call(move |state| state.cached((id, index)))
            .await
        {
            return Ok(cached);
        }

        let data = Bytes::from(self.load_segment(upstream, &media.segments[index]).await?);
        let cached = data.clone();
        self.registry
            .call(move |state| {
                if let Some(session) = state.sessions.get_mut(&id) {
                    session.expires = Instant::now() + IDLE;
                    state.store((id, index), cached);
                }
            })
            .await;
        Ok(data)
    }
}

impl Registry {
    fn prune(&mut self) {
        let now = Instant::now();
        self.sessions.retain(|_, session| session.expires > now);
        self.cache.retain(|((session, _), data)| {
            let retained = self.sessions.contains_key(session);
            if !retained {
                self.cached_bytes -= data.len();
            }
            retained
        });
    }

    fn cached(&mut self, key: (Uuid, usize)) -> Option<Bytes> {
        let index = self.cache.iter().position(|(entry, _)| *entry == key)?;
        let entry = self.cache.remove(index)?;
        let data = entry.1.clone();
        self.cache.push_back(entry);
        Some(data)
    }

    fn store(&mut self, key: (Uuid, usize), data: Bytes) {
        while self.cached_bytes + data.len() > MAX_CACHE {
            let Some((_, expired)) = self.cache.pop_front() else {
                return;
            };
            self.cached_bytes -= expired.len();
        }
        self.cached_bytes += data.len();
        self.cache.push_back((key, data));
    }
}

impl Media {
    fn parse(source: &Url, bytes: &[u8]) -> Result<Self, Error> {
        let unsupported = Error::PlaybackUnsupported;
        let text = std::str::from_utf8(bytes).map_err(|_| unsupported)?;
        let mut lines = text.lines().map(str::trim);
        if lines.next() != Some("#EXTM3U") {
            return Err(unsupported);
        }

        let mut target_duration = None;
        let mut sequence = 0u64;
        let mut end = false;
        let mut independent = false;
        let mut discontinuity = false;
        let mut duration = None;
        let mut encryption = None::<Encryption>;
        let mut keys = HashMap::<Url, Arc<OnceCell<Key>>>::new();
        let mut segments = Vec::new();

        for line in lines.filter(|line| !line.is_empty()) {
            if let Some(value) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
                target_duration = value.parse::<u32>().ok().filter(|value| *value > 0);
            } else if let Some(value) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                if !segments.is_empty() {
                    return Err(unsupported);
                }
                sequence = value.parse().map_err(|_| unsupported)?;
            } else if let Some(value) = line.strip_prefix("#EXTINF:") {
                let (seconds, _) = value.split_once(',').ok_or(unsupported)?;
                if !seconds
                    .parse::<f64>()
                    .is_ok_and(|n| n.is_finite() && n >= 0.0)
                    || !seconds.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                {
                    return Err(unsupported);
                }
                duration = Some(seconds.to_owned());
            } else if let Some(value) = line.strip_prefix("#EXT-X-KEY:") {
                encryption = parse_key(source, value, &mut keys)?;
            } else if !line.starts_with('#') {
                if end || segments.len() == MAX_SEGMENTS {
                    return Err(unsupported);
                }
                let mut segment_key = encryption.clone();
                if let Some(key) = &mut segment_key {
                    let sequence = sequence
                        .checked_add(segments.len() as u64)
                        .ok_or(unsupported)?;
                    key.iv.get_or_insert(u128::from(sequence).to_be_bytes());
                }
                segments.push(Segment {
                    duration: duration.take().ok_or(unsupported)?,
                    discontinuity: std::mem::take(&mut discontinuity),
                    url: join_media(source, line)?,
                    encryption: segment_key,
                });
            } else if line == "#EXT-X-ENDLIST" {
                end = true;
            } else if line == "#EXT-X-DISCONTINUITY" {
                discontinuity = true;
            } else if line == "#EXT-X-INDEPENDENT-SEGMENTS" {
                independent = true;
            } else if [
                "#EXT-X-BYTERANGE:",
                "#EXT-X-MAP:",
                "#EXT-X-GAP",
                "#EXT-X-I-FRAMES-ONLY",
                "#EXT-X-STREAM-INF:",
                "#EXT-X-DEFINE:",
                "#EXT-X-SKIP:",
            ]
            .iter()
            .any(|tag| line.starts_with(tag))
            {
                return Err(unsupported);
            }
        }

        if !end || segments.is_empty() || duration.is_some() {
            return Err(unsupported);
        }
        Ok(Self {
            target_duration: target_duration.ok_or(unsupported)?,
            independent,
            segments,
        })
    }

    fn playlist(&self, video: u64, id: Uuid) -> String {
        let mut result = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:0\n",
            self.target_duration,
        );
        if self.independent {
            result.push_str("#EXT-X-INDEPENDENT-SEGMENTS\n");
        }
        for (index, segment) in self.segments.iter().enumerate() {
            if segment.discontinuity {
                result.push_str("#EXT-X-DISCONTINUITY\n");
            }
            let _ = writeln!(
                result,
                "#EXTINF:{},\n/dy/media/{video}/sessions/{id}/segments/{index}.ts",
                segment.duration,
            );
        }
        result.push_str("#EXT-X-ENDLIST\n");
        result
    }
}

fn parse_key(
    source: &Url,
    mut attributes: &str,
    keys: &mut HashMap<Url, Arc<OnceCell<Key>>>,
) -> Result<Option<Encryption>, Error> {
    let unsupported = Error::PlaybackUnsupported;
    let (mut method, mut uri, mut iv) = (None, None, None);
    while !attributes.is_empty() {
        let (name, value) = attributes.split_once('=').ok_or(unsupported)?;
        let (value, rest) = if let Some(quoted) = value.strip_prefix('"') {
            let (value, rest) = quoted.split_once('"').ok_or(unsupported)?;
            (value, rest.strip_prefix(',').unwrap_or(rest))
        } else {
            value.split_once(',').unwrap_or((value, ""))
        };
        match name.trim() {
            "METHOD" => method = Some(value),
            "URI" => uri = Some(value),
            "IV" => iv = Some(parse_iv(value)?),
            "KEYFORMAT" if value != "identity" => return Err(unsupported),
            _ => {}
        }
        attributes = rest;
    }
    match method {
        Some("NONE") => Ok(None),
        Some("AES-128") => {
            let url = join_media(source, uri.ok_or(unsupported)?)?;
            let key = keys.entry(url.clone()).or_default().clone();
            Ok(Some(Encryption { url, key, iv }))
        }
        _ => Err(unsupported),
    }
}

fn parse_iv(value: &str) -> Result<[u8; 16], Error> {
    let hex = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .ok_or(Error::PlaybackUnsupported)?;
    u128::from_str_radix(hex, 16)
        .map(u128::to_be_bytes)
        .map_err(|_| Error::PlaybackUnsupported)
}

fn join_media(base: &Url, uri: &str) -> Result<Url, Error> {
    let joined = base.join(uri).map_err(|_| Error::PlaybackUnsupported)?;
    media_url(joined.as_str()).ok_or(Error::PlaybackUnsupported)
}

impl Segment {
    async fn load(&self, upstream: &Upstream, transfer: MediaTransfer) -> Result<Vec<u8>, Error> {
        let decryption = if let Some(encryption) = &self.encryption {
            let key = encryption
                .key
                .get_or_try_init(|| async {
                    upstream
                        .fetch_media(&encryption.url, 16, transfer, MediaKind::Key, |bytes, _| {
                            let bytes = Zeroizing::new(bytes);
                            let key: [u8; 16] =
                                bytes.as_slice().try_into().map_err(|_| Error::Upstream)?;
                            Ok(Zeroizing::new(key))
                        })
                        .await
                })
                .await?;
            Some((key, encryption.iv.ok_or(Error::PlaybackUnsupported)?))
        } else {
            None
        };
        upstream
            .fetch_media(
                &self.url,
                MAX_SEGMENT,
                transfer,
                MediaKind::Segment,
                |mut data, _| {
                    if let Some((key, iv)) = decryption {
                        decrypt(&mut data, key, iv)?;
                    }
                    normalize_transport(&mut data, decryption.is_some())?;
                    Ok(data)
                },
            )
            .await
    }
}

fn normalize_transport(data: &mut Vec<u8>, encrypted: bool) -> Result<(), Error> {
    if data.is_empty() || !data.len().is_multiple_of(TS_PACKET_SIZE) {
        return Err(Error::PlaybackUnsupported);
    }
    if !data[TS_PACKET_SIZE..]
        .chunks_exact(TS_PACKET_SIZE)
        .all(|packet| packet[0] == 0x47)
    {
        return Err(Error::PlaybackUnsupported);
    }
    if data[0] == 0x47 {
        return Ok(());
    }

    // 某些上游分片的首包在解密后损坏。完整的节目表可作为剩余分片的起点。
    let remaining = &data[TS_PACKET_SIZE..];
    if !encrypted || !starts_with_program_tables(remaining) {
        return Err(Error::PlaybackUnsupported);
    }
    data.drain(..TS_PACKET_SIZE);
    Ok(())
}

fn starts_with_program_tables(data: &[u8]) -> bool {
    if data.len() < TS_PACKET_SIZE * 3 {
        return false;
    }
    let Some(pat) = program_section(&data[..TS_PACKET_SIZE], 0, 0) else {
        return false;
    };
    let Some(programs) = pat.get(8..pat.len() - 4) else {
        return false;
    };
    let pmt = &data[TS_PACKET_SIZE..2 * TS_PACKET_SIZE];
    programs.chunks_exact(4).any(|entry| {
        let program = u16::from_be_bytes([entry[0], entry[1]]);
        let pmt_pid = u16::from_be_bytes([entry[2] & 0x1f, entry[3]]);
        program != 0
            && program_section(pmt, pmt_pid, 2).is_some_and(|pmt| {
                pmt.len() >= 16 && u16::from_be_bytes([pmt[3], pmt[4]]) == program
            })
    })
}

fn program_section(packet: &[u8], pid: u16, table_id: u8) -> Option<&[u8]> {
    let actual_pid = u16::from_be_bytes([packet[1] & 0x1f, packet[2]]);
    if packet[0] != 0x47 || packet[1] & 0xc0 != 0x40 || actual_pid != pid {
        return None;
    }
    let start = match packet[3] & 0xf0 {
        0x10 => 4,
        0x30 => 5 + usize::from(packet[4]),
        _ => return None,
    };
    let pointer = usize::from(*packet.get(start)?);
    let table = packet.get(start + 1 + pointer..)?;
    let [actual_id, high, low, ..] = table else {
        return None;
    };
    let length = usize::from(u16::from_be_bytes([high & 0x0f, *low])) + 3;
    if *actual_id != table_id || high & 0x80 == 0 || length < 12 {
        return None;
    }
    table.get(..length)
}

fn decrypt(data: &mut Vec<u8>, key: &[u8; 16], iv: [u8; 16]) -> Result<(), Error> {
    let length = cbc::Decryptor::<Aes128>::new(key.into(), (&iv).into())
        .decrypt_padded_mut::<Pkcs7>(data)
        .map_err(|_| Error::Upstream)?
        .len();
    data.truncate(length);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_first_encrypted_packet_can_be_omitted_before_program_tables() {
        use cbc::cipher::BlockEncryptMut;

        let mut pat = [0xff; TS_PACKET_SIZE];
        pat[..5].copy_from_slice(&[0x47, 0x40, 0, 0x10, 0]);
        pat[5..21].copy_from_slice(&[0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xf0, 0, 0, 0, 0, 0]);
        let mut pmt = [0xff; TS_PACKET_SIZE];
        pmt[..5].copy_from_slice(&[0x47, 0x50, 0, 0x10, 0]);
        pmt[5..26].copy_from_slice(&[
            2, 0xb0, 18, 0, 1, 0xc1, 0, 0, 0xe1, 0, 0xf0, 0, 0x1b, 0xe1, 0, 0xf0, 0, 0, 0, 0, 0,
        ]);
        let mut payload = [0; TS_PACKET_SIZE];
        payload[..4].copy_from_slice(&[0x47, 1, 0, 0x10]);
        let expected = [pat, pmt, payload].concat();
        let original = [payload, pat, pmt, payload].concat();
        let key = [3; 16];
        let mut segment = cbc::Encryptor::<Aes128>::new((&key).into(), (&[5; 16]).into())
            .encrypt_padded_vec_mut::<Pkcs7>(&original);
        decrypt(&mut segment, &key, [0; 16]).unwrap();

        assert_eq!(&segment[TS_PACKET_SIZE..], &expected);
        assert_eq!(
            normalize_transport(&mut segment.clone(), false),
            Err(Error::PlaybackUnsupported)
        );
        let mut unrelated = segment.clone();
        unrelated[2 * TS_PACKET_SIZE + 2] = 1;
        assert_eq!(
            normalize_transport(&mut unrelated, true),
            Err(Error::PlaybackUnsupported)
        );
        let mut truncated = segment.clone();
        truncated.pop();
        assert_eq!(
            normalize_transport(&mut truncated, true),
            Err(Error::PlaybackUnsupported)
        );
        normalize_transport(&mut segment, true).unwrap();
        assert_eq!(segment, expected);
    }

    #[test]
    fn media_sequence_sets_iv_until_key_changes() {
        let source = Url::parse("https://video.tjyyjk.cn/media/index.m3u8").unwrap();
        let input = b"#EXTM3U\n#EXT-X-TARGETDURATION:3\n#EXT-X-MEDIA-SEQUENCE:256\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"keys?id=a,b\"\n#EXTINF:3,\nfirst.ts\n#EXTINF:3,\nsecond.ts\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"keys?id=a,b\",IV=0xAB\n#EXTINF:2.5,\nthird.ts\n\
            #EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\nclear.ts\n#EXT-X-ENDLIST\n";
        let media = Media::parse(&source, input).unwrap();
        let key = |index: usize| media.segments[index].encryption.as_ref().unwrap();
        assert_eq!(key(0).iv, Some(256u128.to_be_bytes()));
        assert_eq!(key(1).iv, Some(257u128.to_be_bytes()));
        assert_eq!(key(2).iv, Some(0xABu128.to_be_bytes()));
        assert!(Arc::ptr_eq(&key(0).key, &key(2).key));
        assert_eq!(
            key(0).url.as_str(),
            "https://video.tjyyjk.cn/media/keys?id=a,b"
        );
        assert!(media.segments[3].encryption.is_none());
        let alternate = "https://media.example.com/content.ts";
        assert_eq!(join_media(&source, alternate).unwrap().as_str(), alternate);
        for url in [
            "http://media.example.com/content.ts",
            "https://127.0.0.1/content.ts",
            "https://media.example.com:8443/content.ts",
            "https://user@media.example.com/content.ts",
        ] {
            assert_eq!(join_media(&source, url), Err(Error::PlaybackUnsupported));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cache_evicts_to_its_byte_budget_and_releases_expired_sessions() {
        let mut registry = Registry::default();
        let id = Uuid::new_v4();
        registry.sessions.insert(
            id,
            ActiveSession {
                owner: None,
                epoch: 1,
                video_id: 123,
                expires: Instant::now() + IDLE,
                media: Arc::new(Media {
                    target_duration: 1,
                    independent: false,
                    segments: Vec::new(),
                }),
                playlist: String::new(),
                fill: Process::start(()),
            },
        );
        let data = Bytes::from(vec![0; MAX_SEGMENT]);
        for index in 0..4 {
            registry.store((id, index), data.clone());
        }
        assert_eq!(registry.cached_bytes, MAX_CACHE);
        assert!(registry.cached((id, 0)).is_none());
        assert!(registry.cached((id, 1)).is_some());
        tokio::time::advance(IDLE).await;
        registry.prune();
        assert!(registry.sessions.is_empty());
        assert_eq!(registry.cached_bytes, 0);
    }
}
