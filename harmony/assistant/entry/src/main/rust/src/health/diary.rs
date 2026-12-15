//! 手机按电脑的写入回执筛选变化，电脑按日记行身份幂等写入。

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Local;
use http::Method;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
    task::spawn_blocking,
};

use super::{
    Health, HealthResult, Metric, STORAGE_ERROR, WorkoutRecord,
    medication::{
        DiaryMedication, confirm_diary_medication, diary_medications, remove_diary_medication,
        store_diary_medication,
    },
    workout::{read_workouts, store_workout},
};
use crate::{
    network::{
        BindingState, Network, QueryParameter, ResponsError, ServiceRequest, ServiceState,
        SseEvent, SseUpdate,
    },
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
    pub workout: Option<String>,
    pub records: u32,
}

#[derive(Default)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct DiarySyncSummary {
    pub uploaded: u32,
    pub added: u32,
    pub requests: u32,
}

#[derive(Default, Serialize)]
struct Batch {
    #[serde(skip)]
    pending: bool,
    measurements: Vec<Measurement>,
    workouts: Vec<WorkoutRecord>,
    medication_records: Vec<DiaryMedication>,
}

impl Batch {
    fn len(&self) -> usize {
        self.measurements.len() + self.workouts.len() + self.medication_records.len()
    }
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

fn diary_day_path(date: &str) -> String {
    format!("{HEALTH_DAYS}/{date}")
}

#[derive(Deserialize)]
struct Day {
    date: String,
    measurements: Vec<Measurement>,
    workouts: Vec<WorkoutRecord>,
    #[serde(default)]
    medication_records: Vec<DiaryMedication>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HealthStreamEvent {
    Day { day: Day },
    Complete,
    Error { message: String },
}

async fn stream_health_days(
    target: &ServiceState,
    proxy: &ServiceProxy,
    range: Option<&(String, String)>,
    progress: &ProgressObserver,
) -> HealthResult<Vec<Day>> {
    let mut request = ServiceRequest::get(HEALTH_DAYS);
    if let Some((from, through)) = range {
        request.query = vec![
            QueryParameter {
                name: "from".into(),
                value: from.clone(),
            },
            QueryParameter {
                name: "through".into(),
                value: through.clone(),
            },
        ];
    }
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let events = sender.clone();
    let request = proxy.request_sse::<SseEvent<HealthStreamEvent>>(
        target.generation,
        request,
        move |update| {
            if let SseUpdate::Event(event) = update {
                let result = if event.event == "health-days" {
                    Ok(event.data)
                } else {
                    Err("电脑返回了未知的健康同步事件".to_owned())
                };
                let _ = events.send(result.map(Some));
            }
        },
        move |result| {
            let _ = sender.send(result.map(|()| None).map_err(|error| error.to_string()));
        },
    );
    let result = async {
        let mut days: Vec<Day> = Vec::new();
        while let Some(event) = receiver.recv().await {
            match event? {
                Some(HealthStreamEvent::Day { day }) => {
                    validate_download_day(&day, days.last(), range)?;
                    report_download(progress, &day, days.len() + 1);
                    days.push(day);
                }
                Some(HealthStreamEvent::Complete) => return Ok(days),
                Some(HealthStreamEvent::Error { message }) => return Err(message),
                None => break,
            }
        }
        Err("电脑提前结束了健康数据传输".to_owned())
    }
    .await;
    request.cancel();
    result
}

fn validate_download_day(
    day: &Day,
    previous: Option<&Day>,
    range: Option<&(String, String)>,
) -> HealthResult<()> {
    if previous.is_some_and(|previous| previous.date >= day.date) {
        return Err("电脑返回了无效的健康日期顺序".to_owned());
    }
    if range.is_some_and(|(from, through)| &day.date < from || &day.date > through) {
        return Err("电脑返回了无效的健康日期范围".to_owned());
    }
    Ok(())
}

fn report_download(progress: &ProgressObserver, day: &Day, count: usize) {
    let mut update = DiarySyncProgress::batch(
        DiarySyncPhase::Downloading,
        count,
        0,
        &day.date,
        &day.measurements,
    );
    update.records += (day.workouts.len() + day.medication_records.len()) as u32;
    if day.measurements.is_empty()
        && let Some(workout) = day.workouts.first()
    {
        update.time = Some(workout.start_time.clone());
        update.workout = Some(workout.activity.clone());
    } else if day.measurements.is_empty()
        && let Some(record) = day.medication_records.first()
    {
        update.time = Some(record.taken_time.clone());
    }
    progress(update);
}

const HEALTH_DAYS: &str = "/health/days";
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
            workout: None,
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
        let range = spawn_blocking(move || store.diary_range(&endpoint, full))
            .await
            .map_err(|_| STORAGE_ERROR)??;
        let mut summary = DiarySyncSummary::default();
        let schedule_result = self.sync_medication_schedule(&target, proxy).await;
        for _ in 0..2 {
            let retry = self
                .sync_round(&target, proxy, &range, full, progress, &mut summary)
                .await?;
            if !retry {
                summary.requests += schedule_result?;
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
        full: bool,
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
            workout: None,
            records: 0,
        });
        let endpoint = target.endpoint_id.clone();
        summary.requests += 1;
        let days = stream_health_days(target, proxy, range.as_ref(), progress).await?;
        let store = self.clone();
        let snapshot_endpoint = endpoint.clone();
        let scope = range.clone();
        let (batches, added) = spawn_blocking(move || {
            store.merge_diary(&snapshot_endpoint, days, scope.as_ref(), full)
        })
        .await
        .map_err(|_| STORAGE_ERROR)??;
        summary.added += added;
        let upload_total = batches.len();
        for (index, (date, batch)) in batches.into_iter().enumerate() {
            let mut update = DiarySyncProgress::batch(
                DiarySyncPhase::Uploading,
                index,
                upload_total,
                &date,
                &batch.measurements,
            );
            update.records = batch.len() as u32;
            progress(update);
            let body = serde_json::to_value(&batch).map_err(|_| "无法编码健康记录")?;
            summary.requests += 1;
            let response = proxy
                .request::<Receipt>(
                    target.generation,
                    ServiceRequest {
                        method: Method::PATCH,
                        path: diary_day_path(&date),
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
            if response.data.changed > batch.len() {
                return Err("电脑返回了无效的健康同步回执".into());
            }
            let count = batch.len() as u32;
            let store = self.clone();
            let endpoint = endpoint.clone();
            spawn_blocking(move || store.confirm_diary(&endpoint, &date, &batch))
                .await
                .map_err(|_| STORAGE_ERROR)??;
            summary.uploaded += count;
        }
        Ok(false)
    }

    fn diary_range(&self, endpoint: &str, full: bool) -> HealthResult<Option<(String, String)>> {
        if full || !self.has_synced_diary(endpoint)? {
            return Ok(None);
        }
        let today = Local::now().date_naive();
        let start = (today - chrono::Days::new(6)).to_string();
        let oldest: Option<String> = self.open()?.query_row(
            "SELECT min(date) FROM (
                SELECT date FROM health_measurement
                 WHERE metric <> 'sleep_duration' AND (sync_pending = 1 OR synced_endpoint IS NOT ?1)
                UNION ALL SELECT date FROM health_workout WHERE synced_endpoint <> ?1
                UNION ALL SELECT m.date FROM health_medication m WHERE NOT EXISTS (
                    SELECT 1 FROM sync_state.medication_receipt r WHERE r.endpoint = ?1
                      AND r.date = m.date AND r.time = m.time AND r.name = m.name)
             )",
            [endpoint],
            |row| row.get(0),
        ).map_err(|_| STORAGE_ERROR)?;
        Ok(Some((
            oldest.map_or(start.clone(), |date| date.min(start)),
            today.to_string(),
        )))
    }

    fn has_synced_diary(&self, endpoint: &str) -> HealthResult<bool> {
        self.open()?
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM health_measurement WHERE synced_endpoint = ?1
                                UNION ALL SELECT 1 FROM health_workout WHERE synced_endpoint = ?1
                                UNION ALL SELECT 1 FROM sync_state.medication_receipt WHERE endpoint = ?1)",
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
        full: bool,
    ) -> HealthResult<(BTreeMap<String, Batch>, u32)> {
        let mut connection = self.open()?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        let from = range.map(|(from, _)| from.as_str());
        let to = range.map(|(_, to)| to.as_str());
        let mut remote_rows = BTreeMap::new();
        let mut remote_medications = BTreeSet::new();
        let mut added = 0;
        for day in days {
            if range.is_some_and(|(from, to)| &day.date < from || &day.date > to) {
                continue;
            }
            for row in day.measurements {
                remote_rows.insert(measurement_key(&day.date, &row), row);
            }
            for row in day.workouts {
                added += store_workout(&transaction, endpoint, &day.date, row)?;
            }
            for row in day.medication_records {
                added += store_diary_medication(&transaction, endpoint, &day.date, &row)?;
                remote_medications.insert((day.date.clone(), row.time, row.name));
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
        let mut batches = BTreeMap::<String, Batch>::new();
        for (date, mut row, pending, synced_endpoint) in locals {
            let known = synced_endpoint.as_deref() == Some(endpoint);
            let remote = remote_rows.remove(&measurement_key(&date, &row));
            match remote {
                Some(remote) if remote.value == row.value => {
                    mark_synced(&transaction, endpoint, &date, &row)?;
                    row.base = Some(Base {
                        value: Some(remote.value),
                    });
                }
                Some(remote) if !pending => {
                    store_measurement(&transaction, &date, &remote)?;
                    mark_synced(&transaction, endpoint, &date, &remote)?;
                    row = remote;
                    row.base = Some(Base {
                        value: Some(row.value.clone()),
                    });
                }
                None if known && !pending => {
                    transaction
                        .execute(
                            "DELETE FROM health_measurement WHERE date = ?1 AND metric = ?2
                           AND time = ?3 AND device_type = ?4 AND device_id = ?5",
                            params![date, row.metric, row.time, row.device_type, row.device_id],
                        )
                        .map_err(|_| STORAGE_ERROR)?;
                    continue;
                }
                remote => {
                    row.base = Some(Base {
                        value: remote.map(|row| row.value),
                    });
                    batches.entry(date.clone()).or_default().pending = true;
                }
            }
            batches.entry(date).or_default().measurements.push(row);
        }
        for ((date, ..), mut row) in remote_rows {
            added += store_measurement(&transaction, &date, &row)?;
            mark_synced(&transaction, endpoint, &date, &row)?;
            row.base = Some(Base {
                value: Some(row.value.clone()),
            });
            batches.entry(date).or_default().measurements.push(row);
        }
        for (row, synced_endpoint) in read_workouts(&transaction, range)? {
            let batch = batches.entry(row.date.clone()).or_default();
            batch.pending |= synced_endpoint != endpoint;
            batch.workouts.push(row);
        }
        for (date, row, synced) in diary_medications(&transaction, endpoint, range)? {
            if synced
                && !remote_medications.contains(&(date.clone(), row.time.clone(), row.name.clone()))
            {
                remove_diary_medication(&transaction, &date, &row)?;
                continue;
            }
            let batch = batches.entry(date).or_default();
            batch.pending |= !synced;
            batch.medication_records.push(row);
        }
        batches.retain(|_, batch| full || batch.pending);
        transaction.commit().map_err(|_| STORAGE_ERROR)?;
        Ok((batches, added))
    }

    fn confirm_diary(&self, endpoint: &str, date: &str, batch: &Batch) -> HealthResult<()> {
        let mut connection = self.open()?;
        let transaction = connection.transaction().map_err(|_| STORAGE_ERROR)?;
        for measurement in &batch.measurements {
            mark_synced(&transaction, endpoint, date, measurement)?;
        }
        for workout in &batch.workouts {
            transaction
                .execute(
                    "UPDATE health_workout SET synced_endpoint = ?4
                  WHERE date = ?1 AND start_time = ?2 AND source = ?3",
                    params![date, workout.start_time, workout.source, endpoint],
                )
                .map_err(|_| STORAGE_ERROR)?;
        }
        for medication in &batch.medication_records {
            confirm_diary_medication(&transaction, endpoint, date, medication)?;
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
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS health_measurement (
                 date TEXT NOT NULL, metric TEXT NOT NULL, time TEXT NOT NULL,
                 device_type TEXT NOT NULL, device_id TEXT NOT NULL, value TEXT NOT NULL,
                 device_name TEXT,
                 sync_pending INTEGER NOT NULL DEFAULT 1 CHECK (sync_pending IN (0, 1)),
                 synced_endpoint TEXT,
                 PRIMARY KEY (date, metric, time, device_type, device_id)
             );
             CREATE TABLE IF NOT EXISTS health_workout (
                 date TEXT NOT NULL, activity TEXT NOT NULL,
                 start_time TEXT NOT NULL, end_time TEXT NOT NULL, duration TEXT NOT NULL,
                 distance TEXT, energy TEXT, average_heart_rate TEXT, max_heart_rate TEXT,
                 source TEXT NOT NULL, source_name TEXT NOT NULL,
                 synced_endpoint TEXT NOT NULL,
                 PRIMARY KEY (date, start_time, source)
             );
             CREATE TABLE IF NOT EXISTS sync_state.ble_observation (
                 date TEXT NOT NULL, metric TEXT NOT NULL, time TEXT NOT NULL,
                 device_type TEXT NOT NULL, device_id TEXT NOT NULL, fingerprint TEXT NOT NULL,
                 PRIMARY KEY (date, metric, time, device_type, device_id)
             );
             CREATE TABLE IF NOT EXISTS sync_state.medication_receipt (
                 endpoint TEXT NOT NULL, date TEXT NOT NULL, time TEXT NOT NULL, name TEXT NOT NULL,
                 PRIMARY KEY (endpoint, date, time, name)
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
    fn stream_checks_day_order_and_requested_range() {
        let day = |date: &str| Day {
            date: date.into(),
            measurements: vec![],
            workouts: vec![],
            medication_records: vec![],
        };
        let range = ("2024-12-28".into(), "2025-01-03".into());
        let first = day("2024-12-28");
        let last = day("2025-01-03");
        assert!(validate_download_day(&first, None, Some(&range)).is_ok());
        assert!(validate_download_day(&last, Some(&first), Some(&range)).is_ok());
        assert!(validate_download_day(&first, Some(&first), Some(&range)).is_err());
        assert!(validate_download_day(&first, Some(&last), Some(&range)).is_err());
        assert!(validate_download_day(&day("2024-12-27"), None, Some(&range)).is_err());
        assert!(validate_download_day(&day("2025-01-04"), Some(&last), Some(&range)).is_err());
        assert!(validate_download_day(&day("2024-12-27"), None, None).is_ok());
    }

    #[test]
    fn merges_workout_only_days_without_duplicate_rows() {
        let (health, _cleanup) = test_health();
        let workout_day = |date: &str, duration: &str| {
            serde_json::from_value::<Day>(serde_json::json!({
                "date": date,
                "measurements": [],
                "workouts": [{
                    "activity": "泳池游泳",
                    "start_time": "23:59:59.123",
                    "end_time": "2026-12-05 00:10:00",
                    "duration": duration,
                    "source": "huawei_health",
                    "source_name": "运动健康"
                }]
            }))
            .unwrap()
        };
        let date = "2026-12-04";
        let range = ("2026-12-01".to_owned(), "2026-12-07".to_owned());
        let (uploads, added) = health
            .merge_diary(
                "pc",
                vec![
                    workout_day("2026-11-30", "00:02:00"),
                    workout_day(date, "00:10:00"),
                ],
                Some(&range),
                false,
            )
            .unwrap();
        assert!(uploads.is_empty());
        assert_eq!(added, 1);
        assert!(health.has_synced_diary("pc").unwrap());
        assert!(!health.has_synced_diary("other-pc").unwrap());
        for duration in ["00:11:00", "00:11:00"] {
            let (_, added) = health
                .merge_diary("pc", vec![workout_day(date, duration)], Some(&range), false)
                .unwrap();
            assert_eq!(added, 0);
        }
        let workouts = health.workouts().unwrap();
        assert_eq!(workouts.len(), 1);
        assert_eq!(workouts[0].date, date);
        assert_eq!(workouts[0].start_time, "23:59:59.123");
        assert_eq!(workouts[0].duration, "00:11:00");
        assert!(workouts[0].distance.is_none());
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
        let (recent, _) = health
            .merge_diary("pc", vec![], Some(&range), false)
            .unwrap();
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
                workouts: vec![],
                medication_records: vec![],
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
        let (full, _) = health.merge_diary("pc", remote, None, false).unwrap();
        assert_eq!(
            full.keys().map(String::as_str).collect::<Vec<_>>(),
            ["2026-11-30", "2026-12-08"]
        );
    }

    #[test]
    fn medication_change_uploads_all_three_categories_for_the_day() {
        let (health, _cleanup) = test_health();
        let date = "2026-11-24";
        let remote = || {
            serde_json::from_value::<Day>(serde_json::json!({
                "date": date,
                "measurements": [{
                    "metric": "steps", "time": "", "value": "300", "device_type": "huawei_health",
                    "device_id": ""
                }],
                "workouts": [{
                    "activity": "自由训练", "start_time": "07:00:00", "end_time": "08:00:00",
                    "duration": "01:00:00", "source": "huawei_health", "source_name": "运动健康"
                }]
            }))
            .unwrap()
        };
        health.open().unwrap().execute(
            "INSERT INTO health_medication (device, compartment, date, time, name, quantity, unit, taken_time)
             VALUES ('', 0, ?1, '08:30', '维生素', 1.5, '片', '08:35:00')",
            [date],
        ).unwrap();
        let (batches, added) = health
            .merge_diary("pc", vec![remote()], None, false)
            .unwrap();
        let batch = &batches[date];
        assert_eq!(added, 2);
        assert_eq!(batch.len(), 3);
        let body = serde_json::to_value(batch).unwrap();
        assert_eq!(body["measurements"][0]["base"]["value"], "300");
        assert_eq!(body["workouts"][0]["activity"], "自由训练");
        assert!(body["workouts"][0].get("date").is_none());
        assert_eq!(body["medication_records"][0]["quantity"], "1.5");
        assert!(health.diary_range("pc", false).unwrap().unwrap().0 <= date.to_owned());
        health.confirm_diary("pc", date, batch).unwrap();
        let synced_day = || {
            let mut day = remote();
            day.medication_records = batch.medication_records.clone();
            day
        };
        let (incremental, _) = health
            .merge_diary("pc", vec![synced_day()], None, false)
            .unwrap();
        assert!(incremental.is_empty());
        let (full, _) = health
            .merge_diary("pc", vec![synced_day()], None, true)
            .unwrap();
        assert_eq!(full[date].len(), 3);
    }

    #[test]
    fn removes_synced_medication_deleted_from_diary_and_reopens_the_time_slot() {
        let (health, _cleanup) = test_health();
        let date = Local::now().date_naive().to_string();
        let connection = health.open().unwrap();
        connection
            .execute(
                "INSERT INTO medication_schedule (singleton, plans) VALUES (1, ?1)",
                [
                    r#"[{"name":"维生素","time":"08:30","quantity":1,"unit":"片"},
                 {"name":"钙片","time":"08:30","quantity":1,"unit":"片"}]"#,
                ],
            )
            .unwrap();
        let row = DiaryMedication {
            name: "维生素".into(),
            time: "08:30".into(),
            taken_time: "08:35:00".into(),
            quantity: "1".into(),
            unit: "片".into(),
        };
        store_diary_medication(&connection, "pc", &date, &row).unwrap();
        health.confirm_medication(&date, "08:30").unwrap();
        assert_eq!(health.medication_day().unwrap().groups[0].pending, 0);

        let other_day = ("2000-01-01".to_string(), "2000-01-01".to_string());
        health
            .merge_diary("pc", vec![], Some(&other_day), false)
            .unwrap();
        assert_eq!(health.medication_records().unwrap().len(), 2);

        let today = (date.clone(), date.clone());
        let (batches, _) = health
            .merge_diary("pc", vec![], Some(&today), false)
            .unwrap();
        assert_eq!(batches[&date].medication_records.len(), 1);
        assert_eq!(batches[&date].medication_records[0].name, "钙片");
        assert_eq!(health.medication_day().unwrap().groups[0].pending, 1);

        health.confirm_medication(&date, "08:30").unwrap();
        let (batches, _) = health
            .merge_diary("pc", vec![], Some(&today), false)
            .unwrap();
        assert_eq!(batches[&date].medication_records.len(), 2);
        assert_eq!(health.medication_day().unwrap().groups[0].pending, 0);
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
                    workouts: vec![],
                    medication_records: vec![],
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
        health.merge_diary("pc", days, None, false).unwrap();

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
            workouts: vec![],
            medication_records: vec![],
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
                vec![day(vec![remote.clone(), weight.clone()])],
                None,
                false,
            )
            .unwrap();
        assert_eq!(imported, 2);
        assert_eq!(push[date].len(), 3);
        assert_eq!(push[date].measurements[0].base, Some(Base { value: None }));
        assert_eq!(push[date].measurements[0].value, "7.0");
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
                false,
            )
            .unwrap();
        assert_eq!(
            delta[date]
                .measurements
                .iter()
                .find(|row| row.time == "09:10:00")
                .unwrap()
                .base,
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
                false,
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
