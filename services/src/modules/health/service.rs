use std::{
    fs::Permissions,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::{UnixListener, UnixStream},
};

use super::protocol::{
    DayRange, Failure, FullHealthDay, HealthDaysEvent, MeasurementDay, Reply, SavedMeasurements,
    SyncMeasurements, WorkoutDay, valid_date,
};
use crate::{
    http::sse,
    modules::emacs::{
        json_request::{self, Endpoint, RequestError},
        service::EmacsService,
    },
};

const STREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub(super) struct HealthService {
    emacs: Arc<EmacsService>,
}

pub(super) enum SyncError {
    Request(RequestError),
    Business(Failure),
    InvalidReply,
    StreamUnavailable,
    StreamTooLarge,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum ReadRequest {
    ReadDays {
        #[serde(flatten)]
        range: DayRange,
    },
    StreamDays {
        socket: PathBuf,
        #[serde(flatten)]
        range: DayRange,
    },
    ReadDay {
        date: String,
    },
    ReadFullDay {
        date: String,
    },
    ReadWorkouts {
        date: String,
    },
}

pub(super) struct HealthDaysStream {
    socket: BufReader<UnixStream>,
    range: DayRange,
    last_date: Option<String>,
}

impl HealthDaysStream {
    pub async fn next(&mut self) -> Result<HealthDaysEvent, SyncError> {
        let mut line = Vec::new();
        (&mut self.socket)
            .take((sse::EVENT_LIMIT + 1) as u64)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| SyncError::StreamUnavailable)?;
        if line.len() > sse::EVENT_LIMIT {
            return Err(SyncError::StreamTooLarge);
        }
        if line.last() != Some(&b'\n') {
            return Err(SyncError::InvalidReply);
        }
        let event: HealthDaysEvent =
            serde_json::from_slice(&line).map_err(|_| SyncError::InvalidReply)?;
        match &event {
            HealthDaysEvent::Day { day } => {
                if !valid_date(&day.date)
                    || !self.range.contains(&day.date)
                    || self
                        .last_date
                        .as_ref()
                        .is_some_and(|last| last >= &day.date)
                    || day.is_empty()
                    || !day.valid_for(&day.date)
                {
                    return Err(SyncError::InvalidReply);
                }
                self.last_date = Some(day.date.clone());
            }
            HealthDaysEvent::Error { code, message }
                if code.trim().is_empty() || message.trim().is_empty() =>
            {
                return Err(SyncError::InvalidReply);
            }
            _ => {}
        }
        Ok(event)
    }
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

    pub async fn read_days(&self, range: DayRange) -> Result<Vec<FullHealthDay>, SyncError> {
        let request = ReadRequest::ReadDays {
            range: range.clone(),
        };
        let days: Vec<FullHealthDay> = self.call(request).await?;
        if !range.valid_days(&days) {
            return Err(SyncError::InvalidReply);
        }
        Ok(days)
    }

    pub async fn stream_days(&self, range: DayRange) -> Result<HealthDaysStream, SyncError> {
        // 短路径适配 Unix socket 的平台长度上限，随机目录只允许当前用户访问。
        let directory = tempfile::Builder::new()
            .prefix("loki-health-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(Path::new("/tmp"))
            .map_err(|_| SyncError::StreamUnavailable)?;
        let socket = directory.path().join("stream.sock");
        let listener = UnixListener::bind(&socket).map_err(|_| SyncError::StreamUnavailable)?;
        if !self
            .call::<bool>(ReadRequest::StreamDays {
                socket,
                range: range.clone(),
            })
            .await?
        {
            return Err(SyncError::InvalidReply);
        }
        let (socket, _) = tokio::time::timeout(STREAM_CONNECT_TIMEOUT, listener.accept())
            .await
            .map_err(|_| SyncError::StreamUnavailable)?
            .map_err(|_| SyncError::StreamUnavailable)?;
        Ok(HealthDaysStream {
            socket: BufReader::new(socket),
            range,
            last_date: None,
        })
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

    pub async fn read_full_day(&self, date: String) -> Result<FullHealthDay, SyncError> {
        let day: FullHealthDay = self
            .call(ReadRequest::ReadFullDay { date: date.clone() })
            .await?;
        if !day.valid_for(&date) {
            return Err(SyncError::InvalidReply);
        }
        Ok(day)
    }

    pub async fn read_workouts(&self, date: String) -> Result<WorkoutDay, SyncError> {
        let day: WorkoutDay = self
            .call(ReadRequest::ReadWorkouts { date: date.clone() })
            .await?;
        if day.date != date {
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
