use http::{Method, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    error::{InvalidRequestReason, NetworkReason, Outcome, ResponsError},
    network::{
        HeaderField, RequestBody, ServiceRequest, ServiceResponse, encode_path, response_etag,
    },
    service_proxy::ServiceProxy,
};

/// 上传密文大小上限，与服务端一致（pass 条目远小于该值）。
const MAX_UPLOAD_BYTES: usize = 64 * 1024;

/// 取钥口令头：仅经端到端加密通道传输，任何一侧都不得写入日志。
const PASSPHRASE_HEADER: &str = "x-loki-passphrase";

/// 服务端 files 集合条目（wire 结构）。etag 为密文 sha256 的 64 位小写 hex 裸值。
#[derive(Deserialize)]
pub(crate) struct SyncFileWire {
    pub path: String,
    pub etag: String,
    pub size: u64,
}

#[derive(Deserialize)]
pub(crate) struct SyncFilesWire {
    pub generated_at: u64,
    pub recipients: Vec<String>,
    pub files: Vec<SyncFileWire>,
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
pub(crate) struct KeyWire {
    pub keys: Vec<ExportedKey>,
}

/// 拉取整库密文 files 集合。
pub(crate) async fn fetch_files(
    proxy: &ServiceProxy,
    endpoint: &str,
) -> Result<SyncFilesWire, ResponsError> {
    let generation = proxy.bound_generation(endpoint)?;
    let mut data: SyncFilesWire = request_json(
        proxy,
        generation,
        ServiceRequest::get("/password/sync/files"),
    )
    .await?;
    // 手机直接使用清单的 recipients，镜像只需要可解密的密码条目。
    data.files.retain(|file| file.path.ends_with(".gpg"));
    for file in &data.files {
        validate_relative_path(&file.path)?;
    }
    Ok(data)
}

/// 下载单个密文文件（原始字节），返回 (密文, ETag 裸值)。
pub(crate) async fn fetch_file(
    proxy: &ServiceProxy,
    endpoint: &str,
    file: &str,
) -> Result<(Vec<u8>, String), ResponsError> {
    validate_relative_path(file)?;
    let generation = proxy.bound_generation(endpoint)?;
    let response = proxy
        .request_raw(
            generation,
            ServiceRequest::get(format!("/password/sync/files/{}", encode_path(file))),
        )
        .await?;
    ensure_file_response(&response)?;
    let etag = response_etag(&response.headers)?;
    Ok((response.data, etag))
}

/// 条件上传原始密文：`base_etag` 为 None 时新建（`If-None-Match: *`），
/// Some 时按基线覆盖（`If-Match`）。前置失败由服务端回 412 password-sync-conflict。
/// 成功返回服务端回写的新 ETag 裸值，供调用方与本地 sha256 核对。
pub(crate) async fn upload_file(
    proxy: &ServiceProxy,
    endpoint: &str,
    file: &str,
    bytes: &[u8],
    base_etag: Option<&str>,
) -> Result<String, ResponsError> {
    if !file.ends_with(".gpg") {
        return Err(InvalidRequestReason::InvalidPath.into());
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(InvalidRequestReason::RequestTooLarge.into());
    }
    validate_relative_path(file)?;
    let generation = proxy.bound_generation(endpoint)?;
    let condition = match base_etag {
        Some(etag) => HeaderField {
            name: "if-match".into(),
            value: format!("\"{etag}\""),
        },
        None => HeaderField {
            name: "if-none-match".into(),
            value: "*".into(),
        },
    };
    let request = ServiceRequest {
        method: Method::PUT,
        path: format!("/password/sync/files/{}", encode_path(file)),
        query: vec![],
        headers: vec![condition],
        body: Some(RequestBody::Raw(bytes.to_vec())),
    };
    let response = proxy.request_raw(generation, request).await?;
    ensure_file_response(&response)?;
    response_etag(&response.headers)
}

/// 文件接口成功时返回原始字节，失败时返回标准 JSON 错误。
fn ensure_file_response(response: &ServiceResponse<Vec<u8>>) -> Result<(), ResponsError> {
    if response.status == StatusCode::OK {
        return Ok(());
    }
    let request_id = Some(response.request_id.to_string());
    if response.status.is_client_error() || response.status.is_server_error() {
        if let Ok(body) = serde_json::from_slice(&response.data) {
            if let Ok(mut error) = ResponsError::api(&body, response.status.as_u16()) {
                error.set_context(request_id, Outcome::Rejected);
                return Err(error);
            }
        }
    }
    let mut error = ResponsError::from(NetworkReason::InvalidResponse);
    error.set_context(request_id, Outcome::Unknown);
    Err(error)
}

/// 请求电脑导出 GPG 私钥；passphrase 为 None 时电脑端走 gpg-agent 缓存静默导出。
pub(crate) async fn export_keys(
    proxy: &ServiceProxy,
    endpoint: &str,
    passphrase: Option<&str>,
) -> Result<Vec<ExportedKey>, ResponsError> {
    let generation = proxy.bound_generation(endpoint)?;
    let mut headers = Vec::new();
    if let Some(passphrase) = passphrase {
        headers.push(HeaderField {
            name: PASSPHRASE_HEADER.into(),
            value: passphrase.to_owned(),
        });
    }
    let request: ServiceRequest<Value> = ServiceRequest {
        method: Method::GET,
        path: "/password/key".into(),
        query: vec![],
        headers,
        body: None,
    };
    let data: KeyWire = request_json(proxy, generation, request).await?;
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

/// JSON 请求包装：ServiceProxy::request 的泛型默认值在 body 为 None 时无法推断，统一显式指定。
async fn request_json<T: DeserializeOwned + Send + 'static>(
    proxy: &ServiceProxy,
    generation: u64,
    request: ServiceRequest<Value>,
) -> Result<T, ResponsError> {
    proxy
        .request(generation, request)
        .await
        .map(|response| response.data)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_response_preserves_upload_conflict_without_an_etag() {
        let response = ServiceResponse {
            request_id: uuid::Uuid::nil(),
            status: StatusCode::PRECONDITION_FAILED,
            headers: vec![],
            data: br#"{"status":412,"error":{"source":"business","code":"password-sync-conflict","message":"conflict"}}"#.to_vec(),
            generation: 1,
        };
        let error = ensure_file_response(&response).unwrap_err();
        assert!(matches!(error, ResponsError::Services(failure)
            if failure.status == 412 && failure.code == "password-sync-conflict"
                && failure.outcome == Outcome::Rejected
                && failure.request_id.as_deref() == Some("00000000-0000-0000-0000-000000000000")));
    }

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
}
