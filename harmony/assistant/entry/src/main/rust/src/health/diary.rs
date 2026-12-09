//! 手机按电脑的写入回执筛选变化，电脑按日记行身份幂等写入。

use std::{collections::BTreeMap, sync::Arc};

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

type ProgressObserver = Box<dyn Fn(DiarySyncProgress) + Send + Sync>;

pub(super) struct SyncRequest {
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

#[derive(Deserialize)]
struct Day {
    date: String,
    revision: String,
    measurements: Vec<Measurement>,
}

#[derive(Deserialize)]
struct DayList {
    days: Vec<DayRevision>,
}

#[derive(Deserialize)]
struct DayRevision {
    date: String,
    revision: String,
}

const MEASUREMENT_DAYS: &str = "/health/measurements/days";
// 空测量数组的 SHA-256，与电脑返回的单日修订号一致。
const EMPTY_DAY_REVISION: &str = "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945";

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

pub(super) fn ensure_local_time_column(connection: &Connection) -> HealthResult<()> {
    let has_column = |database: &Connection| {
        database.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('health_record')
                            WHERE name = 'measured_local_time')",
            [],
            |row| row.get::<_, bool>(0),
        )
    };
    if !has_column(connection).map_err(|_| STORAGE_ERROR)? {
        let transaction = rusqlite::Transaction::new_unchecked(
            connection,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(|_| STORAGE_ERROR)?;
        if !has_column(&transaction).map_err(|_| STORAGE_ERROR)? {
            transaction
                .execute(
                    "ALTER TABLE health_record ADD COLUMN measured_local_time TEXT",
                    [],
                )
                .map_err(|_| STORAGE_ERROR)?;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR)?;
    }
    Ok(())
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
                    .sync_selected(&network, &proxy, &request.progress)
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
        progress: impl Fn(DiarySyncProgress) + Send + Sync + 'static,
    ) -> HealthResult<DiarySyncSummary> {
        let sender = self.diary_sync.as_ref().ok_or("日记同步不可用")?;
        let (reply, result) = oneshot::channel();
        sender
            .try_send(SyncRequest {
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
        progress: &ProgressObserver,
    ) -> HealthResult<DiarySyncSummary> {
        let target = network.service().ok_or("请先选择已绑定的电脑")?;
        if !matches!(target.binding, BindingState::Bound { .. }) {
            return Err("请先绑定电脑".into());
        }
        let mut summary = DiarySyncSummary::default();
        for _ in 0..2 {
            let retry = self
                .sync_round(&target, proxy, progress, &mut summary)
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
        let store = self.clone();
        let endpoint = target.endpoint_id.clone();
        let snapshot_endpoint = endpoint.clone();
        let mut revisions = spawn_blocking(move || store.diary_revisions(&snapshot_endpoint))
            .await
            .map_err(|_| STORAGE_ERROR)??;
        summary.requests += 1;
        let manifest = proxy
            .request::<DayList>(target.generation, ServiceRequest::get(MEASUREMENT_DAYS))
            .await
            .map_err(|error| error.to_string())?
            .data;
        let changed_days: Vec<_> = manifest
            .days
            .into_iter()
            .filter(|entry| revisions.remove(&entry.date).as_ref() != Some(&entry.revision))
            .collect();
        let mut days = Vec::new();
        let download_total = changed_days.len();
        if let Some(first) = changed_days.first() {
            progress(DiarySyncProgress::batch(
                DiarySyncPhase::Downloading,
                0,
                download_total,
                &first.date,
                &[],
            ));
        }
        for (index, entry) in changed_days.into_iter().enumerate() {
            summary.requests += 1;
            let day = proxy
                .request::<Day>(
                    target.generation,
                    ServiceRequest::get(format!("{MEASUREMENT_DAYS}/{}", entry.date)),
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
        // 日期清单省略已无测量的日期，按空快照合并此前已知的记录。
        for (date, revision) in revisions {
            if revision != EMPTY_DAY_REVISION {
                days.push(Day {
                    date,
                    revision: EMPTY_DAY_REVISION.into(),
                    measurements: Vec::new(),
                });
            }
        }
        let store = self.clone();
        let snapshot_endpoint = endpoint.clone();
        let (batches, added) = spawn_blocking(move || store.merge_diary(&snapshot_endpoint, days))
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
                        path: format!("{MEASUREMENT_DAYS}/{date}"),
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

    fn diary_revisions(&self, endpoint: &str) -> HealthResult<BTreeMap<String, String>> {
        let connection = self.open()?;
        let mut statement = connection
            .prepare(
                "SELECT date, revision FROM sync_state.health_day WHERE endpoint = ?1
                 UNION
                 SELECT date, printf('%064x', 0) FROM sync_state.health_receipt AS receipt
                  WHERE endpoint = ?1 AND NOT EXISTS (
                 SELECT 1 FROM sync_state.health_day AS day
                  WHERE day.endpoint = receipt.endpoint AND day.date = receipt.date)",
            )
            .map_err(|_| STORAGE_ERROR)?;
        statement
            .query_map(params![endpoint], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<_>>()
            .map_err(|_| STORAGE_ERROR.to_owned())
    }

    fn merge_diary(
        &self,
        endpoint: &str,
        days: Vec<Day>,
    ) -> HealthResult<(BTreeMap<String, Vec<Measurement>>, u32)> {
        let mut connection = self.open()?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        let mut added = 0;
        for day in days {
            // Retain the last common value until each incoming row is reconciled.
            let mut missing = {
                let mut statement = transaction.prepare(
                    "SELECT metric, time, device_type, device_id, value FROM sync_state.health_receipt
                     WHERE endpoint = ?1 AND date = ?2"
                ).map_err(|_| STORAGE_ERROR)?;
                statement
                    .query_map(params![endpoint, day.date], |row| {
                        Ok((
                            (
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                            ),
                            row.get::<_, String>(4)?,
                        ))
                    })
                    .map_err(|_| STORAGE_ERROR)?
                    .collect::<rusqlite::Result<BTreeMap<_, _>>>()
                    .map_err(|_| STORAGE_ERROR)?
            };
            for measurement in day.measurements {
                let identity = (
                    measurement.metric.clone(),
                    measurement.time.clone(),
                    measurement.device_type.clone(),
                    measurement.device_id.clone(),
                );
                let base = missing.remove(&identity);
                // Restore remote rows absent locally, and apply remote edits over the baseline.
                // When both sides changed the same reading, the diary value takes precedence.
                let local = stored_value(&transaction, &day.date, &measurement)?;
                if local.is_none() || base.as_ref() != Some(&measurement.value) {
                    let changed = store_measurement(&transaction, &day.date, &measurement)?;
                    if local.is_none() {
                        added += changed;
                    }
                }
                save_receipt(&transaction, endpoint, &day.date, &measurement)?;
            }
            for ((metric, time, device_type, device_id), value) in missing {
                transaction
                    .execute(
                        "DELETE FROM health_measurement
                      WHERE date = ?1 AND metric = ?2 AND time = ?3 AND device_type = ?4
                        AND device_id = ?5 AND value = ?6",
                        params![day.date, metric, time, device_type, device_id, value],
                    )
                    .map_err(|_| STORAGE_ERROR)?;
                transaction
                    .execute(
                        "DELETE FROM sync_state.health_receipt WHERE endpoint = ?1 AND date = ?2
                       AND metric = ?3 AND time = ?4 AND device_type = ?5 AND device_id = ?6",
                        params![endpoint, day.date, metric, time, device_type, device_id],
                    )
                    .map_err(|_| STORAGE_ERROR)?;
            }
            transaction.execute(
                "INSERT INTO sync_state.health_day (endpoint, date, revision) VALUES (?1, ?2, ?3)
                 ON CONFLICT (endpoint, date) DO UPDATE SET revision = excluded.revision",
                params![endpoint, day.date, day.revision],
            ).map_err(|_| STORAGE_ERROR)?;
        }

        let batches = {
            let mut statement = transaction
                .prepare(
                    "SELECT m.date, m.metric, m.time, m.value, m.device_type, m.device_id,
                        m.device_name, r.value
                   FROM health_measurement AS m
                   LEFT JOIN sync_state.health_receipt AS r ON r.endpoint = ?1
                        AND r.date = m.date AND r.metric = m.metric AND r.time = m.time
                        AND r.device_type = m.device_type AND r.device_id = m.device_id
                  WHERE r.value IS NOT m.value
                  ORDER BY m.date, m.time, m.metric, m.device_type, m.device_id",
                )
                .map_err(|_| STORAGE_ERROR)?;
            let mut rows = statement
                .query(params![endpoint])
                .map_err(|_| STORAGE_ERROR)?;
            let mut batches = BTreeMap::<String, Vec<Measurement>>::new();
            while let Some(row) = rows.next().map_err(|_| STORAGE_ERROR)? {
                let read = || -> rusqlite::Result<_> {
                    Ok((
                        row.get::<_, String>(0)?,
                        Measurement {
                            metric: row.get(1)?,
                            time: row.get(2)?,
                            value: row.get(3)?,
                            device_type: row.get(4)?,
                            device_id: row.get(5)?,
                            device_name: row.get(6)?,
                            base: Some(Base { value: row.get(7)? }),
                        },
                    ))
                };
                let (date, measurement) = read().map_err(|_| STORAGE_ERROR)?;
                batches.entry(date).or_default().push(measurement);
            }
            batches
        };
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
            save_receipt(&transaction, endpoint, date, measurement)?;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR.to_owned())
    }
}

fn save_receipt(
    connection: &Connection,
    endpoint: &str,
    date: &str,
    row: &Measurement,
) -> HealthResult<()> {
    connection
        .execute(
            "INSERT INTO sync_state.health_receipt
         (endpoint, date, metric, time, device_type, device_id, value)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (endpoint, date, metric, time, device_type, device_id)
         DO UPDATE SET value = excluded.value",
            params![
                endpoint,
                date,
                row.metric,
                row.time,
                row.device_type,
                row.device_id,
                row.value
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
         DO UPDATE SET value = excluded.value, device_name = coalesce(excluded.device_name, health_measurement.device_name)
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
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS health_measurement (
                 date TEXT NOT NULL, metric TEXT NOT NULL, time TEXT NOT NULL,
                 device_type TEXT NOT NULL, device_id TEXT NOT NULL, value TEXT NOT NULL,
                 device_name TEXT,
                 PRIMARY KEY (date, metric, time, device_type, device_id)
             );
             CREATE TABLE IF NOT EXISTS sync_state.health_receipt (
                 endpoint TEXT NOT NULL, date TEXT NOT NULL, metric TEXT NOT NULL,
                 time TEXT NOT NULL, device_type TEXT NOT NULL, device_id TEXT NOT NULL,
                 value TEXT NOT NULL,
                 PRIMARY KEY (endpoint, date, metric, time, device_type, device_id)
             );
             CREATE TABLE IF NOT EXISTS sync_state.health_day (
                 endpoint TEXT NOT NULL, date TEXT NOT NULL, revision TEXT NOT NULL,
                 PRIMARY KEY (endpoint, date)
             );
             CREATE TABLE IF NOT EXISTS sync_state.ble_observation (
                 date TEXT NOT NULL, metric TEXT NOT NULL, time TEXT NOT NULL,
                 device_type TEXT NOT NULL, device_id TEXT NOT NULL, value TEXT NOT NULL,
                 PRIMARY KEY (date, metric, time, device_type, device_id)
             );
             CREATE TEMP VIEW health_readings AS
             SELECT source_id, source_kind, metric, record_date, measured_at_ms, received_at_ms,
                    value_scaled, pending, NULL AS device_type
               FROM health_record AS local
              WHERE NOT (local.source_kind = 'huawei_health' AND local.metric = 'steps'
                         AND EXISTS (SELECT 1 FROM health_measurement AS diary
                                      WHERE diary.date = local.record_date AND diary.metric = local.metric
                                        AND diary.device_type = 'huawei_health' AND diary.device_id = ''))
             UNION ALL
             SELECT CASE WHEN device_id = '' THEN device_type ELSE device_id END,
                    CASE device_type WHEN 'huawei_health' THEN 'huawei_health' ELSE 'ble_device' END,
                    metric, date,
                    CASE WHEN time <> '' THEN unixepoch(date || ' ' || time, 'utc') * 1000 END,
                    CASE WHEN time = '' THEN unixepoch(date, 'utc') * 1000
                         ELSE unixepoch(date || ' ' || time, 'utc') * 1000 END,
                    CAST(round(CAST(value AS REAL) *
                         CASE WHEN metric IN ('body_weight', 'blood_glucose', 'active_energy') THEN 1000 ELSE 1 END) AS INTEGER),
                    NOT EXISTS (SELECT 1 FROM sync_state.health_receipt AS r
                                 WHERE r.date = m.date AND r.metric = m.metric AND r.time = m.time
                                   AND r.device_type = m.device_type AND r.device_id = m.device_id
                                   AND r.value = m.value),
                    device_type
               FROM health_measurement AS m;",
            )
            .map_err(|_| STORAGE_ERROR)?;
        migrate_legacy_receipts(connection)?;
        self.migrate_legacy_measurements(connection)
    }

    fn migrate_legacy_measurements(&self, connection: &Connection) -> HealthResult<()> {
        let exists: bool = connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM health_record WHERE source_kind = 'ble_device'
                             AND metric IN ('blood_glucose', 'uric_acid'))",
                [],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE_ERROR)?;
        if !exists {
            return Ok(());
        }
        let transaction = rusqlite::Transaction::new_unchecked(
            connection,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(|_| STORAGE_ERROR)?;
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
        {
            let mut statement = transaction.prepare(
                "SELECT rowid, source_id, metric, record_date, measured_at_ms, measured_local_time,
                        original_value, source_name
                   FROM health_record WHERE source_kind = 'ble_device'
                    AND metric IN ('blood_glucose', 'uric_acid') ORDER BY received_at_ms"
            ).map_err(|_| STORAGE_ERROR)?;
            let entries = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                    ))
                })
                .map_err(|_| STORAGE_ERROR)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| STORAGE_ERROR)?;
            for (rowid, source, metric, date, timestamp, wall_time, value, name) in entries {
                let Some((id, device_type)) = devices.get(&source) else {
                    continue;
                };
                let time = wall_time.or_else(|| {
                    let local = DateTime::from_timestamp_millis(timestamp?)
                        .map(|time| time.with_timezone(&Local))?;
                    (local.format("%F").to_string() == date).then(|| local.format("%T").to_string())
                });
                let Some(time) = time else { continue };
                let measurement = Measurement {
                    metric,
                    time,
                    value,
                    device_type: device_type.clone(),
                    device_id: id.clone(),
                    device_name: Some(name),
                    base: None,
                };
                merge_device_row(&transaction, &date, &measurement)?;
                transaction
                    .execute("DELETE FROM health_record WHERE rowid = ?1", params![rowid])
                    .map_err(|_| STORAGE_ERROR)?;
            }
        }
        transaction.commit().map_err(|_| STORAGE_ERROR.to_owned())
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

fn migrate_legacy_receipts(connection: &Connection) -> HealthResult<()> {
    let has_legacy_receipts = |database: &Connection| {
        database.query_row(
            "SELECT EXISTS (SELECT 1 FROM main.sqlite_master
                             WHERE type = 'table' AND name = 'health_diary_receipt')",
            [],
            |row| row.get::<_, bool>(0),
        )
    };
    if !has_legacy_receipts(connection).map_err(|_| STORAGE_ERROR)? {
        return Ok(());
    }
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
    if has_legacy_receipts(&transaction).map_err(|_| STORAGE_ERROR)? {
        transaction
            .execute_batch(
                "INSERT OR IGNORE INTO sync_state.health_receipt
                 (endpoint, date, metric, time, device_type, device_id, value)
                 SELECT endpoint, date, metric, time, device_type, device_id, value
                   FROM main.health_diary_receipt;
                 DROP TABLE main.health_diary_receipt;",
            )
            .map_err(|_| STORAGE_ERROR)?;
    }
    transaction.commit().map_err(|_| STORAGE_ERROR.to_owned())
}

fn merge_device_row(connection: &Connection, date: &str, row: &Measurement) -> HealthResult<u32> {
    let previous: Option<String> = connection
        .query_row(
            "SELECT value FROM sync_state.ble_observation
              WHERE date = ?1 AND metric = ?2 AND time = ?3 AND device_type = ?4 AND device_id = ?5",
            params![date, row.metric, row.time, row.device_type, row.device_id],
            |record| record.get(0),
        )
        .optional()
        .map_err(|_| STORAGE_ERROR)?;
    if previous.as_ref() == Some(&row.value) {
        return Ok(0);
    }
    connection.execute(
        "INSERT INTO sync_state.ble_observation (date, metric, time, device_type, device_id, value)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (date, metric, time, device_type, device_id)
         DO UPDATE SET value = excluded.value WHERE ble_observation.value IS NOT excluded.value",
        params![date, row.metric, row.time, row.device_type, row.device_id, row.value],
    ).map_err(|_| STORAGE_ERROR)?;
    if previous.is_none() && stored_value(connection, date, row)?.is_some() {
        return Ok(0);
    }
    store_measurement(connection, date, row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::{Metric, RecordQuery, SourceKind};

    #[test]
    fn merges_both_sides_and_keeps_device_observations_out_of_measurements() {
        let path =
            std::env::temp_dir().join(format!("loki-health-diary-{}.db", uuid::Uuid::new_v4()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for path in [&self.0, &self.0.with_extension("sync.db")] {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        let _cleanup = Cleanup(path.clone());
        let health = Health::new(path);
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
        let day = |revision: &str, measurements| Day {
            date: date.into(),
            revision: revision.into(),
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
            .merge_diary(
                "pc",
                vec![day("first", vec![remote.clone(), weight.clone()])],
            )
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
        let (delta, _) = health.merge_diary("pc", vec![]).unwrap();
        assert_eq!(
            delta[date][0].base,
            Some(Base {
                value: Some("7.0".into())
            })
        );
        let remote_edit = row("09:10:00", "7.4");
        let (delta, imported) = health
            .merge_diary(
                "pc",
                vec![day("second", vec![remote, remote_edit.clone(), weight])],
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
