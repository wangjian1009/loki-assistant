use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{sync::watch, task::JoinHandle};
use uuid::Uuid;

use crate::actor::Actor;
use crate::service_proxy::{DeviceConnection, ServiceProxy, ServiceSnapshot};

use super::{
    Dy, Playback, Video,
    cache::{Cache, now_ms, write_json},
    downloads::Downloads,
    parse_video_id,
};

const PREFETCH: usize = 5;
const PREVIEWS: usize = 5;
const VIDEO_SEARCH_COLLECTION_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CollectionKey {
    Search { keyword: String },
    Author { author_id: String },
    LegacyAuthor { name: String },
}

#[derive(Clone, Deserialize, Serialize)]
struct StoredCollection {
    version: u32,
    id: Uuid,
    kind: String,
    name: String,
    author_id: Option<String>,
    items: Vec<Video>,
    #[serde(default)]
    downloaded_ids: Vec<String>,
    position: Option<String>,
    next_page: Option<u32>,
    #[serde(default)]
    updated_at: u64,
    last_opened_at: Option<u64>,
}

impl StoredCollection {
    fn key(&self) -> CollectionKey {
        if self.kind == "keyword" {
            CollectionKey::Search {
                keyword: self.name.clone(),
            }
        } else if let Some(author_id) = &self.author_id {
            CollectionKey::Author {
                author_id: author_id.clone(),
            }
        } else {
            CollectionKey::LegacyAuthor {
                name: self.name.clone(),
            }
        }
    }

    fn last_opened(&self) -> u64 {
        self.last_opened_at.unwrap_or(self.updated_at)
    }

    fn needs_search_refresh(&self) -> bool {
        self.kind == "keyword" && self.version == 1
    }

    fn request_page(&self) -> u32 {
        if self.needs_search_refresh() {
            return 1;
        }
        self.next_page.unwrap_or(1)
    }
}

struct Group {
    data: StoredCollection,
    favorite: bool,
    loading: bool,
    error: Option<String>,
}

#[derive(Serialize)]
pub struct CollectionSummary {
    key: CollectionKey,
    name: String,
    favorite: bool,
    loaded_count: usize,
    total_count: Option<usize>,
}

impl Group {
    fn summary(&self) -> CollectionSummary {
        CollectionSummary {
            key: self.data.key(),
            name: self.data.name.clone(),
            favorite: self.favorite,
            loaded_count: self.data.items.len(),
            total_count: (self.data.next_page == Some(0)).then_some(self.data.items.len()),
        }
    }
}

#[derive(Serialize)]
pub struct CollectionsSnapshot {
    total_count: usize,
    items: Vec<CollectionSummary>,
    error: Option<String>,
}

#[derive(Serialize)]
pub struct CollectionRow {
    video: Video,
    thumbnail_path: Option<PathBuf>,
    preview_loading: bool,
}

#[derive(Serialize)]
pub struct CollectionSnapshot {
    #[serde(flatten)]
    summary: CollectionSummary,
    position: usize,
    rows: Vec<CollectionRow>,
    loading: bool,
    error: Option<String>,
    storage_error: Option<String>,
    can_retry: bool,
}

#[derive(Deserialize)]
pub struct Viewport {
    pub first: usize,
    pub last: usize,
    pub forward: bool,
}

struct View {
    first: usize,
    last: usize,
    armed: bool,
    enabled: bool,
    attempted: HashSet<String>,
}

struct State {
    groups: HashMap<Uuid, Group>,
    storage_error: Option<String>,
    active: Weak<Opened>,
    views: HashMap<Uuid, View>,
    previews: HashSet<String>,
}

#[derive(Clone)]
pub struct DyLibrary(Arc<Library>);

pub(super) struct Library {
    pub dy: Dy,
    pub cache: Arc<Cache>,
    pub downloads: Downloads,
    state: Actor<State>,
    pub changed: watch::Sender<()>,
}

#[derive(Clone)]
pub struct Collection(Arc<Opened>);

struct Opened {
    library: DyLibrary,
    id: Uuid,
    opening: Uuid,
}

impl Drop for Opened {
    fn drop(&mut self) {
        let opening = self.opening;
        self.library.0.state.post(move |state| {
            state.views.remove(&opening);
        });
    }
}

pub struct DySubscription(JoinHandle<()>);

impl DySubscription {
    pub fn cancel(&self) {
        self.0.abort();
    }
}

impl Drop for DySubscription {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn read_groups(directory: &Path) -> (HashMap<Uuid, Group>, Option<String>) {
    let mut error = None;
    let mut groups = HashMap::new();
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let read = || {
            let data: StoredCollection = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            if !(data.version == 1
                || (data.version == VIDEO_SEARCH_COLLECTION_VERSION && data.kind == "keyword"))
                || path.file_stem()?.to_str()?.parse::<Uuid>().ok()? != data.id
                || !matches!(data.kind.as_str(), "keyword" | "author")
                || data
                    .items
                    .iter()
                    .any(|video| parse_video_id(&video.id).is_none())
            {
                return None;
            }
            Some(data)
        };
        if let Some(data) = read() {
            groups.insert(
                data.id,
                Group {
                    data,
                    favorite: true,
                    loading: false,
                    error: None,
                },
            );
        } else {
            error = Some("部分收藏集合无法读取".into());
        }
    }
    (groups, error)
}

impl DyLibrary {
    pub fn new(proxy: Arc<ServiceProxy>, directory: PathBuf) -> Self {
        let (groups, storage_error) = read_groups(&directory.join("collections"));
        let cache = Arc::new(Cache::new(directory));
        let downloads = Downloads::new(&cache);
        let this = Self(Arc::new(Library {
            dy: Dy::new(proxy.clone()),
            cache,
            downloads,
            state: Actor::start(
                State {
                    groups,
                    storage_error,
                    active: Weak::new(),
                    views: HashMap::new(),
                    previews: HashSet::new(),
                },
                "loki-dy-collections",
            ),
            changed: watch::channel(()).0,
        }));
        this.0.update_pins();
        this.0.cache.collect();
        let weak = Arc::downgrade(&this.0);
        let mut playbacks = proxy.playback_updates();
        let mut status = proxy.status_updates();
        proxy.spawn(async move {
            let mut clean = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = clean.tick() => {
                        let Some(library) = weak.upgrade() else { break };
                        library.cache.collect();
                    }
                    Ok(()) = status.changed() => {
                        let Some(library) = weak.upgrade() else { break };
                        library.publish();
                        DyLibrary(library).kick();
                    }
                    Ok(()) = playbacks.changed() => {
                        let Some(library) = weak.upgrade() else { break };
                        DyLibrary(library).kick();
                    }
                }
            }
        });
        this
    }

    pub(super) fn inner(&self) -> &Arc<Library> {
        &self.0
    }

    pub fn online(&self) -> bool {
        self.0.endpoint().is_some()
    }

    pub fn collections(&self) -> CollectionsSnapshot {
        self.0.state.call(|state| {
            let mut groups: Vec<_> = state.groups.values().collect();
            groups.sort_unstable_by_key(|group| std::cmp::Reverse(group.data.last_opened()));
            CollectionsSnapshot {
                total_count: groups.len(),
                items: groups.into_iter().map(Group::summary).collect(),
                error: state.storage_error.clone(),
            }
        })
    }

    pub fn open_collection(&self, key: CollectionKey) -> Result<Collection, String> {
        let key = match key {
            CollectionKey::Search { keyword } => {
                let keyword = keyword.trim();
                if keyword.is_empty()
                    || keyword.len() > 512
                    || keyword.chars().any(char::is_control)
                {
                    return Err("搜索关键词无效".into());
                }
                CollectionKey::Search {
                    keyword: keyword.into(),
                }
            }
            CollectionKey::Author { ref author_id } if parse_video_id(author_id).is_none() => {
                return Err("博主 ID 无效".into());
            }
            key => key,
        };
        let library = self.clone();
        let view = self.0.state.call(move |state| {
            let last_opened_at = state
                .groups
                .values()
                .map(|group| group.data.last_opened())
                .max()
                .unwrap_or_default()
                .saturating_add(1)
                .max(now_ms());
            let mut source = None;
            let mut author_name = None;
            if let CollectionKey::Author { author_id } = &key {
                source = state
                    .groups
                    .values()
                    .flat_map(|group| &group.data.items)
                    .find(|video| {
                        video.author_id.as_ref() == Some(author_id) && video.author.is_some()
                    })
                    .map(|video| video.id.clone());
                author_name = source.as_ref().and_then(|id| {
                    state
                        .groups
                        .values()
                        .flat_map(|group| &group.data.items)
                        .find(|video| &video.id == id)
                        .and_then(|video| video.author.clone())
                });
                if author_name.is_none() {
                    author_name = library
                        .0
                        .cache
                        .offline()
                        .into_iter()
                        .find(|video| video.video.author_id.as_ref() == Some(author_id))
                        .and_then(|video| video.video.author);
                }
            }
            let id = state
                .groups
                .values()
                .find(|group| group.data.key() == key)
                .map(|group| group.data.id)
                .or_else(|| {
                    state
                        .groups
                        .values()
                        .find(|group| {
                            group.data.kind == "author"
                                && group.data.author_id.is_none()
                                && Some(&group.data.name) == author_name.as_ref()
                                && group
                                    .data
                                    .items
                                    .iter()
                                    .any(|video| Some(&video.id) == source.as_ref())
                        })
                        .map(|group| group.data.id)
                })
                .unwrap_or_else(Uuid::new_v4);
            let group = state.groups.entry(id).or_insert_with(|| {
                let (kind, name, author_id) = match &key {
                    CollectionKey::Search { keyword } => ("keyword", keyword.clone(), None),
                    CollectionKey::Author { author_id } => (
                        "author",
                        author_name.clone().unwrap_or_else(|| author_id.clone()),
                        Some(author_id.clone()),
                    ),
                    CollectionKey::LegacyAuthor { name } => ("author", name.clone(), None),
                };
                Group {
                    favorite: false,
                    loading: false,
                    error: None,
                    data: StoredCollection {
                        version: if kind == "keyword" {
                            VIDEO_SEARCH_COLLECTION_VERSION
                        } else {
                            1
                        },
                        id,
                        kind: kind.into(),
                        name,
                        author_id,
                        items: Vec::new(),
                        downloaded_ids: Vec::new(),
                        position: None,
                        next_page: None,
                        updated_at: now_ms(),
                        last_opened_at: None,
                    },
                }
            });
            if let CollectionKey::Author { author_id } = key {
                group.data.author_id = Some(author_id);
                if let Some(name) = author_name {
                    group.data.name = name;
                }
            }
            group.data.last_opened_at = Some(last_opened_at);
            let saved = library.0.save(group);
            let index = position(&group.data);
            let opening = Uuid::new_v4();
            state.views.insert(
                opening,
                View {
                    first: index,
                    last: index,
                    armed: group.data.items.is_empty(),
                    enabled: true,
                    attempted: HashSet::new(),
                },
            );
            let view = Collection(Arc::new(Opened {
                library,
                id,
                opening,
            }));
            state.active = Arc::downgrade(&view.0);
            if let Err(error) = saved {
                state.storage_error = Some(error);
            }
            view
        });
        self.0.publish();
        view.pump(false);
        Ok(view)
    }

    pub fn subscribe(&self, changed: impl FnMut(()) -> bool + Send + 'static) -> DySubscription {
        self.0.subscribe(changed)
    }

    pub async fn open_playback(&self, id: &str) -> Result<Playback, String> {
        if let Some(local) = self.0.cache.local(id) {
            return Ok(Playback::local(local.path));
        }
        let video = self.video(id).ok_or("视频不存在")?;
        let endpoint = self.0.endpoint().ok_or("请连接电脑后播放。")?;
        let lease = self.0.cache.begin(&video).ok();
        let playback = self
            .0
            .dy
            .open_cached_playback(
                &endpoint,
                id,
                lease.as_ref().map(|lease| lease.path.as_path()),
            )
            .await
            .map_err(|error| error.to_string())?;
        playback.set_cache_lease(lease);
        Ok(playback)
    }

    pub(super) fn video(&self, id: &str) -> Option<Video> {
        let search = id.to_owned();
        self.0
            .state
            .call(move |state| {
                state
                    .groups
                    .values()
                    .flat_map(|group| &group.data.items)
                    .find(|video| video.id == search)
                    .cloned()
            })
            .or_else(|| self.0.cache.local(id).map(|video| video.video))
    }

    pub(super) fn kick(&self) {
        let active = self.0.state.call(|state| state.active.upgrade());
        if let Some(active) = active {
            Collection(active).pump(false);
        }
        self.run_downloads();
    }
}

fn position(data: &StoredCollection) -> usize {
    data.items
        .iter()
        .position(|video| Some(&video.id) == data.position.as_ref())
        .unwrap_or(0)
}

impl Library {
    fn save(&self, group: &Group) -> Result<(), String> {
        if group.favorite {
            write_json(&self.collection_file(group.data.id), &group.data)
                .map_err(|_| "无法保存收藏集合".to_owned())?;
        }
        Ok(())
    }

    fn collection_file(&self, id: Uuid) -> PathBuf {
        self.cache
            .root
            .join("collections")
            .join(format!("{id}.json"))
    }

    pub fn publish(&self) {
        self.changed.send_replace(());
    }

    fn update_pins(&self) {
        let cache = self.cache.clone();
        self.state.call(move |state| {
            cache.pin(
                state
                    .groups
                    .values()
                    .filter(|group| group.favorite)
                    .flat_map(|group| group.data.items.iter().map(|video| video.id.clone()))
                    .collect(),
            );
        });
    }

    pub(super) fn update_downloaded(self: &Arc<Self>, id: &str, present: bool) {
        let library = self.clone();
        let id = id.to_owned();
        self.state.call(move |state| {
            for group in state
                .groups
                .values_mut()
                .filter(|group| group.data.items.iter().any(|video| video.id == id))
            {
                group.data.downloaded_ids.retain(|video| video != &id);
                if present {
                    group.data.downloaded_ids.push(id.clone());
                }
                let _ = library.save(group);
            }
        });
    }

    pub fn endpoint(&self) -> Option<String> {
        let ServiceSnapshot {
            endpoint_id,
            connection,
            ..
        } = self.dy.proxy.snapshot();
        (connection == DeviceConnection::Online)
            .then_some(endpoint_id)
            .flatten()
    }

    fn subscribe(&self, mut changed: impl FnMut(()) -> bool + Send + 'static) -> DySubscription {
        let mut updates = self.changed.subscribe();
        DySubscription(self.dy.proxy.runtime_handle().spawn(async move {
            loop {
                updates.borrow_and_update();
                if !changed(()) || updates.changed().await.is_err() {
                    break;
                }
            }
        }))
    }
}

impl Collection {
    pub fn snapshot(&self) -> CollectionSnapshot {
        let library = &self.0.library.0;
        let id = self.0.id;
        let cache = library.cache.clone();
        library.state.call(move |state| {
            let group = &state.groups[&id];
            let thumbnails = cache.thumbnails(
                group
                    .data
                    .items
                    .iter()
                    .map(|video| video.id.clone())
                    .collect(),
            );
            let error = group.error.clone().or_else(|| {
                (group.data.kind == "author" && group.data.author_id.is_none())
                    .then(|| "缺少博主 ID，请从搜索结果重新打开该博主。".into())
            });
            CollectionSnapshot {
                summary: group.summary(),
                position: position(&group.data),
                loading: group.loading,
                can_retry: error.is_some()
                    && group.data.request_page() != 0
                    && !matches!(group.data.key(), CollectionKey::LegacyAuthor { .. }),
                error,
                storage_error: state.storage_error.clone(),
                rows: group
                    .data
                    .items
                    .iter()
                    .zip(thumbnails)
                    .map(|(video, thumbnail_path)| CollectionRow {
                        thumbnail_path,
                        preview_loading: state.previews.contains(&video.id),
                        video: video.clone(),
                    })
                    .collect(),
            }
        })
    }

    pub fn subscribe(
        &self,
        mut changed: impl FnMut(CollectionSnapshot) -> bool + Send + 'static,
    ) -> DySubscription {
        let this = self.clone();
        self.0.library.subscribe(move |()| changed(this.snapshot()))
    }

    pub fn set_viewport(&self, viewport: Viewport) {
        let library = &self.0.library.0;
        let cache = library.cache.clone();
        let id = self.0.id;
        let opening = self.0.opening;
        library.state.call(move |state| {
            let group = state.groups.get_mut(&id).unwrap();
            let view = state.views.get_mut(&opening).unwrap();
            let count = group.data.items.len();
            if viewport.first < count && viewport.first <= viewport.last {
                view.first = viewport.first;
                view.last = viewport.last.min(count - 1);
                group.data.position = Some(group.data.items[view.first].id.clone());
                cache.view(
                    group.data.items[view.first..=view.last]
                        .iter()
                        .map(|video| video.id.as_str()),
                );
            }
            view.armed |= viewport.forward;
        });
        self.pump(false);
    }

    pub fn forward_scroll(&self) {
        let opening = self.0.opening;
        let was_armed = self.0.library.0.state.call(move |state| {
            std::mem::replace(&mut state.views.get_mut(&opening).unwrap().armed, true)
        });
        if !was_armed {
            self.pump(false);
        }
    }

    pub fn settle(&self) -> Result<(), String> {
        let library = self.0.library.0.clone();
        let id = self.0.id;
        self.0
            .library
            .0
            .state
            .call(move |state| library.save(&state.groups[&id]))
    }

    pub fn set_enabled(&self, enabled: bool) {
        let opening = self.0.opening;
        self.0.library.0.state.call(move |state| {
            state.views.get_mut(&opening).unwrap().enabled = enabled;
        });
        if enabled {
            self.pump(false);
        } else {
            let _ = self.settle();
        }
    }

    pub fn set_favorite(&self, favorite: bool) -> Result<(), String> {
        let library = &self.0.library.0;
        let id = self.0.id;
        let path = library.collection_file(id);
        library.state.call(move |state| {
            let group = state.groups.get_mut(&id).unwrap();
            if favorite && !group.favorite {
                write_json(&path, &group.data).map_err(|_| "无法收藏集合")?;
            } else if !favorite && group.favorite {
                super::cache::ignore_missing(fs::remove_file(path)).map_err(|_| "无法取消收藏")?;
            }
            group.favorite = favorite;
            Ok::<_, String>(())
        })?;
        library.update_pins();
        library.publish();
        Ok(())
    }

    pub fn retry(&self) {
        self.pump(true);
    }

    fn pump(&self, retry: bool) {
        let library = &self.0.library.0;
        let Some(endpoint) = library.endpoint() else {
            return;
        };
        let opened = Arc::downgrade(&self.0);
        let id = self.0.id;
        let opening = self.0.opening;
        let cache = library.cache.clone();
        let playbacks = library.dy.proxy.playback_updates();
        let jobs = library.state.call(move |state| {
            if !state.active.ptr_eq(&opened) {
                return None;
            }
            let view = state.views.get_mut(&opening).unwrap();
            if !view.enabled {
                return None;
            }
            let group = state.groups.get_mut(&id).unwrap();
            let page = group.data.request_page();
            let near_end =
                view.armed && view.last.saturating_add(PREFETCH) >= group.data.items.len();
            let should_load = group.data.needs_search_refresh() || near_end;
            let page_job = if page != 0
                && !group.loading
                && (retry || (group.error.is_none() && should_load))
                && !matches!(group.data.key(), CollectionKey::LegacyAuthor { .. })
            {
                group.error = None;
                group.loading = true;
                Some((group.data.key(), page))
            } else {
                None
            };
            let wanted: Vec<_> = group
                .data
                .items
                .iter()
                .skip(view.first)
                .take(view.last.saturating_sub(view.first) + PREFETCH + 1)
                .cloned()
                .collect();
            let mut thumbnails = Vec::new();
            if *playbacks.borrow() == 0 {
                for video in wanted {
                    if state.previews.len() == PREVIEWS {
                        break;
                    }
                    if !view.attempted.contains(&video.id)
                        && !state.previews.contains(&video.id)
                        && cache.thumbnail(&video.id).is_none()
                    {
                        view.attempted.insert(video.id.clone());
                        state.previews.insert(video.id.clone());
                        thumbnails.push(video);
                    }
                }
            }
            Some((page_job, thumbnails))
        });
        let Some((page_job, thumbnails)) = jobs else {
            return;
        };
        if page_job.is_some() || !thumbnails.is_empty() {
            library.publish();
        }
        if let Some((key, page)) = page_job {
            let this = self.clone();
            let endpoint = endpoint.clone();
            library.dy.proxy.spawn(async move {
                this.load_page(endpoint, key, page).await;
            });
        }
        for video in thumbnails {
            let this = self.0.library.clone();
            let endpoint = endpoint.clone();
            library.dy.proxy.spawn(async move {
                let library = &this.0;
                let mut response = library.dy.thumbnail(&endpoint, &video.id).await;
                if matches!(&response, Err(crate::error::ResponsError::Services(error)) if error.code == "too-many-requests") {
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    let active = library.state.call(|state| state.active.upgrade());
                    let wanted = active.is_some_and(|active| Collection(active).wants(&video.id));
                    if wanted { response = library.dy.thumbnail(&endpoint, &video.id).await; }
                }
                if let Ok(bytes) = response { let _ = library.cache.store_thumbnail(&video, &bytes); }
                library.state.call(move |state| state.previews.remove(&video.id));
                library.publish();
                this.kick();
            });
        }
    }

    fn wants(&self, id: &str) -> bool {
        let opening = self.0.opening;
        let group_id = self.0.id;
        let id = id.to_owned();
        self.0.library.0.state.call(move |state| {
            let view = &state.views[&opening];
            view.enabled
                && state.groups[&group_id]
                    .data
                    .items
                    .iter()
                    .skip(view.first)
                    .take(view.last.saturating_sub(view.first) + PREFETCH + 1)
                    .any(|video| video.id == id)
        })
    }

    async fn load_page(&self, endpoint: String, key: CollectionKey, page: u32) {
        let library = &self.0.library.0;
        let result = match key {
            CollectionKey::Search { keyword } => library.dy.search(&endpoint, &keyword, page).await,
            CollectionKey::Author { author_id } => {
                library.dy.author_videos(&endpoint, &author_id, page).await
            }
            CollectionKey::LegacyAuthor { .. } => return,
        };
        let id = self.0.id;
        let owner = library.clone();
        library.state.call(move |state| {
            let group = state.groups.get_mut(&id).unwrap();
            group.loading = false;
            match result {
                Ok(result) => {
                    let data = &mut group.data;
                    let refreshing_search = data.needs_search_refresh();
                    if refreshing_search {
                        data.version = VIDEO_SEARCH_COLLECTION_VERSION;
                        data.items.clear();
                    }
                    let mut positions: HashMap<_, _> = data
                        .items
                        .iter()
                        .enumerate()
                        .map(|(index, video)| (video.id.clone(), index))
                        .collect();
                    for mut video in result.items {
                        if let Some(id) = &data.author_id {
                            video.author.get_or_insert_with(|| data.name.clone());
                            video.author_id.get_or_insert_with(|| id.clone());
                        }
                        if let Some(index) = positions.get(&video.id) {
                            data.items[*index] = video;
                        } else {
                            positions.insert(video.id.clone(), data.items.len());
                            data.items.push(video);
                        }
                    }
                    data.next_page =
                        Some(result.next_page.filter(|next| *next > page).unwrap_or(0));
                    data.updated_at = now_ms();
                    data.downloaded_ids = owner
                        .cache
                        .downloaded_ids(data.items.iter().map(|video| video.id.clone()).collect());
                    if refreshing_search {
                        let index = position(data);
                        data.position = data.items.get(index).map(|video| video.id.clone());
                        if let Some(active) =
                            state.active.upgrade().filter(|active| active.id == id)
                        {
                            let view = state.views.get_mut(&active.opening).unwrap();
                            view.first = index;
                            view.last = index;
                            view.armed = false;
                        }
                    }
                    if let Err(error) = owner.save(group) {
                        state.storage_error = Some(error);
                    }
                }
                Err(error) => {
                    group.error = Some(error.to_string());
                }
            }
        });
        library.update_pins();
        library.publish();
        self.0.library.kick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn reopens_an_existing_favorite_by_key_and_preserves_its_position_and_cursor() {
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let file = root.path().join("collections").join(format!("{id}.json"));
        write_json(
            &file,
            &json!({
                "version": 1, "id": id, "kind": "author", "name": "博主",
                "author_id": "100", "updated_at": 100,
                "items": [
                    {"id": "2", "title": "首条", "author": "博主", "duration_seconds": 18},
                    {"id": "3", "title": "次条", "author": "博主", "duration_seconds": 24}
                ],
                "position": "3", "next_page": 3, "downloaded_ids": []
            }),
        )
        .unwrap();
        let proxy = ServiceProxy::new(
            Arc::new(crate::network::Network::new()),
            tokio::runtime::Handle::current(),
        );
        let library = DyLibrary::new(proxy.clone(), root.path().to_path_buf());
        let key = CollectionKey::Author {
            author_id: "100".into(),
        };
        let opened = library.open_collection(key.clone()).unwrap();
        let snapshot = opened.snapshot();
        assert_eq!(snapshot.position, 1);
        assert_eq!(snapshot.summary.loaded_count, 2);
        assert_eq!(snapshot.summary.total_count, None);
        assert!(snapshot.summary.favorite);
        let cache = &library.0.cache;
        cache
            .store_thumbnail(&snapshot.rows[1].video, b"preview")
            .unwrap();
        assert!(opened.snapshot().rows[1].thumbnail_path.is_some());

        opened.set_viewport(Viewport {
            first: 0,
            last: 1,
            forward: false,
        });
        assert_eq!(opened.snapshot().position, 0);
        opened.settle().unwrap();
        let same_collection = library.open_collection(key.clone()).unwrap();
        drop(opened);
        same_collection.set_viewport(Viewport {
            first: 0,
            last: 1,
            forward: false,
        });
        assert_eq!(same_collection.snapshot().position, 0);
        let reopened = DyLibrary::new(proxy, root.path().to_path_buf())
            .open_collection(key)
            .unwrap();
        assert_eq!(reopened.snapshot().position, 0);
        assert_eq!(
            reopened
                .0
                .library
                .0
                .state
                .call(move |state| state.groups[&id].data.next_page),
            Some(3)
        );
        reopened.set_favorite(false).unwrap();
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn restores_a_completed_legacy_search_and_refreshes_from_the_first_page() {
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        write_json(
            &root.path().join("collections").join(format!("{id}.json")),
            &json!({
                "version": 1, "id": id, "kind": "keyword", "name": "关键词",
                "items": [], "next_page": 0, "updated_at": 0
            }),
        )
        .unwrap();
        let proxy = ServiceProxy::new(
            Arc::new(crate::network::Network::new()),
            tokio::runtime::Handle::current(),
        );
        let library = DyLibrary::new(proxy, root.path().to_path_buf());
        let collection = library
            .open_collection(CollectionKey::Search {
                keyword: "关键词".into(),
            })
            .unwrap();
        assert_eq!(collection.snapshot().summary.total_count, Some(0));
        assert_eq!(library.collections().total_count, 1);
        assert_eq!(
            library
                .0
                .state
                .call(move |state| state.groups[&id].data.request_page()),
            1
        );
    }
}
