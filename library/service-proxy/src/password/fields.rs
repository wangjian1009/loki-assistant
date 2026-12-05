use serde::{Deserialize, Serialize};
use sha1::Digest as Sha1Digest;
use sha2::Digest as Sha2Digest;
use url::Url;

/// 解密后条目的结构化内容，字段规则对齐 browserpass 的 parseFields。
#[derive(Clone, Deserialize, Serialize)]
pub struct PasswordEntry {
    pub file: String,
    pub password: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otp: Option<OtpParameters>,
    /// otp 字段在明文中的原文（otpauth:// URI 或裸 base32 secret），
    /// 供编辑表单预填，保证 parse → 编辑 → 重新加密的往返不丢真。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otp_uri: Option<String>,
    pub notes: String,
}

/// otpauth:// URI 中解析出的 TOTP 参数。algorithm 保留字符串形式，
/// 未知算法在生成验证码时降级为无 TOTP。
#[derive(Clone, Deserialize, Serialize)]
pub struct OtpParameters {
    pub secret: String,
    pub algorithm: String,
    pub digits: u32,
    pub period_seconds: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct TotpCode {
    pub code: String,
    pub remaining_seconds: u32,
}

/// 按 browserpass parseFields 规则拆解密码文件明文。
pub(super) fn parse(file: &str, content: &str) -> PasswordEntry {
    let mut password: Option<String> = None;
    let mut login: Option<String> = None;
    let mut url: Option<String> = None;
    let mut otp: Option<OtpParameters> = None;
    let mut otp_uri: Option<String> = None;
    let mut notes: Vec<&str> = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            notes.push(line);
            continue;
        }
        // otpauth:// 链接或以 otp:/totp: 开头的行解析为 TOTP 参数，并保留原文供编辑预填。
        if otp.is_none()
            && let Some(rest) = trimmed
                .strip_prefix("otpauth://")
                .map(|_| trimmed)
                .or_else(|| split_field(trimmed, &["otp", "totp"]))
            && let Some(parsed) = parse_otp_field(rest)
        {
            otp = Some(parsed);
            otp_uri = Some(rest.to_owned());
            continue;
        }
        if password.is_none()
            && let Some(value) = ["password", "secret", "pass"]
                .iter()
                .find_map(|key| split_field(trimmed, std::slice::from_ref(key)))
        {
            password = Some(value.to_owned());
            continue;
        }
        if login.is_none()
            && let Some(value) = ["login", "username", "user"]
                .iter()
                .find_map(|key| split_field(trimmed, std::slice::from_ref(key)))
        {
            login = Some(value.to_owned());
            continue;
        }
        if url.is_none()
            && let Some(value) = split_field(trimmed, &["url"])
        {
            url = Some(value.to_owned());
            continue;
        }
        notes.push(line);
    }

    // 没有显式 password/secret/pass 行时，首个非空行就是密码（pass 默认格式），
    // 从 notes 候选中取出该行，其余保留为备注。
    let password = match password {
        Some(value) => value,
        None => {
            let index = notes.iter().position(|line| !line.trim().is_empty());
            match index {
                Some(index) => notes.remove(index).trim().to_owned(),
                None => String::new(),
            }
        }
    };

    PasswordEntry {
        file: file.to_owned(),
        password,
        login,
        url,
        otp,
        otp_uri,
        notes: notes.join("\n").trim().to_owned(),
    }
}

/// 匹配 `key: value` 或 `key:value` 形式的行，key 不区分大小写。
fn split_field<'a>(line: &'a str, keys: &[&str]) -> Option<&'a str> {
    let (head, rest) = line.split_once(':')?;
    let head = head.trim();
    if keys.iter().any(|key| key.eq_ignore_ascii_case(head)) {
        Some(rest.trim())
    } else {
        None
    }
}

/// 解析 otp 字段值：otpauth:// URI，或 pass-otp 风格的裸 base32 secret（默认 SHA1/6 位/30 秒）。
fn parse_otp_field(value: &str) -> Option<OtpParameters> {
    if value.starts_with("otpauth://") {
        return parse_otpauth(value);
    }
    let secret = value.trim();
    if secret.len() >= 8 && base32_decode(secret).is_some_and(|key| !key.is_empty()) {
        return Some(OtpParameters {
            secret: secret.to_owned(),
            algorithm: "SHA1".into(),
            digits: 6,
            period_seconds: 30,
            label: None,
        });
    }
    None
}

/// 解析 otpauth:// URI；仅支持 TOTP，缺少 secret 或类型不符时返回 None。
fn parse_otpauth(uri: &str) -> Option<OtpParameters> {
    let url = Url::parse(uri).ok()?;
    if url.scheme() != "otpauth" || url.host_str().is_some_and(|h| h != "totp") {
        return None;
    }
    let mut secret = None;
    let mut algorithm = "SHA1".to_owned();
    let mut digits = 6u32;
    let mut period = 30u32;
    let mut issuer = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "secret" => secret = Some(value.trim().to_owned()),
            "algorithm" => algorithm = value.trim().to_uppercase(),
            "digits" => digits = value.trim().parse().unwrap_or(6),
            "period" => period = value.trim().parse().unwrap_or(30),
            "issuer" => issuer = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    let secret = secret.filter(|value| !value.is_empty())?;
    if !(1..=120).contains(&period) || !(4..=10).contains(&digits) {
        return None;
    }
    // label 在路径段中，形如 /Issuer:Name 或 /Name。
    let label = url
        .path_segments()
        .and_then(|mut segments| segments.next())
        .map(|segment| {
            percent_encoding::percent_decode_str(segment)
                .decode_utf8_lossy()
                .trim()
                .to_owned()
        })
        .filter(|label| !label.is_empty());
    Some(OtpParameters {
        secret,
        algorithm,
        digits,
        period_seconds: period,
        label: label.or(issuer),
    })
}

/// 生成当前时刻的 TOTP 验证码；算法不支持或 secret 无效时返回 None（界面降级为不显示）。
pub fn totp(params: &OtpParameters, now_ms: u64) -> Option<TotpCode> {
    let key = base32_decode(&params.secret)?;
    if key.is_empty() {
        return None;
    }
    let period = params.period_seconds as u64;
    let seconds = now_ms / 1000;
    let counter = seconds / period;
    let digest = match params.algorithm.to_uppercase().as_str() {
        "SHA1" => hmac_sha1(&key, &counter.to_be_bytes()),
        "SHA256" => hmac_sha256(&key, &counter.to_be_bytes()),
        "SHA512" => hmac_sha512(&key, &counter.to_be_bytes()),
        _ => return None,
    };
    let code = truncate(&digest, params.digits)?;
    Some(TotpCode {
        code,
        remaining_seconds: (period - seconds % period) as u32,
    })
}

/// RFC 4226 动态截断。
fn truncate(hash: &[u8], digits: u32) -> Option<String> {
    let last = hash.last()?;
    let offset = (last & 0x0f) as usize;
    let chunk = hash.get(offset..offset + 4)?;
    let binary = u32::from_be_bytes([chunk[0] & 0x7f, chunk[1], chunk[2], chunk[3]]);
    let code = (binary as u64) % 10u64.pow(digits);
    Some(format!("{code:0>width$}", width = digits as usize))
}

// HMAC 直接基于哈希原语实现（RFC 2104），避免引入与 sha2 0.11 digest 版本不一致的 hmac crate。
// sha1 0.10 与 sha2 0.11 依赖不同版本的 digest trait，只能各写一份同构逻辑。
fn hmac_run<D: Sha1Digest>(key: &[u8], message: &[u8], block: usize) -> Vec<u8> {
    let mut block_key = vec![0u8; block];
    if key.len() > block {
        let hashed = D::digest(key);
        block_key[..hashed.len()].copy_from_slice(&hashed);
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut inner = D::new();
    inner.update(xor_pad(&block_key, 0x36));
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = D::new();
    outer.update(xor_pad(&block_key, 0x5c));
    outer.update(inner);
    outer.finalize().to_vec()
}

fn hmac_run2<D: Sha2Digest>(key: &[u8], message: &[u8], block: usize) -> Vec<u8> {
    let mut block_key = vec![0u8; block];
    if key.len() > block {
        let hashed = D::digest(key);
        block_key[..hashed.len()].copy_from_slice(&hashed);
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut inner = D::new();
    inner.update(xor_pad(&block_key, 0x36));
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = D::new();
    outer.update(xor_pad(&block_key, 0x5c));
    outer.update(inner);
    outer.finalize().to_vec()
}

fn xor_pad(block_key: &[u8], pad: u8) -> Vec<u8> {
    block_key.iter().map(|byte| byte ^ pad).collect()
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> Vec<u8> {
    hmac_run::<sha1::Sha1>(key, message, 64)
}
fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    hmac_run2::<sha2::Sha256>(key, message, 64)
}
fn hmac_sha512(key: &[u8], message: &[u8]) -> Vec<u8> {
    hmac_run2::<sha2::Sha512>(key, message, 128)
}

/// RFC 4648 base32 解码（容忍小写、空格与缺失的 = 填充）。
fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut buffer = 0u32;
    let mut output = Vec::new();
    for character in input.chars() {
        if character.is_whitespace() || character == '=' {
            continue;
        }
        let value = match character.to_ascii_uppercase() {
            c @ 'A'..='Z' => (c as u32) - ('A' as u32),
            c @ '2'..='7' => (c as u32) - ('2' as u32) + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_non_empty_line_is_password() {
        let entry = parse(
            "a.gpg",
            "s3cret\nlogin: loki\nurl: https://a.dev\n备注一行\n",
        );
        assert_eq!(entry.password, "s3cret");
        assert_eq!(entry.login.as_deref(), Some("loki"));
        assert_eq!(entry.url.as_deref(), Some("https://a.dev"));
        assert_eq!(entry.notes, "备注一行");
        assert!(entry.otp.is_none());
    }

    #[test]
    fn explicit_secret_line_wins() {
        let entry = parse("a.gpg", "第一行不是密码\nPassword: hunter2\nuser: wang\n");
        assert_eq!(entry.password, "hunter2");
        assert_eq!(entry.login.as_deref(), Some("wang"));
        assert_eq!(entry.notes, "第一行不是密码");
    }

    #[test]
    fn otpauth_line_becomes_totp() {
        let entry = parse(
            "a.gpg",
            "pw\notpauth://totp/GitHub:loki?secret=GEZDGNBVGY3TQOJQ&issuer=GitHub&digits=6&period=30\n",
        );
        let otp = entry.otp.expect("应解析出 TOTP 参数");
        assert_eq!(otp.secret, "GEZDGNBVGY3TQOJQ");
        assert_eq!(otp.algorithm, "SHA1");
        assert_eq!(otp.digits, 6);
        assert_eq!(otp.period_seconds, 30);
        assert_eq!(otp.label.as_deref(), Some("GitHub:loki"));
        assert_eq!(entry.notes, "");
        // 编辑预填用的 otp 原文与明文中的 URI 一致
        assert_eq!(
            entry.otp_uri.as_deref(),
            Some(
                "otpauth://totp/GitHub:loki?secret=GEZDGNBVGY3TQOJQ&issuer=GitHub&digits=6&period=30"
            )
        );
    }

    #[test]
    fn hotp_line_and_unknown_fields_go_to_notes() {
        let entry = parse(
            "a.gpg",
            "pw\notp: otpauth://hotp/x?secret=AA\nrandom line\n",
        );
        assert!(entry.otp.is_none());
        assert!(entry.notes.contains("random line"));
    }

    #[test]
    fn rfc6238_sha1_vectors() {
        let params = OtpParameters {
            // "12345678901234567890" 的 base32 形式
            secret: "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".into(),
            algorithm: "SHA1".into(),
            digits: 8,
            period_seconds: 30,
            label: None,
        };
        for (seconds, expected) in [
            (59u64, "94287082"),
            (1111111109, "07081804"),
            (1111111111, "14050471"),
            (1234567890, "89005924"),
            (2000000000, "69279037"),
            (20000000000, "65353130"),
        ] {
            let code = totp(&params, seconds * 1000).expect("SHA1 应可生成");
            assert_eq!(code.code, expected, "T={seconds}");
        }
        // 周期内剩余秒数
        let code = totp(&params, 59_000).unwrap();
        assert_eq!(code.remaining_seconds, 1);
    }

    #[test]
    fn rfc6238_sha256_and_sha512_vectors() {
        let sha256 = OtpParameters {
            // "12345678901234567890123456789012" 的 base32 形式
            secret: base32_encode(b"12345678901234567890123456789012"),
            algorithm: "SHA256".into(),
            digits: 8,
            period_seconds: 30,
            label: None,
        };
        assert_eq!(totp(&sha256, 59_000).unwrap().code, "46119246");
        let sha512 = OtpParameters {
            // RFC 6238 附录 B 的 SHA512 seed："1234567890" 循环至 64 字节
            secret: base32_encode(
                b"12345678901234567890123456789012\
                                      34567890123456789012345678901234",
            ),
            algorithm: "SHA512".into(),
            digits: 8,
            period_seconds: 30,
            label: None,
        };
        assert_eq!(totp(&sha512, 59_000).unwrap().code, "90693936");
    }

    #[test]
    fn unknown_algorithm_degrades() {
        let params = OtpParameters {
            secret: "GEZDGNBVGY3TQOJQ".into(),
            algorithm: "SHA3-256".into(),
            digits: 6,
            period_seconds: 30,
            label: None,
        };
        assert!(totp(&params, 1_700_000_000_000).is_none());
    }

    #[test]
    fn base32_roundtrip() {
        assert_eq!(base32_decode("GEZDGNBVGY3TQOJQ").unwrap(), b"1234567890");
        assert_eq!(
            base32_decode("gezd gnbvgy3tqojq====").unwrap(),
            b"1234567890"
        );
        assert!(base32_decode("0189").is_none());
    }

    /// 测试辅助：标准 base32 编码（无填充）。
    fn base32_encode(input: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut output = String::new();
        let mut bits = 0u32;
        let mut buffer = 0u32;
        for byte in input {
            buffer = (buffer << 8) | (*byte as u32);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                output.push(ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
            }
        }
        if bits > 0 {
            output.push(ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
        }
        output
    }
}
