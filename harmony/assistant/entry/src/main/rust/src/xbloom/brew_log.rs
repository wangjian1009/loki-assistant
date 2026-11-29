use super::{BrewParameters, XbloomError, XbloomRecipe, XbloomResult, read_json, save_json};
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct NewBrewLog {
    pub title: String,
    pub brewed_at: u64,
    pub method: BrewMethod,
    pub recipe_snapshot: Option<XbloomRecipe>,
    pub used_parameters: Option<BrewParameters>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BrewLog {
    pub id: String,
    pub title: String,
    pub brewed_at: u64,
    pub method: BrewMethod,
    pub recipe_snapshot: Option<XbloomRecipe>,
    pub used_parameters: Option<BrewParameters>,
    pub notes: Vec<BrewNote>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrewMethod {
    Studio,
    Manual,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BrewNote {
    pub text: String,
    pub added_at: u64,
}

pub(super) struct LogStore {
    directory: PathBuf,
    files: Mutex<()>,
}

impl LogStore {
    pub(super) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            files: Mutex::new(()),
        }
    }

    pub(super) fn add(&self, input: NewBrewLog) -> XbloomResult<BrewLog> {
        let title = input.title.trim();
        if title.is_empty() {
            return Err(XbloomError::invalid_input("请填写咖啡名称"));
        }
        if input
            .recipe_snapshot
            .as_ref()
            .is_some_and(|recipe| !recipe.valid())
        {
            return Err(XbloomError::invalid_input("配方快照缺少名称或标识"));
        }
        let date = brew_date(input.brewed_at)?;
        let log = BrewLog {
            id: Uuid::new_v4().to_string(),
            title: title.into(),
            brewed_at: input.brewed_at,
            method: input.method,
            recipe_snapshot: input.recipe_snapshot,
            used_parameters: input.used_parameters,
            notes: Vec::new(),
        };
        let _guard = self.files.lock().unwrap();
        let path = self
            .directory
            .join(date.format("%Y-%m-%d.json").to_string());
        let mut logs = read_logs(&path)?;
        logs.push(log.clone());
        write_logs(&path, &logs)?;
        Ok(log)
    }

    pub(super) fn recent(&self, limit: usize) -> XbloomResult<Vec<BrewLog>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let _guard = self.files.lock().unwrap();
        let mut logs = Vec::new();
        for path in self.daily_files()? {
            logs.extend(read_logs(&path)?);
        }
        // 按实际时间排序，系统时区变更后也能正确跨文件取最近的记录。
        logs.sort_unstable_by(|a, b| b.brewed_at.cmp(&a.brewed_at).then_with(|| a.id.cmp(&b.id)));
        logs.truncate(limit);
        Ok(logs)
    }

    pub(super) fn add_note(&self, log_id: &str, text: &str) -> XbloomResult<BrewLog> {
        let text = text.trim();
        if text.is_empty() {
            return Err(XbloomError::invalid_input("请填写备注"));
        }
        let added_at = u64::try_from(Utc::now().timestamp_millis())
            .map_err(|_| XbloomError::invalid_input("手机时间无效"))?;
        let _guard = self.files.lock().unwrap();
        for path in self.daily_files()? {
            let mut logs = read_logs(&path)?;
            if let Some(log) = logs.iter_mut().find(|log| log.id == log_id) {
                log.notes.push(BrewNote {
                    text: text.into(),
                    added_at,
                });
                let updated = log.clone();
                write_logs(&path, &logs)?;
                return Ok(updated);
            }
        }
        Err(XbloomError::NotFound {
            message: "找不到该冲煮记录".into(),
        })
    }

    fn daily_files(&self) -> XbloomResult<Vec<PathBuf>> {
        let unreadable = |_| XbloomError::storage("无法读取咖啡日志目录");
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(unreadable(error)),
        };
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(unreadable)?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|stem| {
                        stem.len() == 10 && NaiveDate::parse_from_str(stem, "%Y-%m-%d").is_ok()
                    })
                && entry.file_type().map_err(unreadable)?.is_file()
            {
                paths.push(path);
            }
        }
        Ok(paths)
    }
}

fn brew_date(timestamp: u64) -> XbloomResult<NaiveDate> {
    i64::try_from(timestamp)
        .ok()
        .and_then(DateTime::from_timestamp_millis)
        .map(|time| time.with_timezone(&Local).date_naive())
        .filter(|date| (0..=9999).contains(&date.year()))
        .ok_or_else(|| XbloomError::invalid_input("冲煮时间无效"))
}

fn read_logs(path: &Path) -> XbloomResult<Vec<BrewLog>> {
    read_json(path)
        .map(Option::unwrap_or_default)
        .map_err(|_| XbloomError::storage("无法读取咖啡日志"))
}

fn write_logs(path: &Path, logs: &[BrewLog]) -> XbloomResult<()> {
    save_json(path, logs).map_err(|_| XbloomError::storage("无法保存咖啡日志"))
}
