use super::{Health, HealthResult, STORAGE_ERROR};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;

/// 日记中一次运动的摘要，使用日记表格中的时间精度和显示单位。
#[derive(Debug, Deserialize)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct WorkoutRecord {
    #[serde(default)]
    pub date: String,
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

pub(super) fn store_workout(
    connection: &Connection,
    endpoint: &str,
    date: &str,
    row: WorkoutRecord,
) -> HealthResult<u32> {
    let existing = connection
        .query_row(
            "SELECT 1 FROM health_workout WHERE date = ?1 AND start_time = ?2 AND source = ?3",
            params![date, row.start_time, row.source],
            |row| row.get::<_, i32>(0),
        )
        .optional()
        .map_err(|_| STORAGE_ERROR)?;
    connection
        .execute(
            "INSERT INTO health_workout
              (date, activity, start_time, end_time, duration, distance, energy, average_heart_rate,
               max_heart_rate, source, source_name, synced_endpoint)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT (date, start_time, source) DO UPDATE SET
               activity = excluded.activity, end_time = excluded.end_time, duration = excluded.duration,
               distance = excluded.distance, energy = excluded.energy, average_heart_rate = excluded.average_heart_rate,
               max_heart_rate = excluded.max_heart_rate, source_name = excluded.source_name,
               synced_endpoint = excluded.synced_endpoint
             WHERE (activity, end_time, duration, distance, energy, average_heart_rate, max_heart_rate,
                    source_name, synced_endpoint) IS NOT
                   (excluded.activity, excluded.end_time, excluded.duration, excluded.distance, excluded.energy,
                    excluded.average_heart_rate, excluded.max_heart_rate, excluded.source_name, excluded.synced_endpoint)",
            params![
                date, row.activity, row.start_time, row.end_time, row.duration, row.distance, row.energy,
                row.average_heart_rate, row.max_heart_rate, row.source, row.source_name, endpoint
            ],
        )
        .map_err(|_| STORAGE_ERROR)?;
    Ok(u32::from(existing.is_none()))
}

impl Health {
    /// 按记录日期和开始时间倒序读取本机运动记录。
    pub fn workouts(&self) -> HealthResult<Vec<WorkoutRecord>> {
        let connection = self.open()?;
        let mut statement = connection
            .prepare(
                "SELECT date, activity, start_time, end_time, duration,
                        distance, energy, average_heart_rate, max_heart_rate, source, source_name
                 FROM health_workout ORDER BY date DESC, start_time DESC, source",
            )
            .map_err(|_| STORAGE_ERROR)?;
        statement
            .query_map([], |row| {
                Ok(WorkoutRecord {
                    date: row.get(0)?,
                    activity: row.get(1)?,
                    start_time: row.get(2)?,
                    end_time: row.get(3)?,
                    duration: row.get(4)?,
                    distance: row.get(5)?,
                    energy: row.get(6)?,
                    average_heart_rate: row.get(7)?,
                    max_heart_rate: row.get(8)?,
                    source: row.get(9)?,
                    source_name: row.get(10)?,
                })
            })
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR.to_owned())
    }
}
