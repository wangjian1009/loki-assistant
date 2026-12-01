use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes::Aes128;
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use md5::Md5;
use reqwest::Url;
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{SearchPage, Video, parse_id, session::Session};

const API_ROOT: &str = "https://api5.bf73s86z.cc/api.php";
const PAGE_SIZE: usize = 15;

// APK 3.2.1 使用的传输常量。账号会话独立保存在 Keychain。
const PACKET_KEY: &[u8; 16] = b"tjJHooEeIYLszIUt";
const PACKET_IV: &[u8; 16] = b"bleBrccsf7MZLG29";

pub struct Api {
    http: Client,
}

#[derive(Debug)]
pub struct AuthRequired;

impl fmt::Display for AuthRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "需要有效的账号会话，请运行 dy auth login")
    }
}

impl std::error::Error for AuthRequired {}

#[derive(Debug)]
pub struct LoginRejected(String);

impl fmt::Display for LoginRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "登录失败：{}", self.0)
    }
}

impl std::error::Error for LoginRejected {}

#[derive(Debug)]
pub struct DownloadForbidden;

impl fmt::Display for DownloadForbidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "当前会话没有可下载的完整视频")
    }
}

impl std::error::Error for DownloadForbidden {}

#[derive(Deserialize)]
struct Envelope {
    errcode: i64,
    data: String,
}

#[derive(Deserialize)]
struct Response {
    status: i64,
    #[serde(default)]
    msg: String,
    #[serde(default, rename = "isLogin")]
    is_login: Option<bool>,
    #[serde(default, rename = "needLogin")]
    need_login: bool,
    #[serde(default)]
    data: Value,
}

impl Response {
    fn login_required(&self) -> bool {
        match self.is_login {
            Some(logged_in) => !logged_in,
            None => self.status != 1 && self.need_login,
        }
    }

    fn authenticated_data(self) -> Result<Value> {
        if self.login_required() {
            return Err(AuthRequired.into());
        }
        anyhow::ensure!(
            self.status == 1,
            "上游请求失败：{}",
            clean_message(&self.msg)
        );
        anyhow::ensure!(self.is_login == Some(true), "上游响应缺少登录状态");
        Ok(self.data)
    }
}

fn clean_message(message: &str) -> String {
    let message: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    if message.trim().is_empty() {
        return "上游未返回说明".to_owned();
    }
    message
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

fn decode_packet(outer: Envelope) -> Result<Response> {
    anyhow::ensure!(outer.errcode == 0, "上游传输错误（{}）", outer.errcode);
    let ciphertext = STANDARD.decode(outer.data).context("上游数据编码无效")?;
    let plaintext = cbc::Decryptor::<Aes128>::new(PACKET_KEY.into(), PACKET_IV.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&ciphertext)
        .map(Zeroizing::new)
        .map_err(|_| anyhow::anyhow!("无法解包上游响应"))?;
    serde_json::from_slice(&plaintext).context("上游响应结构无效")
}

impl Api {
    pub fn new() -> Result<Self> {
        let http = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Dart/3.4 (dart:io)")
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .build()
            .context("无法创建 HTTPS 客户端")?;
        Ok(Self { http })
    }

    fn call(
        &self,
        route: &str,
        device_id: &str,
        token: Option<&str>,
        params: Value,
    ) -> Result<Response> {
        let fingerprint = format!("{:x}", Sha256::digest(device_id.as_bytes()));
        let mut payload = json!({
            "new_hash": 1,
            "support_webp": 1,
            "oauth_id": "fb14ba5193061dc899224d3eae5d21e7",
            "bundleId": "tv.vaogz.iacrpu",
            "version": "3.2.1",
            "oauth_type": "android",
            "device": "Android",
            "device_id": device_id,
            "device_model": "dy-max",
            "system_name": "Android",
            "device_fingerprint": fingerprint,
            "fp_version": "3.0.0",
            "sdk_version": "1.4.7",
            "app_version": "26.0810.1145",
        });
        let fields = payload.as_object_mut().unwrap();
        fields.extend(params.as_object().context("请求参数必须为对象")?.clone());
        if let Some(token) = token {
            fields.insert("token".to_owned(), token.into());
        }
        let plaintext = Zeroizing::new(serde_json::to_vec(&payload)?);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let response = self
            .http
            .post(format!("{API_ROOT}{route}"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(encode_packet(&plaintext, timestamp))
            .send()
            .with_context(|| format!("无法请求 {route}"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && token.is_some() {
            return Err(AuthRequired.into());
        }
        anyhow::ensure!(
            response.status().is_success(),
            "上游返回 HTTP {}",
            response.status()
        );
        decode_packet(response.json().context("上游未返回有效的传输封包")?)
    }

    pub fn login(&self, username: &str, password: &str) -> Result<Session> {
        let device_id = Uuid::new_v4().simple().to_string();
        let response = self.call(
            "/api/users/login",
            &device_id,
            None,
            json!({ "username": username, "password": password }),
        )?;
        if response.status != 1
            || response
                .data
                .get("success")
                .is_some_and(|value| !flag(value))
        {
            let message = clean_message(&response.msg).replace(password, "••••");
            return Err(LoginRejected(message).into());
        }
        let token = response
            .data
            .get("token")
            .and_then(Value::as_str)
            .filter(|token| !token.trim().is_empty())
            .context("登录响应缺少 token")?
            .to_owned();
        Ok(Session { token, device_id })
    }

    pub fn authenticated(&self, session: &Session) -> Result<bool> {
        let response = match self.call(
            "/api/users/base_info",
            &session.device_id,
            Some(&session.token),
            json!({}),
        ) {
            Ok(response) => response,
            Err(error) if error.is::<AuthRequired>() => return Ok(false),
            Err(error) => return Err(error),
        };
        if response.login_required() {
            return Ok(false);
        }
        anyhow::ensure!(
            response.status == 1,
            "无法验证登录会话：{}",
            clean_message(&response.msg)
        );
        Ok(response.is_login == Some(true) || flag(&response.data["is_reg"]))
    }

    pub fn search(&self, session: &Session, keyword: &str, page: u32) -> Result<SearchPage> {
        let data = self
            .call(
                "/api/search/mv",
                &session.device_id,
                Some(&session.token),
                json!({ "kwy": keyword, "style": 1, "page": page, "limit": PAGE_SIZE }),
            )?
            .authenticated_data()?;
        search_page(data, page)
    }

    pub fn download_url(&self, session: Option<&Session>, id: &str) -> Result<Url> {
        let id: u64 = id.parse().context("视频 ID 超出支持的范围")?;
        let guest_device;
        let (device_id, token) = match session {
            Some(session) => (session.device_id.as_str(), Some(session.token.as_str())),
            None => {
                guest_device = Uuid::new_v4().simple().to_string();
                (guest_device.as_str(), None)
            }
        };
        let response = self.call("/api/mv/detail", device_id, token, json!({ "id": id }))?;
        let data = if session.is_some() {
            response.authenticated_data()?
        } else {
            if response.status != 1 && response.need_login {
                return Err(AuthRequired.into());
            }
            anyhow::ensure!(
                response.status == 1,
                "无法获取视频详情：{}",
                clean_message(&response.msg)
            );
            response.data
        };
        full_video_url(data.get("row").context("视频详情缺少 row")?)
    }
}

fn flag(value: &Value) -> bool {
    value.as_bool() == Some(true)
        || value.as_u64() == Some(1)
        || value
            .as_str()
            .is_some_and(|text| text == "1" || text == "true")
}

fn search_page(data: Value, page: u32) -> Result<SearchPage> {
    let rows = data["list"].as_array().context("搜索响应缺少 list")?;
    let items = rows
        .iter()
        .map(|row| {
            let id = scalar_id(&row["id"]).context("搜索结果缺少有效的视频 ID")?;
            Ok(Video {
                id,
                title: row["title"].as_str().unwrap_or_default().to_owned(),
                author: row["user"]["nickname"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                duration_seconds: row["duration"].as_u64(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    // 服务端的 total 是本页条数。满页时允许继续查询，最后一页也可能为空。
    let next_page = if items.len() >= PAGE_SIZE {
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

fn scalar_id(value: &Value) -> Option<String> {
    if let Some(value) = value.as_u64() {
        return Some(value.to_string());
    }
    parse_id(value.as_str()?).ok()
}

fn full_video_url(row: &Value) -> Result<Url> {
    if row["is_free"].as_u64() == Some(2) && !flag(&row["is_pay"]) {
        return Err(DownloadForbidden.into());
    }
    let sources = &row["video_sources"];
    let preview = &row["preview_sources"];
    let url = [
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
    .ok_or(DownloadForbidden)?;
    let url = Url::parse(url).map_err(|_| anyhow::anyhow!("上游完整视频地址格式无效"))?;
    anyhow::ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none(),
        "完整视频地址必须是 HTTPS URL"
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_matches_protocol_and_decodes_login_rejection() {
        let packet =
            br#"{"status":0,"msg":"invalid credentials","isLogin":false,"needLogin":true}"#;
        let encoded = encode_packet(packet, 1796053786);
        assert_eq!(
            encoded,
            concat!(
                "timestamp=1796053786&",
                "data=rXWylpwBijtnCtiIicAKwTbx3Dg8lUc+gFAUUeo2wsMHLd7JKWEfhQPxJKwB0Tay4Znw7/pKg6KeM/pia0/X+woDvWA+GgUZcdFV6OLAjtM=&",
                "sign=43c103cdcb544422f7493100714beb04"
            )
        );
        let response = decode_packet(Envelope {
            errcode: 0,
            data: "rXWylpwBijtnCtiIicAKwTbx3Dg8lUc+gFAUUeo2wsMHLd7JKWEfhQPxJKwB0Tay4Znw7/pKg6KeM/pia0/X+woDvWA+GgUZcdFV6OLAjtM=".to_owned(),
        })
        .unwrap();
        assert_eq!(response.status, 0);
        assert_eq!(response.msg, "invalid credentials");
        assert!(response.login_required());
    }

    #[test]
    fn requires_account_even_if_search_returns_guest_results() {
        let response: Response = serde_json::from_value(json!({
            "status": 1,
            "isLogin": false,
            "needLogin": true,
            "data": { "list": [] },
        }))
        .unwrap();
        let error = response.authenticated_data().unwrap_err();
        assert!(error.is::<AuthRequired>());
    }

    #[test]
    fn never_uses_preview_as_the_full_video() {
        let preview = "https://media.example.org/preview.m3u8";
        let full = "https://media.example.org/full.m3u8";
        let row = json!({
            "is_free": 2,
            "is_pay": 0,
            "play_url": preview,
            "video_sources": { "url_264": full },
            "preview_sources": { "url_264": preview },
        });
        assert!(full_video_url(&row).unwrap_err().is::<DownloadForbidden>());

        let row = json!({
            "is_free": 1,
            "play_url": preview,
            "video_sources": { "url_264": preview, "url_265": full },
            "preview_sources": { "url_264": preview },
        });
        assert_eq!(full_video_url(&row).unwrap().as_str(), full);
    }

    #[test]
    fn maps_video_fields_and_preserves_string_ids() {
        let page = search_page(
            json!({"list": [
                { "id": 9007199254740993_u64, "title": "视频", "duration": 60, "user": {"nickname": "作者"} },
                { "id": "00042", "title": "另一条" },
            ]}),
            2,
        )
        .unwrap();
        assert_eq!(page.page, 2);
        assert_eq!(page.next_page, None);
        assert_eq!(page.items[0].id, "9007199254740993");
        assert_eq!(page.items[0].author.as_deref(), Some("作者"));
        assert_eq!(page.items[0].duration_seconds, Some(60));
        assert_eq!(page.items[1].id, "00042");
    }
}
