use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use aes::Aes128;
use base64::{Engine, engine::general_purpose::STANDARD};
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use futures_util::StreamExt;
use md5::Md5;
use reqwest::{Client, ClientBuilder, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    media_cache::{MediaCache, MediaKind},
    protocol::{Error, SearchPage, Video, VideoCategory, valid_id},
};
use crate::{
    http::public_dns::{PublicAddressResolver, resolve_public_addresses},
    process::Process,
};

const API_ROOT: &str = "https://api5.bf73s86z.cc/api.php";
const PAGE_SIZE: usize = 15;
// 原 App 的「视频」搜索分类使用 style=0。
const VIDEO_SEARCH_STYLE: u8 = 0;

// APK 3.2.1 协议常量，仅用于上游请求封装。
const PACKET_KEY: &[u8; 16] = b"tjJHooEeIYLszIUt";
const PACKET_IV: &[u8; 16] = b"bleBrccsf7MZLG29";
const IMAGE_KEY: &[u8; 16] = b"f5d965df75336270";
const IMAGE_IV: &[u8; 16] = b"97b60394abc2fbe1";
const MEDIA_TIMEOUT: Duration = Duration::from_secs(8);
// 上游 CDN 实测只有 200-400KB/s 且波动大；下载分片给足单次时间，避免
// 8s 超时后从 0 重试反复浪费带宽。
const DOWNLOAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
const DOWNLOAD_MEDIA_TIMEOUT: Duration = Duration::from_secs(90);
const HLS_RETRY_DELAYS: &[u64] = &[100, 200, 300, 450, 600];
const DOWNLOAD_RETRY_DELAYS: &[u64] = &[500, 1500, 3000];
const IMAGE_RETRY_DELAYS: &[u64] = &[200];
const MAX_MEDIA_ADDRESSES: usize = 8;
const FALLBACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const USER_AGENT: &str = "Dart/3.4 (dart:io)";

#[derive(Clone, Copy)]
pub(super) enum MediaTransfer {
    Cover,
    Playback,
    Download,
}

impl MediaTransfer {
    /// 单次媒体拉取的总时间预算（含重试）。
    fn timeout(self) -> Duration {
        match self {
            Self::Download => DOWNLOAD_MEDIA_TIMEOUT,
            _ => MEDIA_TIMEOUT,
        }
    }

    /// 单个 HTTP 请求的限时，覆盖 client 级超时。
    fn request_timeout(self) -> Duration {
        match self {
            Self::Download => DOWNLOAD_REQUEST_TIMEOUT,
            _ => MEDIA_TIMEOUT,
        }
    }
}

enum MediaReadError {
    Network(reqwest::Error),
    Status(StatusCode),
    Oversize,
    Invalid(Error),
}

impl MediaReadError {
    fn connection_failed(&self) -> bool {
        matches!(self, Self::Network(error) if error.is_connect() && !error.is_dns())
    }

    fn error(&self, fallback: Error) -> Error {
        match self {
            Self::Network(error) if error.is_timeout() => Error::Timeout,
            Self::Invalid(error) => *error,
            _ => fallback,
        }
    }

    fn can_fallback(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Status(status) => {
                status.is_server_error() || *status == StatusCode::REQUEST_TIMEOUT
            }
            _ => false,
        }
    }

    fn retryable(&self, cover: bool) -> bool {
        match self {
            Self::Network(error) => {
                error.is_connect()
                    || error.is_request()
                    || (!cover && (error.is_timeout() || error.is_body() || error.is_decode()))
            }
            Self::Status(status) if !cover => matches!(
                *status,
                StatusCode::REQUEST_TIMEOUT
                    | StatusCode::TOO_MANY_REQUESTS
                    | StatusCode::INTERNAL_SERVER_ERROR
                    | StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            ),
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Upstream {
    http: Option<Client>,
    media_http: Option<Client>,
    media_cache: Process<MediaCache>,
    #[cfg(test)]
    base_url: Option<String>,
}

pub(super) struct Session {
    token: Zeroizing<String>,
    device_id: String,
}

#[derive(Deserialize)]
struct Envelope {
    errcode: i64,
    data: String,
}

#[derive(Deserialize)]
struct Response {
    status: i64,
    #[serde(default, rename = "isLogin")]
    is_login: Option<bool>,
    #[serde(default, rename = "needLogin")]
    need_login: bool,
    #[serde(default)]
    data: Value,
}

impl Response {
    fn authenticated_data(self) -> Result<Value, Error> {
        match (self.status, self.is_login, self.need_login) {
            (1, Some(true), _) => Ok(self.data),
            (_, Some(false), _) | (0, None, true) => Err(Error::AuthRequired),
            _ => Err(Error::Upstream),
        }
    }
}

impl Upstream {
    pub(super) fn new() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let cache_path = if cfg!(test) {
            None
        } else {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".cache/assistant/dy/media-endpoints.json"))
        };
        Self {
            http: http_client().build().ok(),
            media_http: media_client().build().ok(),
            media_cache: MediaCache::start(cache_path),
            #[cfg(test)]
            base_url: None,
        }
    }

    async fn call(
        &self,
        route: &str,
        device_id: &str,
        token: Option<&str>,
        mut fields: serde_json::Map<String, Value>,
    ) -> Result<Response, Error> {
        let fingerprint = format!("{:x}", Sha256::digest(device_id.as_bytes()));
        let common = [
            ("new_hash", json!(1)),
            ("support_webp", json!(1)),
            ("oauth_id", json!("fb14ba5193061dc899224d3eae5d21e7")),
            ("bundleId", json!("tv.vaogz.iacrpu")),
            ("version", json!("3.2.1")),
            ("oauth_type", json!("android")),
            ("device", json!("Android")),
            ("device_id", json!(device_id)),
            ("device_model", json!("dy-max")),
            ("system_name", json!("Android")),
            ("device_fingerprint", json!(fingerprint)),
            ("fp_version", json!("3.0.0")),
            ("sdk_version", json!("1.4.7")),
            ("app_version", json!("26.0810.1145")),
        ];
        fields.extend(
            common
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value)),
        );
        if let Some(token) = token {
            fields.insert("token".into(), token.into());
        }
        let plaintext = Zeroizing::new(serde_json::to_vec(&fields).map_err(|_| Error::Upstream)?);
        for key in ["password", "token"] {
            if let Some(Value::String(secret)) = fields.remove(key) {
                drop(Zeroizing::new(secret));
            }
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Upstream)?
            .as_secs();
        let base_url = API_ROOT;
        #[cfg(test)]
        let base_url = self.base_url.as_deref().unwrap_or(base_url);
        let response = self
            .http
            .as_ref()
            .ok_or(Error::Upstream)?
            .post(format!("{base_url}{route}"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(encode_packet(&plaintext, timestamp))
            .send()
            .await
            .map_err(|error| map_network(error, Error::Upstream))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(if token.is_some() {
                Error::AuthRequired
            } else {
                Error::LoginRejected
            });
        }
        let envelope = load_bytes(response, 4 * 1024 * 1024)
            .await
            .map_err(|error| error.error(Error::Upstream))?;
        decode_packet(&envelope)
    }

    pub(super) async fn login(&self, username: &str, password: &str) -> Result<Session, Error> {
        let device_id = Uuid::new_v4().simple().to_string();
        let mut reply = self
            .call(
                "/api/users/login",
                &device_id,
                None,
                [
                    ("username".into(), username.into()),
                    ("password".into(), password.into()),
                ]
                .into_iter()
                .collect(),
            )
            .await?;
        if reply.status != 1 || reply.data.get("success").is_some_and(|value| !flag(value)) {
            return Err(Error::LoginRejected);
        }
        let Value::String(token) = reply
            .data
            .get_mut("token")
            .map(Value::take)
            .unwrap_or_default()
        else {
            return Err(Error::Upstream);
        };
        if token.trim().is_empty() {
            return Err(Error::Upstream);
        }
        Ok(Session {
            token: Zeroizing::new(token),
            device_id,
        })
    }

    pub(super) async fn search(
        &self,
        session: &Session,
        keyword: &str,
        page: u32,
    ) -> Result<SearchPage, Error> {
        let data = self
            .call(
                "/api/search/mv",
                &session.device_id,
                Some(&session.token),
                [
                    ("kwy".into(), keyword.into()),
                    ("style".into(), json!(VIDEO_SEARCH_STYLE)),
                    ("page".into(), json!(page)),
                    ("limit".into(), json!(PAGE_SIZE)),
                ]
                .into_iter()
                .collect(),
            )
            .await?
            .authenticated_data()?;
        let rows = data["list"].as_array().ok_or(Error::Upstream)?;
        video_page(rows, page)
    }

    pub(super) async fn author_videos(
        &self,
        session: &Session,
        author_id: u64,
        page: u32,
    ) -> Result<SearchPage, Error> {
        let data = self
            .call(
                "/api/works/videos",
                &session.device_id,
                Some(&session.token),
                [
                    ("uid".into(), json!(author_id)),
                    ("type".into(), json!(0)),
                    ("page".into(), json!(page)),
                    ("limit".into(), json!(PAGE_SIZE)),
                ]
                .into_iter()
                .collect(),
            )
            .await?
            .authenticated_data()?;
        let rows = data["data"].as_array().ok_or(Error::Upstream)?;
        video_page(rows, page)
    }

    pub(super) async fn media(&self, session: &Session, id: u64) -> Result<Url, Error> {
        full_video_url(&self.detail(session, id).await?)
    }

    pub(super) async fn thumbnail(&self, session: &Session, id: u64) -> Result<Vec<Url>, Error> {
        let row = self.detail(session, id).await?;
        let sources = cover_urls(&row["cover_thumb_url"]);
        if sources.is_empty() {
            return Err(Error::ThumbnailMissing);
        }
        Ok(sources)
    }

    async fn detail(&self, session: &Session, id: u64) -> Result<Value, Error> {
        let mut data = self
            .call(
                "/api/mv/detail",
                &session.device_id,
                Some(&session.token),
                [("id".into(), json!(id))].into_iter().collect(),
            )
            .await?
            .authenticated_data()?;
        data.get_mut("row").map(Value::take).ok_or(Error::Upstream)
    }

    pub(super) async fn fetch_media<T>(
        &self,
        url: &Url,
        limit: usize,
        transfer: MediaTransfer,
        kind: MediaKind,
        validate: impl Fn(Vec<u8>, &Url) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let cover = matches!(transfer, MediaTransfer::Cover);
        let (accept, fallback, retries) = match transfer {
            MediaTransfer::Cover => (
                "image/webp,image/*,*/*;q=0.8",
                Error::ThumbnailUpstream,
                IMAGE_RETRY_DELAYS,
            ),
            MediaTransfer::Download => ("*/*", Error::Upstream, DOWNLOAD_RETRY_DELAYS),
            MediaTransfer::Playback => ("*/*", Error::Upstream, HLS_RETRY_DELAYS),
        };
        let client = self.media_http.as_ref().ok_or(fallback)?;
        let host = url.domain().ok_or(fallback)?;
        let attempt = async |client: &Client, source: &Url| {
            let request = client.get(source.clone());
            #[cfg(test)]
            let request = if let Some(target) = self.fixture_url(source) {
                client
                    .get(target)
                    .header(reqwest::header::HOST, source.host_str().unwrap())
            } else {
                request
            };
            let response = request
                .header(reqwest::header::ACCEPT, accept)
                .timeout(transfer.request_timeout())
                .send()
                .await
                .map_err(MediaReadError::Network)?;
            let ip = response.remote_addr().map(|address| address.ip());
            let bytes = load_bytes(response, limit).await?;
            let media = validate(bytes, source).map_err(MediaReadError::Invalid)?;
            MediaCache::record(&self.media_cache, kind, source, ip);
            Ok::<T, MediaReadError>(media)
        };
        timeout(transfer.timeout(), async {
            let mut error = match attempt(client, url).await {
                Ok(media) => return Ok(media),
                Err(error) => error,
            };
            if error.can_fallback() {
                let cache_host = host.to_owned();
                // 媒体查询参数可能带签名，保留在原域名使用。
                let allow_other_hosts = url.query().is_none();
                let (known_ips, mirrors) = self
                    .media_cache
                    .call(move |cache| cache.candidates(kind, &cache_host, allow_other_hosts))
                    .await;
                for ip in known_ips.iter().take(MAX_MEDIA_ADDRESSES) {
                    if let Some(client) = self.fallback_client(host, Some(*ip))
                        && let Ok(media) = attempt(&client, url).await
                    {
                        return Ok(media);
                    }
                }
                for mirror in mirrors.iter().take(MAX_MEDIA_ADDRESSES) {
                    let mut source = url.clone();
                    if source.set_host(Some(&mirror.host)).is_err() {
                        continue;
                    }
                    for ip in mirror
                        .ips
                        .iter()
                        .take(MAX_MEDIA_ADDRESSES)
                        .copied()
                        .map(Some)
                        .chain(std::iter::once(None))
                    {
                        if let Some(client) = self.fallback_client(&mirror.host, ip)
                            && let Ok(media) = attempt(&client, &source).await
                        {
                            return Ok(media);
                        }
                    }
                }
                // TLS 握手失败时尝试该域名本次解析出的其余公网地址。
                let resolve_again = error.connection_failed();
                #[cfg(test)]
                let resolve_again = resolve_again && self.base_url.is_none();
                if resolve_again {
                    let addresses = resolve_public_addresses(host).await.unwrap_or_default();
                    for ip in addresses
                        .into_iter()
                        .map(|address| address.ip())
                        .filter(|ip| !known_ips.contains(ip))
                        .take(MAX_MEDIA_ADDRESSES)
                    {
                        if let Some(client) = self.fallback_client(host, Some(ip))
                            && let Ok(media) = attempt(&client, url).await
                        {
                            return Ok(media);
                        }
                    }
                }
            }
            for delay in retries {
                if !error.retryable(cover) {
                    break;
                }
                sleep(Duration::from_millis(*delay)).await;
                error = match attempt(client, url).await {
                    Ok(media) => return Ok(media),
                    Err(error) => error,
                };
            }
            Err(error.error(fallback))
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    #[cfg(test)]
    pub(super) fn fixture(base_url: String) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            http: Some(Client::new()),
            media_http: Some(Client::new()),
            media_cache: MediaCache::start(None),
            base_url: Some(base_url),
        }
    }

    #[cfg(test)]
    fn fixture_url(&self, url: &Url) -> Option<Url> {
        self.base_url.as_ref().map(|base| {
            let mut target = Url::parse(base).unwrap();
            target.set_path(url.path());
            target.set_query(url.query());
            target
        })
    }

    pub(super) async fn first_image(&self, urls: &[Url]) -> Result<(Vec<u8>, &'static str), Error> {
        timeout(MEDIA_TIMEOUT, async {
            let mut error = Error::ThumbnailMissing;
            for url in urls {
                match self.image(url).await {
                    Ok(image) => return Ok(image),
                    Err(reason) => error = reason,
                }
            }
            Err(error)
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn image(&self, url: &Url) -> Result<(Vec<u8>, &'static str), Error> {
        self.fetch_media(
            url,
            2 * 1024 * 1024,
            MediaTransfer::Cover,
            MediaKind::Cover,
            |data, _| decode_image(data),
        )
        .await
    }

    fn fallback_client(&self, host: &str, ip: Option<IpAddr>) -> Option<Client> {
        #[cfg(test)]
        if self.base_url.is_some() {
            return self.media_http.clone();
        }
        let mut client = media_client().connect_timeout(FALLBACK_CONNECT_TIMEOUT);
        if let Some(ip) = ip {
            client = client.resolve(host, SocketAddr::new(ip, 0));
        }
        client.build().ok()
    }
}

fn decode_image(mut data: Vec<u8>) -> Result<(Vec<u8>, &'static str), Error> {
    if let Some(content_type) = image_type(&data) {
        return Ok((data, content_type));
    }
    let plain = cbc::Decryptor::<Aes128>::new(IMAGE_KEY.into(), IMAGE_IV.into())
        .decrypt_padded_mut::<Pkcs7>(&mut data)
        .map_err(|_| Error::ThumbnailUpstream)?;
    let content_type = image_type(plain).ok_or(Error::ThumbnailUpstream)?;
    let length = plain.len();
    data.truncate(length);
    Ok((data, content_type))
}

fn image_type(data: &[u8]) -> Option<&'static str> {
    match image::guess_format(data).ok()? {
        image::ImageFormat::WebP => Some("image/webp"),
        image::ImageFormat::Jpeg => Some("image/jpeg"),
        image::ImageFormat::Png => Some("image/png"),
        image::ImageFormat::Gif => Some("image/gif"),
        _ => None,
    }
}

fn http_client() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(MEDIA_TIMEOUT)
        .user_agent(USER_AGENT)
}

fn media_client() -> ClientBuilder {
    http_client().no_proxy().dns_resolver(PublicAddressResolver)
}

fn map_network(error: reqwest::Error, fallback: Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        fallback
    }
}

async fn load_bytes(response: reqwest::Response, limit: usize) -> Result<Vec<u8>, MediaReadError> {
    if !response.status().is_success() {
        return Err(MediaReadError::Status(response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(MediaReadError::Oversize);
    }
    let mut data = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(MediaReadError::Network)?;
        if chunk.len() > limit - data.len() {
            return Err(MediaReadError::Oversize);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

fn encode_packet(plain: &[u8], timestamp: u64) -> String {
    let ciphertext = cbc::Encryptor::<Aes128>::new(PACKET_KEY.into(), PACKET_IV.into())
        .encrypt_padded_vec_mut::<Pkcs7>(plain);
    let data = STANDARD.encode(ciphertext);
    let mut sha = Sha256::new();
    sha.update(format!("data={data}&timestamp={timestamp}"));
    sha.update(PACKET_KEY);
    let sign = Md5::digest(format!("{:x}", sha.finalize()).as_bytes());
    format!("timestamp={timestamp}&data={data}&sign={sign:x}")
}

fn decode_packet(body: &[u8]) -> Result<Response, Error> {
    let outer: Envelope = serde_json::from_slice(body).map_err(|_| Error::Upstream)?;
    if outer.errcode != 0 {
        return Err(Error::Upstream);
    }
    let ciphertext = STANDARD.decode(outer.data).map_err(|_| Error::Upstream)?;
    let plaintext = Zeroizing::new(
        cbc::Decryptor::<Aes128>::new(PACKET_KEY.into(), PACKET_IV.into())
            .decrypt_padded_vec_mut::<Pkcs7>(&ciphertext)
            .map_err(|_| Error::Upstream)?,
    );
    serde_json::from_slice(&plaintext).map_err(|_| Error::Upstream)
}

fn flag(value: &Value) -> bool {
    value.as_bool() == Some(true)
        || value.as_u64() == Some(1)
        || value
            .as_str()
            .is_some_and(|value| matches!(value, "1" | "true"))
}

fn identifier(value: &Value) -> Option<String> {
    value
        .as_u64()
        .map(|id| id.to_string())
        .or_else(|| value.as_str().map(str::to_owned))
        .filter(|id| valid_id(id))
}

fn video_page(rows: &[Value], page: u32) -> Result<SearchPage, Error> {
    let items = rows
        .iter()
        .take(PAGE_SIZE)
        .map(|row| {
            let id = identifier(&row["id"]).ok_or(Error::Upstream)?;
            Ok(Video {
                id,
                title: row["title"].as_str().unwrap_or_default().to_owned(),
                author: row["user"]["nickname"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                author_id: identifier(&row["user"]["uid"]).or_else(|| identifier(&row["uid"])),
                duration_seconds: row["duration"].as_u64(),
                category: match row["is_free"].as_u64() {
                    Some(1) => Some(VideoCategory::Vip),
                    Some(2) => Some(VideoCategory::Coins),
                    Some(3) => Some(VideoCategory::Exclusive),
                    _ => None,
                },
                play_count: row["rating"]
                    .as_u64()
                    .or_else(|| row["rating"].as_str()?.parse().ok()),
                thumbnail_sources: cover_urls(&row["cover_thumb_url"]),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let next_page = if items.len() == PAGE_SIZE {
        page.checked_add(1)
    } else {
        None
    };
    Ok(SearchPage {
        page,
        next_page,
        items,
    })
}

fn cover_urls(value: &Value) -> Vec<Url> {
    let decoded;
    let cover = if let Some(value) = value.as_str() {
        if let Some(url) = media_url(value) {
            return vec![url];
        }
        let Ok(value) = serde_json::from_str::<Value>(value) else {
            return Vec::new();
        };
        decoded = value;
        &decoded
    } else {
        value
    };
    let mut urls = Vec::new();
    for size in ["360", "720", "ori"] {
        if let Some(url) = cover[size].as_str().and_then(media_url)
            && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls
}

fn full_video_url(row: &Value) -> Result<Url, Error> {
    if row["is_free"].as_u64() == Some(2) && !flag(&row["is_pay"]) {
        return Err(Error::DownloadForbidden);
    }
    let preview = &row["preview_sources"];
    let sources = &row["video_sources"];
    let complete = [
        &sources["url_264"],
        &sources["url_265"],
        &row["pay_url_full"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|url| {
        !url.is_empty()
            && Some(*url) != preview["url_264"].as_str()
            && Some(*url) != preview["url_265"].as_str()
    })
    .ok_or(Error::DownloadForbidden)?;
    media_url(complete).ok_or(Error::Upstream)
}

pub(super) fn media_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.domain().is_some())
    .then_some(url)
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{
        Json, Router,
        extract::State,
        http::Uri,
        routing::{get, post},
    };

    use super::*;

    #[tokio::test]
    async fn hls_retries_after_early_connection_failures() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (connection, _) = listener.accept().await.unwrap();
                drop(connection);
            }
            let router = Router::new().route("/segment.ts", get(|| async { "segment" }));
            axum::serve(listener, router).await.unwrap();
        });
        let upstream = Upstream::fixture(format!("http://{address}"));
        let url = Url::parse("https://media.tjyyjk.cn/segment.ts").unwrap();
        assert_eq!(
            upstream
                .fetch_media(
                    &url,
                    16,
                    MediaTransfer::Download,
                    MediaKind::Segment,
                    |data, _| Ok(data)
                )
                .await
                .unwrap(),
            b"segment"
        );
        server.abort();
    }

    #[tokio::test]
    async fn download_restarts_the_current_segment_after_a_transient_status_and_incomplete_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for response in [
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice(),
                b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nseg",
            ] {
                let (mut connection, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 512];
                assert!(connection.read(&mut request).await.unwrap() > 0);
                connection.write_all(response).await.unwrap();
                connection.shutdown().await.unwrap();
            }
            let router = Router::new().route("/segment.ts", get(|| async { "segment" }));
            axum::serve(listener, router).await.unwrap();
        });
        let upstream = Upstream::fixture(format!("http://{address}"));
        let url = Url::parse("https://media.tjyyjk.cn/segment.ts").unwrap();
        assert_eq!(
            upstream
                .fetch_media(
                    &url,
                    16,
                    MediaTransfer::Download,
                    MediaKind::Segment,
                    |data, _| Ok(data)
                )
                .await
                .unwrap(),
            b"segment"
        );
        server.abort();
    }

    #[tokio::test]
    async fn falls_back_to_a_successful_domain_for_the_same_media_kind() {
        use axum::http::{HeaderMap, StatusCode};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = Router::new().route(
            "/segment.ts",
            get(|headers: HeaderMap| async move {
                match headers["host"].to_str().unwrap() {
                    "working.example.com" => (StatusCode::OK, "segment"),
                    "invalid.example.com" => (StatusCode::OK, "invalid"),
                    _ => (StatusCode::SERVICE_UNAVAILABLE, ""),
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let upstream = Upstream::fixture(format!("http://{address}"));
        let fetch = async |url: &str, kind| {
            let url = Url::parse(url).unwrap();
            upstream
                .fetch_media(&url, 16, MediaTransfer::Playback, kind, |data, url| {
                    if data != b"segment" {
                        return Err(Error::PlaybackUnsupported);
                    }
                    Ok(url.host_str().unwrap().to_owned())
                })
                .await
        };
        let original = "https://working.example.com/segment.ts";
        let replaced = "https://replacement.example.com/segment.ts";
        let kind = MediaKind::Segment;
        assert_eq!(fetch(original, kind).await.unwrap(), "working.example.com");
        assert_eq!(fetch(replaced, kind).await.unwrap(), "working.example.com");
        assert_eq!(fetch(replaced, MediaKind::Key).await, Err(Error::Upstream));
        assert_eq!(
            fetch(
                "https://replacement.example.com/segment.ts?token=fixture",
                kind
            )
            .await,
            Err(Error::Upstream)
        );
        assert_eq!(
            fetch("https://invalid.example.com/segment.ts", kind).await,
            Err(Error::PlaybackUnsupported)
        );
        let (_, mirrors) = upstream
            .media_cache
            .call(move |cache| cache.candidates(kind, "replacement.example.com", true))
            .await;
        assert_eq!(mirrors.len(), 1);
        assert_eq!(mirrors[0].host, "working.example.com");
        server.abort();
    }

    pub(in crate::modules::dy) fn playback_fixture() -> (Router, Vec<u8>) {
        async fn api(uri: Uri) -> Json<Value> {
            let response = match uri.path() {
                "/api/users/login" => json!({"status":1,"data":{"token":"fixture-token"}}),
                "/api/search/mv" => json!({"status":1,"isLogin":true,"data":{"list":[{
                    "id":123,"title":"测试视频",
                    "cover_thumb_url":{"360":"https://cover.example.com/cover.gif"}
                }]}}),
                _ => json!({"status":1,"isLogin":true,"data":{"row":{
                    "video_sources":{"url_264":"https://playlist.example.com/full.m3u8"},
                    "cover_thumb_url":"https://cover.example.com/cover.gif"
                }}}),
            };
            let raw = serde_json::to_vec(&response).unwrap();
            let packet = encode_packet(&raw, 0);
            let data = packet
                .split('&')
                .find_map(|value| value.strip_prefix("data="))
                .unwrap();
            Json(json!({"errcode":0,"data":data}))
        }

        const PLAYLIST: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:15\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example.com/key\"\n#EXTINF:4.0,\n\
            https://video.example.com/segment.ts?token=fixture\n#EXT-X-ENDLIST\n";
        const KEY: [u8; 16] = [3; 16];
        let mut packet = [1; 188];
        packet[0] = 0x47;
        let expected = packet.repeat(3000);
        let encrypted =
            cbc::Encryptor::<Aes128>::new((&KEY).into(), (&15u128.to_be_bytes()).into())
                .encrypt_padded_vec_mut::<Pkcs7>(&expected);
        let cover = cbc::Encryptor::<Aes128>::new(IMAGE_KEY.into(), IMAGE_IV.into())
            .encrypt_padded_vec_mut::<Pkcs7>(b"GIF89a");
        let router = Router::new()
            .route("/api/users/login", post(api))
            .route("/api/search/mv", post(api))
            .route("/api/mv/detail", post(api))
            .route("/full.m3u8", get(|| async { PLAYLIST }))
            .route("/cover.gif", get(move || async move { cover }))
            .route("/key", get(|| async { KEY.to_vec() }))
            .route("/segment.ts", get(move || async move { encrypted }));
        (router, expected)
    }

    #[tokio::test]
    async fn reads_video_lists_through_the_authenticated_upstream_protocol() {
        async fn reply(
            uri: Uri,
            State(requests): State<&'static AtomicUsize>,
            body: String,
        ) -> Json<Value> {
            requests.fetch_add(1, Ordering::Relaxed);
            let encoded = body
                .split('&')
                .find_map(|value| value.strip_prefix("data="))
                .unwrap();
            let encrypted = STANDARD.decode(encoded).unwrap();
            let plaintext = cbc::Decryptor::<Aes128>::new(PACKET_KEY.into(), PACKET_IV.into())
                .decrypt_padded_vec_mut::<Pkcs7>(&encrypted)
                .unwrap();
            let request: Value = serde_json::from_slice(&plaintext).unwrap();
            let response = match uri.path() {
                "/api/users/login" => {
                    assert_eq!(request["username"], "fixture-user");
                    assert_eq!(request["password"], "fixture-password");
                    json!({"status":1, "data":{"token":"fixture-token"}})
                }
                "/api/search/mv" => {
                    assert_eq!(request["token"], "fixture-token");
                    assert_eq!(request["kwy"], "旅行");
                    assert_eq!(request["style"], 0);
                    assert_eq!(request["page"], 2);
                    json!({"status":1,"isLogin":true,"data":{"list":[{
                        "id":123,
                        "title":"旅程",
                        "cover_thumb_url": "{\"ori\":\"https://new2.qnlycc.cn/original.webp\",\"360\":\"https://new2.qnlycc.cn/360.webp\"}",
                        "duration": 95,
                        "is_free": 1,
                        "rating": 12600,
                        "user":{"nickname":"作者","uid":456}
                    }, {"id":124,"is_free":2,"rating":0,"uid":"457"},
                        {"id":125,"is_free":3,"rating":"321","uid":"0"},
                        {"id":126,"is_free":4,"rating":-1}, {"id":127}]}})
                }
                "/api/works/videos" => {
                    assert_eq!(request["token"], "fixture-token");
                    assert_eq!(request["uid"], 456);
                    assert_eq!(request["type"], 0);
                    assert_eq!(request["limit"], PAGE_SIZE);
                    let page = request["page"].as_u64().unwrap();
                    let rows = match page {
                        1 => (0..PAGE_SIZE)
                            .map(|index| json!({"id":1000 + index,"uid":456}))
                            .collect(),
                        2 => vec![json!({"id":2000,"uid":456})],
                        _ => panic!("意外的页码"),
                    };
                    json!({"status":1,"isLogin":true,"data":{"data":rows}})
                }
                "/api/mv/detail" if request["id"] == 123 => {
                    assert_eq!(request["token"], "fixture-token");
                    json!({"status":1,"isLogin":true,"data":{"row":{
                        "is_free":1,
                        "video_sources":{"url_264":"https://media.tjyyjk.cn/full.m3u8"}
                    }}})
                }
                _ => json!({"status":0,"isLogin":false}),
            };
            let packet = encode_packet(serde_json::to_string(&response).unwrap().as_bytes(), 0);
            let data = packet
                .split('&')
                .find_map(|value| value.strip_prefix("data="))
                .unwrap();
            Json(json!({"errcode":0,"data":data}))
        }

        static REQUESTS: AtomicUsize = AtomicUsize::new(0);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/api/users/login", post(reply))
            .route("/api/search/mv", post(reply))
            .route("/api/works/videos", post(reply))
            .route("/api/mv/detail", post(reply))
            .with_state(&REQUESTS);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut upstream = Upstream::new();
        upstream.http = Some(Client::new());
        upstream.base_url = Some(base_url);
        let session = upstream
            .login("fixture-user", "fixture-password")
            .await
            .unwrap();
        let page = upstream.search(&session, "旅行", 2).await.unwrap();
        assert_eq!(page.page, 2);
        assert_eq!(page.items[0].id, "123");
        let response = serde_json::to_value(&page).unwrap();
        assert_eq!(response["items"][0]["category"], "vip");
        assert_eq!(response["items"][1]["category"], "coins");
        assert_eq!(response["items"][2]["category"], "exclusive");
        assert!(response["items"][3].get("category").is_none());
        assert!(response["items"][4].get("category").is_none());
        assert_eq!(response["items"][0]["play_count"], 12600);
        assert_eq!(response["items"][0]["author_id"], "456");
        assert_eq!(response["items"][1]["author_id"], "457");
        assert!(response["items"][2].get("author_id").is_none());
        assert_eq!(response["items"][1]["play_count"], 0);
        assert_eq!(response["items"][2]["play_count"], 321);
        assert!(response["items"][3].get("play_count").is_none());
        assert!(response["items"][4].get("play_count").is_none());
        assert_eq!(
            page.items[0]
                .thumbnail_sources
                .iter()
                .map(Url::as_str)
                .collect::<Vec<_>>(),
            [
                "https://new2.qnlycc.cn/360.webp",
                "https://new2.qnlycc.cn/original.webp"
            ]
        );
        let first = upstream.author_videos(&session, 456, 1).await.unwrap();
        assert_eq!(first.items.len(), PAGE_SIZE);
        assert_eq!(first.next_page, Some(2));
        assert_eq!(first.items[0].author_id.as_deref(), Some("456"));
        assert!(first.items[0].author.is_none());
        let second = upstream.author_videos(&session, 456, 2).await.unwrap();
        assert_eq!(second.page, 2);
        assert_eq!(second.next_page, None);
        assert_eq!(second.items[0].id, "2000");
        assert_eq!(
            upstream.media(&session, 123).await.unwrap().path(),
            "/full.m3u8"
        );
        assert_eq!(
            upstream.media(&session, 124).await,
            Err(Error::AuthRequired)
        );
        assert_eq!(REQUESTS.load(Ordering::Relaxed), 6);
        server.abort();
    }

    #[test]
    fn rejects_guest_results_unsafe_image_urls_and_preview_only_media() {
        let response: Response = serde_json::from_value(json!({
            "status":1, "isLogin":false, "data":{"list":[]}
        }))
        .unwrap();
        assert_eq!(response.authenticated_data(), Err(Error::AuthRequired));
        assert!(cover_urls(&json!("https://[::1]/a.webp")).is_empty());
        assert_eq!(
            cover_urls(&json!("https://cover.example.com/a.webp")).len(),
            1
        );
        let preview = "https://media.tjyyjk.cn/preview.m3u8";
        let row = json!({
            "preview_sources":{"url_264":preview},
            "video_sources":{"url_264":preview},
        });
        assert_eq!(full_video_url(&row), Err(Error::DownloadForbidden));
    }
}
