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

#[derive(Serialize)]
pub(super) struct SyncDay {
    pub operation: &'static str,
    pub date: String,
    #[serde(flatten)]
    pub patch: DayPatch,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DayPatch {
    pub measurements: Vec<Measurement>,
    pub workouts: Vec<Workout>,
    pub medication_records: Vec<MedicationRecord>,
}

impl DayPatch {
    pub fn len(&self) -> usize {
        self.measurements.len() + self.workouts.len() + self.medication_records.len()
    }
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<HealthQueryKind>,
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

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum HealthQueryKind {
    Measurements,
    Workouts,
    MedicationRecords,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct FullHealthDay {
    pub date: String,
    pub measurements: Vec<Measurement>,
    pub workouts: Vec<Workout>,
    #[serde(default)]
    pub medication_records: Vec<MedicationRecord>,
}

impl FullHealthDay {
    pub fn matches_kind(&self, kind: Option<HealthQueryKind>) -> bool {
        match kind {
            None => true,
            Some(HealthQueryKind::Measurements) => {
                self.workouts.is_empty() && self.medication_records.is_empty()
            }
            Some(HealthQueryKind::Workouts) => {
                self.measurements.is_empty() && self.medication_records.is_empty()
            }
            Some(HealthQueryKind::MedicationRecords) => {
                self.measurements.is_empty() && self.workouts.is_empty()
            }
        }
    }

    pub fn valid(&self) -> bool {
        valid_read_measurements(&self.measurements)
            && self.medication_records.iter().all(MedicationRecord::valid)
    }

    pub fn is_empty(&self) -> bool {
        self.measurements.is_empty()
            && self.workouts.is_empty()
            && self.medication_records.is_empty()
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
#[serde(deny_unknown_fields)]
pub(super) struct MedicationRecord {
    pub name: String,
    pub time: String,
    pub taken_time: String,
    pub quantity: String,
    pub unit: String,
}

impl MedicationRecord {
    pub fn valid(&self) -> bool {
        valid_time(&self.time, "%H:%M")
            && valid_time(&self.taken_time, "%H:%M:%S")
            && !self.name.trim().is_empty()
            && !self.unit.trim().is_empty()
            && !self.name.chars().any(char::is_control)
            && !self.unit.chars().any(char::is_control)
            && positive_decimal(&self.quantity)
    }
}

fn valid_time(value: &str, format: &str) -> bool {
    chrono::NaiveTime::parse_from_str(value, format)
        .is_ok_and(|time| time.format(format).to_string() == value)
}

fn positive_decimal(value: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let valid = match value.split_once('.') {
        Some((integer, fraction)) => digits(integer) && digits(fraction),
        None => digits(value),
    };
    valid
        && value
            .parse::<f64>()
            .is_ok_and(|amount| amount.is_finite() && amount > 0.0)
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

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct SavedRecords {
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
