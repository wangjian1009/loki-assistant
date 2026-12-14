use std::path::Path;

use chrono::NaiveDateTime;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(super) const MAX_CHUNK_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_LIST_ITEMS: usize = 100;
pub(super) const INCOMING: &str = ".incoming";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UploadQuery {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct UploadResponse {
    pub api_version: &'static str,
    pub received: u64,
    pub complete: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListQuery {
    pub kind: Option<Kind>,
    pub before: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct ListResponse {
    pub api_version: &'static str,
    pub items: Vec<Item>,
    pub has_more: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct Item {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub modified_at: u64,
    pub revision: String,
    pub preview: Option<Preview>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Text,
    Image,
    Video,
    Audio,
    Document,
    Other,
}

#[derive(Clone, Copy, Debug, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Preview {
    Text,
    Image,
}

pub(super) fn valid_name(name: &str) -> bool {
    let Some((timestamp, basename)) = name.split_once('_') else {
        return false;
    };
    name.len() <= 255
        && !basename.is_empty()
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && valid_timestamp(timestamp)
}

fn valid_timestamp(timestamp: &str) -> bool {
    timestamp.len() == 15
        && timestamp.bytes().enumerate().all(|(index, byte)| {
            if index == 8 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
        && !timestamp.starts_with("0000")
        && &timestamp[13..] < "60"
        && NaiveDateTime::parse_from_str(timestamp, "%Y%m%d-%H%M%S").is_ok()
}

pub(super) fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn classify(name: &str) -> (Kind, Option<Preview>) {
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "txt" | "text" | "md" | "markdown" | "org" | "csv" | "tsv" | "json" | "xml" | "html"
        | "htm" | "yaml" | "yml" | "toml" | "ini" | "log" | "rtf" | "url" | "webloc" | "vcf"
        | "ics" => (Kind::Text, Some(Preview::Text)),
        "png" | "jpg" | "jpeg" | "webp" | "gif" => (Kind::Image, Some(Preview::Image)),
        "avif" | "bmp" | "heic" | "heif" | "ico" | "svg" | "tif" | "tiff" => (Kind::Image, None),
        "mp4" | "mov" | "m4v" | "avi" | "mkv" | "webm" | "mpeg" | "mpg" | "3gp" => {
            (Kind::Video, None)
        }
        "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "opus" | "aiff" | "amr" => {
            (Kind::Audio, None)
        }
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "pages" | "numbers" | "key" | "epub" => (Kind::Document, None),
        _ => (Kind::Other, None),
    }
}
