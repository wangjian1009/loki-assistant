use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize};

use crate::runtime::RuntimeState;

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

fn valid_revision(revision: &str) -> bool {
    revision.len() == 64
        && revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Deserialize, Serialize)]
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

#[derive(Deserialize, Serialize)]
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
pub(super) struct MeasurementDays {
    pub days: Vec<DayRevision>,
}

impl MeasurementDays {
    pub fn valid(&self) -> bool {
        let mut dates = BTreeSet::new();
        self.days.iter().all(|day| {
            valid_date(&day.date) && valid_revision(&day.revision) && dates.insert(&day.date)
        })
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct DayRevision {
    pub date: String,
    pub revision: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct MeasurementDay {
    pub date: String,
    pub revision: String,
    pub measurements: Vec<Measurement>,
}

impl MeasurementDay {
    pub fn valid_for(&self, date: &str) -> bool {
        self.date == date
            && valid_revision(&self.revision)
            && self
                .measurements
                .iter()
                .all(|measurement| measurement.base.is_none())
    }
}

#[derive(Deserialize, Serialize)]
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
