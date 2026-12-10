use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{http::sse::SseEvent, runtime::RuntimeState};

pub const SERVICE_NAME: &str = "loki-services";
pub const SERVICE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub service: &'static str,
    pub status: &'static str,
    pub version: &'static str,
    pub uptime_seconds: u64,
}

impl HealthResponse {
    pub fn from_runtime(runtime: &RuntimeState) -> Self {
        Self {
            service: SERVICE_NAME,
            status: "ok",
            version: SERVICE_VERSION,
            uptime_seconds: runtime.uptime().as_secs(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct SyncMeasurements {
    pub date: String,
    pub measurements: Vec<Measurement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MeasurementPatch {
    pub measurements: Vec<Measurement>,
}

pub(super) fn valid_date(value: &str) -> bool {
    value.len() == 10
        && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .is_ok_and(|date| date.format("%Y-%m-%d").to_string() == value)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DayRange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub through: Option<String>,
}

impl DayRange {
    pub fn valid(&self) -> bool {
        self.from.as_deref().is_none_or(valid_date)
            && self.through.as_deref().is_none_or(valid_date)
            && self.from.as_deref().is_none_or(|from| {
                self.through
                    .as_deref()
                    .is_none_or(|through| from <= through)
            })
    }

    pub fn contains(&self, date: &str) -> bool {
        self.from.as_deref().is_none_or(|from| from <= date)
            && self
                .through
                .as_deref()
                .is_none_or(|through| date <= through)
    }

    pub fn valid_days(&self, days: &[FullHealthDay]) -> bool {
        let mut dates = BTreeSet::new();
        days.iter().all(|day| {
            valid_date(&day.date)
                && self.contains(&day.date)
                && dates.insert(&day.date)
                && !day.is_empty()
                && valid_read_measurements(&day.measurements)
        })
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Measurement {
    pub metric: Metric,
    pub time: String,
    pub value: String,
    pub device_type: String,
    pub device_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_base"
    )]
    pub base: Option<MeasurementBase>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MeasurementBase {
    #[serde(deserialize_with = "Option::deserialize")]
    pub value: Option<String>,
}

fn deserialize_base<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<MeasurementBase>, D::Error> {
    MeasurementBase::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, Serialize)]
pub(super) struct MeasurementDay {
    pub date: String,
    pub measurements: Vec<Measurement>,
}

impl MeasurementDay {
    pub fn valid_for(&self, date: &str) -> bool {
        self.date == date && valid_read_measurements(&self.measurements)
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct FullHealthDay {
    pub date: String,
    pub measurements: Vec<Measurement>,
    pub workouts: Vec<Workout>,
}

impl FullHealthDay {
    pub fn valid_for(&self, date: &str) -> bool {
        self.date == date && valid_read_measurements(&self.measurements)
    }

    pub fn is_empty(&self) -> bool {
        self.measurements.is_empty() && self.workouts.is_empty()
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum HealthDaysEvent {
    Day { day: FullHealthDay },
    Complete,
    Error { code: String, message: String },
}

impl SseEvent for HealthDaysEvent {
    const EVENT: &'static str = "health-days";
}

fn valid_read_measurements(measurements: &[Measurement]) -> bool {
    measurements
        .iter()
        .all(|measurement| measurement.base.is_none())
}

#[derive(Deserialize, Serialize)]
pub(super) struct WorkoutDay {
    pub date: String,
    pub workouts: Vec<Workout>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Workout {
    pub activity: String,
    pub start_time: String,
    pub end_time: String,
    pub duration: String,
    pub distance: Option<String>,
    pub energy: Option<String>,
    pub average_heart_rate: Option<String>,
    pub max_heart_rate: Option<String>,
    pub source: String,
    pub source_name: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Metric {
    BloodGlucose,
    UricAcid,
    BodyWeight,
    Steps,
    ActiveEnergy,
}

#[derive(Deserialize, Serialize)]
pub(super) struct SavedMeasurements {
    pub changed: usize,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Reply<T> {
    Success { result: T },
    Failure { error: Failure },
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Failure {
    InvalidRequest,
    HealthDailyConflict,
    HealthSaveFailed,
}
