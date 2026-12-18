use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, header},
    middleware,
    response::Response,
};
use loki_services_macros::loki_api;
use serde::Serialize;

use crate::{
    http::{error::API_VERSION, mount_routes},
    modules::{
        discover::registry::ModuleRegistration,
        doc::{DocService, DocumentSummary},
    },
};

#[linkme::distributed_slice(crate::modules::discover::registry::MODULE_DESCRIPTORS)]
static READING_MODULE: ModuleRegistration = ModuleRegistration {
    id: "reading",
    name: "阅读",
    description: "列出带有阅读文件标签的 Org 文档。",
    version: env!("CARGO_PKG_VERSION"),
};

pub(crate) fn router(doc: DocService) -> Router {
    mount_routes(Router::new(), "reading")
        .layer(middleware::map_response(no_store))
        .with_state(doc)
}

#[derive(Serialize)]
struct BooksResponse {
    api_version: &'static str,
    books: Vec<DocumentSummary>,
}

#[loki_api(
    module = "reading",
    mount = "DocService",
    id = "list-books",
    method = "GET",
    path = "/reading/books",
    access = "paired",
    summary = "列出阅读书目",
    description = "返回 Org-roam 中带阅读文件标签的文件级节点。"
)]
async fn books(State(doc): State<DocService>) -> Result<Json<BooksResponse>, Response> {
    let books = doc.list_by_file_tag("阅读").await?;
    Ok(Json(BooksResponse {
        api_version: API_VERSION,
        books,
    }))
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
