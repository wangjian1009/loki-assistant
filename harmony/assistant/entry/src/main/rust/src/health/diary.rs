//! 手机按电脑的写入回执筛选变化，电脑按日记行身份幂等写入。

use std::{collections::BTreeMap, sync::Arc};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Local};
use http::Method;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
    task::spawn_blocking,
};

use super::{Health, HealthResult, Metric, STORAGE_ERROR, device::device_source_id};
use crate::{
    network::{BindingState, Network, ResponsError, ServiceRequest, ServiceState},
    service_proxy::ServiceProxy,
};
use sha2::{Digest, Sha256};

type ProgressObserver = Box<dyn Fn(DiarySyncProgress) + Send + Sync>;

pub(super) struct SyncRequest {
    full: bool,
    progress: ProgressObserver,
    reply: oneshot::Sender<HealthResult<DiarySyncSummary>>,
}

#[derive(Clone, Copy)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi)]
pub enum DiarySyncPhase {
    Checking,
    Downloading,
    Uploading,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct DiarySyncProgress {
    pub phase: DiarySyncPhase,
    pub completed: u32,
    pub total: u32,
    pub date: Option<String>,
    pub time: Option<String>,
    pub metric: Option<Metric>,
    pub records: u32,
}

#[derive(Default)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct DiarySyncSummary {
    pub uploaded: u32,
    pub added: u32,
    pub requests: u32,
}

#[derive(Serialize)]
struct Batch<'a> {
    measurements: &'a [Measurement],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Measurement {
    pub(super) metric: String,
    pub(super) time: String,
    pub(super) value: String,
    pub(super) device_type: String,
    pub(super) device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) base: Option<Base>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Base {
    value: Option<String>,
}

fn fingerprint(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

fn read_measurement_day(date: &str) -> String {
    format!("{MEASUREMENT_DAYS}/{date}")
}

#[derive(Deserialize)]
struct Day {
    date: String,
    measurements: Vec<Measurement>,
}

#[derive(Deserialize)]
struct DayList {
    days: Vec<DayDate>,
}

#[derive(Deserialize)]
struct DayDate {
    date: String,
}

const MEASUREMENT_DAYS: &str = "/health/measurements/days";
#[derive(Deserialize)]
struct Receipt {
    changed: usize,
}

impl DiarySyncProgress {
    fn batch(
        phase: DiarySyncPhase,
        completed: usize,
        total: usize,
        date: &str,
        rows: &[Measurement],
    ) -> Self {
        let row = rows.first();
        Self {
            phase,
            completed: completed as u32,
            total: total as u32,
            date: Some(date.to_owned()),
            time: row
                .filter(|row| !row.time.is_empty())
                .map(|row| row.time.clone()),
            metric: row.and_then(|row| Metric::from_str(&row.metric)),
            records: rows.len() as u32,
        }
    }
}

impl Health {
    pub(crate) fn with_diary_sync(
        mut self,
        network: Arc<Network>,
        proxy: Arc<ServiceProxy>,
        executor: &Handle,
    ) -> Self {
        let (sender, mut requests) = mpsc::channel::<SyncRequest>(1);
        let store = self.clone();
        executor.spawn(async move {
            while let Some(request) = requests.recv().await {
                let result = store
                    .sync_selected(&network, &proxy, request.full, &request.progress)
                    .await;
                let _ = request.reply.send(result);
            }
        });
        self.diary_sync = Some(sender);
        self
    }

    /// 与当前绑定电脑同步测量，报告传输进度并返回本次统计。
    pub async fn sync_diary(
        &self,
        full: bool,
        progress: impl Fn(DiarySyncProgress) + Send + Sync + 'static,
    ) -> HealthResult<DiarySyncSummary> {
        let sender = self.diary_sync.as_ref().ok_or("日记同步不可用")?;
        let (reply, result) = oneshot::channel();
        sender
            .try_send(SyncRequest {
                full,
                progress: Box::new(progress),
                reply,
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => "日记同步正在进行",
                mpsc::error::TrySendError::Closed(_) => "日记同步不可用",
            })?;
        result.await.map_err(|_| "日记同步已中止".to_owned())?
    }

    async fn sync_selected(
        &self,
        network: &Network,
        proxy: &ServiceProxy,
        full: bool,
        progress: &ProgressObserver,
    ) -> HealthResult<DiarySyncSummary> {
        let target = network.service().ok_or("请先选择已绑定的电脑")?;
        if !matches!(target.binding, BindingState::Bound { .. }) {
            return Err("请先绑定电脑".into());
        }
        let store = self.clone();
        let endpoint = target.endpoint_id.clone();
        let initialized = spawn_blocking(move || store.has_synced_diary(&endpoint))
            .await
            .map_err(|_| STORAGE_ERROR)??;
        let range = if full || !initialized {
            None
        } else {
            let today = Local::now().date_naive();
            Some((
                (today - chrono::Days::new(6)).to_string(),
                today.to_string(),
            ))
        };
        let mut summary = DiarySyncSummary::default();
        for _ in 0..2 {
            let retry = self
                .sync_round(&target, proxy, &range, progress, &mut summary)
                .await?;
            if !retry {
                return Ok(summary);
            }
        }
        Err("电脑日记仍在修改，请稍后再次同步".into())
    }

    async fn sync_round(
        &self,
        target: &ServiceState,
        proxy: &ServiceProxy,
        range: &Option<(String, String)>,
        progress: &ProgressObserver,
        summary: &mut DiarySyncSummary,
    ) -> HealthResult<bool> {
        progress(DiarySyncProgress {
            phase: DiarySyncPhase::Checking,
            completed: 0,
            total: 0,
            date: None,
            time: None,
            metric: None,
            records: 0,
        });
        let endpoint = target.endpoint_id.clone();
        summary.requests += 1;
        let manifest = proxy
            .request::<DayList>(target.generation, ServiceRequest::get(MEASUREMENT_DAYS))
            .await
            .map_err(|error| error.to_string())?
            .data;
        let download_days: Vec<_> = manifest
            .days
            .into_iter()
            .filter(|entry| {
                range
                    .as_ref()
                    .is_none_or(|(from, to)| from <= &entry.date && &entry.date <= to)
            })
            .collect();
        let mut days = Vec::new();
        let download_total = download_days.len();
        if let Some(first) = download_days.first() {
            progress(DiarySyncProgress::batch(
                DiarySyncPhase::Downloading,
                0,
                download_total,
                &first.date,
                &[],
            ));
        }
        for (index, entry) in download_days.into_iter().enumerate() {
            summary.requests += 1;
            let day = proxy
                .request::<Day>(
                    target.generation,
                    ServiceRequest::get(read_measurement_day(&entry.date)),
                )
                .await
                .map_err(|error| error.to_string())?
                .data;
            if day.date != entry.date {
                return Err("电脑返回了其他日期的测量".into());
            }
            progress(DiarySyncProgress::batch(
                DiarySyncPhase::Downloading,
                index + 1,
                download_total,
                &day.date,
                &day.measurements,
            ));
            days.push(day);
        }
        let store = self.clone();
        let snapshot_endpoint = endpoint.clone();
        let scope = range.clone();
        let (batches, added) =
            spawn_blocking(move || store.merge_diary(&snapshot_endpoint, days, scope.as_ref()))
                .await
                .map_err(|_| STORAGE_ERROR)??;
        summary.added += added;
        let upload_total = batches.len();
        for (index, (date, measurements)) in batches.into_iter().enumerate() {
            progress(DiarySyncProgress::batch(
                DiarySyncPhase::Uploading,
                index,
                upload_total,
                &date,
                &measurements,
            ));
            let body = serde_json::to_value(Batch {
                measurements: &measurements,
            })
            .map_err(|_| "无法编码健康测量")?;
            summary.requests += 1;
            let response = proxy
                .request::<Receipt>(
                    target.generation,
                    ServiceRequest {
                        method: Method::PATCH,
                        path: read_measurement_day(&date),
                        query: vec![],
                        headers: vec![],
                        body: Some(body),
                    },
                )
                .await;
            let response = match response {
                Ok(response) => response,
                Err(ResponsError::Services(error)) if error.code == "health-daily-conflict" => {
                    return Ok(true);
                }
                Err(error) => return Err(error.to_string()),
            };
            if response.data.changed > measurements.len() {
                return Err("电脑返回了无效的健康同步回执".into());
            }
            let count = measurements.len() as u32;
            let store = self.clone();
            let endpoint = endpoint.clone();
            spawn_blocking(move || store.confirm_diary(&endpoint, &date, &measurements))
                .await
                .map_err(|_| STORAGE_ERROR)??;
            summary.uploaded += count;
        }
        Ok(false)
    }

    fn has_synced_diary(&self, endpoint: &str) -> HealthResult<bool> {
        self.open()?
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM health_measurement WHERE synced_endpoint = ?1)",
                [endpoint],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE_ERROR.to_owned())
    }

    fn merge_diary(
        &self,
        endpoint: &str,
        days: Vec<Day>,
        range: Option<&(String, String)>,
    ) -> HealthResult<(BTreeMap<String, Vec<Measurement>>, u32)> {
        let mut connection = self.open()?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        let from = range.map(|(from, _)| from.as_str());
        let to = range.map(|(_, to)| to.as_str());
        let mut remote_rows = BTreeMap::new();
        for day in days {
            if range.is_some_and(|(from, to)| &day.date < from || &day.date > to) {
                continue;
            }
            for row in day.measurements {
                remote_rows.insert(measurement_key(&day.date, &row), row);
            }
        }

        let locals = {
            let mut query = transaction
                .prepare(
                    "SELECT date, metric, time, device_type, device_id, value, device_name,
                        sync_pending, synced_endpoint
                   FROM health_measurement
                  WHERE metric <> 'sleep_duration'
                    AND (?1 IS NULL OR date >= ?1) AND (?2 IS NULL OR date <= ?2)
                  ORDER BY date, time, metric, device_type, device_id",
                )
                .map_err(|_| STORAGE_ERROR)?;
            query
                .query_map(params![from, to], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        Measurement {
                            metric: row.get(1)?,
                            time: row.get(2)?,
                            device_type: row.get(3)?,
                            device_id: row.get(4)?,
                            value: row.get(5)?,
                            device_name: row.get(6)?,
                            base: None,
                        },
                        row.get::<_, bool>(7)?,
                        row.get::<_, Option<String>>(8)?,
                    ))
                })
                .map_err(|_| STORAGE_ERROR)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| STORAGE_ERROR)?
        };
        let mut batches = BTreeMap::<String, Vec<Measurement>>::new();
        for (date, mut row, pending, synced_endpoint) in locals {
            let known = synced_endpoint.as_deref() == Some(endpoint);
            let remote = remote_rows.remove(&measurement_key(&date, &row));
            match remote {
                Some(remote) if remote.value == row.value => {
                    mark_synced(&transaction, endpoint, &date, &row)?;
                }
                Some(remote) if !pending => {
                    store_measurement(&transaction, &date, &remote)?;
                    mark_synced(&transaction, endpoint, &date, &remote)?;
                }
                None if known && !pending => {
                    transaction
                        .execute(
                            "DELETE FROM health_measurement WHERE date = ?1 AND metric = ?2
                           AND time = ?3 AND device_type = ?4 AND device_id = ?5",
                            params![date, row.metric, row.time, row.device_type, row.device_id],
                        )
                        .map_err(|_| STORAGE_ERROR)?;
                }
                remote => {
                    row.base = Some(Base {
                        value: remote.map(|row| row.value),
                    });
                    batches.entry(date).or_default().push(row);
                }
            }
        }
        let mut added = 0;
        for ((date, ..), row) in remote_rows {
            added += store_measurement(&transaction, &date, &row)?;
            mark_synced(&transaction, endpoint, &date, &row)?;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR)?;
        Ok((batches, added))
    }

    fn confirm_diary(
        &self,
        endpoint: &str,
        date: &str,
        measurements: &[Measurement],
    ) -> HealthResult<()> {
        let mut connection = self.open()?;
        let transaction = connection.transaction().map_err(|_| STORAGE_ERROR)?;
        for measurement in measurements {
            mark_synced(&transaction, endpoint, date, measurement)?;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR.to_owned())
    }
}

fn measurement_key(date: &str, row: &Measurement) -> (String, String, String, String, String) {
    (
        date.into(),
        row.metric.clone(),
        row.time.clone(),
        row.device_type.clone(),
        row.device_id.clone(),
    )
}

fn mark_synced(
    connection: &Connection,
    endpoint: &str,
    date: &str,
    row: &Measurement,
) -> HealthResult<()> {
    connection
        .execute(
            "UPDATE health_measurement SET sync_pending = 0, synced_endpoint = ?7
          WHERE date = ?1 AND metric = ?2 AND time = ?3 AND device_type = ?4
            AND device_id = ?5 AND value = ?6",
            params![
                date,
                row.metric,
                row.time,
                row.device_type,
                row.device_id,
                row.value,
                endpoint
            ],
        )
        .map_err(|_| STORAGE_ERROR)?;
    Ok(())
}

fn stored_value(
    connection: &Connection,
    date: &str,
    row: &Measurement,
) -> HealthResult<Option<String>> {
    connection
        .query_row(
            "SELECT value FROM health_measurement WHERE date = ?1 AND metric = ?2
                      AND time = ?3 AND device_type = ?4 AND device_id = ?5",
            params![date, row.metric, row.time, row.device_type, row.device_id],
            |data| data.get(0),
        )
        .optional()
        .map_err(|_| STORAGE_ERROR.to_owned())
}

pub(super) fn store_measurement(
    connection: &Connection,
    date: &str,
    row: &Measurement,
) -> HealthResult<u32> {
    connection.execute(
        "INSERT INTO health_measurement (date, metric, time, device_type, device_id, value, device_name)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (date, metric, time, device_type, device_id)
         DO UPDATE SET value = excluded.value, device_name = coalesce(excluded.device_name, health_measurement.device_name), sync_pending = 1
         WHERE health_measurement.value IS NOT excluded.value",
        params![date, row.metric, row.time, row.device_type, row.device_id, row.value, row.device_name],
    ).map(|count| count as u32).map_err(|_| STORAGE_ERROR.to_owned())
}

impl Health {
    pub(super) fn open_diary_tables(&self, connection: &Connection) -> HealthResult<()> {
        let state_path = self.path.with_extension("sync.db");
        connection
            .execute(
                "ATTACH DATABASE ?1 AS sync_state",
                params![state_path.to_str().ok_or(STORAGE_ERROR)?],
            )
            .map_err(|_| STORAGE_ERROR)?;
        connection
            .create_scalar_function(
                "health_fingerprint",
                1,
                rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
                |context| Ok(fingerprint(&context.get::<String>(0)?)),
            )
            .map_err(|_| STORAGE_ERROR)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS health_measurement (
                 date TEXT NOT NULL, metric TEXT NOT NULL, time TEXT NOT NULL,
                 device_type TEXT NOT NULL, device_id TEXT NOT NULL, value TEXT NOT NULL,
                 device_name TEXT,
                 sync_pending INTEGER NOT NULL DEFAULT 1 CHECK (sync_pending IN (0, 1)),
                 synced_endpoint TEXT,
                 PRIMARY KEY (date, metric, time, device_type, device_id)
             );
             CREATE TABLE IF NOT EXISTS sync_state.ble_observation (
                 date TEXT NOT NULL, metric TEXT NOT NULL, time TEXT NOT NULL,
                 device_type TEXT NOT NULL, device_id TEXT NOT NULL, fingerprint TEXT NOT NULL,
                 PRIMARY KEY (date, metric, time, device_type, device_id)
             );
             CREATE TEMP VIEW health_readings AS
             SELECT CASE WHEN device_id = '' THEN device_type ELSE device_id END AS source_id,
                    CASE device_type WHEN 'huawei_health' THEN 'huawei_health'
                         WHEN 'manual' THEN 'manual' ELSE 'ble_device' END AS source_kind,
                    metric, date AS record_date,
                    CASE WHEN time <> '' THEN unixepoch(date || ' ' || time, 'utc') * 1000 END AS measured_at_ms,
                    CASE WHEN time = '' THEN unixepoch(date, 'utc') * 1000
                         ELSE unixepoch(date || ' ' || time, 'utc') * 1000 END AS received_at_ms,
                    CAST(round(CAST(value AS REAL) * CASE
                         WHEN metric IN ('body_weight', 'blood_glucose', 'active_energy') THEN 1000
                         WHEN metric = 'sleep_duration' THEN 60000 ELSE 1 END) AS INTEGER) AS value_scaled,
                    sync_pending AS pending, device_type
               FROM health_measurement;",
            )
            .map_err(|_| STORAGE_ERROR)?;
        let upgrade_required: bool = connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM main.sqlite_master
                             WHERE name IN ('health_record', 'health_steps', 'health_diary_receipt'))
                 OR EXISTS (SELECT 1 FROM sync_state.sqlite_master
                             WHERE name IN ('health_receipt', 'health_day'))
                 OR EXISTS (SELECT 1 FROM pragma_table_info('ble_observation', 'sync_state') WHERE name = 'value')
                 OR NOT EXISTS (SELECT 1 FROM pragma_table_info('health_measurement') WHERE name = 'sync_pending')",
            [], |row| row.get(0),
        ).map_err(|_| STORAGE_ERROR)?;
        if upgrade_required {
            migrate_legacy_tables(connection)?;
        }
        Ok(())
    }

    pub(super) fn merge_device_measurements(
        &self,
        measurements: &[(String, Measurement)],
    ) -> HealthResult<u32> {
        let mut connection = self.open()?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        let mut changed = 0;
        for (date, measurement) in measurements {
            changed += merge_device_row(&transaction, date, measurement)?;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR)?;
        Ok(changed)
    }
}

fn has_table(connection: &Connection, db: &str, table: &str) -> HealthResult<bool> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM {db}.sqlite_master WHERE name = ?1 AND type = 'table')"
    );
    connection
        .query_row(&sql, [table], |row| row.get(0))
        .map_err(|_| STORAGE_ERROR.to_owned())
}

fn has_column(connection: &Connection, db: &str, table: &str, column: &str) -> HealthResult<bool> {
    connection
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1, ?2) WHERE name = ?3)",
            params![table, db, column],
            |row| row.get(0),
        )
        .map_err(|_| STORAGE_ERROR.to_owned())
}

fn migrate_legacy_tables(connection: &Connection) -> HealthResult<()> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
    if !has_column(&transaction, "main", "health_measurement", "sync_pending")? {
        transaction.execute_batch(
            "ALTER TABLE main.health_measurement ADD COLUMN sync_pending INTEGER NOT NULL DEFAULT 1
                CHECK (sync_pending IN (0, 1));
             ALTER TABLE main.health_measurement ADD COLUMN synced_endpoint TEXT;",
        ).map_err(|_| STORAGE_ERROR)?;
    }
    if has_table(&transaction, "main", "health_record")? {
        migrate_health_records(&transaction)?;
    }
    if has_table(&transaction, "main", "health_steps")? {
        transaction
            .execute_batch(
                "INSERT OR IGNORE INTO health_measurement
                (date, metric, time, device_type, device_id, value, device_name)
             SELECT date, 'steps', '', 'huawei_health', '', CAST(MAX(steps) AS TEXT), '运动健康'
               FROM health_steps GROUP BY date;
             DROP TABLE main.health_steps;",
            )
            .map_err(|_| STORAGE_ERROR)?;
    }
    for (db, table) in [
        ("sync_state", "health_receipt"),
        ("main", "health_diary_receipt"),
    ] {
        if has_table(&transaction, db, table)? {
            transaction
                .execute_batch(&format!(
                    "UPDATE health_measurement AS m
                    SET (synced_endpoint, sync_pending) = (
                      SELECT r.endpoint, (r.value IS NOT m.value)
                        FROM {db}.{table} AS r
                       WHERE (r.date, r.metric, r.time, r.device_type, r.device_id)
                           = (m.date, m.metric, m.time, m.device_type, m.device_id)
                       ORDER BY (r.value IS NOT m.value), r.endpoint LIMIT 1
                    )
                  WHERE m.synced_endpoint IS NULL AND EXISTS (
                      SELECT 1 FROM {db}.{table} AS r
                       WHERE (r.date, r.metric, r.time, r.device_type, r.device_id)
                           = (m.date, m.metric, m.time, m.device_type, m.device_id)
                  );
                 DROP TABLE {db}.{table};"
                ))
                .map_err(|_| STORAGE_ERROR)?;
        }
    }
    transaction
        .execute_batch("DROP TABLE IF EXISTS sync_state.health_day;")
        .map_err(|_| STORAGE_ERROR)?;
    if has_column(&transaction, "sync_state", "ble_observation", "value")? {
        transaction
            .execute_batch(
                "ALTER TABLE sync_state.ble_observation RENAME COLUMN value TO fingerprint;
             UPDATE sync_state.ble_observation SET fingerprint = health_fingerprint(fingerprint);",
            )
            .map_err(|_| STORAGE_ERROR)?;
    }
    transaction.commit().map_err(|_| STORAGE_ERROR.to_owned())
}

fn migrate_health_records(transaction: &Connection) -> HealthResult<()> {
    let devices = {
        let mut statement = transaction
            .prepare("SELECT stable_id, device_type FROM health_device")
            .map_err(|_| STORAGE_ERROR)?;
        statement
            .query_map([], |row| {
                let id: String = row.get(0)?;
                Ok((device_source_id(&id), (id, row.get::<_, String>(1)?)))
            })
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()
            .map_err(|_| STORAGE_ERROR)?
    };
    let wall_time = if has_column(transaction, "main", "health_record", "measured_local_time")? {
        "measured_local_time"
    } else {
        "NULL"
    };
    {
        let mut statement = transaction
            .prepare(&format!(
                "SELECT source_id, source_kind, source_name, metric, record_date,
                    measured_at_ms, {wall_time}, received_at_ms, value_scaled
               FROM health_record ORDER BY received_at_ms DESC, rowid DESC"
            ))
            .map_err(|_| STORAGE_ERROR)?;
        let mut rows = statement.query([]).map_err(|_| STORAGE_ERROR)?;
        while let Some(row) = rows.next().map_err(|_| STORAGE_ERROR)? {
            let read = || {
                Ok::<_, rusqlite::Error>((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            };
            let (source, kind, name, metric, date, measured, wall, received, scaled) =
                read().map_err(|_| STORAGE_ERROR)?;
            let metric = Metric::from_str(&metric).ok_or("旧健康记录的指标无法识别")?;
            let (device_type, device_id) =
                if kind == "huawei_health" && metric.granularity() == super::TimeGranularity::Day {
                    (kind, String::new())
                } else if let Some((id, device_type)) = devices.get(&source) {
                    (device_type.clone(), id.clone())
                } else {
                    let id = source.split_once(':').map_or(source.as_str(), |(_, id)| id);
                    (kind, id.to_owned())
                };
            let time = if metric.granularity() == super::TimeGranularity::Day {
                String::new()
            } else {
                wall.or_else(|| {
                    DateTime::from_timestamp_millis(measured.unwrap_or(received))
                        .map(|time| time.with_timezone(&Local).format("%T").to_string())
                })
                .ok_or("旧健康记录的采集时刻无效")?
            };
            let value = match metric {
                Metric::Steps | Metric::UricAcid => scaled.to_string(),
                _ => metric.display_value(scaled).to_string(),
            };
            transaction
                .execute(
                    "INSERT OR IGNORE INTO health_measurement
                    (date, metric, time, device_type, device_id, value, device_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        date,
                        metric.as_str(),
                        time,
                        device_type,
                        device_id,
                        value,
                        name
                    ],
                )
                .map_err(|_| STORAGE_ERROR)?;
        }
    }
    transaction
        .execute_batch("DROP TABLE main.health_record;")
        .map_err(|_| STORAGE_ERROR.to_owned())
}

fn merge_device_row(connection: &Connection, date: &str, row: &Measurement) -> HealthResult<u32> {
    let next = fingerprint(&row.value);
    let previous: Option<String> = connection
        .query_row(
            "SELECT fingerprint FROM sync_state.ble_observation
              WHERE date = ?1 AND metric = ?2 AND time = ?3 AND device_type = ?4 AND device_id = ?5",
            params![date, row.metric, row.time, row.device_type, row.device_id],
            |record| record.get(0),
        )
        .optional()
        .map_err(|_| STORAGE_ERROR)?;
    if previous.as_ref() == Some(&next) {
        return Ok(0);
    }
    connection.execute(
        "INSERT INTO sync_state.ble_observation (date, metric, time, device_type, device_id, fingerprint)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (date, metric, time, device_type, device_id)
         DO UPDATE SET fingerprint = excluded.fingerprint",
        params![date, row.metric, row.time, row.device_type, row.device_id, next],
    ).map_err(|_| STORAGE_ERROR)?;
    if previous.is_none() && stored_value(connection, date, row)?.is_some() {
        return Ok(0);
    }
    store_measurement(connection, date, row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::{Metric, RecordQuery, SourceKind, TrendDirection};

    struct Cleanup(std::path::PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for path in [&self.0, &self.0.with_extension("sync.db")] {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn test_health() -> (Health, Cleanup) {
        let path =
            std::env::temp_dir().join(format!("loki-health-diary-{}.db", uuid::Uuid::new_v4()));
        (Health::new(path.clone()), Cleanup(path))
    }

    #[test]
    fn migrates_direct_imports_into_the_diary_measurement_table() {
        let (health, cleanup) = test_health();
        let legacy = Connection::open(&cleanup.0).unwrap();
        legacy.execute_batch(
            "CREATE TABLE health_record (
                source_id TEXT, source_kind TEXT, source_name TEXT, metric TEXT,
                record_date TEXT, measured_at_ms INTEGER, received_at_ms INTEGER, value_scaled INTEGER
             );
             INSERT INTO health_record VALUES
                ('account-a', 'huawei_health', '运动健康', 'steps', '2026-12-01', NULL, 1, 101),
                ('account-b', 'huawei_health', '运动健康', 'steps', '2026-12-01', NULL, 2, 102),
                ('account-b', 'huawei_health', '运动健康', 'steps', '2026-12-02', NULL, 3, 103);
             CREATE TABLE health_measurement (
                date TEXT, metric TEXT, time TEXT, device_type TEXT, device_id TEXT, value TEXT,
                device_name TEXT, PRIMARY KEY (date, metric, time, device_type, device_id)
             );
             INSERT INTO health_measurement VALUES ('2026-12-02', 'steps', '', 'huawei_health', '', '900', '运动健康');",
        ).unwrap();
        drop(legacy);
        let sync_db = Connection::open(cleanup.0.with_extension("sync.db")).unwrap();
        sync_db.execute_batch(
            "CREATE TABLE health_receipt (endpoint TEXT, date TEXT, metric TEXT, time TEXT,
                 device_type TEXT, device_id TEXT, value TEXT);
             INSERT INTO health_receipt VALUES ('pc', '2026-12-02', 'steps', '', 'huawei_health', '', '900');
             CREATE TABLE health_day (endpoint TEXT, date TEXT, revision TEXT);
             CREATE TABLE ble_observation (date TEXT, metric TEXT, time TEXT, device_type TEXT,
                 device_id TEXT, value TEXT);
             INSERT INTO ble_observation VALUES ('2026-12-02', 'blood_glucose', '09:10:00',
                 'sinocare_sn', 'SN-TEST', '7.0');",
        ).unwrap();
        drop(sync_db);

        let rows = health
            .query(RecordQuery {
                metric: Some(Metric::Steps),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| (row.value, row.pending))
                .collect::<Vec<_>>(),
            [(900.0, false), (102.0, true)]
        );
        assert!(health.has_synced_diary("pc").unwrap());
        let connection = health.open().unwrap();
        for (db, table) in [
            ("main", "health_record"),
            ("sync_state", "health_receipt"),
            ("sync_state", "health_day"),
        ] {
            assert!(!has_table(&connection, db, table).unwrap());
        }
        let device_state: String = connection
            .query_row(
                "SELECT fingerprint FROM sync_state.ble_observation",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(device_state, fingerprint("7.0"));
    }

    #[test]
    fn ordinary_sync_keeps_historical_edits_for_full_sync() {
        let (health, _cleanup) = test_health();
        let days = || {
            [
                ("2026-11-30", 100),
                ("2026-12-01", 200),
                ("2026-12-07", 300),
                ("2026-12-08", 400),
            ]
            .into_iter()
            .map(|(date, steps)| super::super::HealthStepTotal {
                date: date.into(),
                steps,
            })
            .collect()
        };
        health.write("account", days()).unwrap();
        let range = ("2026-12-01".to_owned(), "2026-12-07".to_owned());
        let (recent, _) = health.merge_diary("pc", vec![], Some(&range)).unwrap();
        assert_eq!(
            recent.keys().map(String::as_str).collect::<Vec<_>>(),
            ["2026-12-01", "2026-12-07"]
        );
        for (date, measurements) in recent {
            health.confirm_diary("pc", &date, &measurements).unwrap();
        }
        assert!(health.has_synced_diary("pc").unwrap());
        let remote = days()
            .into_iter()
            .filter(|day| range.0 <= day.date && day.date <= range.1)
            .map(|day| Day {
                date: day.date,
                measurements: vec![Measurement {
                    metric: "steps".into(),
                    time: String::new(),
                    value: day.steps.to_string(),
                    device_type: "huawei_health".into(),
                    device_id: String::new(),
                    device_name: None,
                    base: None,
                }],
            })
            .collect();
        let (full, _) = health.merge_diary("pc", remote, None).unwrap();
        assert_eq!(
            full.keys().map(String::as_str).collect::<Vec<_>>(),
            ["2026-11-30", "2026-12-08"]
        );
    }

    #[test]
    fn calculates_daily_trends_from_synced_diary_records() {
        let (health, _cleanup) = test_health();
        let days = (1..=14)
            .map(|day| {
                let (steps, energy) = if day <= 7 {
                    ("8000", "300")
                } else {
                    ("9000", "350")
                };
                Day {
                    date: format!("2026-12-{day:02}"),
                    measurements: [("steps", steps), ("active_energy", energy)]
                        .into_iter()
                        .map(|(metric, value)| Measurement {
                            metric: metric.into(),
                            time: String::new(),
                            value: value.into(),
                            device_type: "huawei_health".into(),
                            device_id: String::new(),
                            device_name: Some("运动健康".into()),
                            base: None,
                        })
                        .collect(),
                }
            })
            .collect();
        health.merge_diary("pc", days, None).unwrap();

        let trends = health.trends().unwrap();
        for metric in [Metric::Steps, Metric::ActiveEnergy] {
            let trend = trends.iter().find(|trend| trend.metric == metric).unwrap();
            assert_eq!(trend.direction, Some(TrendDirection::Up));
        }
    }

    #[test]
    fn merges_both_sides_and_keeps_device_observations_out_of_measurements() {
        let (health, _cleanup) = test_health();
        let date = "2026-12-04";
        let row = |time: &str, value: &str| Measurement {
            metric: "blood_glucose".into(),
            time: time.into(),
            value: value.into(),
            device_type: "sinocare_sn".into(),
            device_id: "SN-TEST".into(),
            device_name: None,
            base: None,
        };
        let day = |measurements| Day {
            date: date.into(),
            measurements,
        };
        let record = row("09:10:00", "7.0");
        health
            .merge_device_measurements(&[(date.into(), record.clone())])
            .unwrap();

        let remote = row("10:15:00", "7.1");
        let weight = Measurement {
            metric: "body_weight".into(),
            time: "07:57:25".into(),
            value: "89.05".into(),
            device_type: "huawei_health".into(),
            device_id: "12345".into(),
            device_name: Some("运动健康".into()),
            base: None,
        };
        let (push, imported) = health
            .merge_diary("pc", vec![day(vec![remote.clone(), weight.clone()])], None)
            .unwrap();
        assert_eq!(imported, 2);
        assert_eq!(push[date].len(), 1);
        assert_eq!(push[date][0].base, Some(Base { value: None }));
        assert_eq!(push[date][0].value, "7.0");
        health.confirm_diary("pc", date, &push[date]).unwrap();
        let weights = health
            .query(RecordQuery {
                metric: Some(Metric::BodyWeight),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(weights.len(), 1);
        assert_eq!(weights[0].value, 89.05);
        assert_eq!(weights[0].date, date);
        assert_eq!(weights[0].source.kind, SourceKind::HuaweiHealth);
        assert_eq!(weights[0].source.id, "12345");
        assert!(weights[0].measured_at_ms.is_some());
        assert!(!weights[0].pending);

        let local_edit = row("09:10:00", "7.2");
        health
            .merge_device_measurements(&[(date.into(), local_edit)])
            .unwrap();
        let (delta, _) = health
            .merge_diary(
                "pc",
                vec![day(vec![record, remote.clone(), weight.clone()])],
                None,
            )
            .unwrap();
        assert_eq!(
            delta[date][0].base,
            Some(Base {
                value: Some("7.0".into())
            })
        );
        health.confirm_diary("pc", date, &delta[date]).unwrap();
        let remote_edit = row("09:10:00", "7.4");
        let (delta, imported) = health
            .merge_diary(
                "pc",
                vec![day(vec![remote, remote_edit.clone(), weight])],
                None,
            )
            .unwrap();
        assert_eq!(imported, 0);
        assert!(delta.is_empty());
        let repeated_device_read = row("09:10:00", "7.2");
        assert_eq!(
            health
                .merge_device_measurements(&[(date.into(), repeated_device_read)])
                .unwrap(),
            0
        );
        assert_eq!(
            stored_value(&health.open().unwrap(), date, &remote_edit)
                .unwrap()
                .as_deref(),
            Some("7.4")
        );
        let first_device_read = row("10:15:00", "7.0");
        assert_eq!(
            health
                .merge_device_measurements(&[(date.into(), first_device_read.clone())])
                .unwrap(),
            0
        );
        assert_eq!(
            stored_value(&health.open().unwrap(), date, &first_device_read)
                .unwrap()
                .as_deref(),
            Some("7.1")
        );
    }
}
