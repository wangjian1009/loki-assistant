use std::sync::Arc;

use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};

use crate::{
    error::{InvalidRequestReason, NetworkReason, ResponsError},
    network::{QueryParameter, ServiceRequest, encode_path},
    service_proxy::ServiceProxy,
};

#[derive(Deserialize, Serialize)]
pub struct ArchivePage {
    pub items: Vec<ArchiveItem>,
    pub has_more: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ArchiveItem {
    pub name: String,
    pub kind: ArchiveKind,
    pub size: u64,
    pub preview: Option<ArchivePreviewKind>,
    #[serde(default)]
    pub modified_at: u64,
    #[serde(default)]
    pub revision: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveKind {
    Text,
    Image,
    Video,
    Audio,
    Document,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchivePreviewKind {
    Text,
    Image,
}

#[derive(Clone)]
pub struct ArchiveClient {
    proxy: Arc<ServiceProxy>,
}

impl ArchiveClient {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    pub async fn list(
        &self,
        endpoint: &str,
        before: Option<String>,
    ) -> Result<ArchivePage, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let mut request = ServiceRequest::get("/archive/items");
        if let Some(value) = before {
            request.query.push(QueryParameter {
                name: "before".into(),
                value,
            });
        }
        Ok(self.proxy.request(generation, request).await?.data)
    }

    pub async fn preview(
        &self,
        endpoint: &str,
        name: &str,
        progress: impl FnMut(u64, Option<u64>) + Send + 'static,
    ) -> Result<Vec<u8>, ResponsError> {
        let path = item_path(name)?;
        let generation = self.proxy.bound_generation(endpoint)?;
        let response = self
            .proxy
            .request_raw_with_progress(
                generation,
                ServiceRequest::get(format!("{path}/preview")),
                progress,
            )
            .await?;
        if response.status.is_success() {
            return Ok(response.data);
        }
        Err(api_error(response.status, &response.data))
    }

    pub async fn delete(&self, endpoint: &str, name: &str) -> Result<(), ResponsError> {
        let mut request = ServiceRequest::get(item_path(name)?);
        request.method = Method::DELETE;
        let generation = self.proxy.bound_generation(endpoint)?;
        let response = self.proxy.request_raw(generation, request).await?;
        if response.status == StatusCode::NO_CONTENT {
            Ok(())
        } else {
            Err(api_error(response.status, &response.data))
        }
    }
}

fn item_path(name: &str) -> Result<String, ResponsError> {
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\']) {
        return Err(InvalidRequestReason::InvalidPath.into());
    }
    Ok(format!("/archive/items/{}", encode_path(name)))
}

fn api_error(status: StatusCode, body: &[u8]) -> ResponsError {
    let Ok(value) = serde_json::from_slice(body) else {
        return NetworkReason::InvalidResponse.into();
    };
    ResponsError::api(&value, status.as_u16()).unwrap_or_else(|error| error)
}
