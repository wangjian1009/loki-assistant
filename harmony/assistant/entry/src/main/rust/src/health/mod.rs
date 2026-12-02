use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::NaiveDate;
use rusqlite::{Connection, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::PathBuf, time::Duration};

pub mod device;
pub mod protocol;

pub use device::{
    DeviceRecord, DeviceRegistration, DeviceSession, detect_device_type, device_transport,
};
pub use protocol::{DeviceTransport, Reading, SessionAction};

// ── NAPI 导出：步数专用（华为导入兼容） ────────────────────────────

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct HealthStepTotal {
    pub date: String,
    pub steps: u32,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct HealthStepRecord {
    pub source_id: String,
    pub date: String,
    pub steps: u32,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct HealthStepHistory {
    pub records: Vec<HealthStepRecord>,
    pub pending: u32,
}

// ── 核心类型 ────────────────────────────────────────────────────

/// 来源三元组，唯一标识一条记录。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecordKey {
    pub source_id: String,
    pub stream_key: String,
    pub source_record_key: String,
}

/// 可存库的指标枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Steps,
    SleepDuration,
    ExerciseDuration,
    RestingHeartRate,
    BodyWeight,
    BloodGlucose,
    UricAcid,
}

impl Metric {
    pub fn as_str(&self) -> &'static str {
        match self {
            Metric::Steps => "steps",
            Metric::SleepDuration => "sleep_duration",
            Metric::ExerciseDuration => "exercise_duration",
            Metric::RestingHeartRate => "resting_heart_rate",
            Metric::BodyWeight => "body_weight",
            Metric::BloodGlucose => "blood_glucose",
            Metric::UricAcid => "uric_acid",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "steps" => Some(Metric::Steps),
            "sleep_duration" => Some(Metric::SleepDuration),
            "exercise_duration" => Some(Metric::ExerciseDuration),
            "resting_heart_rate" => Some(Metric::RestingHeartRate),
            "body_weight" => Some(Metric::BodyWeight),
            "blood_glucose" => Some(Metric::BloodGlucose),
            "uric_acid" => Some(Metric::UricAcid),
            _ => None,
        }
    }

    /// value_scaled 的存储单位。
    pub fn scaled_unit(&self) -> &'static str {
        match self {
            Metric::Steps => "步",
            Metric::SleepDuration => "毫秒",
            Metric::ExerciseDuration => "毫秒",
            Metric::RestingHeartRate => "0.001 次/分",
            Metric::BodyWeight => "g",
            Metric::BloodGlucose => "0.001 mmol/L",
            Metric::UricAcid => "µmol/L",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    HuaweiHealth,
    BleDevice,
    Manual,
}

impl SourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceKind::HuaweiHealth => "huawei_health",
            SourceKind::BleDevice => "ble_device",
            SourceKind::Manual => "manual",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "huawei_health" => Some(SourceKind::HuaweiHealth),
            "ble_device" => Some(SourceKind::BleDevice),
            "manual" => Some(SourceKind::Manual),
            _ => None,
        }
    }
}

/// 写入用的单条记录。
#[derive(Clone, Debug)]
pub struct RecordEntry {
    pub key: RecordKey,
    pub source_kind: SourceKind,
    pub source_name: String,
    pub metric: Metric,
    pub record_date: NaiveDate,
    /// 测量时刻（UTC 毫秒），日汇总为 None。
    pub measured_at_ms: Option<i64>,
    /// 首次收到时间（UTC 毫秒）。
    pub received_at_ms: i64,
    /// 归一化整数值，单位由 Metric::scaled_unit 定义。
    pub value_scaled: i64,
    /// 原始读数（显示用）。
    pub original_value: String,
    /// 原始单位。
    pub original_unit: String,
    /// 跨来源归并键，同一次测量的多个来源共享。
    pub measurement_key: Option<String>,
}

/// 查询返回的记录行。
#[derive(Clone, Debug)]
pub struct RecordRow {
    pub source_id: String,
    pub source_name: String,
    pub metric: String,
    pub record_date: String,
    pub measured_at_ms: Option<i64>,
    pub value_scaled: i64,
    pub original_value: String,
    pub original_unit: String,
}

// ── 存储层 ──────────────────────────────────────────────────────

#[derive(Clone)]
pub struct Health {
    path: PathBuf,
}

type HealthResult<T> = Result<T, String>;

const STORAGE_ERROR: &str = "无法读写本机健康记录";

impl Health {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn open(&self) -> HealthResult<Connection> {
        let connection = Connection::open(&self.path).map_err(|_| STORAGE_ERROR)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|_| STORAGE_ERROR)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS health_record (
                 source_id          TEXT NOT NULL,
                 stream_key         TEXT NOT NULL DEFAULT '',
                 source_record_key  TEXT NOT NULL,
                 source_kind        TEXT NOT NULL,
                 source_name        TEXT NOT NULL,
                 metric             TEXT NOT NULL,
                 record_date        TEXT NOT NULL,
                 measured_at_ms     INTEGER,
                 received_at_ms     INTEGER NOT NULL,
                 value_scaled       INTEGER NOT NULL,
                 original_value     TEXT NOT NULL,
                 original_unit      TEXT NOT NULL,
                 measurement_key    TEXT,
                 pending            INTEGER NOT NULL DEFAULT 1
                     CHECK (pending IN (0, 1)),
                 PRIMARY KEY (source_id, stream_key, source_record_key)
             );",
            )
            .map_err(|_| STORAGE_ERROR)?;
        device::ensure_table(&connection)?;
        // 迁移旧表
        self.migrate_steps(&connection)?;
        Ok(connection)
    }

    /// 将旧 health_steps 迁移到 health_record。
    fn migrate_steps(&self, connection: &Connection) -> HealthResult<()> {
        let has_steps: bool = connection
            .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='health_steps'")
            .map_err(|_| STORAGE_ERROR)?
            .exists([])
            .map_err(|_| STORAGE_ERROR)?;
        if !has_steps {
            return Ok(());
        }
        let migrated: i64 = connection
            .query_row(
                "SELECT count(*) FROM health_record WHERE metric = 'steps'",
                [],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE_ERROR)?;
        if migrated > 0 {
            // 已迁移过，删除旧表
            connection
                .execute_batch("DROP TABLE health_steps")
                .map_err(|_| STORAGE_ERROR)?;
            return Ok(());
        }
        // 迁移数据
        connection
            .execute_batch(
                "INSERT OR IGNORE INTO health_record
                 (source_id, stream_key, source_record_key, source_kind, source_name,
                  metric, record_date, measured_at_ms, received_at_ms,
                  value_scaled, original_value, original_unit, pending)
                 SELECT
                     source_id, '', date, 'huawei_health', '华为运动健康',
                     'steps', date, NULL,
                     CAST((julianday(date) - 2440587.5) * 86400000 AS INTEGER),
                     steps, CAST(steps AS TEXT), '步', pending
                 FROM health_steps;",
            )
            .map_err(|_| STORAGE_ERROR)?;
        connection
            .execute_batch("DROP TABLE health_steps")
            .map_err(|_| STORAGE_ERROR)?;
        Ok(())
    }

    // ── 通用写入 ────────────────────────────────────────────────

    /// 写入多条记录。同一来源键相同内容返回 0。
    pub fn write_records(&self, entries: &[RecordEntry]) -> HealthResult<u32> {
        if entries.is_empty() {
            return Ok(0);
        }
        let mut connection = self.open()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        let mut changed = 0u32;
        for entry in entries {
            let date_str = entry.record_date.format("%Y-%m-%d").to_string();
            let existing = transaction
                .query_row(
                    "SELECT value_scaled, original_value FROM health_record
                     WHERE source_id = ?1 AND stream_key = ?2 AND source_record_key = ?3",
                    params![
                        entry.key.source_id,
                        entry.key.stream_key,
                        entry.key.source_record_key
                    ],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )
                .ok();
            if let Some((val, orig)) = existing {
                if val == entry.value_scaled && orig == entry.original_value {
                    continue;
                }
            }
            transaction
                .execute(
                    "INSERT INTO health_record
                     (source_id, stream_key, source_record_key,
                      source_kind, source_name, metric, record_date,
                      measured_at_ms, received_at_ms, value_scaled,
                      original_value, original_unit, measurement_key, pending)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1)
                     ON CONFLICT (source_id, stream_key, source_record_key) DO UPDATE SET
                         metric = excluded.metric,
                         record_date = excluded.record_date,
                         measured_at_ms = excluded.measured_at_ms,
                         value_scaled = excluded.value_scaled,
                         original_value = excluded.original_value,
                         original_unit = excluded.original_unit,
                         measurement_key = excluded.measurement_key,
                         pending = 1
                     WHERE health_record.value_scaled <> excluded.value_scaled
                        OR health_record.original_value <> excluded.original_value
                        OR health_record.record_date <> excluded.record_date",
                    params![
                        entry.key.source_id,
                        entry.key.stream_key,
                        entry.key.source_record_key,
                        entry.source_kind.as_str(),
                        entry.source_name,
                        entry.metric.as_str(),
                        date_str,
                        entry.measured_at_ms,
                        entry.received_at_ms,
                        entry.value_scaled,
                        entry.original_value,
                        entry.original_unit,
                        entry.measurement_key,
                    ],
                )
                .map_err(|_| STORAGE_ERROR)?;
            changed += 1;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR)?;
        Ok(changed)
    }

    /// 按指标和日期范围查询记录。from/to 包含首尾，省略不限。按日期和测量时间倒序。
    pub fn query(
        &self,
        metric: Option<Metric>,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        limit: Option<u32>,
    ) -> HealthResult<Vec<RecordRow>> {
        if let (Some(from), Some(to)) = (&from, &to) {
            if from > to {
                return Err("日期范围无效".into());
            }
        }
        let mut connection = self.open()?;
        let snapshot = connection.transaction().map_err(|_| STORAGE_ERROR)?;
        let mut sql = String::from(
            "SELECT source_id, source_name, metric, record_date,
                    measured_at_ms, value_scaled, original_value, original_unit
             FROM health_record WHERE 1=1",
        );
        let mut params_vec: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        if let Some(ref m) = metric {
            sql.push_str(" AND metric = ?");
            params_vec.push(Box::new(m.as_str().to_owned()));
        }
        if let Some(ref from) = from {
            sql.push_str(" AND record_date >= ?");
            params_vec.push(Box::new(from.format("%Y-%m-%d").to_string()));
        }
        if let Some(ref to) = to {
            sql.push_str(" AND record_date <= ?");
            params_vec.push(Box::new(to.format("%Y-%m-%d").to_string()));
        }
        sql.push_str(" ORDER BY record_date DESC, measured_at_ms DESC, source_id");
        if let Some(limit) = limit {
            sql.push_str(&format!(" LIMIT {}", limit));
        }
        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            params_vec.iter().map(|p| p.as_ref()).collect();
        let mut statement = snapshot.prepare(&sql).map_err(|_| STORAGE_ERROR)?;
        let records = statement
            .query_map(param_refs.as_slice(), |row| {
                Ok(RecordRow {
                    source_id: row.get(0)?,
                    source_name: row.get(1)?,
                    metric: row.get(2)?,
                    record_date: row.get(3)?,
                    measured_at_ms: row.get(4)?,
                    value_scaled: row.get(5)?,
                    original_value: row.get(6)?,
                    original_unit: row.get(7)?,
                })
            })
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        Ok(records)
    }

    /// 待同步条数（按指标）。
    pub fn pending_count(&self) -> HealthResult<u32> {
        let connection = self.open()?;
        connection
            .query_row(
                "SELECT count(*) FROM health_record WHERE pending = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE_ERROR.to_owned())
    }

    // ── 华为步数导入（兼容方法，内部使用 write_records） ──────

    /// 华为日汇总以来源和日期标识。重复导入相同值时保留原同步状态。
    pub fn write(&self, huawei_open_id: &str, totals: Vec<HealthStepTotal>) -> HealthResult<u32> {
        if huawei_open_id.is_empty() || huawei_open_id.len() > 512 {
            return Err("无法识别当前华为账号".into());
        }
        let source_id = format!(
            "huawei_health:{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(huawei_open_id.as_bytes()))
        );
        let mut dates = BTreeSet::new();
        for total in &totals {
            let date = NaiveDate::parse_from_str(&total.date, "%Y-%m-%d").ok();
            if !date.is_some_and(|date| total.date.len() == 10 && date.to_string() == total.date)
                || !dates.insert(&total.date)
            {
                return Err("步数记录的日期无效或重复".into());
            }
        }
        // 用 now 近似 received_at —— 华为数据没有精确接收时间
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let entries: Vec<RecordEntry> = totals
            .into_iter()
            .map(|total| {
                let date = NaiveDate::parse_from_str(&total.date, "%Y-%m-%d").unwrap();
                RecordEntry {
                    key: RecordKey {
                        source_id: source_id.clone(),
                        stream_key: String::new(),
                        source_record_key: total.date.clone(),
                    },
                    source_kind: SourceKind::HuaweiHealth,
                    source_name: "华为运动健康".into(),
                    metric: Metric::Steps,
                    record_date: date,
                    measured_at_ms: None,
                    received_at_ms: now_ms,
                    value_scaled: total.steps as i64,
                    original_value: total.steps.to_string(),
                    original_unit: "步".into(),
                    measurement_key: None,
                }
            })
            .collect();
        self.write_records(&entries)
    }

    /// 读取步数历史（兼容方法）。
    pub fn step_history(&self) -> HealthResult<HealthStepHistory> {
        let mut connection = self.open()?;
        let snapshot = connection.transaction().map_err(|_| STORAGE_ERROR)?;
        let pending: u32 = snapshot
            .query_row(
                "SELECT count(*) FROM health_record WHERE pending = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE_ERROR)?;
        let mut statement = snapshot
            .prepare(
                "SELECT source_id, record_date, value_scaled
                 FROM health_record
                 WHERE metric = 'steps'
                 ORDER BY record_date DESC, source_id
                 LIMIT 30",
            )
            .map_err(|_| STORAGE_ERROR)?;
        let records = statement
            .query_map([], |row| {
                Ok(HealthStepRecord {
                    source_id: row.get(0)?,
                    date: row.get(1)?,
                    steps: row.get::<_, i64>(2)? as u32,
                })
            })
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        Ok(HealthStepHistory { records, pending })
    }
}
