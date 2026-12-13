use std::sync::Arc;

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

#[derive(Deserialize, Serialize)]
pub struct ArchiveItem {
    pub name: String,
    pub kind: ArchiveKind,
    pub size: u64,
    pub preview: Option<ArchivePreviewKind>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveKind {
    Text,
    Image,
    Video,
    Audio,
    Document,
    Other,
}

#[derive(Deserialize, Serialize)]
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

    pub async fn preview(&self, endpoint: &str, name: &str) -> Result<Vec<u8>, ResponsError> {
        if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\']) {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        let generation = self.proxy.bound_generation(endpoint)?;
        let response = self
            .proxy
            .request_raw(
                generation,
                ServiceRequest::get(format!("/archive/items/{}/preview", encode_path(name))),
            )
            .await?;
        if response.status.is_success() {
            return Ok(response.data);
        }
        let error =
            serde_json::from_slice(&response.data).map_err(|_| NetworkReason::InvalidResponse)?;
        Err(ResponsError::api(&error, response.status.as_u16()).unwrap_or_else(|error| error))
    }
}
