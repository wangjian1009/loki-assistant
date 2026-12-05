use std::sync::Arc;

use crate::{
    http::RemoteRequest,
    http::error::{ApiError, ErrorSource, response as api_error_response},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{
        HeaderMap, StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE, IF_NONE_MATCH},
    },
    response::{IntoResponse, Response},
};
use loki_services_macros::loki_api;
use serde::Deserialize;
use serde_json::Value;

use super::{
    model::{ConfigValue, ConfigValueSource},
    protocol::{
        EditBatchRequest, MetaResponse, ModuleDataResponse, ModuleMetaResponse, RecordResponse,
        ValidateRequest, ValidateResponse, ValueResponse,
    },
    service::{ConfigService, ConfigServiceError},
};

pub fn router(service: Arc<ConfigService>) -> Router {
    crate::http::mount_routes(Router::new(), "config")
        .with_state(service)
        .layer(axum::middleware::map_response(no_store))
}

async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "create-validation",
    method = "POST",
    path = "/config/validations",
    access = "paired",
    summary = "校验配置值",
    description = "校验 module_id、key 对应的 value，不修改配置；成功返回规范化 value，失败返回 valid=false 和错误说明。保存接口执行相同校验。"
)]
async fn validate(
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    headers: HeaderMap,
    Json(request): Json<ValidateRequest>,
) -> Result<Json<ValidateResponse>, Response> {
    check_write_access(&service, peer.is_some(), &request.module_id, &request.key).await?;
    service
        .authorize_secret_request(&request.module_id, &request.key, bearer(&headers))
        .await
        .map_err(error_response)?;
    let (value, error) = match service
        .validate_value(&request.module_id, &request.key, &request.value)
        .await
    {
        Ok(value) => (
            Some(project_response(
                peer.is_some(),
                &request.module_id,
                &request.key,
                value,
            )),
            None,
        ),
        Err(error @ ConfigServiceError::InvalidValue(_)) => (
            None,
            Some(ApiError {
                source: ErrorSource::Business,
                code: error_code(&error).to_owned(),
                message: error.to_string(),
            }),
        ),
        Err(error) => return Err(error_response(error)),
    };
    Ok(Json(ValidateResponse {
        module_id: request.module_id,
        key: request.key,
        valid: error.is_none(),
        value,
        error,
    }))
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "meta",
    method = "GET",
    path = "/meta",
    access = "paired",
    summary = "获取完整配置模型",
    description = "返回所有配置模块及配置项类型、默认值和检查器描述。"
)]
async fn meta(
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
) -> Json<MetaResponse> {
    Json(MetaResponse {
        modules: service
            .metadata_for(peer.is_some())
            .await
            .into_iter()
            .map(|module| ModuleMetaResponse::for_audience(module, peer.is_some()))
            .collect(),
    })
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "module-meta",
    method = "GET",
    path = "/meta/{module_id}",
    access = "paired",
    summary = "获取模块配置模型",
    description = "返回单个配置模块的完整描述。"
)]
async fn module_meta(
    Path(module_id): Path<String>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
) -> Result<Json<ModuleMetaResponse>, Response> {
    service
        .metadata_for(peer.is_some())
        .await
        .into_iter()
        .find(|metadata| metadata.id == module_id)
        .map(|metadata| Json(ModuleMetaResponse::for_audience(metadata, peer.is_some())))
        .ok_or_else(|| error_response(ConfigServiceError::ModuleNotFound(module_id)))
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "module-data",
    method = "GET",
    path = "/data/{module_id}",
    access = "paired",
    summary = "获取模块配置数据",
    description = "返回模块生效配置；每项包含 value 和 source，source 为 user 或 default。"
)]
async fn module_data(
    Path(module_id): Path<String>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
) -> Result<Json<ModuleDataResponse>, Response> {
    let remote = peer.is_some();
    let mut values = service
        .module_values_for(&module_id, remote)
        .await
        .map_err(error_response)?;
    if !remote {
        for (key, value) in &mut values {
            service
                .omit_missing_password_entries(&module_id, key, Some(&mut value.value), &mut [])
                .await;
        }
    }
    Ok(Json(ModuleDataResponse { module_id, values }))
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "value",
    method = "GET",
    path = "/data/{module_id}/{key}",
    access = "paired",
    summary = "获取配置项",
    description = "返回单个生效配置的 value 和 source；用户设置优先，否则返回默认值。"
)]
async fn get_value(
    Path((module_id, key)): Path<(String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
) -> Result<Json<ValueResponse>, Response> {
    let mut data = service
        .value_for(&module_id, &key, peer.is_some())
        .await
        .map_err(error_response)?;
    if peer.is_none() {
        service
            .omit_missing_password_entries(&module_id, &key, Some(&mut data.value), &mut [])
            .await;
    }
    Ok(Json(ValueResponse {
        module_id,
        key,
        data,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordTarget {
    field: Option<String>,
}

#[derive(Deserialize)]
struct PasswordUpdate {
    value: String,
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "read-password",
    method = "GET",
    path = "/config/password/{module_id}/{key}",
    summary = "读取一个本机配置密码",
    description = "按配置项和可选字段读取单个密码；记录密码使用 instances 子路径。"
)]
async fn read_password(
    Path((module_id, key)): Path<(String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    target: Result<Query<PasswordTarget>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    let field = password_target(target)?.field;
    read_password_with(&service, peer, &module_id, &key, field.as_deref(), None).await
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "read-password-instance",
    method = "GET",
    path = "/config/password/{module_id}/{key}/instances/{instance}",
    summary = "读取一个配置记录密码",
    description = "按配置项、记录主键和可选字段读取单个密码。"
)]
async fn read_password_instance(
    Path((module_id, key, instance)): Path<(String, String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    target: Result<Query<PasswordTarget>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    let field = password_target(target)?.field;
    read_password_with(
        &service,
        peer,
        &module_id,
        &key,
        field.as_deref(),
        Some(&instance),
    )
    .await
}

async fn read_password_with(
    service: &Arc<ConfigService>,
    peer: Option<Extension<RemoteRequest>>,
    module_id: &str,
    key: &str,
    field: Option<&str>,
    instance: Option<&str>,
) -> Result<Json<Value>, Response> {
    require_local_password(peer, module_id, key)?;
    let value = service
        .read_password(module_id, key, field, instance)
        .await
        .map_err(error_response)?;
    Ok(Json(serde_json::json!({"value": value})))
}

fn password_target(
    target: Result<Query<PasswordTarget>, QueryRejection>,
) -> Result<PasswordTarget, Response> {
    target.map(|Query(target)| target).map_err(|_| {
        error_response(ConfigServiceError::InvalidValue(
            "查询参数仅支持 field，记录主键已移入 instances 子路径。".into(),
        ))
    })
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "write-password",
    method = "PUT",
    path = "/config/password/{module_id}/{key}",
    summary = "更新一个本机配置密码",
    description = "依据元数据更新可写的密码字段，返回处理状态；记录密码使用 instances 子路径。"
)]
async fn write_password(
    Path((module_id, key)): Path<(String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    target: Result<Query<PasswordTarget>, QueryRejection>,
    headers: HeaderMap,
    Json(update): Json<PasswordUpdate>,
) -> Result<Response, Response> {
    let field = password_target(target)?.field;
    write_password_with(
        &service,
        peer,
        &module_id,
        &key,
        field.as_deref(),
        None,
        &headers,
        update,
    )
    .await
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "write-password-instance",
    method = "PUT",
    path = "/config/password/{module_id}/{key}/instances/{instance}",
    summary = "更新一个配置记录密码",
    description = "按记录主键依据元数据更新可写的密码字段，返回处理状态。"
)]
async fn write_password_instance(
    Path((module_id, key, instance)): Path<(String, String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    target: Result<Query<PasswordTarget>, QueryRejection>,
    headers: HeaderMap,
    Json(update): Json<PasswordUpdate>,
) -> Result<Response, Response> {
    let field = password_target(target)?.field;
    write_password_with(
        &service,
        peer,
        &module_id,
        &key,
        field.as_deref(),
        Some(&instance),
        &headers,
        update,
    )
    .await
}

async fn write_password_with(
    service: &Arc<ConfigService>,
    peer: Option<Extension<RemoteRequest>>,
    module_id: &str,
    key: &str,
    field: Option<&str>,
    instance: Option<&str>,
    headers: &HeaderMap,
    update: PasswordUpdate,
) -> Result<Response, Response> {
    require_local_password(peer, module_id, key)?;
    if super::registry::item_options(module_id, key).requires_local_auth {
        service
            .authorize_secret_request(module_id, key, bearer(headers))
            .await
            .map_err(error_response)?;
    }
    let pending = service
        .write_password(module_id, key, field, instance, update.value)
        .await
        .map_err(error_response)?;
    Ok((
        write_status(pending),
        Json(serde_json::json!({"status": if pending { "pending" } else { "confirmed" }})),
    )
        .into_response())
}

fn require_local_password(
    peer: Option<Extension<RemoteRequest>>,
    module_id: &str,
    key: &str,
) -> Result<(), Response> {
    if peer.is_some() {
        return Err(error_response(ConfigServiceError::RemoteAccessForbidden {
            module_id: module_id.into(),
            key: key.into(),
        }));
    }
    Ok(())
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "module-editing",
    method = "GET",
    path = "/editing/{module_id}",
    summary = "获取模块的配置编辑快照",
    description = "返回配置编辑值以及业务监控错误。"
)]
async fn module_editing(
    Path(module_id): Path<String>,
    State(service): State<Arc<ConfigService>>,
) -> Result<Json<Value>, Response> {
    service
        .editing_snapshot(&module_id)
        .await
        .map(Json)
        .map_err(error_response)
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "type-candidates",
    method = "GET",
    path = "/config/options/{module_id}/{type_name}",
    summary = "读取命名类型候选",
    description = "从已确认的记录中返回引用键和显示值。"
)]
async fn type_candidates(
    Path((module_id, type_name)): Path<(String, String)>,
    State(service): State<Arc<ConfigService>>,
) -> Result<Json<Value>, Response> {
    use super::registry::{item_options, named_type};
    let Some(reference) = named_type(&module_id, &type_name).and_then(|kind| kind.reference) else {
        return Err(error_response(ConfigServiceError::ActionNotFound));
    };
    let (target_module, target_item) = reference
        .target
        .split_once('.')
        .ok_or_else(|| error_response(ConfigServiceError::ActionNotFound))?;
    let structure = item_options(target_module, target_item)
        .structure
        .filter(|structure| {
            structure.id_field.as_deref() == Some(reference.key_field)
                && structure.label_field.as_deref() == Some(reference.label_field)
                && structure.fields.iter().any(|field| {
                    field.key == reference.label_field
                        && matches!(
                            field.data_type,
                            super::model::ConfigDataType::String
                                | super::model::ConfigDataType::Key
                        )
                })
        })
        .ok_or_else(|| error_response(ConfigServiceError::ActionNotFound))?;
    let _ = structure;
    let data = service
        .value(target_module, target_item)
        .await
        .map_err(error_response)?;
    let records = data
        .value
        .as_array()
        .ok_or_else(|| error_response(ConfigServiceError::ActionNotFound))?;
    let options: Vec<_> = records
        .iter()
        .filter_map(|record| {
            let key = record[reference.key_field].as_str()?;
            let label = record[reference.label_field].as_str().unwrap_or(key);
            Some(serde_json::json!({"key": key, "label": label}))
        })
        .collect();
    Ok(Json(serde_json::json!({"options": options})))
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "module-editing-batch",
    method = "PATCH",
    path = "/editing/{module_id}",
    summary = "保存整个模块的配置编辑",
    description = "校验并保存同一批编辑，合并同一记录的字段修改。"
)]
async fn edit_module(
    Path(module_id): Path<String>,
    State(service): State<Arc<ConfigService>>,
    headers: HeaderMap,
    Json(request): Json<EditBatchRequest>,
) -> Result<Response, Response> {
    for change in &request.changes {
        let key = change.path.first().ok_or_else(|| {
            error_response(ConfigServiceError::InvalidValue(
                "配置路径不能为空。".into(),
            ))
        })?;
        check_write_access(&service, false, &module_id, key).await?;
        service
            .authorize_secret_request(&module_id, key, bearer(&headers))
            .await
            .map_err(error_response)?;
    }
    let pending = service
        .edit_batch(module_id.clone(), request.changes)
        .await
        .map_err(error_response)?;
    let status = if pending {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(serde_json::json!({"module_id": module_id, "pending": pending})),
    )
        .into_response())
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "set-value",
    method = "PUT",
    path = "/editing/{module_id}/{key}",
    access = "paired",
    summary = "设置完整配置值",
    description = "替换一个配置项的完整值。"
)]
async fn put_value(
    Path((module_id, key)): Path<(String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Response> {
    check_write_access(&service, peer.is_some(), &module_id, &key).await?;
    service
        .authorize_secret_request(&module_id, &key, bearer(&headers))
        .await
        .map_err(error_response)?;
    if body.is_empty() {
        return retry_config(&service, &module_id, &key, None).await;
    }
    let value = config_body(&headers, &body, false)?;
    if service.has_notification(&module_id, &key) {
        let (value, pending) = service
            .notify_write(module_id.clone(), key.clone(), None, Some(value), false)
            .await
            .map_err(error_response)?
            .expect("写入值已有处理结果");
        let value = project_response(peer.is_some(), &module_id, &key, value);
        return Ok((
            write_status(pending),
            Json(serde_json::json!({
                "module_id": module_id, "key": key, "value": value, "source": "user",
                "status": if pending { "pending" } else { "confirmed" },
            })),
        )
            .into_response());
    }
    service
        .replace(&module_id, &key, value)
        .await
        .map(|value| {
            let value = project_response(peer.is_some(), &module_id, &key, value);
            Json(ValueResponse {
                module_id,
                key,
                data: ConfigValue {
                    value,
                    source: ConfigValueSource::User,
                },
            })
            .into_response()
        })
        .map_err(error_response)
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "patch-value",
    method = "POST",
    path = "/editing/{module_id}/{key}",
    access = "paired",
    summary = "追加配置记录",
    description = "仅向记录型配置集合追加一条记录；合并语义唯一归 PATCH，非记录型 POST 返回 405。"
)]
async fn post_value(
    Path((module_id, key)): Path<(String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    headers: HeaderMap,
    Json(value): Json<Value>,
) -> Result<Response, Response> {
    check_write_access(&service, peer.is_some(), &module_id, &key).await?;
    service
        .authorize_secret_request(&module_id, &key, bearer(&headers))
        .await
        .map_err(error_response)?;
    let options = super::registry::item_options(&module_id, &key);
    if options.generate_id || options.mutable_key {
        let instance = if options.generate_id {
            uuid::Uuid::new_v4().to_string()
        } else {
            let field = options.notification_key_field().map_err(error_response)?;
            value[field]
                .as_str()
                .ok_or_else(|| {
                    error_response(ConfigServiceError::InvalidValue(
                        "请提供配置记录主键。".into(),
                    ))
                })?
                .to_owned()
        };
        let (value, pending) = service
            .notify_write(
                module_id.clone(),
                key.clone(),
                Some(instance.clone()),
                Some(value),
                true,
            )
            .await
            .map_err(error_response)?
            .ok_or_else(|| error_response(ConfigServiceError::ActionNotFound))?;
        let value = project_response(peer.is_some(), &module_id, &key, value);
        return Ok((
            write_status(pending),
            Json(RecordResponse {
                module_id,
                key,
                instance,
                value,
                status: Some(if pending { "pending" } else { "confirmed" }),
            }),
        )
            .into_response());
    }
    // 合并语义唯一归 PATCH；非记录型值的 POST 一律 405。
    Err(api_error_response(
        StatusCode::METHOD_NOT_ALLOWED,
        ErrorSource::Services,
        "method-not-allowed",
        "该配置项不接受 POST，请改用 PATCH 合并或 PUT 覆盖。",
    ))
}

async fn check_write_access(
    service: &ConfigService,
    remote: bool,
    module_id: &str,
    key: &str,
) -> Result<(), Response> {
    if remote {
        service
            .require_remote_access(module_id, key, true)
            .await
            .map_err(error_response)?;
    }
    if super::registry::item_options(module_id, key).read_only {
        return Err(error_response(ConfigServiceError::ReadOnly {
            module_id: module_id.to_owned(),
            key: key.to_owned(),
        }));
    }
    Ok(())
}

fn project_response(remote: bool, module: &str, key: &str, mut value: Value) -> Value {
    if remote {
        super::remote::project_value(&super::registry::item_options(module, key), &mut value);
    }
    value
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "delete-value",
    method = "DELETE",
    path = "/editing/{module_id}/{key}",
    access = "paired",
    summary = "删除通知型单值配置",
    description = "通过配置项的通知接入点确认删除。"
)]
async fn delete_value(
    Path((module_id, key)): Path<(String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    headers: HeaderMap,
) -> Result<StatusCode, Response> {
    check_write_access(&service, peer.is_some(), &module_id, &key).await?;
    if !service.has_notification(&module_id, &key) {
        return Err(error_response(ConfigServiceError::ActionNotFound));
    }
    service
        .authorize_secret_request(&module_id, &key, bearer(&headers))
        .await
        .map_err(error_response)?;
    let result = service
        .notify_write(module_id, key, None, None, false)
        .await
        .map_err(error_response)?;
    Ok(if result.is_some_and(|(_, pending)| pending) {
        StatusCode::ACCEPTED
    } else {
        StatusCode::NO_CONTENT
    })
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "set-record",
    method = "PUT",
    path = "/editing/{module_id}/{key}/{instance}",
    summary = "保存一条配置记录",
    description = "保存结构数组中的单条记录；携带 If-None-Match: * 时仅允许新增。"
)]
async fn put_record(
    State(service): State<Arc<ConfigService>>,
    Path((module_id, key, instance)): Path<(String, String, String)>,
    peer: Option<Extension<RemoteRequest>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Response> {
    let create_only = match headers.get(IF_NONE_MATCH) {
        None => false,
        Some(header) if header == "*" => true,
        Some(_) => {
            return Err(error_response(ConfigServiceError::InvalidValue(
                "配置记录仅接受 If-None-Match: *。".into(),
            )));
        }
    };
    check_write_access(&service, peer.is_some(), &module_id, &key).await?;
    service
        .authorize_secret_request(&module_id, &key, bearer(&headers))
        .await
        .map_err(error_response)?;
    if body.is_empty() {
        if create_only {
            return Err(error_response(ConfigServiceError::InvalidValue(
                "新增配置记录需要 JSON 请求体。".into(),
            )));
        }
        return retry_config(&service, &module_id, &key, Some(&instance)).await;
    }
    let value = config_body(&headers, &body, false)?;
    if service.has_notification(&module_id, &key) && service.notifications_attached() {
        let (value, pending) = service
            .notify_write(
                module_id.clone(),
                key.clone(),
                Some(instance.clone()),
                Some(value),
                create_only,
            )
            .await
            .map_err(error_response)?
            .expect("写入记录已有处理结果");
        return Ok((
            write_status(pending),
            Json(RecordResponse {
                module_id,
                key,
                instance,
                value,
                status: Some(if pending { "pending" } else { "confirmed" }),
            }),
        )
            .into_response());
    }
    let value = service
        .replace_record(
            module_id.clone(),
            key.clone(),
            instance.clone(),
            value,
            create_only,
            false,
        )
        .await
        .map_err(error_response)?;
    Ok(Json(RecordResponse {
        module_id,
        key,
        instance,
        value,
        status: None,
    })
    .into_response())
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "delete-record",
    method = "DELETE",
    path = "/editing/{module_id}/{key}/{instance}",
    summary = "删除一条配置记录",
    description = "按结构数组元数据声明的主键删除记录。"
)]
async fn delete_record(
    State(service): State<Arc<ConfigService>>,
    Path((module_id, key, instance)): Path<(String, String, String)>,
    peer: Option<Extension<RemoteRequest>>,
    headers: HeaderMap,
) -> Result<StatusCode, Response> {
    check_write_access(&service, peer.is_some(), &module_id, &key).await?;
    service
        .authorize_secret_request(&module_id, &key, bearer(&headers))
        .await
        .map_err(error_response)?;
    if service.has_notification(&module_id, &key) && service.notifications_attached() {
        let result = service
            .notify_write(module_id, key, Some(instance), None, false)
            .await
            .map_err(error_response)?;
        return Ok(if result.is_some_and(|(_, pending)| pending) {
            StatusCode::ACCEPTED
        } else {
            StatusCode::NO_CONTENT
        });
    }
    service
        .remove_record(module_id, key, instance)
        .await
        .map_err(error_response)?;
    Ok(StatusCode::NO_CONTENT)
}

fn config_body(headers: &HeaderMap, body: &[u8], patch: bool) -> Result<Value, Response> {
    let accepted = headers
        .get(CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.split(';').next())
        .map(str::trim)
        .is_some_and(|kind| {
            kind == "application/json" || (patch && kind == "application/merge-patch+json")
        });
    if !accepted {
        return Err(api_error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ErrorSource::Business,
            "invalid-config-content-type",
            "请求需要 JSON Content-Type。",
        ));
    }
    serde_json::from_slice(body).map_err(|_| {
        error_response(ConfigServiceError::InvalidValue(
            "请求需要有效的 JSON。".into(),
        ))
    })
}

async fn retry_config(
    service: &ConfigService,
    module: &str,
    key: &str,
    instance: Option<&str>,
) -> Result<Response, Response> {
    let pending = service
        .retry_notification(module, key, instance)
        .await
        .map_err(error_response)?;
    Ok((
        write_status(pending),
        Json(serde_json::json!({
            "status": if pending { "pending" } else { "confirmed" }
        })),
    )
        .into_response())
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "merge-structure",
    method = "PATCH",
    path = "/editing/{module_id}/{key}",
    access = "paired",
    summary = "修改配置对象字段",
    description = "合并 JSON 对象，对可选字段传 null 可清理。"
)]
async fn patch_value(
    Path((module_id, key)): Path<(String, String)>,
    State(service): State<Arc<ConfigService>>,
    peer: Option<Extension<RemoteRequest>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Response> {
    check_write_access(&service, peer.is_some(), &module_id, &key).await?;
    service
        .authorize_secret_request(&module_id, &key, bearer(&headers))
        .await
        .map_err(error_response)?;
    let patch = config_body(&headers, &body, true)?;
    let (value, pending) = if service.has_notification(&module_id, &key) {
        service
            .notify_patch(module_id.clone(), key.clone(), None, patch)
            .await
            .map_err(error_response)?
            .expect("字段修改已有处理结果")
    } else {
        (
            service
                .update_structure_fields(module_id.clone(), key.clone(), patch)
                .await
                .map_err(error_response)?,
            false,
        )
    };
    let value = project_response(peer.is_some(), &module_id, &key, value);
    Ok((
        write_status(pending),
        Json(serde_json::json!({
            "module_id": module_id, "key": key, "value": value, "source": "user",
            "status": if pending { "pending" } else { "confirmed" },
        })),
    )
        .into_response())
}

#[loki_api(
    module = "config",
    mount = "Arc<ConfigService>",
    id = "merge-record",
    method = "PATCH",
    path = "/editing/{module_id}/{key}/{instance}",
    summary = "修改配置记录字段",
    description = "合并已有记录的字段，对可选字段传 null 可清理。"
)]
async fn patch_record(
    State(service): State<Arc<ConfigService>>,
    Path((module_id, key, instance)): Path<(String, String, String)>,
    peer: Option<Extension<RemoteRequest>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Response> {
    check_write_access(&service, peer.is_some(), &module_id, &key).await?;
    service
        .authorize_secret_request(&module_id, &key, bearer(&headers))
        .await
        .map_err(error_response)?;
    let patch = config_body(&headers, &body, true)?;
    let (value, pending) =
        if service.has_notification(&module_id, &key) && service.notifications_attached() {
            service
                .notify_patch(
                    module_id.clone(),
                    key.clone(),
                    Some(instance.clone()),
                    patch,
                )
                .await
                .map_err(error_response)?
                .expect("字段修改已有处理结果")
        } else {
            (
                service
                    .update_record_fields(module_id.clone(), key.clone(), instance.clone(), patch)
                    .await
                    .map_err(error_response)?,
                false,
            )
        };
    Ok((
        write_status(pending),
        Json(RecordResponse {
            module_id,
            key,
            instance,
            value,
            status: Some(if pending { "pending" } else { "confirmed" }),
        }),
    )
        .into_response())
}

fn write_status(pending: bool) -> StatusCode {
    if pending {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    }
}

fn error_response(error: ConfigServiceError) -> Response {
    let status = match &error {
        ConfigServiceError::ModuleNotFound(_) | ConfigServiceError::ItemNotFound { .. } => {
            StatusCode::NOT_FOUND
        }
        ConfigServiceError::ValueNotSet { .. } => StatusCode::NOT_FOUND,
        ConfigServiceError::ActionNotFound | ConfigServiceError::PendingNotFound => {
            StatusCode::NOT_FOUND
        }
        ConfigServiceError::RetryInProgress => StatusCode::CONFLICT,
        ConfigServiceError::RecordExists => StatusCode::PRECONDITION_FAILED,
        ConfigServiceError::ChangePending => StatusCode::CONFLICT,
        ConfigServiceError::InvalidValue(_) => StatusCode::BAD_REQUEST,
        ConfigServiceError::PendingValidation(_) => StatusCode::UNPROCESSABLE_ENTITY,
        ConfigServiceError::RemoteAccessForbidden { .. } | ConfigServiceError::ReadOnly { .. } => {
            StatusCode::FORBIDDEN
        }
        ConfigServiceError::SecretUnauthorized => StatusCode::UNAUTHORIZED,
        ConfigServiceError::Storage(_) | ConfigServiceError::ChangeRejected { .. } => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    let mut response = api_error_response(
        status,
        ErrorSource::Business,
        error_code(&error),
        error.to_string(),
    );
    if let ConfigServiceError::PendingValidation(detail) = error
        && !detail.clear_password_fields.is_empty()
        && let Ok(fields) = detail.clear_password_fields.join(", ").parse()
    {
        response
            .headers_mut()
            .insert("x-loki-config-cleared-fields", fields);
    }
    response
}

fn error_code(error: &ConfigServiceError) -> &str {
    match error {
        ConfigServiceError::ModuleNotFound(_) => "module-not-found",
        ConfigServiceError::ItemNotFound { .. } => "config-not-found",
        ConfigServiceError::ValueNotSet { .. } => "config-not-set",
        ConfigServiceError::InvalidValue(_) => "invalid-config",
        ConfigServiceError::RemoteAccessForbidden { .. } => "remote-config-forbidden",
        ConfigServiceError::ReadOnly { .. } => "config-read-only",
        ConfigServiceError::SecretUnauthorized => "config-secret-auth-required",
        ConfigServiceError::ActionNotFound => "config-action-not-found",
        ConfigServiceError::RecordExists => "config-record-exists",
        ConfigServiceError::ChangePending => "config-change-pending",
        ConfigServiceError::PendingNotFound => "config-pending-not-found",
        ConfigServiceError::PendingValidation(error) => &error.code,
        ConfigServiceError::RetryInProgress => "config-retry-in-progress",
        ConfigServiceError::Storage(_) => "config-storage-error",
        ConfigServiceError::ChangeRejected { .. } => "config-change-rejected",
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, body::to_bytes, http::Request};
    use serde_json::{Value, json};
    use tower::util::ServiceExt;

    use super::*;
    use crate::modules::config::model::{ConfigDataType, ConfigItemMetadata, ConfigModuleMetadata};
    use crate::modules::config::{
        model::{ConfigItemOptions, ConfigRemoteAccess},
        registry::{CONFIG_ITEMS, ConfigItemRegistration},
    };

    #[linkme::distributed_slice(CONFIG_ITEMS)]
    static PRIVATE_PASSWORD: ConfigItemRegistration = ConfigItemRegistration {
        module_id: "password_fixture",
        key: "secret",
        options: || ConfigItemOptions {
            read_only: true,
            ..Default::default()
        },
    };

    #[linkme::distributed_slice(CONFIG_ITEMS)]
    static PASSWORD_STRUCTURE: ConfigItemRegistration = ConfigItemRegistration {
        module_id: "password_fixture",
        key: "entry",
        options: || {
            ConfigItemOptions {
            structure: Some(serde_json::from_value(json!({
                "type_name":"Entry", "fields":[
                    {"key":"label", "label":"名称", "data_type":"string", "required":true},
                    {"key":"token", "label":"凭据", "data_type":{"password":{"path":"fixture.gpg","key":"token"}}, "required":false},
                    {"key":"refs", "label":"引用", "data_type":"list", "required":false,
                     "list":{"item_type":"password_reference"}}
                ]
            })).unwrap()),
            ..Default::default()
        }
        },
    };

    #[linkme::distributed_slice(CONFIG_ITEMS)]
    static PASSWORD_LIST: ConfigItemRegistration = ConfigItemRegistration {
        module_id: "password_fixture",
        key: "records",
        options: || {
            ConfigItemOptions {
            structure: Some(serde_json::from_value(json!({
                "type_name":"Entry", "id_field":"id", "fields":[
                    {"key":"id", "label":"标识", "data_type":"key", "required":true},
                    {"key":"password", "label":"密码", "data_type":{"password":{"path":"entries/{key}.gpg"}}, "required":false}
                ]
            })).unwrap()),
            ..Default::default()
        }
        },
    };

    fn password_fixture() -> ConfigService {
        let item = |key: &str,
                    data_type: Value,
                    default: Value,
                    remote_access: ConfigRemoteAccess,
                    list: Value| {
            serde_json::from_value(json!({
                "key":key, "name":key, "description":"测试配置",
                "data_type":data_type, "remote_access":remote_access, "required":false,
                "default":default, "list":list,
            }))
            .unwrap()
        };
        ConfigService::new(ConfigModuleMetadata {
            id: "password_fixture".into(),
            name: "密码测试".into(),
            description: String::new(),
            version: "0".into(),
            items: vec![
                item(
                    "secret",
                    json!({"password":{"path":"fixture.gpg"}}),
                    Value::Null,
                    ConfigRemoteAccess::ReadWrite,
                    Value::Null,
                ),
                item(
                    "secret_refs",
                    json!("list"),
                    json!(["private.gpg"]),
                    ConfigRemoteAccess::ReadWrite,
                    json!({"item_type":"password_reference"}),
                ),
                item(
                    "entry",
                    json!("structure"),
                    json!({"label":"名称","token":"fixture.gpg","refs":["private.gpg"]}),
                    ConfigRemoteAccess::ReadWrite,
                    Value::Null,
                ),
                item(
                    "records",
                    json!("list"),
                    json!([{"id":"a","password":"entries/a.gpg"}]),
                    ConfigRemoteAccess::Read,
                    json!({"item_type":"structure"}),
                ),
                item(
                    "local",
                    json!("string"),
                    json!("仅本机"),
                    ConfigRemoteAccess::Local,
                    Value::Null,
                ),
            ],
        })
    }

    async fn password_request(
        app: &Router,
        remote: bool,
        method: &str,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        let request = if remote {
            request.extension(RemoteRequest)
        } else {
            request
        };
        let response = app
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "no-store"
        );
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn remote_config_projects_declared_credentials_out_of_reads_and_writes() {
        let app = router(Arc::new(password_fixture()));
        let path = "/data/password_fixture";
        let (_, local) = password_request(&app, false, "GET", path, Value::Null).await;
        assert_eq!(local["values"]["entry"]["value"]["token"], "fixture.gpg");

        let (status, remote) = password_request(&app, true, "GET", path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            remote["values"],
            json!({
                "entry":{"value":{"label":"名称"},"source":"default"},
                "records":{"value":[{"id":"a"}],"source":"default"},
            })
        );
        for key in ["secret", "secret_refs", "local"] {
            let (status, response) =
                password_request(&app, true, "GET", &format!("{path}/{key}"), Value::Null).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(response["error"]["code"], "remote-config-forbidden");
        }
        let (_, single) =
            password_request(&app, true, "GET", &format!("{path}/entry"), Value::Null).await;
        assert_eq!(single["value"], json!({"label":"名称"}));

        let (status, patch) = password_request(
            &app,
            true,
            "PATCH",
            "/editing/password_fixture/entry",
            json!({"label":"新名称"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(patch["value"], json!({"label":"新名称"}));
        let (_, local) =
            password_request(&app, false, "GET", &format!("{path}/entry"), Value::Null).await;
        assert_eq!(local["value"]["token"], "fixture.gpg");

        let (_, meta) =
            password_request(&app, true, "GET", "/meta/password_fixture", Value::Null).await;
        assert_eq!(meta["items"].as_array().unwrap().len(), 2);
        assert_eq!(
            meta["items"][0]["structure"]["fields"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(meta["items"][0]["default"], json!({"label":"名称"}));
        assert_eq!(meta["items"][1]["default"], json!([{"id":"a"}]));
    }

    #[tokio::test]
    async fn local_password_routes_read_only_the_requested_field_and_respect_write_access() {
        use crate::modules::password::service::{
            CommandFuture, CommandOutput, CommandRunner, PasswordEnvironment, PasswordService,
        };
        use std::{fs, time::Duration};

        #[derive(Debug)]
        struct FixtureRunner;

        impl CommandRunner for FixtureRunner {
            fn run<'a>(
                &'a self,
                _program: &'a str,
                args: &'a [String],
                input: Option<&'a [u8]>,
            ) -> CommandFuture<'a> {
                Box::pin(async move {
                    let stdout = if args.iter().any(|arg| arg == "--show-only-session-key") {
                        b"[GNUPG:] SESSION_KEY 9:1111\n".to_vec()
                    } else if let Some(input) = input {
                        input.to_vec()
                    } else {
                        fs::read(args.last().unwrap()).unwrap()
                    };
                    Ok(CommandOutput {
                        status: Some(0),
                        stdout,
                    })
                })
            }
        }

        let fixture = tempfile::tempdir().unwrap();
        fs::write(
            fixture.path().join("fixture.gpg"),
            "首行密码\ntoken: 单字段密码\n",
        )
        .unwrap();
        fs::create_dir(fixture.path().join("entries")).unwrap();
        fs::write(fixture.path().join("entries/a.gpg"), "记录密码\n").unwrap();
        let mut environment = PasswordEnvironment::new("fixture".into(), fixture.path().into());
        environment.recipients = vec!["测试收件人".into()];
        let passwords = Arc::new(PasswordService::with_fixture_runner(
            Some(environment),
            Arc::new(FixtureRunner),
            Duration::from_secs(1),
            crate::modules::notification::NotificationService::silent(),
        ));
        let app = router(Arc::new(
            password_fixture().with_password_service(passwords),
        ));
        let prefix = "/config/password/password_fixture";
        for (suffix, expected) in [
            ("secret", "首行密码"),
            ("entry?field=token", "单字段密码"),
            ("records/instances/a?field=password", "记录密码"),
        ] {
            let path = format!("{prefix}/{suffix}");
            assert_eq!(
                password_request(&app, false, "GET", &path, Value::Null).await,
                (StatusCode::OK, json!({"value":expected})),
            );
            assert_eq!(
                password_request(&app, true, "GET", &path, Value::Null)
                    .await
                    .0,
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                password_request(&app, true, "PUT", &path, json!({"value":"替换"}))
                    .await
                    .0,
                StatusCode::FORBIDDEN
            );
        }
        // instance 已移入 instances 子路径：旧查询参数被拒绝。
        let (status, body) = password_request(
            &app,
            false,
            "GET",
            &format!("{prefix}/records?instance=a"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid-config");
        let (status, body) = password_request(
            &app,
            false,
            "PUT",
            &format!("{prefix}/secret"),
            json!({"value":"替换"}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["code"], "config-read-only");

        let (status, body) = password_request(
            &app,
            false,
            "PUT",
            &format!("{prefix}/entry?field=token"),
            json!({"value":"替换"}),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::OK, json!({"status":"confirmed"}))
        );
        assert_eq!(
            fs::read_to_string(fixture.path().join("fixture.gpg")).unwrap(),
            "首行密码\ntoken: 替换\n",
        );
        let (_, batch) =
            password_request(&app, false, "GET", "/data/password_fixture", Value::Null).await;
        assert_eq!(batch["values"]["secret"]["value"], true);
        assert!(!batch.to_string().contains("替换"));
    }

    fn service() -> Arc<ConfigService> {
        Arc::new(ConfigService::new(ConfigModuleMetadata {
            id: "module_a".to_owned(),
            name: "模块 A".to_owned(),
            description: "测试模块".to_owned(),
            version: "0.1.0".to_owned(),
            items: vec![
                ConfigItemMetadata {
                    key: "config_a".to_owned(),
                    name: "配置 A".to_owned(),
                    description: "字符串".to_owned(),
                    data_type: ConfigDataType::String,
                    remote_access: crate::modules::config::model::ConfigRemoteAccess::Local,
                    required: false,
                    default: Some(json!("默认值")),
                    dictionary: None,
                    list: None,
                    checker: None,
                    file_path: None,
                    executable: None,
                },
                ConfigItemMetadata {
                    key: "config_b".to_owned(),
                    name: "配置 B".to_owned(),
                    description: "字典".to_owned(),
                    data_type: ConfigDataType::Dictionary,
                    remote_access: crate::modules::config::model::ConfigRemoteAccess::Local,
                    required: false,
                    default: None,
                    dictionary: None,
                    list: None,
                    checker: None,
                    file_path: None,
                    executable: None,
                },
            ],
        }))
    }

    async fn json_request(
        service: Arc<ConfigService>,
        method: &str,
        uri: &str,
        body: Value,
    ) -> Value {
        let response = router(service)
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn supports_meta_and_value_routes() {
        let response = router(service())
            .oneshot(
                Request::builder()
                    .uri("/meta/module_a")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let config_service = service();
        let body = json_request(
            config_service.clone(),
            "PUT",
            "/editing/module_a/config_a",
            json!("已设置"),
        )
        .await;
        assert_eq!(body["value"], "已设置");
        assert_eq!(body["source"], "user");

        let body = json_request(
            config_service,
            "GET",
            "/data/module_a/config_a",
            Value::Null,
        )
        .await;
        assert_eq!(body["value"], "已设置");
        assert_eq!(body["source"], "user");
    }

    #[tokio::test]
    async fn post_rejects_non_record_values_with_method_not_allowed() {
        let config_service = service();
        json_request(
            config_service.clone(),
            "PUT",
            "/editing/module_a/config_b",
            json!({"a": 1}),
        )
        .await;
        let response = router(config_service.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/editing/module_a/config_b")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"b": 2}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
            "method-not-allowed"
        );
        // 原值保持不变；合并语义唯一归 PATCH。
        let body = json_request(
            config_service,
            "GET",
            "/data/module_a/config_b",
            Value::Null,
        )
        .await;
        assert_eq!(body["value"], json!({"a": 1}));
    }

    #[tokio::test]
    async fn read_routes_return_effective_values_with_sources() {
        let service = service();
        let body = json_request(service.clone(), "GET", "/data/module_a", Value::Null).await;
        assert_eq!(
            body["values"],
            json!({"config_a":{"value":"默认值","source":"default"}})
        );
        let body = json_request(
            service.clone(),
            "GET",
            "/data/module_a/config_a",
            Value::Null,
        )
        .await;
        assert_eq!(body["value"], "默认值");
        assert_eq!(body["source"], "default");
        json_request(
            service.clone(),
            "PUT",
            "/editing/module_a/config_a",
            json!("用户值"),
        )
        .await;
        let body = json_request(service, "GET", "/data/module_a", Value::Null).await;
        assert_eq!(
            body["values"]["config_a"],
            json!({"value":"用户值","source":"user"})
        );
    }

    #[tokio::test]
    async fn relay_token_metadata_and_routes_are_read_only() {
        let service = Arc::new(ConfigService::from_registry());
        let metadata = json_request(service.clone(), "GET", "/meta/network", Value::Null).await;
        let fields = metadata["items"].as_array().unwrap();
        assert!(
            fields
                .iter()
                .any(|field| { field["key"] == "relay_token" && field["read_only"] == true })
        );
        assert_eq!(
            json_request(
                service.clone(),
                "GET",
                "/data/network/relay_token",
                Value::Null
            )
            .await["value"],
            false
        );
        for method in ["PUT", "PATCH", "POST", "DELETE"] {
            let response = router(service.clone())
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/editing/network/relay_token")
                        .header("content-type", "application/json")
                        .body(Body::from(r#""replacement""#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method}");
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
                "config-read-only"
            );
        }
    }

    #[tokio::test]
    async fn validate_route_is_read_only_and_invalid_writes_preserve_the_existing_value() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let directory =
            std::env::temp_dir().join(format!("loki-config-http-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let executable = directory.join("emacsclient");
        fs::write(&executable, "测试文件，不执行").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("config.yml");
        let service = Arc::new(
            ConfigService::load_with_metadata(
                &path,
                vec![ConfigModuleMetadata {
                    id: "emacs".into(),
                    name: "测试程序".into(),
                    description: String::new(),
                    version: "1".into(),
                    items: vec![
                        serde_json::from_value(json!({
                            "key": "emacsclient_path",
                            "name": "测试可执行路径",
                            "description": "",
                            "data_type": "executable",
                            "required": false,
                            "executable": {"default_program": "emacsclient"}
                        }))
                        .unwrap(),
                    ],
                }],
            )
            .unwrap()
            .with_executable_search_path(vec![directory.clone()]),
        );
        let mut changes = service.subscribe();
        let body = json_request(
            service.clone(),
            "POST",
            "/config/validations",
            json!({"module_id":"emacs","key":"emacsclient_path","value":"emacsclient"}),
        )
        .await;
        assert_eq!(body["valid"], true);
        assert_eq!(body["value"], json!(executable));
        assert!(!path.exists());
        assert!(changes.try_recv().is_err());
        let body = json_request(
            service.clone(),
            "POST",
            "/config/validations",
            json!({"module_id":"emacs","key":"emacsclient_path","value":42}),
        )
        .await;
        assert_eq!(body["valid"], false);
        assert_eq!(body["error"]["code"], "invalid-config");

        json_request(
            service.clone(),
            "PUT",
            "/editing/emacs/emacsclient_path",
            json!(executable),
        )
        .await;
        changes.try_recv().unwrap();
        let original = fs::read(&path).unwrap();
        let response = router(service.clone())
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/editing/emacs/emacsclient_path")
                    .header("content-type", "application/json")
                    .body(Body::from(json!(directory.join("missing")).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["error"]["code"], "invalid-config");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("文件不存在")
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(
            service
                .value("emacs", "emacsclient_path")
                .await
                .unwrap()
                .value,
            json!(executable)
        );
        assert!(changes.try_recv().is_err());
        fs::remove_dir_all(directory).unwrap();
    }
}
