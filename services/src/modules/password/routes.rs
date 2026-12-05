use std::sync::Arc;

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{
        Path, Query, State,
        rejection::{BytesRejection, PathRejection, QueryRejection},
    },
    http::{
        HeaderMap, HeaderName, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, ETAG, IF_MATCH, IF_NONE_MATCH},
    },
    middleware,
    response::{IntoResponse, Response},
};
use loki_services_macros::loki_api;
use zeroize::Zeroizing;

use crate::{
    http::error::{ErrorSource, response as api_error},
    logging::PASSWORD_UPDATES_TARGET,
};

use super::{
    protocol::{
        API_VERSION, EntriesResponse, EntryResponse, ExportedKey, KeyExportResponse, ListRequest,
        SyncFileMetadata, SyncFilesResponse,
    },
    service::{PasswordError, PasswordService},
};

/// 可选口令请求头；值绝不进入日志、审计、错误信息与通知。
const PASSPHRASE_HEADER: HeaderName = HeaderName::from_static("x-loki-passphrase");

pub(super) fn router(service: Arc<PasswordService>) -> Router {
    crate::http::mount_routes(Router::new(), "password")
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::map_response(no_store))
        .with_state(service)
}

async fn method_not_allowed() -> Response {
    api_error(
        StatusCode::METHOD_NOT_ALLOWED,
        ErrorSource::Services,
        "method-not-allowed",
        "密码接口不接受该 HTTP 方法。",
    )
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "entries",
    method = "GET",
    path = "/password/entries",
    summary = "查询密码条目",
    description = "协议版本 1：列出相对 .gpg 路径；可选 query 按路径进行不区分大小写的子串过滤，不解密条目。"
)]
async fn entries(
    State(service): State<Arc<PasswordService>>,
    request: Result<Query<ListRequest>, QueryRejection>,
) -> Result<Json<EntriesResponse>, Response> {
    let Query(request) = request.map_err(|_| error_response(PasswordError::InvalidRequest))?;
    let files = service
        .entries(&request.query)
        .await
        .map_err(error_response)?;
    Ok(Json(EntriesResponse {
        api_version: API_VERSION.to_owned(),
        files,
    }))
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "entry",
    method = "GET",
    path = "/password/entries/{*file}",
    summary = "读取单条密码原文",
    description = "协议版本 1：file 为路径中的相对 .gpg 文件名，支持多级目录；通过 GPG 解密并返回完整 contents，不解析字段、不写入密码库。"
)]
async fn entry(
    State(service): State<Arc<PasswordService>>,
    file: Result<Path<String>, PathRejection>,
) -> Result<Json<EntryResponse>, Response> {
    let Path(file) = file.map_err(|_| error_response(PasswordError::InvalidPath))?;
    let contents = service.fetch_public(&file).await.map_err(error_response)?;
    Ok(Json(EntryResponse {
        api_version: API_VERSION.to_owned(),
        file,
        contents,
    }))
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "sync-files",
    method = "GET",
    path = "/password/sync/files",
    access = "paired",
    summary = "获取密码密文同步集合",
    description = "返回全部可同步密文文件集合：generated_at 为 Unix 秒，recipients 为生效 GPG 收件人，files 每项含相对路径 path、etag（64 位小写 sha256 hex 裸值）与字节数 size。隐藏路径与内部凭据不下发，.gpg-id 与 .gpg-id.sig 随集合同步。"
)]
async fn sync_files(
    State(service): State<Arc<PasswordService>>,
) -> Result<Json<SyncFilesResponse>, Response> {
    let files = service.sync_files().await.map_err(error_response)?;
    Ok(Json(SyncFilesResponse {
        generated_at: files.generated_at,
        recipients: files.recipients,
        files: files
            .files
            .into_iter()
            .map(|entry| SyncFileMetadata {
                path: entry.path,
                etag: entry.sha256,
                size: entry.size,
            })
            .collect(),
    }))
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "sync-read",
    method = "GET",
    path = "/password/sync/files/{*file}",
    access = "paired",
    summary = "下载单个密码密文文件",
    description = "file 为密码库内相对 .gpg 路径，200 返回原始密文字节；响应头 ETag 为带双引号的强 ETag（64 位小写 sha256 hex），Content-Type 为 application/octet-stream，不解密；内部凭据条目按不存在处理。"
)]
async fn sync_read(
    State(service): State<Arc<PasswordService>>,
    file: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let Path(file) = file.map_err(|_| error_response(PasswordError::InvalidPath))?;
    sync_read_response(service, &file, true).await
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "sync-read-head",
    method = "HEAD",
    path = "/password/sync/files/{*file}",
    access = "paired",
    summary = "探测单个密码密文文件",
    description = "与 GET 相同的路径与响应头（ETag、Content-Type、Content-Length、Cache-Control），但不返回响应体，用于客户端探测条目存在性与最新 ETag。"
)]
async fn sync_read_head(
    State(service): State<Arc<PasswordService>>,
    file: Result<Path<String>, PathRejection>,
) -> Result<Response, Response> {
    let Path(file) = file.map_err(|_| error_response(PasswordError::InvalidPath))?;
    sync_read_response(service, &file, false).await
}

/// GET/HEAD 共用：读取密文并生成原始字节响应；HEAD 返回相同响应头、空响应体。
async fn sync_read_response(
    service: Arc<PasswordService>,
    file: &str,
    include_body: bool,
) -> Result<Response, Response> {
    let contents = service.sync_read(file).await.map_err(error_response)?;
    let mut headers = HeaderMap::new();
    headers.insert(ETAG, etag_value(&contents.sha256));
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from(contents.data.len() as u64),
    );
    let body = if include_body {
        Body::from(contents.data)
    } else {
        Body::empty()
    };
    Ok((StatusCode::OK, headers, body).into_response())
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "sync-write",
    method = "PUT",
    path = "/password/sync/files/{*file}",
    access = "paired",
    summary = "条件上传密码密文文件",
    description = "请求体为原始密文字节，条件经真实请求头表达：If-None-Match: * 仅在目标不存在时新建，If-Match: \"<etag>\" 按带引号的 64 位 sha256 覆盖；两个条件头必须且只能提供一个，缺失或非法返回 400 invalid-request。前置条件不符返回 412 password-sync-conflict，超过 64 KiB 返回 413 password-entry-too-large。成功返回 200，响应头 ETag 给出新密文的强 ETag，响应体为空。服务端不解密、不修改密文，写入按路径排队并原子落盘，成功写入记入审计日志。"
)]
async fn sync_write(
    State(service): State<Arc<PasswordService>>,
    headers: HeaderMap,
    file: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Response> {
    let Path(file) = file.map_err(|_| error_response(PasswordError::InvalidPath))?;
    let body = body.map_err(|_| error_response(PasswordError::InvalidRequest))?;
    // If-None-Match 仅接受 `*`（新建语义）；其他值一律按非法条件拒绝。
    let if_none_match = match headers.get(IF_NONE_MATCH) {
        Some(value) => {
            if value.as_bytes() != b"*" {
                return Err(error_response(PasswordError::InvalidRequest));
            }
            true
        }
        None => false,
    };
    // If-Match 仅接受带双引号的强 ETag；引号内的裸值交给服务层按 64 位 hex 校验。
    let if_match = match headers.get(IF_MATCH) {
        Some(value) => {
            Some(quoted_etag(value).ok_or_else(|| error_response(PasswordError::InvalidRequest))?)
        }
        None => None,
    };
    let outcome = service
        .sync_write(&file, &body, if_none_match, if_match.as_deref())
        .await
        .map_err(error_response)?;
    // 审计日志只记录动作、相对路径、摘要与设备，绝不包含明文或密文。
    let device = headers
        .get("x-loki-device")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("local");
    let action = if outcome.created { "create" } else { "update" };
    log::info!(
        target: PASSWORD_UPDATES_TARGET,
        "action={action} file={file} sha256={} device={device}",
        outcome.sha256
    );
    Ok((StatusCode::OK, [(ETAG, etag_value(&outcome.sha256))]).into_response())
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "key",
    method = "GET",
    path = "/password/key",
    access = "paired",
    summary = "导出收件人 GPG 私钥",
    description = "导出全部生效收件人的私钥 armor 与指纹，供已绑定设备离线解密，成功响应 keys[{fingerprint,armor}]。导出由脱离请求生命周期的后台任务执行（任务超时 120 秒，覆盖电脑端 pinentry 人工输入），请求最多等待 1 秒：命中内存缓存（成功结果缓存 5 分钟）或任务在 1 秒内完成则正常返回，未决返回 409 password-key-exporting，客户端应在电脑端完成口令输入后重试；同一时刻只有一个后台任务，并发请求共享其结果。可选请求头 X-Loki-Passphrase 携带 UTF-8 口令：省略时依赖 gpg-agent 缓存或电脑端 pinentry 输入，携带时经 loopback pinentry 解锁，任务进行中时后续请求的口令不生效；口令绝不进入日志、审计、通知和错误回显。私钥不存在或无法导出返回 404 password-key-not-found。属危险操作：命中缓存或发起新后台任务的请求到达与后台任务失败都会向用户发送系统通知，任务未决返回 409 的重复请求不通知。"
)]
async fn key(
    State(service): State<Arc<PasswordService>>,
    headers: HeaderMap,
) -> Result<Json<KeyExportResponse>, Response> {
    // 来源设备标识：远端分发注入的绑定设备 Endpoint ID；规则与审计日志一致。
    let device = headers
        .get("x-loki-device")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("local");
    // 口令经请求头以 UTF-8 字节传递；非法 UTF-8 按请求无效拒绝，绝不回显原值。
    let passphrase = match headers.get(PASSPHRASE_HEADER) {
        Some(value) => {
            let text = String::from_utf8(value.as_bytes().to_vec())
                .map_err(|_| error_response(PasswordError::InvalidRequest))?;
            (!text.is_empty()).then(|| Zeroizing::new(text))
        }
        None => None,
    };
    let keys = service
        .acquire_keys(passphrase, device)
        .await
        .map_err(error_response)?;
    Ok(Json(KeyExportResponse {
        keys: keys
            .iter()
            .map(|key| ExportedKey {
                fingerprint: key.fingerprint.clone(),
                armor: key.armor.to_string(),
            })
            .collect(),
    }))
}

/// 生成带双引号的强 ETag 头值；sha256 hex 必然是合法头部值。
fn etag_value(sha256: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{sha256}\"")).expect("sha256 hex 是合法头部值")
}

/// 解析 `"<etag>"` 形式的条件头值，返回引号内的裸摘要；格式非法返回 None。
fn quoted_etag(value: &HeaderValue) -> Option<String> {
    let text = value.to_str().ok()?;
    let inner = text.strip_prefix('"')?.strip_suffix('"')?;
    (!inner.is_empty() && !inner.contains('"')).then(|| inner.to_owned())
}

fn error_response(error: PasswordError) -> Response {
    // 错误码由 PasswordError::code 统一维护，导出失败日志复用同一份。
    let (status, source) = match &error {
        PasswordError::InvalidRequest => (StatusCode::BAD_REQUEST, ErrorSource::Business),
        PasswordError::NotConfigured => (StatusCode::SERVICE_UNAVAILABLE, ErrorSource::Business),
        PasswordError::StoreUnavailable | PasswordError::Recipients => {
            (StatusCode::SERVICE_UNAVAILABLE, ErrorSource::Business)
        }
        PasswordError::EntryNotFound => (StatusCode::NOT_FOUND, ErrorSource::Business),
        PasswordError::InvalidPath => (StatusCode::BAD_REQUEST, ErrorSource::Business),
        // 决策4：条件前置失败按 RFC 9110 返回 412，错误码保持不变。
        PasswordError::SyncConflict => (StatusCode::PRECONDITION_FAILED, ErrorSource::Business),
        PasswordError::EntryTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, ErrorSource::Business),
        PasswordError::KeyNotFound => (StatusCode::NOT_FOUND, ErrorSource::Business),
        PasswordError::ExportInProgress => (StatusCode::CONFLICT, ErrorSource::Business),
        PasswordError::Process => (StatusCode::BAD_GATEWAY, ErrorSource::Services),
        PasswordError::CommandFailed { .. } => (StatusCode::BAD_GATEWAY, ErrorSource::Services),
        PasswordError::Timeout => (StatusCode::GATEWAY_TIMEOUT, ErrorSource::Services),
        PasswordError::InvalidOutput => (StatusCode::BAD_GATEWAY, ErrorSource::Services),
    };
    api_error(status, source, error.code(), error.to_string()).into_response()
}
