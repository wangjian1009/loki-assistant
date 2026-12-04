use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header::CACHE_CONTROL},
    middleware,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use loki_services_macros::loki_api;
use zeroize::Zeroizing;

use crate::{
    http::error::{ErrorSource, response as api_error},
    logging::PASSWORD_UPDATES_TARGET,
};

use super::{
    protocol::{
        API_VERSION, EntriesResponse, EntryResponse, ExportedKey, KeyExportRequest,
        KeyExportResponse, ListRequest, SyncAction, SyncFileMetadata, SyncFileResponse,
        SyncManifestResponse, SyncUploadRequest, SyncUploadResponse,
    },
    service::{PasswordError, PasswordService},
};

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
    id = "sync-manifest",
    method = "GET",
    path = "/password/sync/manifest",
    access = "paired",
    summary = "获取密码密文同步清单",
    description = "协议版本 1：返回全部可同步密文文件的相对路径、sha256 与大小，附带生效 GPG 收件人和生成时间；隐藏路径与内部凭据不下发，.gpg-id 与 .gpg-id.sig 随清单同步。"
)]
async fn sync_manifest(
    State(service): State<Arc<PasswordService>>,
) -> Result<Json<SyncManifestResponse>, Response> {
    let manifest = service.sync_manifest().await.map_err(error_response)?;
    Ok(Json(SyncManifestResponse {
        api_version: API_VERSION.to_owned(),
        generated_at: manifest.generated_at,
        recipients: manifest.recipients,
        files: manifest
            .files
            .into_iter()
            .map(|entry| SyncFileMetadata {
                path: entry.path,
                sha256: entry.sha256,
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
    description = "协议版本 1：file 为密码库内相对 .gpg 路径，返回 base64 密文与 sha256，不解密；内部凭据条目按不存在处理。"
)]
async fn sync_read(
    State(service): State<Arc<PasswordService>>,
    file: Result<Path<String>, PathRejection>,
) -> Result<Json<SyncFileResponse>, Response> {
    let Path(file) = file.map_err(|_| error_response(PasswordError::InvalidPath))?;
    let contents = service.sync_read(&file).await.map_err(error_response)?;
    Ok(Json(SyncFileResponse {
        api_version: API_VERSION.to_owned(),
        file,
        sha256: contents.sha256,
        size: contents.size,
        data_base64: contents.data_base64,
    }))
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "sync-write",
    method = "PUT",
    path = "/password/sync/files/{*file}",
    access = "paired",
    summary = "条件上传密码密文文件",
    description = "协议版本 1：请求体携带 base64 密文；if_none_match 为 true 时仅在目标不存在时新建，if_match 携带 64 位 sha256 时按摘要覆盖，前置条件不满足返回 409 password-sync-conflict。服务端不解密、不修改密文，写入按路径排队并原子落盘，成功写入记入审计日志。"
)]
async fn sync_write(
    State(service): State<Arc<PasswordService>>,
    headers: HeaderMap,
    file: Result<Path<String>, PathRejection>,
    body: Result<Json<SyncUploadRequest>, JsonRejection>,
) -> Result<Json<SyncUploadResponse>, Response> {
    let Path(file) = file.map_err(|_| error_response(PasswordError::InvalidPath))?;
    let Json(request) = body.map_err(|_| error_response(PasswordError::InvalidRequest))?;
    let ciphertext = STANDARD
        .decode(request.data_base64.as_bytes())
        .map_err(|_| error_response(PasswordError::InvalidRequest))?;
    let outcome = service
        .sync_write(
            &file,
            &ciphertext,
            request.if_none_match,
            request.if_match.as_deref(),
        )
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
    Ok(Json(SyncUploadResponse {
        api_version: API_VERSION.to_owned(),
        file,
        sha256: outcome.sha256,
        size: outcome.size,
        action: if outcome.created {
            SyncAction::Create
        } else {
            SyncAction::Update
        },
    }))
}

#[loki_api(
    module = "password",
    mount = "Arc<PasswordService>",
    id = "key-export",
    method = "POST",
    path = "/password/key/export",
    access = "paired",
    summary = "导出收件人 GPG 私钥",
    description = "协议版本 1：导出全部生效收件人的私钥 armor 与指纹，供已绑定设备离线解密；省略 passphrase 时依赖 gpg-agent 缓存，携带 passphrase 时经 loopback pinentry 解锁。私钥与口令不进入日志和错误回显，私钥不存在或无法导出返回 404 password-key-not-found。"
)]
async fn key_export(
    State(service): State<Arc<PasswordService>>,
    body: Result<Json<KeyExportRequest>, JsonRejection>,
) -> Result<Json<KeyExportResponse>, Response> {
    let Json(request) = body.map_err(|_| error_response(PasswordError::InvalidRequest))?;
    let passphrase = request
        .passphrase
        .filter(|value| !value.is_empty())
        .map(Zeroizing::new);
    let keys = service
        .export_keys(passphrase)
        .await
        .map_err(error_response)?;
    Ok(Json(KeyExportResponse {
        api_version: API_VERSION.to_owned(),
        keys: keys
            .into_iter()
            .map(|key| ExportedKey {
                fingerprint: key.fingerprint,
                armor: key.armor,
            })
            .collect(),
    }))
}

fn error_response(error: PasswordError) -> Response {
    let (status, source, code) = match &error {
        PasswordError::InvalidRequest => (
            StatusCode::BAD_REQUEST,
            ErrorSource::Business,
            "invalid-request",
        ),
        PasswordError::NotConfigured => (
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorSource::Business,
            "password-not-configured",
        ),
        PasswordError::StoreUnavailable | PasswordError::Recipients => (
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorSource::Business,
            "password-store-unavailable",
        ),
        PasswordError::EntryNotFound => (
            StatusCode::NOT_FOUND,
            ErrorSource::Business,
            "password-entry-not-found",
        ),
        PasswordError::InvalidPath => (
            StatusCode::BAD_REQUEST,
            ErrorSource::Business,
            "invalid-password-path",
        ),
        PasswordError::SyncConflict => (
            StatusCode::CONFLICT,
            ErrorSource::Business,
            "password-sync-conflict",
        ),
        PasswordError::KeyNotFound => (
            StatusCode::NOT_FOUND,
            ErrorSource::Business,
            "password-key-not-found",
        ),
        PasswordError::Process => (
            StatusCode::BAD_GATEWAY,
            ErrorSource::Services,
            "pass-unavailable",
        ),
        PasswordError::CommandFailed { .. } => (
            StatusCode::BAD_GATEWAY,
            ErrorSource::Services,
            "pass-command-failed",
        ),
        PasswordError::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            ErrorSource::Services,
            "pass-timeout",
        ),
        PasswordError::InvalidOutput => (
            StatusCode::BAD_GATEWAY,
            ErrorSource::Services,
            "invalid-pass-response",
        ),
    };
    api_error(status, source, code, error.to_string()).into_response()
}
