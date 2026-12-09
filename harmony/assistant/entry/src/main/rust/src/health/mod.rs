use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Local, NaiveDate};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    time::Duration,
};

pub mod device;
mod diary;
pub mod protocol;
pub mod scan;

pub use device::{
    DeviceRecord, DeviceRegistration, DeviceSession, detect_device_type, device_transport,
};
pub use diary::{DiarySyncProgress, DiarySyncSummary};
pub use protocol::{DeviceTransport, Reading, SessionAction};
pub use scan::{BleAdvertisement, DeviceScan, DiscoveredDevice};

// ── NAPI 导出：步数专用（华为导入兼容） ────────────────────────────

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct HealthStepTotal {
    pub date: String,
    pub steps: u32,
}

// ── 核心类型 ────────────────────────────────────────────────────

/// 来源三元组，唯一标识一条记录。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecordKey {
    pub source_id: String,
    pub stream_key: String,
    pub source_record_key: String,
}

/// 可存库的指标枚举。类型同时固定显示单位、时间粒度与趋势算法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi)]
pub enum Metric {
    Steps,
    SleepDuration,
    BodyWeight,
    BloodGlucose,
    UricAcid,
    ActiveEnergy,
}

impl Metric {
    /// 全部指标，按声明序。
    pub fn all() -> [Metric; 6] {
        [
            Metric::Steps,
            Metric::SleepDuration,
            Metric::BodyWeight,
            Metric::BloodGlucose,
            Metric::UricAcid,
            Metric::ActiveEnergy,
        ]
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Metric::Steps => "steps",
            Metric::SleepDuration => "sleep_duration",
            Metric::BodyWeight => "body_weight",
            Metric::BloodGlucose => "blood_glucose",
            Metric::UricAcid => "uric_acid",
            Metric::ActiveEnergy => "active_energy",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "steps" => Some(Metric::Steps),
            "sleep_duration" => Some(Metric::SleepDuration),
            "body_weight" => Some(Metric::BodyWeight),
            "blood_glucose" => Some(Metric::BloodGlucose),
            "uric_acid" => Some(Metric::UricAcid),
            "active_energy" => Some(Metric::ActiveEnergy),
            _ => None,
        }
    }

    /// value_scaled 的存储单位。
    pub fn scaled_unit(&self) -> &'static str {
        match self {
            Metric::Steps => "步",
            Metric::SleepDuration => "毫秒",
            Metric::BodyWeight => "g",
            Metric::BloodGlucose => "0.001 mmol/L",
            Metric::UricAcid => "µmol/L",
            Metric::ActiveEnergy => "cal",
        }
    }

    /// 显示单位，随类型固定，查询返回值已按此换算。
    pub fn unit(&self) -> &'static str {
        match self {
            Metric::Steps => "步",
            Metric::SleepDuration => "分钟",
            Metric::BodyWeight => "kg",
            Metric::BloodGlucose => "mmol/L",
            Metric::UricAcid => "µmol/L",
            Metric::ActiveEnergy => "kcal",
        }
    }

    /// 时间粒度，随类型固定。
    pub fn granularity(&self) -> TimeGranularity {
        match self {
            Metric::Steps | Metric::SleepDuration | Metric::ActiveEnergy => TimeGranularity::Day,
            Metric::BodyWeight | Metric::BloodGlucose | Metric::UricAcid => {
                TimeGranularity::Instant
            }
        }
    }

    /// 该指标的趋势算法与阈值，见 docs/health.org「趋势计算」。
    pub fn trend_algorithm(&self) -> TrendAlgorithm {
        match self {
            // 天指标：近 7 天日均对比前 7 天日均，相对变化 5% 起判。
            Metric::Steps | Metric::SleepDuration | Metric::ActiveEnergy => {
                TrendAlgorithm::PeriodAverage {
                    window_days: 7,
                    threshold: 0.05,
                }
            }
            // 体重日噪声约 0.35%，1% 阈值滤掉单日波动。
            Metric::BodyWeight => TrendAlgorithm::LastTwo { threshold: 0.01 },
            // 测量误差与生理波动大，10% 以下的箭头没有信息量。
            Metric::BloodGlucose | Metric::UricAcid => TrendAlgorithm::LastTwo { threshold: 0.10 },
        }
    }

    /// value_scaled 换算为固定显示单位的数值。
    fn display_value(&self, value_scaled: i64) -> f64 {
        match self {
            Metric::Steps | Metric::UricAcid => value_scaled as f64,
            Metric::SleepDuration => value_scaled as f64 / 60_000.0,
            Metric::BodyWeight | Metric::BloodGlucose | Metric::ActiveEnergy => {
                value_scaled as f64 / 1_000.0
            }
        }
    }
}

/// 时间粒度，由指标类型固定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeGranularity {
    /// 按天指标，采集时间到天。
    Day,
    /// 测量指标，采集时间到时间。
    Instant,
}

/// 趋势方向。只表示升降，不带好坏语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi)]
pub enum TrendDirection {
    Up,
    Down,
    Flat,
}

/// 趋势算法，由指标类型固定。内部定义，不跨 NAPI。
#[derive(Clone, Copy, Debug)]
pub enum TrendAlgorithm {
    /// 近 window_days 天日均 vs 前 window_days 天日均，
    /// 相对变化 ≥ threshold 记为变化。
    PeriodAverage { window_days: u32, threshold: f64 },
    /// 最新一条 vs 上一条，相对变化 ≥ threshold 记为变化。
    LastTwo { threshold: f64 },
}

/// 一个指标的趋势结果。
#[derive(Clone, Copy, Debug)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct MetricTrend {
    pub metric: Metric,
    /// None = 记录不足，展示层标「记录不足」、不画箭头。
    pub direction: Option<TrendDirection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi)]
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

/// 统一数据来源。显示名在页面层定义，Rust 记录不携带显示名。
#[derive(Clone, Debug)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct Source {
    pub kind: SourceKind,
    /// 来源唯一标识：平台账号指纹或设备稳定身份，只代表实例，不用于显示。
    pub id: String,
    /// 设备类型键，仅设备来源有值；图标与显示名等平台资源由页面按类型键映射。
    pub device_type: Option<String>,
}

/// 统一健康记录，查询返回行。
#[derive(Clone, Debug)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct MetricRecord {
    pub metric: Metric,
    /// 按类型固定单位换算后的数值。
    pub value: f64,
    pub source: Source,
    /// 采集日期，YYYY-MM-DD。
    pub date: String,
    /// 测量时刻（UTC 毫秒）；按天指标恒为 None，设备未提供时也为 None。
    pub measured_at_ms: Option<i64>,
    /// 首次接收时间（UTC 毫秒）；测量时刻缺失时的显示兜底与行排序依据。
    pub received_at_ms: i64,
    /// 是否待同步到电脑。
    pub pending: bool,
}

/// 查询条件。字段省略即不限。Rust 内部类型，跨 NAPI 时由绑定层转换日期。
#[derive(Clone, Debug, Default)]
pub struct RecordQuery {
    pub metric: Option<Metric>,
    /// 起始日期（含）。
    pub from: Option<NaiveDate>,
    /// 结束日期（含）。
    pub to: Option<NaiveDate>,
    /// 每个指标各自的返回上限；首页取 1，省略不限。
    pub per_metric_limit: Option<u32>,
}

// ── 存储层 ──────────────────────────────────────────────────────

#[derive(Clone)]
pub struct Health {
    path: PathBuf,
    diary_sync: Option<tokio::sync::mpsc::Sender<diary::SyncRequest>>,
}

type HealthResult<T> = Result<T, String>;

const STORAGE_ERROR: &str = "无法读写本机健康记录";

impl Health {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            diary_sync: None,
        }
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
                 measured_local_time TEXT,
                 received_at_ms     INTEGER NOT NULL,
                 value_scaled       INTEGER NOT NULL,
                 original_value     TEXT NOT NULL,
                 original_unit      TEXT NOT NULL,
                 measurement_key    TEXT,
                 pending            INTEGER NOT NULL DEFAULT 1
                     CHECK (pending IN (0, 1)),
                 PRIMARY KEY (source_id, stream_key, source_record_key)
             );
",
            )
            .map_err(|_| STORAGE_ERROR)?;
        device::ensure_table(&connection)?;
        diary::ensure_local_time_column(&connection)?;
        // 迁移旧表
        self.migrate_steps(&connection)?;
        self.open_diary_tables(&connection)?;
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
            let local_time = entry
                .measured_at_ms
                .and_then(DateTime::from_timestamp_millis)
                .map(|time| time.with_timezone(&Local).format("%T").to_string());
            let affected = transaction
                .execute(
                    "INSERT INTO health_record
                     (source_id, stream_key, source_record_key,
                      source_kind, source_name, metric, record_date,
                      measured_at_ms, measured_local_time, received_at_ms, value_scaled,
                      original_value, original_unit, measurement_key, pending)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 1)
                     ON CONFLICT (source_id, stream_key, source_record_key) DO UPDATE SET
                         metric = excluded.metric,
                         record_date = excluded.record_date,
                         measured_at_ms = excluded.measured_at_ms,
                         measured_local_time = excluded.measured_local_time,
                         value_scaled = excluded.value_scaled,
                         original_value = excluded.original_value,
                         original_unit = excluded.original_unit,
                         measurement_key = excluded.measurement_key,
                         pending = 1
                     WHERE health_record.value_scaled <> excluded.value_scaled
                        OR health_record.original_value <> excluded.original_value
                        OR health_record.record_date <> excluded.record_date
                        OR health_record.measured_at_ms IS NOT excluded.measured_at_ms
                        OR health_record.measured_local_time IS NULL AND excluded.measured_local_time IS NOT NULL
                        OR health_record.original_unit <> excluded.original_unit",
                    params![
                        entry.key.source_id,
                        entry.key.stream_key,
                        entry.key.source_record_key,
                        entry.source_kind.as_str(),
                        entry.source_name,
                        entry.metric.as_str(),
                        date_str,
                        entry.measured_at_ms,
                        local_time,
                        entry.received_at_ms,
                        entry.value_scaled,
                        entry.original_value,
                        entry.original_unit,
                        entry.measurement_key,
                    ],
                )
                .map_err(|_| STORAGE_ERROR)?;
            changed += affected as u32;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR)?;
        Ok(changed)
    }

    /// 唯一记录读取接口。按指标分组返回（枚举声明序），
    /// 组内按日期、测量时刻、接收时间倒序。from/to 包含首尾，省略不限。
    pub fn query(&self, query: RecordQuery) -> HealthResult<Vec<MetricRecord>> {
        if let (Some(from), Some(to)) = (&query.from, &query.to) {
            if from > to {
                return Err("日期范围无效".into());
            }
        }
        let metrics: Vec<Metric> = match query.metric {
            Some(metric) => vec![metric],
            None => Metric::all().to_vec(),
        };
        let mut connection = self.open()?;
        let snapshot = connection.transaction().map_err(|_| STORAGE_ERROR)?;
        // 设备来源的 source_id 是不可逆的身份摘要，查询时按档案还原稳定身份
        // 与设备类型：id 代表实例，type 供页面映射显示名
        let devices: Vec<(String, String)> = snapshot
            .prepare("SELECT stable_id, device_type FROM health_device")
            .map_err(|_| STORAGE_ERROR)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        let device_sources: HashMap<String, (String, String)> = devices
            .into_iter()
            .map(|(stable_id, device_type)| {
                (
                    device::device_source_id(&stable_id),
                    (stable_id, device_type),
                )
            })
            .collect();
        let mut records = Vec::new();
        for metric in metrics {
            let mut sql = String::from(
                "SELECT source_id, source_kind, record_date,
                        measured_at_ms, received_at_ms, value_scaled, pending, device_type
                 FROM health_readings WHERE metric = ?",
            );
            let mut params_vec: Vec<Box<dyn rusqlite::types::ToSql>> =
                vec![Box::new(metric.as_str().to_owned())];
            if let Some(from) = &query.from {
                sql.push_str(" AND record_date >= ?");
                params_vec.push(Box::new(from.format("%Y-%m-%d").to_string()));
            }
            if let Some(to) = &query.to {
                sql.push_str(" AND record_date <= ?");
                params_vec.push(Box::new(to.format("%Y-%m-%d").to_string()));
            }
            sql.push_str(
                " ORDER BY record_date DESC, measured_at_ms DESC, received_at_ms DESC, source_id",
            );
            if let Some(limit) = query.per_metric_limit {
                sql.push_str(&format!(" LIMIT {limit}"));
            }
            let param_refs: Vec<&dyn rusqlite::types::ToSql> =
                params_vec.iter().map(|p| p.as_ref()).collect();
            let mut statement = snapshot.prepare(&sql).map_err(|_| STORAGE_ERROR)?;
            let rows = statement
                .query_map(param_refs.as_slice(), |row| {
                    let source_kind: String = row.get(1)?;
                    let value_scaled: i64 = row.get(5)?;
                    let source_id: String = row.get(0)?;
                    let (id, device_type) = match device_sources.get(&source_id) {
                        Some((stable_id, device_type)) => {
                            (stable_id.clone(), Some(device_type.clone()))
                        }
                        None => (source_id, row.get(7)?),
                    };
                    Ok(MetricRecord {
                        metric,
                        value: metric.display_value(value_scaled),
                        source: Source {
                            kind: SourceKind::from_str(&source_kind).unwrap_or(SourceKind::Manual),
                            id,
                            device_type,
                        },
                        date: row.get(2)?,
                        measured_at_ms: row.get(3)?,
                        received_at_ms: row.get(4)?,
                        pending: row.get::<_, i64>(6)? != 0,
                    })
                })
                .map_err(|_| STORAGE_ERROR)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| STORAGE_ERROR)?;
            records.extend(rows);
        }
        Ok(records)
    }

    /// 计算全部指标的当前趋势。算法与阈值由 Metric::trend_algorithm 固定。
    pub fn trends(&self) -> HealthResult<Vec<MetricTrend>> {
        let mut connection = self.open()?;
        let snapshot = connection.transaction().map_err(|_| STORAGE_ERROR)?;
        let mut trends = Vec::new();
        for metric in Metric::all() {
            let direction = match metric.trend_algorithm() {
                TrendAlgorithm::PeriodAverage {
                    window_days,
                    threshold,
                } => Self::period_average_trend(&snapshot, metric, window_days, threshold)?,
                TrendAlgorithm::LastTwo { threshold } => {
                    Self::last_two_trend(&snapshot, metric, threshold)?
                }
            };
            trends.push(MetricTrend { metric, direction });
        }
        Ok(trends)
    }

    /// 近窗日均对比前窗日均。以最新记录日期为终点，导入滞后不影响窗口对齐。
    fn period_average_trend(
        snapshot: &Transaction,
        metric: Metric,
        window_days: u32,
        threshold: f64,
    ) -> HealthResult<Option<TrendDirection>> {
        let end: Option<String> = snapshot
            .query_row(
                "SELECT max(record_date) FROM health_record WHERE metric = ?1",
                params![metric.as_str()],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE_ERROR)?;
        let Some(end) = end.and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok()) else {
            return Ok(None);
        };
        let window = i64::from(window_days);
        let first_from = end - chrono::Duration::days(window - 1);
        let second_to = end - chrono::Duration::days(window);
        let second_from = end - chrono::Duration::days(2 * window - 1);
        let (first_days, first_avg) = Self::window_average(snapshot, metric, first_from, end)?;
        let (second_days, second_avg) =
            Self::window_average(snapshot, metric, second_from, second_to)?;
        // 任一期有效记录不足 3 天，或前窗日均非正时无法比较。
        if first_days < 3 || second_days < 3 || second_avg <= 0.0 {
            return Ok(None);
        }
        let change = (first_avg - second_avg) / second_avg;
        Ok(Some(Self::direction_of(change, threshold)))
    }

    /// 窗口内的有效记录天数与记录均值。
    fn window_average(
        snapshot: &Transaction,
        metric: Metric,
        from: NaiveDate,
        to: NaiveDate,
    ) -> HealthResult<(i64, f64)> {
        snapshot
            .query_row(
                "SELECT count(DISTINCT record_date), coalesce(avg(value_scaled), 0)
                 FROM health_readings
                 WHERE metric = ?1 AND record_date >= ?2 AND record_date <= ?3",
                params![
                    metric.as_str(),
                    from.format("%Y-%m-%d").to_string(),
                    to.format("%Y-%m-%d").to_string()
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|_| STORAGE_ERROR.to_owned())
    }

    /// 最新一条对比上一条。不足两条或上一条为 0 时无法比较。
    fn last_two_trend(
        snapshot: &Transaction,
        metric: Metric,
        threshold: f64,
    ) -> HealthResult<Option<TrendDirection>> {
        let mut statement = snapshot
            .prepare(
                "SELECT value_scaled FROM health_readings
                 WHERE metric = ?1
                 ORDER BY record_date DESC, measured_at_ms DESC, received_at_ms DESC, source_id
                 LIMIT 2",
            )
            .map_err(|_| STORAGE_ERROR)?;
        let values = statement
            .query_map(params![metric.as_str()], |row| row.get::<_, i64>(0))
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        if values.len() < 2 || values[1] == 0 {
            return Ok(None);
        }
        let change = (values[0] - values[1]) as f64 / (values[1].abs() as f64);
        Ok(Some(Self::direction_of(change, threshold)))
    }

    /// 相对变化按阈值判方向，阈值内为持平。
    fn direction_of(change: f64, threshold: f64) -> TrendDirection {
        if change >= threshold {
            TrendDirection::Up
        } else if change <= -threshold {
            TrendDirection::Down
        } else {
            TrendDirection::Flat
        }
    }

    /// 待同步条数（按指标）。
    pub fn pending_count(&self) -> HealthResult<u32> {
        let connection = self.open()?;
        connection
            .query_row(
                "SELECT count(*) FROM health_readings WHERE pending = 1",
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
}
