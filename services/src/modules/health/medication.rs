use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use loki_services_macros::{loki_api, loki_config};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    http::error::{ErrorSource, response},
    modules::config::{
        model::{
            ConfigDataType, ConfigItemMetadata, ConfigItemOptions, ConfigModuleMetadata,
            ConfigRemoteAccess, ListMetadata, NamedType, StructureMetadata,
        },
        registry::{CONFIG_ITEMS, CONFIG_TYPES, ConfigItemRegistration, ConfigTypeRegistration},
        service::{ConfigService, ConfigServiceError},
    },
    runtime::RuntimeState,
};

const MODULE: &str = "health";
const KEY: &str = "medication_plans";
#[derive(Deserialize)]
struct MedicationMetadata {
    structure: StructureMetadata,
    weekday: WeekdayMetadata,
}

#[derive(Deserialize)]
struct WeekdayMetadata {
    data_type: ConfigDataType,
    #[serde(rename = "enum")]
    values: Vec<String>,
}

fn medication_metadata() -> &'static MedicationMetadata {
    static METADATA: OnceLock<MedicationMetadata> = OnceLock::new();
    METADATA.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../../library/service-proxy/src/medication-plan-meta.json"
        ))
        .expect("服药计划共享元数据须有效")
    })
}

#[loki_config]
fn health_config_metadata() -> ConfigModuleMetadata {
    ConfigModuleMetadata {
        id: MODULE.into(),
        name: "健康".into(),
        description: "管理健康应用的服药计划。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: vec![ConfigItemMetadata {
            key: KEY.into(),
            name: "服药计划".into(),
            description: "设置药品的服药时间、服药日、每次数量和单位。".into(),
            data_type: ConfigDataType::List,
            remote_access: ConfigRemoteAccess::Read,
            required: false,
            default: Some(json!([])),
            dictionary: None,
            list: Some(ListMetadata {
                item_type: ConfigDataType::Structure,
                min_items: None,
                max_items: None,
            }),
            checker: None,
            file_path: None,
            executable: None,
        }],
    }
}

#[linkme::distributed_slice(CONFIG_TYPES)]
static WEEKDAY_TYPE: ConfigTypeRegistration = ConfigTypeRegistration {
    module_id: MODULE,
    name: "weekday",
    definition: || {
        let weekday = &medication_metadata().weekday;
        NamedType {
            data_type: weekday.data_type.clone(),
            values: weekday.values.clone(),
            reference: None,
        }
    },
};

#[linkme::distributed_slice(CONFIG_ITEMS)]
static MEDICATION_PLANS_CONFIG: ConfigItemRegistration = ConfigItemRegistration {
    module_id: MODULE,
    key: KEY,
    options: || ConfigItemOptions {
        validate_value: Some(validate_plans),
        mutable_key: true,
        structure: Some(medication_metadata().structure.clone()),
        ..ConfigItemOptions::default()
    },
};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct MedicationPlan {
    name: String,
    time: String,
    #[serde(default)]
    weekdays: Vec<String>,
    quantity: f64,
    unit: String,
}

fn validate_plans(value: &Value) -> Result<(), String> {
    let plans: Vec<MedicationPlan> =
        serde_json::from_value(value.clone()).map_err(|_| "服药计划的字段无效。".to_owned())?;
    for plan in &plans {
        if plan.name.is_empty() || plan.name != plan.name.trim() || plan.name.chars().count() > 80 {
            return Err("药品名称最多 80 字，且首尾须去除空白。".into());
        }
        if !plan.quantity.is_finite() || plan.quantity <= 0.0 {
            return Err("每次数量必须大于 0。".into());
        }
        if plan.unit.is_empty() || plan.unit != plan.unit.trim() || plan.unit.chars().count() > 12 {
            return Err("单位最多 12 字，且首尾须去除空白。".into());
        }
        let days: BTreeSet<_> = plan.weekdays.iter().collect();
        if days.len() != plan.weekdays.len() {
            return Err("服药日不可重复。".into());
        }
    }
    Ok(())
}

fn parse_stored_plans(value: Value) -> Result<Vec<MedicationPlan>, ConfigServiceError> {
    serde_json::from_value(value)
        .map_err(|_| ConfigServiceError::Storage("已保存的服药计划格式无效。".into()))
}

fn ordered_plans(mut plans: Vec<MedicationPlan>) -> Vec<MedicationPlan> {
    let weekdays = &medication_metadata().weekday.values;
    for plan in &mut plans {
        plan.weekdays
            .sort_by_key(|day| weekdays.iter().position(|value| value == day));
    }
    plans.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    plans
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MedicationPlans {
    plans: Vec<MedicationPlan>,
}

struct Representation {
    body: Vec<u8>,
    etag: HeaderValue,
}

impl Representation {
    fn new(value: Value) -> Result<Self, ConfigServiceError> {
        let plans = ordered_plans(parse_stored_plans(value)?);
        let body = serde_json::to_vec(&MedicationPlans { plans })
            .map_err(|_| ConfigServiceError::Storage("无法生成服药计划响应。".into()))?;
        let etag = HeaderValue::from_str(&format!("\"{:x}\"", Sha256::digest(&body)))
            .expect("带双引号的 SHA-256 摘要是合法的 HTTP 头");
        Ok(Self { body, etag })
    }

    fn into_response(self) -> Response {
        (
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                ),
                (header::ETAG, self.etag),
            ],
            self.body,
        )
            .into_response()
    }
}

fn keep_private(result: Response) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], result).into_response()
}

fn config_error(error: ConfigServiceError) -> Response {
    match error {
        ConfigServiceError::InvalidValue(message) => response(
            StatusCode::BAD_REQUEST,
            ErrorSource::Business,
            "invalid-medication-plans",
            message,
        ),
        _ => response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorSource::Services,
            "config-storage-error",
            "无法读写服药计划配置。",
        ),
    }
}

fn json_error(rejection: JsonRejection) -> Response {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return response(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorSource::Services,
            "request-too-large",
            "服药计划请求超过大小限制。",
        );
    }
    response(
        StatusCode::BAD_REQUEST,
        ErrorSource::Business,
        "invalid-medication-plans",
        "请核对服药计划请求的字段。",
    )
}

fn required_etag(headers: &HeaderMap) -> Result<HeaderValue, Response> {
    let mut matches = headers.get_all(header::IF_MATCH).iter();
    let Some(first) = matches.next() else {
        return Err(response(
            StatusCode::PRECONDITION_REQUIRED,
            ErrorSource::Business,
            "medication-plans-precondition-required",
            "请通过 If-Match 提供所读取的服药计划版本。",
        ));
    };
    if matches.next().is_some()
        || !first.to_str().ok().is_some_and(|text| {
            text.strip_prefix('"')
                .and_then(|text| text.strip_suffix('"'))
                .is_some_and(|opaque| {
                    opaque
                        .bytes()
                        .all(|b| b == b'!' || (b'#'..=b'~').contains(&b))
                })
        })
    {
        return Err(response(
            StatusCode::BAD_REQUEST,
            ErrorSource::Business,
            "invalid-medication-plans",
            "If-Match 须包含一个带双引号的强 ETag。",
        ));
    }
    Ok(first.clone())
}

async fn replace_plans(
    config: &ConfigService,
    previous: HeaderValue,
    plans: Vec<MedicationPlan>,
) -> Result<Option<MedicationPlans>, ConfigServiceError> {
    let value = serde_json::to_value(ordered_plans(plans))
        .map_err(|_| ConfigServiceError::InvalidValue("服药计划的字段无效。".into()))?;
    let saved = config
        .reconcile_value(MODULE, KEY, move |current| {
            Ok((Representation::new(current.clone())?.etag == previous).then_some(value))
        })
        .await?;
    saved
        .map(|value| {
            parse_stored_plans(value).map(|plans| MedicationPlans {
                plans: ordered_plans(plans),
            })
        })
        .transpose()
}

#[loki_api(
    module = "health",
    mount = "Arc<RuntimeState>",
    id = "get-medication-plans",
    method = "GET",
    path = "/health/medication-plans",
    access = "paired",
    summary = "读取服药计划",
    description = "返回完整服药计划及其强 ETag。"
)]
async fn get_medication_plans(State(runtime): State<Arc<RuntimeState>>) -> Response {
    let config = runtime.services().config.service();
    let result = config
        .value(MODULE, KEY)
        .await
        .and_then(|current| Representation::new(current.value));
    keep_private(match result {
        Ok(representation) => representation.into_response(),
        Err(error) => config_error(error),
    })
}

#[loki_api(
    module = "health",
    mount = "Arc<RuntimeState>",
    id = "replace-medication-plans",
    method = "PUT",
    path = "/health/medication-plans",
    access = "paired",
    summary = "替换服药计划",
    description = "以 plans 数组替换完整计划，If-Match 须与当前强 ETag 相同。前置条件缺失返回 428，版本已变更返回 412。"
)]
async fn put_medication_plans(
    State(runtime): State<Arc<RuntimeState>>,
    headers: HeaderMap,
    request: Result<Json<MedicationPlans>, JsonRejection>,
) -> Response {
    let result = async {
        let previous = required_etag(&headers)?;
        let Json(MedicationPlans { plans }) = request.map_err(json_error)?;
        let config = runtime.services().config.service();
        let saved = replace_plans(&config, previous, plans)
            .await
            .map_err(config_error)?;
        saved
            .map(|plans| Json(plans).into_response())
            .ok_or_else(|| {
                response(
                    StatusCode::PRECONDITION_FAILED,
                    ErrorSource::Business,
                    "medication-plans-conflict",
                    "服药计划已经更新，请重新读取。",
                )
            })
    }
    .await;
    keep_private(result.unwrap_or_else(|error| error))
}

#[cfg(test)]
mod tests {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Method, Request},
    };
    use tower::ServiceExt;

    use super::*;
    use crate::http::RemoteRequest;

    const PATH: &str = "/health/medication-plans";

    async fn request(
        app: &Router,
        method: Method,
        path: &str,
        payload: Option<Value>,
        previous: Option<&str>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(RemoteRequest);
        if let Some(previous) = previous {
            builder = builder.header(header::IF_MATCH, previous);
        }
        let request = builder
            .body(payload.map_or_else(Body::empty, |value| Body::from(value.to_string())))
            .unwrap();
        let (parts, body) = app.clone().oneshot(request).await.unwrap().into_parts();
        let bytes = to_bytes(body, 65_536).await.unwrap().to_vec();
        if path == PATH {
            assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
        }
        (parts.status, parts.headers, bytes)
    }

    fn updated_plans(status: StatusCode, headers: HeaderMap, body: Vec<u8>) -> Value {
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key(header::ETAG));
        let result: Value = serde_json::from_slice(&body).unwrap();
        result["plans"].clone()
    }

    async fn get(app: &Router) -> (String, Value) {
        let (status, headers, body) = request(app, Method::GET, PATH, None, None).await;
        assert_eq!(status, StatusCode::OK);
        let etag = headers[header::ETAG].to_str().unwrap().to_owned();
        assert_eq!(etag, format!("\"{:x}\"", Sha256::digest(&body)));
        let result: Value = serde_json::from_slice(&body).unwrap();
        (etag, result["plans"].clone())
    }

    async fn put(
        app: &Router,
        plans: Value,
        etag: Option<&str>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        request(app, Method::PUT, PATH, Some(json!({"plans": plans})), etag).await
    }

    #[tokio::test]
    async fn remote_medication_replacement_checks_etag_in_the_config_write_queue() {
        let app = crate::http::router(Arc::new(RuntimeState::default()));
        let (status, _, meta) = request(&app, Method::GET, "/meta/health", None, None).await;
        assert_eq!(status, StatusCode::OK);
        let meta: Value = serde_json::from_slice(&meta).unwrap();
        assert_eq!(meta["items"][0]["structure"]["id_field"], "name");
        assert_eq!(meta["items"][0]["structure"]["label_field"], "name");
        assert_eq!(
            meta["types"]["weekday"]["enum"],
            json!(medication_metadata().weekday.values)
        );

        let (empty_etag, empty) = get(&app).await;
        assert_eq!(empty, json!([]));
        let plan = json!({
            "name":"维生素", "time":"08:30", "weekdays":["周一","周三"], "quantity":1.0, "unit":"片"
        });
        let plans = json!([plan]);
        let (status, _, _) = put(&app, plans.clone(), None).await;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        let (status, _, _) = put(&app, plans.clone(), Some("W/\"weak\"")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, headers, body) = put(&app, plans.clone(), Some(&empty_etag)).await;
        let saved = updated_plans(status, headers, body);
        assert_eq!(saved, plans);
        let (etag, from_get) = get(&app).await;
        assert_eq!(from_get, plans);
        assert_ne!(etag, empty_etag);

        let (status, _, _) = request(
            &app,
            Method::PUT,
            "/editing/health/medication_plans",
            Some(json!([])),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let mut first = plan.clone();
        first["time"] = json!("09:00");
        let mut second = plan.clone();
        second["time"] = json!("10:00");
        let (first, second) = tokio::join!(
            put(&app, json!([first]), Some(&etag)),
            put(&app, json!([second]), Some(&etag)),
        );
        let (saved, stale) = if first.0 == StatusCode::OK {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(stale.0, StatusCode::PRECONDITION_FAILED);
        let error: Value = serde_json::from_slice(&stale.2).unwrap();
        assert_eq!(error["error"]["code"], "medication-plans-conflict");
        let updated = updated_plans(saved.0, saved.1, saved.2);
        let (updated_etag, from_get) = get(&app).await;
        assert_eq!(from_get, updated);

        let mut invalid = plan;
        invalid["quantity"] = json!(0);
        let (status, _, error) = put(&app, json!([invalid]), Some(&updated_etag)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let error: Value = serde_json::from_slice(&error).unwrap();
        assert_eq!(error["error"]["code"], "invalid-medication-plans");
        assert_eq!(get(&app).await, (updated_etag.clone(), updated));
        let (status, headers, body) = put(&app, json!([]), Some(&updated_etag)).await;
        assert_eq!(updated_plans(status, headers, body), empty);
        assert_eq!(get(&app).await, (empty_etag, empty));
    }
}
