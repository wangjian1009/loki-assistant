use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
};
use loki_services_macros::loki_api;
use serde::{Deserialize, Serialize};

use uuid::Version;

use super::{
    XbloomService,
    protocol::{
        self, BrewEntry, Change, Create, Failure, List, Recipe, Request, Saved, SyncedRecipes,
        Update,
    },
    service::Error,
};
use crate::{
    http::error::{ErrorSource, response},
    modules::emacs::{json_request::RequestError, service::EmacsError},
};

impl XbloomService {
    pub fn router(&self) -> Router {
        crate::http::mount_routes(Router::new(), "xbloom")
            .method_not_allowed_fallback(|| async {
                response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    ErrorSource::Services,
                    "method-not-allowed",
                    "此 xBloom 接口不支持当前 HTTP 方法。",
                )
            })
            .layer(DefaultBodyLimit::max(64 * 1024))
            .layer(middleware::map_response(
                |mut response: Response| async move {
                    response.headers_mut().insert(
                        header::CACHE_CONTROL,
                        axum::http::HeaderValue::from_static("no-store"),
                    );
                    response
                },
            ))
            .with_state(self.clone())
    }

    async fn reply<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        request: Request,
    ) -> Result<T, Response> {
        self.call(request).await.map_err(error_response)
    }
}

#[loki_api(
    module = "xbloom",
    mount = "XbloomService",
    id = "list-recipes",
    method = "GET",
    path = "/xbloom/recipes",
    access = "paired",
    summary = "查询 xBloom 咖啡配方",
    description = "一次返回 Org 配方库和日记中符合 q 的全部配方。"
)]
async fn list(
    State(service): State<XbloomService>,
    query: Result<Query<protocol::Query>, QueryRejection>,
) -> Result<Json<List>, Response> {
    let Query(query) = query.map_err(|_| invalid_request())?;
    let q = query.q.map(|value| value.trim().to_owned());
    if q.as_ref()
        .is_some_and(|value| value.len() > 512 || value.chars().any(char::is_control))
    {
        return Err(invalid_request());
    }
    let result = service
        .reply(Request::List {
            q: q.filter(|value| !value.is_empty()),
        })
        .await?;
    Ok(Json(result))
}

#[loki_api(
    module = "xbloom",
    mount = "XbloomService",
    id = "create-recipe",
    method = "POST",
    path = "/xbloom/recipes",
    access = "paired",
    summary = "在日记中新建 xBloom 配方",
    description = "把结构化配方保存到当天的 Org-roam 日记。"
)]
async fn create(
    State(service): State<XbloomService>,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Saved>), Response> {
    let Json(info) = body.map_err(|_| invalid_request())?;
    if info.based_on_id.as_deref().is_some_and(|id| !valid_id(id)) {
        return Err(invalid_request());
    }
    let result = service.reply(Request::Create { info }).await?;
    Ok((StatusCode::CREATED, Json(result)))
}

#[loki_api(
    module = "xbloom",
    mount = "XbloomService",
    id = "update-recipe",
    method = "PUT",
    path = "/xbloom/recipes/{id}",
    access = "paired",
    summary = "修改日记中的 xBloom 配方",
    description = "完整替换日记配方字段并沿用 Org ID；If-Match 携带 ETag 给出的 64 位十六进制修订号，修订号过期返回 409 recipe-conflict，成功响应携带新 ETag。"
)]
async fn update(
    State(service): State<XbloomService>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Json<Update>, JsonRejection>,
) -> Result<Response, Response> {
    let id = path_id(id)?;
    let Json(Update { recipe }) = body.map_err(|_| invalid_request())?;
    // If-Match 必须是 ETag 形式的强校验器（64 位小写十六进制修订号）。
    let base_revision = headers
        .get(header::IF_MATCH)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim_matches('"'))
        .filter(|value| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        .ok_or_else(invalid_request)?
        .to_owned();
    let recipes: SyncedRecipes = service
        .update_recipe(Change::Update {
            id: id.clone(),
            base_revision,
            recipe,
        })
        .await
        .map_err(error_response)?;
    let saved = recipes
        .recipes
        .into_iter()
        .find(|saved| saved.recipe.id == id)
        .ok_or_else(invalid_reply)?;
    verify_id(&saved.recipe, &id)?;
    let etag =
        HeaderValue::from_str(&format!("\"{}\"", saved.revision)).map_err(|_| invalid_reply())?;
    Ok((StatusCode::OK, [(header::ETAG, etag)], Json(saved)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrewEntriesRequest {
    #[serde(default)]
    entries: Vec<BrewEntry>,
}

#[derive(Serialize)]
struct BrewEntries {
    entries: Vec<BrewEntry>,
}

#[loki_api(
    module = "xbloom",
    mount = "XbloomService",
    id = "append-brew-entries",
    method = "POST",
    path = "/xbloom/brew-entries",
    access = "paired",
    summary = "追加冲煮日志",
    description = "一次最多追加 50 条冲煮日志，按 ID 幂等去重；相同 ID 不同内容返回 409 brew-entry-conflict，成功返回全量日志。"
)]
async fn append_brew_entries(
    State(service): State<XbloomService>,
    body: Result<Json<BrewEntriesRequest>, JsonRejection>,
) -> Result<Json<BrewEntries>, Response> {
    let Json(request) = body.map_err(|_| invalid_request())?;
    if request.entries.is_empty()
        || request.entries.len() > 50
        || !request.entries.iter().all(valid_entry)
    {
        return Err(invalid_request());
    }
    let entries = service
        .brew_entries(request.entries)
        .await
        .map_err(error_response)?;
    Ok(Json(BrewEntries { entries }))
}

#[loki_api(
    module = "xbloom",
    mount = "XbloomService",
    id = "list-brew-entries",
    method = "GET",
    path = "/xbloom/brew-entries",
    access = "paired",
    summary = "查询冲煮日志",
    description = "返回全部冲煮日志，按冲煮时间倒序。"
)]
async fn list_brew_entries(
    State(service): State<XbloomService>,
) -> Result<Json<BrewEntries>, Response> {
    let entries = service
        .brew_entries(Vec::new())
        .await
        .map_err(error_response)?;
    Ok(Json(BrewEntries { entries }))
}

fn valid_entry(entry: &BrewEntry) -> bool {
    entry.id.get_version() == Some(Version::Random)
        && (1..=253_402_300_799_999).contains(&entry.brewed_at)
        && entry.recipe_id.as_deref().is_none_or(valid_id)
        && !entry.title.trim().is_empty()
        && entry.title.len() <= 512
        && !entry.title.chars().any(char::is_control)
        && entry.note.as_ref().is_none_or(|note| {
            note.len() <= 2048
                && !note
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t')
        })
}

fn path_id(path: Result<Path<String>, PathRejection>) -> Result<String, Response> {
    match path {
        Ok(Path(id)) if valid_id(&id) => Ok(id),
        _ => Err(invalid_request()),
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn verify_id(recipe: &Recipe, id: &str) -> Result<(), Response> {
    if recipe.id == id {
        return Ok(());
    }
    Err(invalid_reply())
}

fn invalid_reply() -> Response {
    crate::modules::emacs::error_response(EmacsError::InvalidResponse(
        "xBloom 响应缺少更新后的配方或修订号".into(),
    ))
}

fn invalid_request() -> Response {
    error_response(Error::Business(Failure::InvalidRequest))
}

fn error_response(error: Error) -> Response {
    use ErrorSource::{Business, Emacs, Services};
    use Failure::*;
    use StatusCode as S;

    let (status, source, code, message) = match error {
        Error::Request(RequestError::Gateway(error)) => {
            return crate::modules::emacs::error_response(error);
        }
        Error::Request(_) => (
            S::INTERNAL_SERVER_ERROR,
            Services,
            "xbloom-transport-failed",
            "无法将配方请求交给 Emacs。",
        ),
        Error::BrewEntryConflict => (
            S::CONFLICT,
            Business,
            "brew-entry-conflict",
            "相同冲煮日志 ID 已保存了不同内容。",
        ),
        Error::BrewStorage => (
            S::INTERNAL_SERVER_ERROR,
            Services,
            "brew-storage-failed",
            "无法读取或保存冲煮日志。",
        ),
        Error::Business(failure) => match failure {
            InvalidRequest => (
                S::BAD_REQUEST,
                Business,
                "invalid-request",
                "请提供有效的 xBloom 配方或查询参数。",
            ),
            RecipeNotFound => (
                S::NOT_FOUND,
                Business,
                "recipe-not-found",
                "未找到该 Org ID 对应的配方。",
            ),
            RecipeConflict => (
                S::CONFLICT,
                Business,
                "recipe-conflict",
                "配方已发生变化或 Org ID 重复，请检查后重试。",
            ),
            RecipeReadOnly => (
                S::CONFLICT,
                Business,
                "recipe-read-only",
                "可以此配方为来源，在日记中新建配方。",
            ),
            XbloomUnavailable => (
                S::SERVICE_UNAVAILABLE,
                Emacs,
                "xbloom-unavailable",
                "请在目标 Emacs 中加载 Loki Assistant xBloom 模块和 org-roam。",
            ),
            RecipeReadFailed => (
                S::BAD_GATEWAY,
                Emacs,
                "recipe-read-failed",
                "Emacs 无法读取 Org 配方。",
            ),
            DailyTemplateUnavailable => (
                S::SERVICE_UNAVAILABLE,
                Emacs,
                "daily-template-unavailable",
                "请在 Emacs 中配置指向日记目录的 xBloom 捕获模板。",
            ),
            DailyConflict => (
                S::CONFLICT,
                Business,
                "daily-conflict",
                "日记有尚未保存或加载的更改，请在 Emacs 中处理后重试。",
            ),
            RecipeSaveFailed => (
                S::BAD_GATEWAY,
                Emacs,
                "recipe-save-failed",
                "Emacs 无法保存 xBloom 日记配方。",
            ),
        },
    };
    response(status, source, code, message)
}
