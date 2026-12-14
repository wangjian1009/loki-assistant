use std::{
    collections::BTreeMap,
    fs, io,
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use loki_service_proxy::{archive::ArchiveItem, error::ResponsError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::{ArchiveLocalItem, create_file, temporary_name};

const PREVIEW_LIMIT: usize = 24;
const CHANGE_LIMIT: usize = 128;

#[derive(Clone, Debug, Default, Serialize)]
pub struct ArchiveSnapshot {
    pub endpoint_id: Option<String>,
    pub items: Vec<ArchiveRecord>,
    pub changes: Vec<ArchiveChange>,
    pub syncing: bool,
    pub loaded: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ArchiveRecord {
    Pending { key: String, item: ArchiveLocalItem },
    Archived { key: String, item: ArchiveItem },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArchiveChange {
    pub sequence: u64,
    pub name: String,
    pub kind: ChangeKind,
    #[serde(default)]
    pub source: ChangeSource,
    pub timestamp_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSource {
    Pending,
    #[default]
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Updated,
    Deleted,
}

pub(super) type PreviewKey = (u64, String, String, String);

#[derive(Clone)]
pub(super) enum PreviewTransfer {
    Reading(u64, Option<u64>),
    Finished(Result<Vec<u8>, ResponsError>),
}

pub(super) enum PreviewRequest {
    Cached(Vec<u8>),
    Transfer {
        receiver: watch::Receiver<PreviewTransfer>,
        download: Option<(
            PreviewKey,
            Option<ArchiveItem>,
            watch::Sender<PreviewTransfer>,
        )>,
    },
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Downloaded {
    endpoint_id: Option<String>,
    items: Vec<ArchiveItem>,
    changes: Vec<ArchiveChange>,
    #[serde(default)]
    local: Vec<ArchiveLocalItem>,
}

pub(super) struct Catalog {
    root: PathBuf,
    data: Downloaded,
    selected: Option<String>,
    sequence: u64,
    revision: u64,
    syncing: bool,
    error: Option<String>,
    output: watch::Sender<ArchiveSnapshot>,
    transfers: BTreeMap<PreviewKey, watch::Receiver<PreviewTransfer>>,
}

impl Catalog {
    pub(super) fn new(root: PathBuf, output: watch::Sender<ArchiveSnapshot>) -> Self {
        let data: Downloaded = fs::read(root.join("list.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let sequence = data.changes.last().map_or(0, |change| change.sequence);
        Self {
            root,
            data,
            selected: None,
            sequence,
            revision: 0,
            syncing: false,
            error: None,
            output,
            transfers: BTreeMap::new(),
        }
    }

    pub(super) fn set_local(&mut self, items: Vec<ArchiveLocalItem>) {
        if self.data.local == items {
            return;
        }
        let previous = std::mem::replace(&mut self.data.local, items);
        let current: BTreeMap<_, _> = self
            .data
            .local
            .iter()
            .map(|item| (&item.id, item))
            .collect();
        let old: BTreeMap<_, _> = previous.iter().map(|item| (&item.id, item)).collect();
        let mut changes = Vec::new();
        for item in &self.data.local {
            match old.get(&item.id) {
                None => changes.push((item.name.clone(), ChangeKind::Added)),
                Some(prior) if prior.name != item.name || prior.phase != item.phase => {
                    changes.push((item.name.clone(), ChangeKind::Updated));
                }
                _ => {}
            }
        }
        for item in &previous {
            if !current.contains_key(&item.id) {
                changes.push((item.name.clone(), ChangeKind::Deleted));
            }
        }
        if !changes.is_empty() {
            for (name, kind) in changes {
                self.record(&name, kind, ChangeSource::Pending);
            }
            self.persist();
        }
        self.publish();
    }

    pub(super) fn select(&mut self, endpoint: Option<String>) {
        if self.selected == endpoint {
            return;
        }
        self.selected = endpoint;
        self.revision += 1;
        self.syncing = false;
        self.error = None;
        // 只保留一个归档缓存，切换电脑时等待新快照替换。
        self.publish();
    }

    pub(super) fn begin(&mut self, endpoint: &str) -> u64 {
        if self.selected.as_deref() == Some(endpoint) {
            self.syncing = true;
            self.error = None;
            self.publish();
        }
        self.revision
    }

    pub(super) fn failed(&mut self, endpoint: &str, revision: u64, error: Option<String>) {
        if self.selected.as_deref() == Some(endpoint) && self.revision == revision {
            self.syncing = false;
            self.error = error;
            self.publish();
        }
    }

    pub(super) fn replace(&mut self, endpoint: &str, revision: u64, items: Vec<ArchiveItem>) {
        if self.selected.as_deref() != Some(endpoint) || revision != self.revision {
            return;
        }
        let newly_loaded = self.data.endpoint_id.as_deref() != Some(endpoint);
        let previous = if self.data.endpoint_id.as_deref() == Some(endpoint) {
            std::mem::take(&mut self.data.items)
        } else {
            let _ = fs::remove_dir_all(self.root.join("previews"));
            self.data
                .changes
                .retain(|change| change.source == ChangeSource::Pending);
            Vec::new()
        };
        let old: BTreeMap<_, _> = previous.iter().map(|item| (&item.name, item)).collect();
        let new: BTreeMap<_, _> = items.iter().map(|item| (&item.name, item)).collect();
        for item in &items {
            match old.get(&item.name) {
                None => self.record(&item.name, ChangeKind::Added, ChangeSource::Archived),
                Some(prior) if *prior != item => {
                    self.remove_preview(prior);
                    self.record(&item.name, ChangeKind::Updated, ChangeSource::Archived);
                }
                _ => {}
            }
        }
        for item in &previous {
            if !new.contains_key(&item.name) {
                self.remove_preview(item);
                self.record(&item.name, ChangeKind::Deleted, ChangeSource::Archived);
            }
        }
        self.data.endpoint_id = Some(endpoint.to_owned());
        self.data.items = items;
        self.syncing = false;
        self.error = None;
        if newly_loaded || self.data.items != previous {
            self.persist();
        }
        self.publish();
    }

    pub(super) fn remove(&mut self, endpoint: &str, name: &str) {
        if self.selected.as_deref() != Some(endpoint) {
            return;
        }
        self.revision += 1;
        self.syncing = false;
        if self.data.endpoint_id.as_deref() != Some(endpoint) {
            return;
        }
        if let Some(index) = self.data.items.iter().position(|item| item.name == name) {
            let item = self.data.items.remove(index);
            self.remove_preview(&item);
            self.record(name, ChangeKind::Deleted, ChangeSource::Archived);
            self.persist();
        }
        self.publish();
    }

    pub(super) fn preview(
        &mut self,
        generation: u64,
        endpoint: String,
        name: String,
    ) -> PreviewRequest {
        let item = if self.selected.as_ref() == Some(&endpoint)
            && self.data.endpoint_id.as_ref() == Some(&endpoint)
        {
            self.data
                .items
                .iter()
                .find(|item| item.name == name)
                .cloned()
        } else {
            None
        };
        if let Some(item) = &item
            && let Ok(bytes) = fs::read(self.preview_path(item))
        {
            return PreviewRequest::Cached(bytes);
        }
        let revision = item
            .as_ref()
            .map_or_else(String::new, |item| item.revision.clone());
        let key = (generation, endpoint, name, revision);
        if let Some(existing) = self.transfers.get(&key) {
            return PreviewRequest::Transfer {
                receiver: existing.clone(),
                download: None,
            };
        }
        let (sender, receiver) = watch::channel(PreviewTransfer::Reading(0, None));
        self.transfers.insert(key.clone(), receiver.clone());
        PreviewRequest::Transfer {
            receiver,
            download: Some((key, item, sender)),
        }
    }

    pub(super) fn missing_previews(&self) -> Option<(String, Vec<String>)> {
        let endpoint = self.selected.as_ref()?;
        if self.data.endpoint_id.as_ref() != Some(endpoint) {
            return None;
        }
        let names = self
            .data
            .items
            .iter()
            .filter(|item| item.preview.is_some())
            .take(PREVIEW_LIMIT)
            .filter(|item| !self.preview_path(item).is_file())
            .map(|item| item.name.clone())
            .collect();
        Some((endpoint.clone(), names))
    }

    pub(super) fn finish_preview(&mut self, key: &PreviewKey) {
        self.transfers.remove(key);
    }

    pub(super) fn save_preview(&self, endpoint: &str, item: &ArchiveItem, bytes: &[u8]) {
        if self.selected.as_deref() != Some(endpoint)
            || self.data.endpoint_id.as_deref() != Some(endpoint)
            || !self.data.items.contains(item)
        {
            return;
        }
        let path = self.preview_path(item);
        if write_cache(&path, bytes).is_ok() {
            let _ = trim_previews(&self.root.join("previews"));
        }
    }

    fn preview_path(&self, item: &ArchiveItem) -> PathBuf {
        let hash = Sha256::digest(format!("{}\0{}", item.name, item.revision));
        let name: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        self.root.join("previews").join(name)
    }

    fn remove_preview(&self, item: &ArchiveItem) {
        let _ = fs::remove_file(self.preview_path(item));
    }

    fn record(&mut self, name: &str, kind: ChangeKind, source: ChangeSource) {
        self.sequence += 1;
        self.data.changes.push(ArchiveChange {
            sequence: self.sequence,
            name: name.to_owned(),
            kind,
            source,
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_millis() as u64),
        });
        if self.data.changes.len() > CHANGE_LIMIT {
            self.data.changes.remove(0);
        }
    }

    fn persist(&self) {
        if let Ok(bytes) = serde_json::to_vec(&self.data) {
            let _ = write_cache(&self.root.join("list.json"), &bytes);
        }
    }

    fn publish(&self) {
        let loaded = self.selected.is_some() && self.selected == self.data.endpoint_id;
        let mut items = Vec::new();
        if loaded {
            items.extend(self.data.items.iter().map(|item| ArchiveRecord::Archived {
                key: format!("remote:{}:{}", item.name, item.revision),
                item: item.clone(),
            }));
        }
        items.extend(self.data.local.iter().map(|item| ArchiveRecord::Pending {
            key: format!("local:{}:{:?}:{}", item.id, item.phase, item.progress),
            item: item.clone(),
        }));
        items.sort_by(|left, right| record_name(right).cmp(record_name(left)));
        self.output.send_replace(ArchiveSnapshot {
            endpoint_id: self.selected.clone(),
            items,
            changes: self
                .data
                .changes
                .iter()
                .filter(|change| loaded || change.source == ChangeSource::Pending)
                .cloned()
                .collect(),
            syncing: self.syncing,
            loaded,
            error: self.error.clone(),
        });
    }
}

fn record_name(record: &ArchiveRecord) -> &str {
    match record {
        ArchiveRecord::Pending { item, .. } => &item.name,
        ArchiveRecord::Archived { item, .. } => &item.name,
    }
}

fn write_cache(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path.parent().expect("缓存应位于目录中");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    let temporary = directory.join(format!(".{}", temporary_name()));
    let result = (|| {
        create_file(temporary.clone())?.write_all(bytes)?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn trim_previews(directory: &Path) -> io::Result<()> {
    let mut previews = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b".") {
            previews.push((entry.metadata()?.modified()?, entry.path()));
        }
    }
    previews.sort_unstable_by(|left, right| right.cmp(left));
    for (_, path) in previews.into_iter().skip(PREVIEW_LIMIT) {
        let _ = fs::remove_file(path);
    }
    Ok(())
}
