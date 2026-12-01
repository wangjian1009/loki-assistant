use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes::Aes128;
use base64::{Engine, engine::general_purpose::STANDARD};
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use futures_util::StreamExt;
use md5::Md5;
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::protocol::{Error, SearchPage, Video, valid_id};

const API_ROOT: &str = "https://api5.bf73s86z.cc/api.php";
const PAGE_SIZE: usize = 15;

// APK 3.2.1 协议常量，仅用于上游请求封装。
const PACKET_KEY: &[u8; 16] = b"tjJHooEeIYLszIUt";
const PACKET_IV: &[u8; 16] = b"bleBrccsf7MZLG29";
const USER_AGENT: &str = "Dart/3.4 (dart:io)";

#[derive(Clone, Debug)]
pub(super) struct Upstream {
    http: Option<Client>,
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
        Self {
            http: Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(4))
                .timeout(Duration::from_secs(8))
                .user_agent(USER_AGENT)
                .build()
                .ok(),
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
        let envelope = load_bytes(response, 4 * 1024 * 1024, Error::Upstream).await?;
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
                    ("style".into(), json!(1)),
                    ("page".into(), json!(page)),
                    ("limit".into(), json!(PAGE_SIZE)),
                ]
                .into_iter()
                .collect(),
            )
            .await?
            .authenticated_data()?;
        search_page(&data, page)
    }

    pub(super) async fn media(&self, session: &Session, id: u64) -> Result<Url, Error> {
        let data = self
            .call(
                "/api/mv/detail",
                &session.device_id,
                Some(&session.token),
                [("id".into(), json!(id))].into_iter().collect(),
            )
            .await?
            .authenticated_data()?;
        full_video_url(data.get("row").ok_or(Error::Upstream)?)
    }

    pub(super) async fn image(&self, url: Url) -> Result<(Vec<u8>, &'static str), Error> {
        let response = self
            .http
            .as_ref()
            .ok_or(Error::ThumbnailUpstream)?
            .get(url)
            .send()
            .await
            .map_err(|error| map_network(error, Error::ThumbnailUpstream))?;
        let data = load_bytes(response, 2 * 1024 * 1024, Error::ThumbnailUpstream).await?;
        let content_type = match image::guess_format(&data) {
            Ok(image::ImageFormat::WebP) => "image/webp",
            Ok(image::ImageFormat::Jpeg) => "image/jpeg",
            Ok(image::ImageFormat::Png) => "image/png",
            Ok(image::ImageFormat::Gif) => "image/gif",
            _ => return Err(Error::ThumbnailUpstream),
        };
        Ok((data, content_type))
    }
}

fn map_network(error: reqwest::Error, fallback: Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        fallback
    }
}

async fn load_bytes(
    response: reqwest::Response,
    limit: usize,
    invalid: Error,
) -> Result<Vec<u8>, Error> {
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > limit as u64)
    {
        return Err(invalid);
    }
    let mut data = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| map_network(error, invalid))?;
        if chunk.len() > limit - data.len() {
            return Err(invalid);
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

fn search_page(data: &Value, page: u32) -> Result<SearchPage, Error> {
    let rows = data["list"].as_array().ok_or(Error::Upstream)?;
    let items = rows
        .iter()
        .take(PAGE_SIZE)
        .map(|row| {
            let id = row["id"]
                .as_u64()
                .map(|id| id.to_string())
                .or_else(|| row["id"].as_str().map(str::to_owned))
                .filter(|id| valid_id(id))
                .ok_or(Error::Upstream)?;
            Ok(Video {
                id,
                title: row["title"].as_str().unwrap_or_default().to_owned(),
                author: row["user"]["nickname"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                duration_seconds: row["duration"].as_u64(),
                thumbnail_url: cover_url(&row["cover_thumb_url"]).map(|url| url.to_string()),
                download_path: "/dy/download",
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

fn cover_url(value: &Value) -> Option<Url> {
    let decoded;
    let cover = if let Some(value) = value.as_str() {
        if let Some(url) = trusted_url(value, &[".qnlycc.cn"]) {
            return Some(url);
        }
        decoded = serde_json::from_str::<Value>(value).ok()?;
        &decoded
    } else {
        value
    };
    ["360", "720", "ori"]
        .into_iter()
        .filter_map(|size| cover[size].as_str())
        .find_map(|value| trusted_url(value, &[".qnlycc.cn"]))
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
    trusted_url(complete, &[".tjyyjk.cn", ".qnlycc.cn"]).ok_or(Error::Upstream)
}

fn trusted_url(value: &str, domains: &[&str]) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    let domain = url.domain()?;
    (url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && domains.iter().any(|suffix| domain.ends_with(suffix)))
    .then_some(url)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{Json, Router, extract::State, http::Uri, routing::post};

    use super::*;

    #[tokio::test]
    async fn logs_in_and_searches_through_the_authenticated_upstream_protocol() {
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
                    assert_eq!(request["page"], 2);
                    json!({"status":1,"isLogin":true,"data":{"list":[{
                        "id":123,
                        "title":"旅程",
                        "cover_thumb_url": "{\"ori\":\"https://new2.qnlycc.cn/original.webp\",\"360\":\"https://new2.qnlycc.cn/360.webp\"}",
                        "duration": 95,
                        "user":{"nickname":"作者"}
                    }]}})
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
        assert_eq!(page.items[0].download_path, "/dy/download");
        assert_eq!(
            page.items[0].thumbnail_url.as_deref(),
            Some("https://new2.qnlycc.cn/360.webp")
        );
        assert_eq!(
            upstream.media(&session, 123).await.unwrap().path(),
            "/full.m3u8"
        );
        assert_eq!(
            upstream.media(&session, 124).await,
            Err(Error::AuthRequired)
        );
        assert_eq!(REQUESTS.load(Ordering::Relaxed), 4);
        server.abort();
    }

    #[test]
    fn rejects_guest_results_unsafe_image_hosts_and_preview_only_media() {
        let response: Response = serde_json::from_value(json!({
            "status":1, "isLogin":false, "data":{"list":[]}
        }))
        .unwrap();
        assert_eq!(response.authenticated_data(), Err(Error::AuthRequired));
        assert!(cover_url(&json!("https://new2.qnlycc.cn.evil.example/a.webp")).is_none());
        let preview = "https://media.tjyyjk.cn/preview.m3u8";
        let row = json!({
            "preview_sources":{"url_264":preview},
            "video_sources":{"url_264":preview},
        });
        assert_eq!(full_video_url(&row), Err(Error::DownloadForbidden));
    }
}
