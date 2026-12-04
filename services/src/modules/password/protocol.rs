use serde::{Deserialize, Serialize};

pub const API_VERSION: &str = "1";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListRequest {
    #[serde(default)]
    pub query: String,
}

#[derive(Serialize)]
pub struct EntriesResponse {
    pub api_version: String,
    pub files: Vec<String>,
}

#[derive(Serialize)]
pub struct EntryResponse {
    pub api_version: String,
    pub file: String,
    pub contents: String,
}

/// manifest 中的单个密文文件描述。
#[derive(Serialize)]
pub struct SyncFileMetadata {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Serialize)]
pub struct SyncManifestResponse {
    pub api_version: String,
    pub generated_at: u64,
    pub recipients: Vec<String>,
    pub files: Vec<SyncFileMetadata>,
}

#[derive(Serialize)]
pub struct SyncFileResponse {
    pub api_version: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub data_base64: String,
}

/// 条件上传请求；wire 信封已携带 api_version，请求体不重复。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncUploadRequest {
    pub data_base64: String,
    #[serde(default)]
    pub if_none_match: bool,
    #[serde(default)]
    pub if_match: Option<String>,
}

#[derive(Serialize)]
pub struct SyncUploadResponse {
    pub api_version: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub action: SyncAction,
}

/// 写入动作：新建或覆盖更新。
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncAction {
    Create,
    Update,
}

/// 私钥导出请求；passphrase 绝不进入日志与错误信息。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyExportRequest {
    #[serde(default)]
    pub passphrase: Option<String>,
}

#[derive(Serialize)]
pub struct KeyExportResponse {
    pub api_version: String,
    pub keys: Vec<ExportedKey>,
}

/// 导出的私钥；不派生 Debug，避免 armor 进入诊断输出。
#[derive(Serialize)]
pub struct ExportedKey {
    pub fingerprint: String,
    pub armor: String,
}
