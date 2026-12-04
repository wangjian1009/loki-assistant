use base64::{Engine, engine::general_purpose::STANDARD};
use http::Method;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use crate::{
    error::{InvalidRequestReason, NetworkReason, ResponsError},
    network::ServiceRequest,
    service_proxy::ServiceProxy,
};

/// 同步协议版本，响应中 api_version 不是该值时视为电脑服务不兼容。
const API_VERSION: &str = "1";

/// 上传密文大小上限，与服务端一致（pass 条目远小于该值）。
const MAX_UPLOAD_BYTES: usize = 64 * 1024;

/// URL 路径段编码集：控制字符与 RFC 3986 路径保留字符（含 `%` 本身）；
/// `/` 用作段分隔符，逐段编码后拼接，无需加入。
const PATH_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'`')
    .add(b'#')
    .add(b'?')
    .add(b'{')
    .add(b'}');

/// 服务端清单条目（wire 结构）。
#[derive(Deserialize)]
pub(crate) struct ManifestFileWire {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Deserialize)]
pub(crate) struct ManifestWire {
    pub api_version: String,
    pub generated_at: u64,
    pub recipients: Vec<String>,
    pub files: Vec<ManifestFileWire>,
}

#[derive(Deserialize)]
pub(crate) struct SyncFileWire {
    pub api_version: String,
    pub sha256: String,
    pub data_base64: String,
}

/// 上传应答；服务端 409 冲突走 ResponsError::Services(code = password-sync-conflict)。
#[derive(Deserialize)]
pub(crate) struct UploadAckWire {
    pub api_version: String,
    pub sha256: String,
}

/// 导出的 GPG 私钥（wire 结构与对 ArkTS 的公开结构一致）。
#[derive(Clone, Deserialize, Serialize)]
pub struct ExportedKey {
    /// 主密钥指纹，大写十六进制。
    pub fingerprint: String,
    /// ASCII armor 的完整私钥（含子钥）。仅在取钥流程中一次性经 NAPI 交给 ArkTS 做 HUKS 包裹。
    pub armor: String,
}

#[derive(Deserialize)]
pub(crate) struct KeyExportWire {
    pub api_version: String,
    pub keys: Vec<ExportedKey>,
}

/// 拉取整库密文清单。
pub(crate) async fn fetch_manifest(
    proxy: &ServiceProxy,
    endpoint: &str,
) -> Result<ManifestWire, ResponsError> {
    let generation = proxy.bound_generation(endpoint)?;
    let data: ManifestWire = proxy
        .request(generation, ServiceRequest::get("/password/sync/manifest"))
        .await?
        .data;
    check_version(&data.api_version)?;
    for file in &data.files {
        validate_relative_path(&file.path)?;
    }
    Ok(data)
}

/// 下载单个密文文件并 base64 解码。
pub(crate) async fn fetch_file(
    proxy: &ServiceProxy,
    endpoint: &str,
    file: &str,
) -> Result<(Vec<u8>, String), ResponsError> {
    validate_relative_path(file)?;
    let generation = proxy.bound_generation(endpoint)?;
    let data: SyncFileWire = proxy
        .request(
            generation,
            ServiceRequest::get(format!("/password/sync/files/{}", encode_path(file))),
        )
        .await?
        .data;
    check_version(&data.api_version)?;
    let bytes = STANDARD
        .decode(&data.data_base64)
        .map_err(|_| NetworkReason::InvalidResponse)?;
    Ok((bytes, data.sha256))
}

/// 条件上传密文：`if_none_match` 用于新建（服务端已存在则 409），`if_match` 用于按 ETag 覆盖。
pub(crate) async fn upload_file(
    proxy: &ServiceProxy,
    endpoint: &str,
    file: &str,
    bytes: &[u8],
    if_none_match: bool,
    if_match: Option<&str>,
) -> Result<UploadAckWire, ResponsError> {
    if !file.ends_with(".gpg") {
        return Err(InvalidRequestReason::InvalidPath.into());
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(InvalidRequestReason::RequestTooLarge.into());
    }
    validate_relative_path(file)?;
    let generation = proxy.bound_generation(endpoint)?;
    let request = ServiceRequest {
        method: Method::PUT,
        path: format!("/password/sync/files/{}", encode_path(file)),
        query: vec![],
        headers: vec![],
        body: Some(serde_json::json!({
            "data_base64": STANDARD.encode(bytes),
            "if_none_match": if_none_match,
            "if_match": if_match,
        })),
    };
    let data: UploadAckWire = proxy.request(generation, request).await?.data;
    check_version(&data.api_version)?;
    Ok(data)
}

/// 请求电脑导出 GPG 私钥；passphrase 为 None 时电脑端走 gpg-agent 缓存静默导出。
pub(crate) async fn export_keys(
    proxy: &ServiceProxy,
    endpoint: &str,
    passphrase: Option<&str>,
) -> Result<Vec<ExportedKey>, ResponsError> {
    let generation = proxy.bound_generation(endpoint)?;
    let request = ServiceRequest {
        method: Method::POST,
        path: "/password/key/export".into(),
        query: vec![],
        headers: vec![],
        body: Some(serde_json::json!({ "passphrase": passphrase })),
    };
    let data: KeyExportWire = proxy.request(generation, request).await?.data;
    check_version(&data.api_version)?;
    if data.keys.is_empty() {
        return Err(NetworkReason::InvalidResponse.into());
    }
    for key in &data.keys {
        if !key.armor.contains("BEGIN PGP PRIVATE KEY BLOCK") {
            return Err(NetworkReason::InvalidResponse.into());
        }
    }
    Ok(data.keys)
}

fn check_version(version: &str) -> Result<(), ResponsError> {
    if version == API_VERSION {
        Ok(())
    } else {
        Err(NetworkReason::InvalidResponse.into())
    }
}

/// 相对路径规则：非空、不以 `/` 开头、无反斜杠、每段非 `.`/`..`。
pub(super) fn validate_relative_path(file: &str) -> Result<(), ResponsError> {
    if file.is_empty() || file.starts_with('/') || file.contains('\\') {
        return Err(InvalidRequestReason::InvalidPath.into());
    }
    for segment in file.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
    }
    Ok(())
}

fn encode_path(file: &str) -> String {
    file.split('/')
        .map(|segment| utf8_percent_encode(segment, PATH_SET).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_validation() {
        assert!(validate_relative_path("a.gpg").is_ok());
        assert!(validate_relative_path("dir/中文 名.gpg").is_ok());
        assert!(validate_relative_path(".gpg-id").is_ok());
        assert!(validate_relative_path("").is_err());
        assert!(validate_relative_path("/a.gpg").is_err());
        assert!(validate_relative_path("a/../b.gpg").is_err());
        assert!(validate_relative_path("a//b.gpg").is_err());
        assert!(validate_relative_path("a\\b.gpg").is_err());
        assert!(validate_relative_path("./a.gpg").is_err());
    }

    #[test]
    fn path_encoding_keeps_structure_and_escapes_specials() {
        assert_eq!(encode_path("a.gpg"), "a.gpg");
        assert_eq!(encode_path("dir/sub/x.gpg"), "dir/sub/x.gpg");
        // CJK 与空格必须被百分号编码，`%` 本身也要转义
        assert_eq!(encode_path("苹果/x y.gpg"), "%E8%8B%B9%E6%9E%9C/x%20y.gpg");
        assert_eq!(encode_path("100%.gpg"), "100%25.gpg");
    }
}
