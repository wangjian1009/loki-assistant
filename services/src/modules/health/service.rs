use std::sync::Arc;

use serde::{Serialize, de::DeserializeOwned};

use super::protocol::{
    Failure, MeasurementDay, MeasurementDays, Reply, SavedMeasurements, SyncMeasurements,
};
use crate::modules::emacs::{
    json_request::{self, Endpoint, RequestError},
    service::EmacsService,
};

#[derive(Clone, Debug)]
pub(super) struct HealthService {
    emacs: Arc<EmacsService>,
}

pub(super) enum SyncError {
    Request(RequestError),
    Business(Failure),
    InvalidReply,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum ReadRequest {
    ListDays,
    ReadDay { date: String },
}

impl HealthService {
    pub fn new(emacs: Arc<EmacsService>) -> Self {
        Self { emacs }
    }

    pub async fn sync(&self, request: SyncMeasurements) -> Result<SavedMeasurements, SyncError> {
        let submitted = request.measurements.len();
        let saved: SavedMeasurements = self.call(request).await?;
        if saved.changed > submitted {
            return Err(SyncError::InvalidReply);
        }
        Ok(saved)
    }

    pub async fn list_days(&self) -> Result<MeasurementDays, SyncError> {
        let days: MeasurementDays = self.call(ReadRequest::ListDays).await?;
        if !days.valid() {
            return Err(SyncError::InvalidReply);
        }
        Ok(days)
    }

    pub async fn read_day(&self, date: String) -> Result<MeasurementDay, SyncError> {
        let day: MeasurementDay = self
            .call(ReadRequest::ReadDay { date: date.clone() })
            .await?;
        if !day.valid_for(&date) {
            return Err(SyncError::InvalidReply);
        }
        Ok(day)
    }

    async fn call<T: DeserializeOwned + Send + 'static>(
        &self,
        request: impl Serialize + Send + 'static,
    ) -> Result<T, SyncError> {
        match json_request::call(Arc::clone(&self.emacs), Endpoint::Health, request)
            .await
            .map_err(SyncError::Request)?
        {
            Reply::Success { result } => Ok(result),
            Reply::Failure { error } => Err(SyncError::Business(error)),
        }
    }
}
