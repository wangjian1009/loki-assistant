use std::sync::Arc;

use serde::Deserialize;

use crate::{error::ResponsError, network::ServiceRequest, service_proxy::ServiceProxy};

#[derive(Deserialize)]
struct Catalog {
    books: Vec<ReadingDocument>,
}

#[derive(Deserialize)]
pub struct ReadingDocument {
    pub id: String,
    pub title: String,
    /// 下载内容的 SHA-256。
    pub revision: String,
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
}
