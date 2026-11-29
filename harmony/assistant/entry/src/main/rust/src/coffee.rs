use crate::{
    error::{CancelledReason, NetworkReason, NotConfiguredReason, ResponsError},
    network::ServiceRequest,
    service_proxy::ServiceProxy,
};
use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
pub struct Recipe {
    pub id: String,
    pub storage: String,
    pub revision: String,
    pub data: Value,
    #[serde(flatten)]
    metadata: serde_json::Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct BrewEntry {
    pub id: String,
    pub brewed_at: u64,
    pub method: BrewMethod,
    pub recipe_id: Option<String>,
    pub title: String,
    pub note: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrewMethod {
    Studio,
    Manual,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Change {
    Create {
        id: String,
        based_on_id: Option<String>,
        recipe: Value,
    },
    Update {
        id: String,
        base_revision: String,
        recipe: Value,
    },
}

impl Change {
    fn id(&self) -> &str {
        match self {
            Self::Create { id, .. } | Self::Update { id, .. } => id,
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Catalog {
    recipes: Vec<Recipe>,
    entries: Vec<BrewEntry>,
    changes: Vec<Change>,
    pending_entries: Vec<BrewEntry>,
}

#[derive(Serialize)]
pub struct CoffeeSnapshot {
    recipes: Vec<Recipe>,
    entries: Vec<BrewEntry>,
    pending: usize,
}

impl Catalog {
    fn snapshot(mut self) -> CoffeeSnapshot {
        self.entries.extend(self.pending_entries.iter().cloned());
        self.entries
            .sort_by(|a, b| b.brewed_at.cmp(&a.brewed_at).then_with(|| a.id.cmp(&b.id)));
        let mut seen = std::collections::HashSet::new();
        self.entries.retain(|entry| seen.insert(entry.id.clone()));
        for change in &self.changes {
            match change {
                Change::Create {
                    id,
                    based_on_id,
                    recipe,
                } => {
                    self.recipes.retain(|current| current.id != *id);
                    self.recipes.insert(
                        0,
                        Recipe {
                            id: id.clone(),
                            storage: "daily".into(),
                            revision: String::new(),
                            data: recipe.clone(),
                            metadata: json!({"based_on_id": based_on_id})
                                .as_object()
                                .unwrap()
                                .clone(),
                        },
                    );
                }
                Change::Update {
                    id,
                    base_revision,
                    recipe,
                } => {
                    if let Some(current) = self.recipes.iter_mut().find(|current| current.id == *id)
                    {
                        current.data = recipe.clone();
                    } else {
                        self.recipes.insert(
                            0,
                            Recipe {
                                id: id.clone(),
                                storage: "daily".into(),
                                revision: base_revision.clone(),
                                data: recipe.clone(),
                                metadata: Default::default(),
                            },
                        );
                    }
                }
            }
        }
        CoffeeSnapshot {
            pending: self.changes.len() + self.pending_entries.len(),
            recipes: self.recipes,
            entries: self.entries,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CoffeeError {
    Storage { message: String },
    Input { message: String },
    Remote { error: ResponsError },
}

impl From<ResponsError> for CoffeeError {
    fn from(error: ResponsError) -> Self {
        Self::Remote { error }
    }
}

fn storage_error() -> CoffeeError {
    CoffeeError::Storage {
        message: "无法读取或保存手机上的咖啡数据".into(),
    }
}

fn input_error(message: &str) -> CoffeeError {
    CoffeeError::Input {
        message: message.into(),
    }
}

#[derive(Deserialize)]
struct SyncResult {
    recipes: Vec<Recipe>,
    entries: Vec<BrewEntry>,
}

pub struct Coffee {
    proxy: Arc<ServiceProxy>,
    directory: PathBuf,
    disk: Mutex<()>,
    syncing: tokio::sync::Mutex<()>,
    brewing: tokio::sync::Mutex<()>,
}

impl Coffee {
    pub(crate) fn new(proxy: Arc<ServiceProxy>, directory: PathBuf) -> Self {
        Self {
            proxy,
            directory,
            disk: Mutex::new(()),
            syncing: tokio::sync::Mutex::new(()),
            brewing: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    fn path(&self, endpoint: &str) -> Result<PathBuf, CoffeeError> {
        if endpoint.is_empty() {
            return Ok(self.directory.join("local.json"));
        }
        if endpoint.len() != 64 || !endpoint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(input_error("电脑标识无效"));
        }
        Ok(self.directory.join(format!("{endpoint}.json")))
    }

    pub fn snapshot(&self, endpoint: &str) -> Result<CoffeeSnapshot, CoffeeError> {
        let _lock = self.disk.lock().unwrap();
        Ok(load(&self.path(endpoint)?)?.snapshot())
    }

    pub fn record_brew(
        &self,
        endpoint: &str,
        recipe_id: Option<String>,
        title: String,
        method: BrewMethod,
        note: Option<String>,
    ) -> Result<CoffeeSnapshot, CoffeeError> {
        let title = title.trim();
        let note = note
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if title.is_empty()
            || title.len() > 512
            || title.chars().any(char::is_control)
            || note.as_ref().is_some_and(|note| {
                note.len() > 2048
                    || note
                        .chars()
                        .any(|c| c.is_control() && c != '\n' && c != '\t')
            })
        {
            return Err(input_error("请填写有效的咖啡名称和备注"));
        }
        let _lock = self.disk.lock().unwrap();
        let path = self.path(endpoint)?;
        let mut catalog = load(&path)?;
        let brewed_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| input_error("手机时间无效"))?
            .as_millis() as u64;
        catalog.pending_entries.push(BrewEntry {
            id: Uuid::new_v4().to_string(),
            brewed_at,
            method,
            recipe_id,
            title: title.into(),
            note,
        });
        save(&path, &catalog)?;
        Ok(catalog.snapshot())
    }

    pub async fn save_recipe(
        &self,
        endpoint: &str,
        id: Option<String>,
        recipe: Value,
    ) -> Result<CoffeeSnapshot, CoffeeError> {
        let _syncing = self.syncing.lock().await;
        let _lock = self.disk.lock().unwrap();
        let path = self.path(endpoint)?;
        let mut catalog = load(&path)?;
        if recipe["title"]
            .as_str()
            .is_none_or(|title| title.trim().is_empty())
        {
            return Err(input_error("请填写配方名称"));
        }
        if let Some(change) = id
            .as_ref()
            .and_then(|id| catalog.changes.iter_mut().find(|change| change.id() == id))
        {
            match change {
                Change::Create {
                    recipe: pending, ..
                }
                | Change::Update {
                    recipe: pending, ..
                } => *pending = recipe,
            }
        } else {
            let base = if let Some(id) = id {
                Some(
                    catalog
                        .recipes
                        .iter()
                        .find(|item| item.id == id)
                        .ok_or_else(|| input_error("本地找不到该配方"))?,
                )
            } else {
                None
            };
            let change = match base {
                Some(base) if base.storage == "daily" => Change::Update {
                    id: base.id.clone(),
                    base_revision: base.revision.clone(),
                    recipe,
                },
                _ => Change::Create {
                    id: Uuid::new_v4().to_string(),
                    based_on_id: base.map(|item| item.id.clone()),
                    recipe,
                },
            };
            catalog.changes.push(change);
        }
        save(&path, &catalog)?;
        Ok(catalog.snapshot())
    }

    pub async fn sync(&self, endpoint: &str) -> Result<CoffeeSnapshot, CoffeeError> {
        let _syncing = self.syncing.lock().await;
        let target = self.proxy.snapshot();
        let current = target
            .endpoint_id
            .as_deref()
            .ok_or(NotConfiguredReason::ServiceNotSet)
            .map_err(ResponsError::from)?;
        if current != endpoint {
            return Err(ResponsError::from(CancelledReason::ServiceChanged).into());
        }
        let path = self.path(endpoint)?;
        let local = self.path("")?;
        // 没有选择电脑时录入的日志在首次同步时归入当前电脑。
        {
            let _lock = self.disk.lock().unwrap();
            let mut unassigned = load(&local)?;
            if !unassigned.pending_entries.is_empty() || !unassigned.changes.is_empty() {
                let mut catalog = load(&path)?;
                for entry in &unassigned.pending_entries {
                    if !catalog
                        .pending_entries
                        .iter()
                        .chain(&catalog.entries)
                        .any(|stored| stored.id == entry.id)
                    {
                        catalog.pending_entries.push(entry.clone());
                    }
                }
                for change in &unassigned.changes {
                    if !catalog
                        .changes
                        .iter()
                        .any(|stored| stored.id() == change.id())
                        && !catalog
                            .recipes
                            .iter()
                            .any(|stored| stored.id == change.id())
                    {
                        catalog.changes.push(change.clone());
                    }
                }
                save(&path, &catalog)?;
                unassigned.pending_entries.clear();
                unassigned.changes.clear();
                save(&local, &unassigned)?;
            }
        }
        // 锁定本轮配方和日志上限，后续录入的日志留到下一轮。
        let (mut changes_left, mut entries_left) = {
            let _lock = self.disk.lock().unwrap();
            let catalog = load(&path)?;
            (catalog.changes.len(), catalog.pending_entries.len())
        };
        loop {
            let (change, entries) = {
                let _lock = self.disk.lock().unwrap();
                let catalog = load(&path)?;
                let change = catalog
                    .changes
                    .first()
                    .filter(|_| changes_left > 0)
                    .cloned();
                let entries: Vec<_> = catalog
                    .pending_entries
                    .iter()
                    .take(entries_left.min(12))
                    .cloned()
                    .collect();
                (change, entries)
            };
            let request = ServiceRequest {
                method: Method::POST,
                path: "/xbloom/sync".into(),
                query: vec![],
                body: Some(json!({ "change": change, "entries": entries })),
            };
            let result = self
                .proxy
                .request::<SyncResult>(target.generation, request)
                .await;
            let response = match result {
                Ok(response) => response.data,
                Err(error) => {
                    // 即使一条待修改配方冲突，仍刷新电脑副本并回传咖啡日志。
                    if let ResponsError::Services(failure) = &error
                        && matches!(
                            failure.code.as_str(),
                            "recipe-conflict" | "recipe-read-only" | "recipe-not-found"
                        )
                        && change.is_some()
                    {
                        let request = ServiceRequest {
                            method: Method::POST,
                            path: "/xbloom/sync".into(),
                            query: vec![],
                            body: Some(json!({ "entries": entries })),
                        };
                        if let Ok(refreshed) = self
                            .proxy
                            .request::<SyncResult>(target.generation, request)
                            .await
                        {
                            self.apply_response(&path, refreshed.data, None, &entries)?;
                        }
                    }
                    return Err(error.into());
                }
            };
            let snapshot = self.apply_response(&path, response, change.as_ref(), &entries)?;
            changes_left = changes_left.saturating_sub(1);
            entries_left -= entries.len();
            if changes_left == 0 && entries_left == 0 {
                return Ok(snapshot);
            }
        }
    }

    fn apply_response(
        &self,
        path: &Path,
        response: SyncResult,
        change: Option<&Change>,
        entries: &[BrewEntry],
    ) -> Result<CoffeeSnapshot, CoffeeError> {
        if change.is_some_and(|change| {
            !response
                .recipes
                .iter()
                .any(|recipe| recipe.id == change.id())
        }) || entries.iter().any(|sent| !response.entries.contains(sent))
        {
            return Err(ResponsError::from(NetworkReason::InvalidResponse).into());
        }
        let _lock = self.disk.lock().unwrap();
        let mut catalog = load(path)?;
        catalog.recipes = response.recipes;
        catalog.entries = response.entries;
        if let Some(change) = change {
            catalog
                .changes
                .retain(|pending| pending.id() != change.id());
        }
        catalog
            .pending_entries
            .retain(|pending| !entries.iter().any(|entry| entry.id == pending.id));
        save(path, &catalog)?;
        Ok(catalog.snapshot())
    }
}

fn load(path: &Path) -> Result<Catalog, CoffeeError> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| storage_error()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Catalog::default()),
        Err(_) => Err(storage_error()),
    }
}

fn save(path: &Path, catalog: &Catalog) -> Result<(), CoffeeError> {
    let directory = path.parent().ok_or_else(storage_error)?;
    fs::create_dir_all(directory).map_err(|_| storage_error())?;
    let temporary = directory.join(format!(".{}.tmp", Uuid::new_v4()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        serde_json::to_writer(&mut file, catalog)?;
        file.flush()?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|_| storage_error())
}

impl Coffee {
    pub async fn brew(
        &self,
        endpoint: &str,
        recipe_id: String,
        transport: impl xbloom_device::BleTransport + Send,
        ready: impl FnOnce() + Send,
        cancelled: impl std::future::Future<Output = ()> + Send,
    ) -> Result<CoffeeSnapshot, CoffeeError> {
        let _brewing = self
            .brewing
            .try_lock()
            .map_err(|_| input_error("已有配方正在冲煮准备中"))?;
        let (title, recipe) = self.studio_recipe(endpoint, &recipe_id)?;
        let mut studio = xbloom_device::Studio::new(transport);
        studio
            .load(&recipe)
            .await
            .map_err(|error| input_error(&error.to_string()))?;
        ready();
        let started = tokio::select! {
            biased;
            result = studio.wait_for_start(Duration::from_secs(90)) => Some(result),
            _ = cancelled => None,
        };
        match started {
            Some(Ok(())) => {}
            result => {
                let cancelled = studio.cancel().await;
                return match result {
                    Some(Err(error)) => Err(input_error(&error.to_string())),
                    _ => {
                        cancelled.map_err(|error| input_error(&error.to_string()))?;
                        self.snapshot(endpoint)
                    }
                };
            }
        }
        self.record_brew(endpoint, Some(recipe_id), title, BrewMethod::Studio, None)
    }

    fn studio_recipe(
        &self,
        endpoint: &str,
        id: &str,
    ) -> Result<(String, xbloom_device::StudioRecipe), CoffeeError> {
        let snapshot = self.snapshot(endpoint)?;
        let recipe = snapshot
            .recipes
            .iter()
            .find(|item| item.id == id)
            .ok_or_else(|| input_error("本地找不到该配方"))?;
        studio_recipe(&recipe.data).map(|encoded| {
            (
                recipe.data["title"].as_str().unwrap_or("咖啡").to_owned(),
                encoded,
            )
        })
    }
}

fn studio_recipe(data: &Value) -> Result<xbloom_device::StudioRecipe, CoffeeError> {
    let brewing = &data["brewing"];
    let switch = |value: &Value| value.as_bool().map(|value| if value { 1 } else { 2 });
    let integer = |value: &Value| {
        value
            .as_f64()
            .filter(|value| *value >= 0.0 && *value <= 255.0 && value.fract() == 0.0)
            .map(|value| value as u8)
    };
    let pours: Vec<_> = data["pours"].as_array().into_iter().flatten().map(|pour| {
        json!({
            "volume": pour["volume_ml"], "temperature": pour["temperature_c"],
            "flowRate": pour["flow_ml_s"], "pausing": integer(&pour["pause_s"]),
            "pattern": match pour["pattern"].as_str() {
                Some("center") => Some(1), Some("spiral") => Some(2), Some("circle") => Some(3), _ => None
            },
            "isEnableVibrationBefore": switch(&pour["vibrate_before"]),
            "isEnableVibrationAfter": switch(&pour["vibrate_after"]),
        })
    }).collect();
    let native = json!({
        "adaptedModel": match data["model"].as_str() { Some("studio") => Some(1), Some("original") => Some(2), _ => None },
        "cupType": match brewing["cup_type"].as_str() { Some("xpod") => Some(1), Some("omni") => Some(2), Some("other") => Some(3), _ => None },
        "dose": brewing["dose_g"], "grinderSize": brewing["grind_size"], "rpm": integer(&brewing["rpm"]),
        "isSetGrinderSize": switch(&brewing["grinder_enabled"]),
        "isEnableBypassWater": switch(&brewing["bypass_enabled"]),
        "bypassVolume": brewing["bypass_ml"], "bypassTemp": brewing["bypass_temp_c"],
        "pourList": pours,
    });
    xbloom_device::StudioRecipe::try_from(&xbloom_recipes::Recipe(
        native.as_object().unwrap().clone(),
    ))
    .map_err(|error| input_error(&error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe() -> Value {
        let pour = json!({"volume_ml": 100, "temperature_c": 93, "flow_ml_s": 3.0,
            "pattern": "spiral", "pause_s": 0, "vibrate_before": false, "vibrate_after": false});
        json!({"title": "日常手冲", "model": "studio",
            "brewing": {"cup_type": "omni", "dose_g": 15, "grind_size": 63, "rpm": 120,
                "grinder_enabled": true, "bypass_enabled": false},
            "pours": [pour, pour]})
    }

    #[tokio::test]
    async fn local_changes_and_manual_history_survive_reopening() {
        let path = std::env::temp_dir().join(format!("loki-coffee-{}", Uuid::new_v4()));
        let workspace = crate::Workspace::open(crate::WorkspaceOptions::new({
            fs::create_dir(&path).unwrap();
            &path
        }))
        .unwrap();
        let coffee = workspace.open_coffee(path.join("cofee")).unwrap();
        let saved = coffee.save_recipe("", None, recipe()).await.unwrap();
        let id = saved.recipes[0].id.clone();
        let mut updated = recipe();
        updated["title"] = json!("更新后的配方");
        coffee
            .save_recipe("", Some(id.clone()), updated)
            .await
            .unwrap();
        coffee
            .record_brew(
                "",
                Some(id.clone()),
                "手冲".into(),
                BrewMethod::Manual,
                Some("备注".into()),
            )
            .unwrap();
        let reopened = load(&path.join("cofee/local.json")).unwrap().snapshot();
        assert_eq!(reopened.pending, 2);
        assert_eq!(reopened.recipes[0].id, id);
        assert_eq!(reopened.recipes[0].data["title"], "更新后的配方");
        assert_eq!(reopened.entries[0].recipe_id, Some(id));
        assert_eq!(reopened.entries[0].note.as_deref(), Some("备注"));
        assert!(coffee.snapshot(&"a".repeat(64)).unwrap().entries.is_empty());
        drop(coffee);
        tokio::task::spawn_blocking(move || {
            drop(workspace);
            fs::remove_dir_all(path).unwrap();
        })
        .await
        .unwrap();
    }

    struct StudioNotifications {
        pending: std::collections::VecDeque<Vec<u8>>,
    }

    impl StudioNotifications {
        fn reply(&mut self, command: u16, status: u8) {
            let mut frame = vec![0x58, 0x02, 0x07];
            frame.extend(command.to_le_bytes());
            frame.extend(13_u32.to_le_bytes());
            frame.extend([0xc1, status]);
            let mut crc = 0_u16;
            for byte in &frame {
                crc ^= u16::from(*byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ if crc & 1 != 0 { 0x8408 } else { 0 };
                }
            }
            frame.extend(crc.to_le_bytes());
            self.pending.push_back(frame);
        }
    }

    impl xbloom_device::BleTransport for StudioNotifications {
        async fn delay(&mut self, _: Duration) {}
        async fn notification(&mut self, _: Duration) -> Result<Option<Vec<u8>>, String> {
            Ok(self.pending.pop_front())
        }
        async fn write(&mut self, frame: &[u8]) -> Result<(), String> {
            match u16::from_le_bytes([frame[3], frame[4]]) {
                8100 => self.reply(8023, 0x01),
                8001 => {
                    self.reply(8023, 0x1f);
                    self.reply(8023, 0x22);
                    self.reply(8023, 0x3b);
                }
                _ => {}
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn studio_start_records_one_entry_after_confirmation() {
        let path = std::env::temp_dir().join(format!("loki-coffee-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        let workspace = crate::Workspace::open(crate::WorkspaceOptions::new(&path)).unwrap();
        let coffee = workspace.open_coffee(path.join("cofee")).unwrap();
        let snapshot = coffee.save_recipe("", None, recipe()).await.unwrap();
        let id = snapshot.recipes[0].id.clone();
        let transport = StudioNotifications {
            pending: Default::default(),
        };
        let logged = coffee
            .brew(
                "",
                id.clone(),
                transport,
                || {
                    assert!(coffee.snapshot("").unwrap().entries.is_empty());
                },
                std::future::pending(),
            )
            .await
            .unwrap();
        assert_eq!(logged.entries.len(), 1);
        assert_eq!(logged.entries[0].method, BrewMethod::Studio);
        assert_eq!(logged.entries[0].recipe_id.as_deref(), Some(id.as_str()));
        drop(coffee);
        tokio::task::spawn_blocking(move || {
            drop(workspace);
            fs::remove_dir_all(path).unwrap();
        })
        .await
        .unwrap();
    }
}
