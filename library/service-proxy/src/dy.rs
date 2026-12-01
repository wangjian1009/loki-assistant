use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use http::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    error::{InvalidRequestReason, NetworkReason, ResponsError},
    network::{QueryParameter, ServiceRequest},
    service_proxy::ServiceProxy,
};

#[derive(Clone)]
pub struct Dy {
    proxy: Arc<ServiceProxy>,
}

#[derive(Deserialize, Serialize)]
pub struct SearchPage {
    pub page: u32,
    pub next_page: Option<u32>,
    pub items: Vec<Video>,
}

#[derive(Deserialize, Serialize)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub author: Option<String>,
    pub duration_seconds: Option<u64>,
    pub thumbnail_url: Option<String>,
    pub download_path: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct DownloadTicket {
    pub download_id: Uuid,
    pub source_url: Option<String>,
}

#[derive(Deserialize)]
struct Thumbnail {
    content_type: String,
    data_base64: String,
}

impl Dy {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    pub async fn search(
        &self,
        endpoint: &str,
        query: &str,
        page: u32,
    ) -> Result<SearchPage, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let mut request = ServiceRequest::get("/dy/search");
        request.query = vec![
            QueryParameter {
                name: "q".into(),
                value: query.into(),
            },
            QueryParameter {
                name: "page".into(),
                value: page.to_string(),
            },
        ];
        Ok(self.proxy.request(generation, request).await?.data)
    }

    pub async fn thumbnail(&self, endpoint: &str, path: &str) -> Result<Vec<u8>, ResponsError> {
        let id = path
            .strip_prefix("/dy/thumbnails/")
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or(InvalidRequestReason::InvalidPath)?;
        let generation = self.proxy.bound_generation(endpoint)?;
        let result = self
            .proxy
            .request::<Thumbnail>(
                generation,
                ServiceRequest::get(format!("/dy/thumbnails/{id}")),
            )
            .await?
            .data;
        if !result.content_type.starts_with("image/") {
            return Err(NetworkReason::InvalidResponse.into());
        }
        let bytes = STANDARD
            .decode(result.data_base64)
            .map_err(|_| NetworkReason::InvalidResponse)?;
        if bytes.is_empty() || bytes.len() > 2 * 1024 * 1024 {
            return Err(NetworkReason::InvalidResponse.into());
        }
        Ok(bytes)
    }

    pub async fn start_download(
        &self,
        endpoint: &str,
        path: &str,
        id: &str,
    ) -> Result<DownloadTicket, ResponsError> {
        if path != "/dy/download" {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        let generation = self.proxy.bound_generation(endpoint)?;
        let request = ServiceRequest {
            method: Method::POST,
            path: path.into(),
            query: vec![],
            body: Some(serde_json::json!({ "id": id })),
        };
        Ok(self.proxy.request(generation, request).await?.data)
    }
}
