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

/// 同步集合中的单个密文文件描述；`etag` 为 64 位小写 sha256 hex 裸值，
/// 客户端构造条件头时自行加双引号。
#[derive(Serialize)]
pub struct SyncFileMetadata {
    pub path: String,
    pub etag: String,
    pub size: u64,
}

/// `GET /password/sync/files` 集合响应；RESTful 化后不再携带 api_version。
#[derive(Serialize)]
pub struct SyncFilesResponse {
    pub generated_at: u64,
    pub recipients: Vec<String>,
    pub files: Vec<SyncFileMetadata>,
}

/// `GET /password/key` 响应；RESTful 化后不再携带 api_version。
#[derive(Serialize)]
pub struct KeyExportResponse {
    pub keys: Vec<ExportedKey>,
}

/// 导出的私钥；不派生 Debug，避免 armor 进入诊断输出。
#[derive(Serialize)]
pub struct ExportedKey {
    pub fingerprint: String,
    pub armor: String,
}
