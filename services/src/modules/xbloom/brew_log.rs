use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

use uuid::Uuid;

use super::{protocol::BrewEntry, service::Error};

type Entries = BTreeMap<Uuid, BrewEntry>;

pub(super) struct BrewLog {
    path: Option<PathBuf>,
    entries: Option<Entries>,
}

impl BrewLog {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            entries: None,
        }
    }

    pub(super) async fn prepare(&mut self, incoming: Vec<BrewEntry>) -> Result<Entries, Error> {
        if self.entries.is_none() {
            let path = self.path.clone();
            let entries =
                tokio::task::spawn_blocking(move || path.as_deref().map(read_log).transpose())
                    .await
                    .map_err(|_| Error::BrewStorage)?
                    .map_err(|_| Error::BrewStorage)?
                    .unwrap_or_default();
            self.entries = Some(entries);
        }
        let saved = self.entries.as_ref().expect("冲煮日志已加载");
        let mut pending = BTreeMap::new();
        for entry in incoming {
            if let Some(existing) = saved.get(&entry.id).or_else(|| pending.get(&entry.id)) {
                if existing != &entry {
                    return Err(Error::BrewEntryConflict);
                }
            } else {
                pending.insert(entry.id, entry);
            }
        }
        Ok(pending)
    }

    pub(super) async fn commit(&mut self, pending: Entries) -> Result<(), Error> {
        if pending.is_empty() {
            return Ok(());
        }
        let saved = self.entries.as_mut().expect("冲煮日志已加载");
        if let Some(path) = self.path.clone() {
            let mut next = saved.clone();
            next.extend(pending);
            *saved = tokio::task::spawn_blocking(move || {
                write_log(&path, &next)?;
                Ok::<_, io::Error>(next)
            })
            .await
            .map_err(|_| Error::BrewStorage)?
            .map_err(|_| Error::BrewStorage)?;
        } else {
            saved.extend(pending);
        }
        Ok(())
    }

    pub(super) fn snapshot(&self) -> Vec<BrewEntry> {
        let mut entries = self
            .entries
            .iter()
            .flat_map(|entries| entries.values().cloned())
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| (std::cmp::Reverse(entry.brewed_at), entry.id));
        entries
    }
}

fn read_log(path: &Path) -> io::Result<Entries> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Entries::new()),
        Err(error) => return Err(error),
    };
    let entries: Entries = serde_json::from_reader(io::BufReader::new(file))?;
    if entries.iter().any(|(id, entry)| id != &entry.id) {
        return Err(io::Error::new(ErrorKind::InvalidData, "冲煮日志 ID 无效"));
    }
    Ok(entries)
}

fn write_log(path: &Path, entries: &Entries) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("冲煮日志路径缺少目录"))?;
    fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(temporary.as_file_mut(), entries)?;
    temporary.as_file_mut().flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}
