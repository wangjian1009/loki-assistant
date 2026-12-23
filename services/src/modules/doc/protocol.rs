use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CaptureInfo {
    pub title: String,
    pub url: String,
    pub captured_at: String,
    pub body: String,
    #[serde(default)]
    pub open_after_capture: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadLaterInfo {
    pub title: String,
    pub url: String,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(super) enum Request {
    Get {
        id: String,
    },
    Download {
        id: String,
        required_file_tag: Option<&'static str>,
    },
    ListByFileTag {
        tag: String,
    },
    Capture {
        target: String,
        info: CaptureInfo,
    },
    CaptureReadLater {
        info: ReadLaterInfo,
    },
    ListReadLater,
    MarkReadLaterRead {
        id: String,
    },
    DeleteReadLater {
        id: String,
    },
}

#[derive(Deserialize, Serialize)]
pub(super) struct ReadLaterEntry {
    pub id: String,
    pub title: String,
    pub url: Option<String>,
    pub captured_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ReadLaterCapture {
    pub entry: ReadLaterEntry,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ReadLaterList {
    pub entries: Vec<ReadLaterEntry>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ReadLaterRead {
    pub id: String,
    pub read_at: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ReadLaterDelete {
    pub id: String,
}

#[derive(Serialize)]
pub(super) struct ReadLaterResponse<T> {
    pub api_version: &'static str,
    #[serde(flatten)]
    pub result: T,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct DocumentSummary {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub domain: String,
    pub node_type: String,
    pub tags: Vec<String>,
    pub date: Option<String>,
    /// 所属文件下载字节的 SHA-256。
    pub revision: String,
}

#[derive(Deserialize)]
pub(super) struct FileNodeList {
    pub documents: Vec<DocumentSummary>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Document {
    #[serde(flatten)]
    pub summary: DocumentSummary,
    pub content: String,
}

#[derive(Deserialize)]
pub(super) struct Download {
    #[serde(flatten)]
    pub summary: DocumentSummary,
    #[serde(flatten)]
    pub artifact: DownloadArtifact,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum DownloadArtifact {
    Encrypted {
        ciphertext_path: std::path::PathBuf,
        filename: String,
    },
    Plain {
        content: String,
    },
}

#[derive(Serialize)]
pub(super) struct DocumentResponse {
    pub api_version: &'static str,
    pub document: Document,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CaptureStatus {
    Saved,
    Existing,
}

#[derive(Deserialize, Serialize)]
pub(super) struct CaptureResult {
    pub status: CaptureStatus,
    pub url: String,
    pub document: DocumentSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<bool>,
}

#[derive(Serialize)]
pub(super) struct CaptureResponse {
    pub api_version: &'static str,
    #[serde(flatten)]
    pub result: CaptureResult,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Reply<T> {
    Success { result: T },
    Failure { error: Failure },
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Failure {
    InvalidRequest,
    DocumentNotFound,
    DocumentLocked,
    DocumentReadFailed,
    DocUnavailable,
    CaptureTargetNotFound,
    CaptureTemplateUnavailable,
    CaptureSourceConflict,
    CaptureSaveFailed,
    CaptureIndexFailed,
    InvalidReadLaterLink,
    ReadLaterNotFound,
    ReadLaterTemplateUnavailable,
    ReadLaterDailyConflict,
    ReadLaterSaveFailed,
    ReadLaterIndexFailed,
}
