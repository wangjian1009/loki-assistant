mod brew_log;

pub use brew_log::{BrewLog, BrewMethod, BrewNote, NewBrewLog};

use crate::{
    actor::Actor,
    error::{CancelledReason, NetworkReason, NotConfiguredReason, ResponsError},
    network::ServiceRequest,
    service_proxy::ServiceProxy,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
};
use uuid::Uuid;

pub type XbloomResult<T> = Result<T, XbloomError>;

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum XbloomError {
    InvalidInput { message: String },
    NotFound { message: String },
    Storage { message: String },
    Remote { error: ResponsError },
}

impl XbloomError {
    pub(crate) fn invalid_input(message: &str) -> Self {
        Self::InvalidInput {
            message: message.into(),
        }
    }

    fn storage(message: &str) -> Self {
        Self::Storage {
            message: message.into(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct XbloomSyncSummary {
    pub recipe_count: usize,
    pub changed: bool,
}

#[derive(Debug, Serialize)]
pub struct RecipeSummary {
    pub id: String,
    pub title: String,
    pub model: Option<Model>,
    pub cup_type: Option<CupType>,
    pub dose_g: Option<f64>,
    pub water_ml: Option<f64>,
    pub pour_count: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct XbloomRecipe {
    pub id: String,
    pub storage: Storage,
    pub region: Option<String>,
    pub source: Option<String>,
    pub saved_on: Option<String>,
    pub based_on_id: Option<String>,
    pub data: XbloomRecipeData,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct XbloomRecipeData {
    pub title: String,
    pub url: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub model: Option<Model>,
    pub coffee: Option<String>,
    pub roaster: Option<String>,
    pub origin: Option<String>,
    pub process: Option<String>,
    pub flavor_notes: Option<String>,
    pub parameters: BrewParameters,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct BrewParameters {
    #[serde(default)]
    pub brewing: XbloomBrewing,
    #[serde(default)]
    pub pours: Vec<XbloomPour>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct XbloomBrewing {
    pub cup_type: Option<CupType>,
    pub dose_g: Option<f64>,
    pub water_ratio: Option<f64>,
    pub water_ml: Option<f64>,
    pub grinder_enabled: Option<bool>,
    pub grind_size: Option<f64>,
    pub rpm: Option<f64>,
    pub bypass_enabled: Option<bool>,
    pub bypass_ml: Option<f64>,
    pub bypass_temp_c: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct XbloomPour {
    pub volume_ml: Option<f64>,
    pub temperature_c: Option<f64>,
    pub flow_ml_s: Option<f64>,
    pub pattern: Option<Pattern>,
    pub pause_s: Option<f64>,
    pub vibrate_before: Option<bool>,
    pub vibrate_after: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Storage {
    Library,
    Daily,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Model {
    Studio,
    Original,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CupType {
    #[serde(rename = "xpod")]
    XPod,
    Omni,
    Other,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pattern {
    Center,
    Spiral,
    Circle,
}

impl XbloomRecipe {
    fn valid(&self) -> bool {
        !self.id.trim().is_empty() && !self.data.title.trim().is_empty()
    }

    fn matches(&self, query: &str) -> bool {
        let data = &self.data;
        [
            Some(data.title.as_str()),
            data.coffee.as_deref(),
            data.roaster.as_deref(),
            data.origin.as_deref(),
            data.process.as_deref(),
            data.flavor_notes.as_deref(),
        ]
        .into_iter()
        .flatten()
        .chain(data.tags.iter().map(String::as_str))
        .any(|field| field.to_lowercase().contains(query))
    }

    fn into_summary(self) -> RecipeSummary {
        let data = self.data;
        let brewing = data.parameters.brewing;
        RecipeSummary {
            id: self.id,
            title: data.title,
            model: data.model,
            cup_type: brewing.cup_type,
            dose_g: brewing.dose_g,
            water_ml: brewing.water_ml,
            pour_count: data.parameters.pours.len(),
        }
    }
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Snapshot {
    api_version: String,
    recipes: Vec<XbloomRecipe>,
}

impl Snapshot {
    fn parse(mut value: Value) -> io::Result<Self> {
        // 电脑协议和旧缓存将整杯参数与注水段放在同一层。
        if let Some(recipes) = value.get_mut("recipes").and_then(Value::as_array_mut) {
            for recipe in recipes {
                if let Some(data) = recipe.get_mut("data").and_then(Value::as_object_mut)
                    && !data.contains_key("parameters")
                {
                    let parameters = ["brewing", "pours"]
                        .into_iter()
                        .filter_map(|key| data.remove(key).map(|value| (key.to_owned(), value)))
                        .collect();
                    data.insert("parameters".into(), Value::Object(parameters));
                }
            }
        }
        let snapshot: Self = serde_json::from_value(value)?;
        let mut ids = HashSet::new();
        if snapshot.api_version != "1"
            || !snapshot
                .recipes
                .iter()
                .all(|recipe| recipe.valid() && ids.insert(&recipe.id))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(snapshot)
    }

    fn read(path: &Path) -> io::Result<Option<Self>> {
        read_json(path)?.map(Self::parse).transpose()
    }
}

pub struct Xbloom {
    proxy: Arc<ServiceProxy>,
    directory: PathBuf,
    syncing: mpsc::Sender<RecipeSync>,
    logs: Actor<brew_log::LogStore>,
}

struct RecipeSync {
    generation: u64,
    path: PathBuf,
    reply: oneshot::Sender<XbloomResult<XbloomSyncSummary>>,
}

impl Xbloom {
    pub(crate) fn new(
        proxy: Arc<ServiceProxy>,
        directory: PathBuf,
        executor: &Handle,
    ) -> Result<Self, String> {
        let logs = Actor::start(
            "loki-xbloom-logs",
            brew_log::LogStore::new(directory.join("brew-logs")),
        )
        .map_err(|_| "无法启动冲煮日志任务")?;
        let (syncing, mut requests) = mpsc::channel::<RecipeSync>(16);
        let target = proxy.clone();
        executor.spawn(async move {
            while let Some(RecipeSync { generation, path, mut reply }) = requests.recv().await {
                let response = tokio::select! {
                    biased;
                    _ = reply.closed() => continue,
                    response = target.request::<Value>(generation, ServiceRequest::get("/xbloom/recipes")) => response,
                };
                let result = match response {
                    Ok(response) => save_recipes(path, response.data).await,
                    Err(error) => Err(XbloomError::Remote { error }),
                };
                let _ = reply.send(result);
            }
        });
        Ok(Self {
            proxy,
            directory,
            syncing,
            logs,
        })
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    fn path(&self, endpoint: &str) -> PathBuf {
        // Endpoint ID 由共享网络模块提供，已解析为固定长度的标识。
        self.directory.join(format!("recipes-{endpoint}.json"))
    }

    async fn local_snapshot(&self) -> XbloomResult<Option<Snapshot>> {
        let target = self.proxy.snapshot();
        let Some(endpoint) = target.endpoint_id else {
            return Ok(None);
        };
        let path = self.path(&endpoint);
        let snapshot = local_io(move || {
            Snapshot::read(&path).map_err(|_| XbloomError::storage("无法读取本地配方，请重新同步"))
        })
        .await?;
        if self.proxy.snapshot().generation != target.generation {
            return Err(XbloomError::Remote {
                error: CancelledReason::ServiceChanged.into(),
            });
        }
        Ok(snapshot)
    }

    pub async fn search(&self, query: &str) -> XbloomResult<Option<Vec<RecipeSummary>>> {
        let query = query.trim().to_lowercase();
        Ok(self.local_snapshot().await?.map(|snapshot| {
            snapshot
                .recipes
                .into_iter()
                .filter(|recipe| query.is_empty() || recipe.matches(&query))
                .map(XbloomRecipe::into_summary)
                .collect()
        }))
    }

    pub async fn recipe(&self, id: &str) -> XbloomResult<Option<XbloomRecipe>> {
        Ok(self
            .local_snapshot()
            .await?
            .and_then(|snapshot| snapshot.recipes.into_iter().find(|recipe| recipe.id == id)))
    }

    pub async fn sync(&self) -> XbloomResult<XbloomSyncSummary> {
        let target = self.proxy.snapshot();
        let endpoint = target.endpoint_id.ok_or_else(|| XbloomError::Remote {
            error: NotConfiguredReason::ServiceNotSet.into(),
        })?;
        let (reply, response) = oneshot::channel();
        let stopped = || XbloomError::Remote {
            error: CancelledReason::NetworkClosed.into(),
        };
        self.syncing
            .send(RecipeSync {
                generation: target.generation,
                path: self.path(&endpoint),
                reply,
            })
            .await
            .map_err(|_| stopped())?;
        response.await.map_err(|_| stopped())?
    }

    pub async fn add_brew_log(&self, input: NewBrewLog) -> XbloomResult<BrewLog> {
        self.logs
            .request_async(move |logs| logs.add(input))
            .await
            .ok_or_else(|| XbloomError::storage("无法访问本地咖啡数据"))?
    }

    pub async fn brew_logs(&self, limit: usize) -> XbloomResult<Vec<BrewLog>> {
        self.logs
            .request_async(move |logs| logs.recent(limit))
            .await
            .ok_or_else(|| XbloomError::storage("无法访问本地咖啡数据"))?
    }

    pub async fn add_brew_note(&self, log_id: &str, text: &str) -> XbloomResult<BrewLog> {
        let log_id = log_id.to_owned();
        let text = text.to_owned();
        self.logs
            .request_async(move |logs| logs.add_note(&log_id, &text))
            .await
            .ok_or_else(|| XbloomError::storage("无法访问本地咖啡数据"))?
    }
}

async fn save_recipes(path: PathBuf, data: Value) -> XbloomResult<XbloomSyncSummary> {
    let snapshot = Snapshot::parse(data).map_err(|_| XbloomError::Remote {
        error: NetworkReason::InvalidResponse.into(),
    })?;
    local_io(move || {
        let changed = Snapshot::read(&path).ok().flatten().as_ref() != Some(&snapshot);
        if changed {
            save_json(&path, &snapshot).map_err(|_| XbloomError::storage("无法保存本地配方"))?;
        }
        Ok(XbloomSyncSummary {
            recipe_count: snapshot.recipes.len(),
            changed,
        })
    })
    .await
}

async fn local_io<T: Send + 'static>(
    action: impl FnOnce() -> XbloomResult<T> + Send + 'static,
) -> XbloomResult<T> {
    tokio::task::spawn_blocking(action)
        .await
        .map_err(|_| XbloomError::storage("无法访问本地咖啡数据"))?
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn save_json(path: &Path, data: &(impl Serialize + ?Sized)) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory)?;
    let temporary = directory.join(format!("{}.tmp", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        serde_json::to_writer(&mut file, data)?;
        file.flush()?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests;
