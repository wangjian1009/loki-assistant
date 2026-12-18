use std::sync::Arc;

use serde::Deserialize;

use crate::{
    error::{InvalidRequestReason, NetworkReason, ResponsError},
    network::{HeaderField, ServiceRequest, encode_path},
    service_proxy::ServiceProxy,
};

#[derive(Deserialize)]
struct Catalog {
    books: Vec<ReadingDocument>,
}

#[derive(Deserialize)]
pub struct ReadingDocument {
    pub id: String,
    pub title: String,
}

#[derive(Clone)]
pub struct ReadingClient {
    proxy: Arc<ServiceProxy>,
}

impl ReadingClient {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    pub async fn list(&self, endpoint: &str) -> Result<Vec<ReadingDocument>, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let response = self
            .proxy
            .request::<Catalog>(generation, ServiceRequest::get("/reading/books"))
            .await?;
        Ok(response.data.books)
    }

    pub async fn download(&self, endpoint: &str, id: &str) -> Result<String, ResponsError> {
        self.download_with_progress(endpoint, id, |_, _| {}).await
    }

    pub async fn download_with_progress(
        &self,
        endpoint: &str,
        id: &str,
        mut progress: impl FnMut(u64, Option<u64>) + Send + 'static,
    ) -> Result<String, ResponsError> {
        if id.trim().is_empty() || id.chars().any(char::is_control) {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        let generation = self.proxy.bound_generation(endpoint)?;
        let path = format!("/doc/{}/download", encode_path(id));
        const CHUNK_SIZE: u64 = 3 * 1024 * 1024;
        let mut offset = 0_u64;
        let mut bytes = Vec::new();
        loop {
            let end = offset.saturating_add(CHUNK_SIZE - 1);
            let mut request = ServiceRequest::get(path.clone());
            request.headers.push(HeaderField {
                name: "range".into(),
                value: format!("bytes={offset}-{end}"),
            });
            let response = self
                .proxy
                .request_raw_with_progress(generation, request, |_, _| {})
                .await?;
            if response.status.is_success() && response.status != http::StatusCode::PARTIAL_CONTENT
            {
                let length = header_value(&response.headers, "content-length")
                    .and_then(|value| value.parse::<u64>().ok());
                progress(response.data.len() as u64, length);
                return String::from_utf8(response.data)
                    .map_err(|_| NetworkReason::InvalidResponse.into());
            }
            if response.status != http::StatusCode::PARTIAL_CONTENT {
                return Err(api_error(response.status, &response.data));
            }
            let (start, end, range_total) = parse_content_range(
                header_value(&response.headers, "content-range")
                    .ok_or_else(|| NetworkReason::InvalidResponse)?,
            )?;
            if start != offset || end < start || end - start + 1 != response.data.len() as u64 {
                return Err(NetworkReason::InvalidResponse.into());
            }
            bytes.extend_from_slice(&response.data);
            offset = end + 1;
            progress(offset, Some(range_total));
            if offset >= range_total {
                return String::from_utf8(bytes).map_err(|_| NetworkReason::InvalidResponse.into());
            }
        }
    }
}

fn header_value<'a>(headers: &'a [HeaderField], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
}

fn parse_content_range(value: &str) -> Result<(u64, u64, u64), ResponsError> {
    let value = value
        .strip_prefix("bytes ")
        .ok_or_else(|| NetworkReason::InvalidResponse)?;
    let (range, total) = value
        .split_once('/')
        .ok_or_else(|| NetworkReason::InvalidResponse)?;
    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| NetworkReason::InvalidResponse)?;
    let start = start
        .parse::<u64>()
        .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
    let end = end
        .parse::<u64>()
        .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
    let total = total
        .parse::<u64>()
        .map_err(|_| ResponsError::from(NetworkReason::InvalidResponse))?;
    Ok((start, end, total))
}

fn api_error(status: http::StatusCode, body: &[u8]) -> ResponsError {
    serde_json::from_slice(body)
        .ok()
        .and_then(|value| ResponsError::api(&value, status.as_u16()).ok())
        .unwrap_or_else(|| NetworkReason::InvalidResponse.into())
}
