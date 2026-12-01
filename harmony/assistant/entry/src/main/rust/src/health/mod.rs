use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::NaiveDate;
use rusqlite::{Connection, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::PathBuf, time::Duration};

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
                "CREATE TABLE IF NOT EXISTS health_steps (
                 source_id TEXT NOT NULL, date TEXT NOT NULL,
                 steps INTEGER NOT NULL CHECK (steps >= 0),
                 pending INTEGER NOT NULL DEFAULT 1 CHECK (pending IN (0, 1)),
                 PRIMARY KEY (source_id, date)
             );",
            )
            .map_err(|_| STORAGE_ERROR)?;
        Ok(connection)
    }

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
        let mut connection = self.open()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        let mut changed = 0;
        for total in totals {
            changed += transaction
                .execute(
                    "INSERT INTO health_steps (source_id, date, steps) VALUES (?1, ?2, ?3)
                 ON CONFLICT (source_id, date) DO UPDATE SET steps = excluded.steps, pending = 1
                 WHERE health_steps.steps <> excluded.steps",
                    params![source_id, total.date, total.steps],
                )
                .map_err(|_| STORAGE_ERROR)? as u32;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR)?;
        Ok(changed)
    }

    pub fn step_history(&self) -> HealthResult<HealthStepHistory> {
        let mut connection = self.open()?;
        let snapshot = connection.transaction().map_err(|_| STORAGE_ERROR)?;
        let pending = snapshot
            .query_row(
                "SELECT count(*) FROM health_steps WHERE pending = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE_ERROR)?;
        let mut statement = snapshot.prepare(
            "SELECT source_id, date, steps FROM health_steps ORDER BY date DESC, source_id LIMIT 30",
        ).map_err(|_| STORAGE_ERROR)?;
        let records = statement
            .query_map([], |row| {
                Ok(HealthStepRecord {
                    source_id: row.get(0)?,
                    date: row.get(1)?,
                    steps: row.get(2)?,
                })
            })
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        Ok(HealthStepHistory { records, pending })
    }
}
