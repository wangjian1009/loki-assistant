use std::sync::Arc;

use axum::{Json, extract::State, response::Response};
use loki_services_macros::loki_api;
use serde_json::{Value, json};

use super::{error_response, service::EmacsService};
use crate::http::error::API_VERSION;

#[loki_api(
    module = "emacs",
    mount = "Arc<EmacsService>",
    id = "open-elfeed",
    method = "POST",
    path = "/emacs/elfeed/open",
    summary = "打开 Elfeed",
    description = "在 Emacs 中打开 elfeed 阅读界面。"
)]
async fn open(State(service): State<Arc<EmacsService>>) -> Result<Json<Value>, Response> {
    service.elfeed_action().await.map_err(error_response)?;
    Ok(Json(json!({"api_version": API_VERSION, "opened": true})))
}
