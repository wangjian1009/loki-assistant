use std::{
    fmt,
    io::{self, SeekFrom},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use bytes::{Buf, Bytes};
use cap_std::fs::{Dir, OpenOptions as FileOptions};
use dav_server::{
    davpath::DavPath,
    fs::{
        DavDirEntry, DavFile, DavFileSystem, DavMetaData, FsError, FsFuture, FsResult, FsStream,
        OpenOptions, ReadDirMeta,
    },
};
use loki_webdav_protocol::{digest, valid_path};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[derive(Clone)]
pub struct Storage {
    pub root: Arc<Dir>,
    pub staged: Arc<Mutex<Vec<Staged>>>,
    pub atomic_put: bool,
    pub empty_delete: bool,
}

fn path(path: &DavPath) -> FsResult<String> {
    let raw = path.as_rel_ospath().to_str().ok_or(FsError::Forbidden)?;
    let raw = raw.trim_end_matches('/');
    if raw.is_empty() {
        return Ok(".".into());
    }
    if !valid_path(raw) {
        return Err(FsError::Forbidden);
    }
    Ok(raw.to_owned())
}

pub struct Staged {
    root: Arc<Dir>,
    temporary: String,
    target: String,
}

impl Staged {
    pub fn etag(&self) -> io::Result<String> {
        Ok(format!("\"{}\"", digest(self.root.open(&self.temporary)?)?))
    }

    pub fn commit(&self) -> io::Result<()> {
        self.root.rename(&self.temporary, &self.root, &self.target)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = self.root.remove_file(&self.temporary);
    }
}

pub fn temporary_name(target: &str) -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    let suffix: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(match target.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/.loki-webdav-{suffix}"),
        None => format!(".loki-webdav-{suffix}"),
    })
}

#[derive(Clone, Debug)]
struct Metadata {
    length: u64,
    modified: SystemTime,
    directory: bool,
    tag: Option<String>,
}

impl Metadata {
    fn from_stats(stats: cap_std::fs::Metadata, tag: Option<String>) -> io::Result<Self> {
        if !stats.is_file() && !stats.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "仅允许普通文件和目录",
            ));
        }
        Ok(Self {
            length: stats.len(),
            modified: stats.modified()?.into_std(),
            directory: stats.is_dir(),
            tag,
        })
    }
}

impl DavMetaData for Metadata {
    fn len(&self) -> u64 {
        self.length
    }
    fn modified(&self) -> FsResult<SystemTime> {
        Ok(self.modified)
    }
    fn is_dir(&self) -> bool {
        self.directory
    }
    fn is_symlink(&self) -> bool {
        false
    }
    fn etag(&self) -> Option<String> {
        self.tag.clone()
    }
}

async fn metadata(root: Arc<Dir>, name: String) -> FsResult<Box<dyn DavMetaData>> {
    tokio::task::spawn_blocking(move || {
        let stats = root.symlink_metadata(&name)?;
        let tag = if stats.is_file() {
            Some(digest(root.open(&name)?)?)
        } else {
            None
        };
        Ok(Box::new(Metadata::from_stats(stats, tag)?) as Box<dyn DavMetaData>)
    })
    .await
    .map_err(|_| FsError::GeneralFailure)?
}

struct Entry {
    root: Arc<Dir>,
    name: String,
    path: String,
}

impl DavDirEntry for Entry {
    fn name(&self) -> Vec<u8> {
        self.name.as_bytes().to_vec()
    }
    fn metadata(&self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        Box::pin(metadata(self.root.clone(), self.path.clone()))
    }
}

struct File {
    file: tokio::fs::File,
    metadata: Metadata,
    staged: Option<Staged>,
    pending: Arc<Mutex<Vec<Staged>>>,
}

impl fmt::Debug for File {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("File").finish_non_exhaustive()
    }
}

impl DavFile for File {
    fn metadata(&mut self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        Box::pin(async { Ok(Box::new(self.metadata.clone()) as Box<dyn DavMetaData>) })
    }
    fn write_buf(&mut self, mut buf: Box<dyn Buf + Send>) -> FsFuture<'_, ()> {
        Box::pin(async move {
            while buf.has_remaining() {
                let chunk = buf.chunk();
                self.file.write_all(chunk).await?;
                let count = chunk.len();
                buf.advance(count);
            }
            Ok(())
        })
    }
    fn write_bytes(&mut self, buf: Bytes) -> FsFuture<'_, ()> {
        Box::pin(async move { Ok(self.file.write_all(&buf).await?) })
    }
    fn read_bytes(&mut self, count: usize) -> FsFuture<'_, Bytes> {
        Box::pin(async move {
            let mut data = vec![0; count];
            let count = self.file.read(&mut data).await?;
            data.truncate(count);
            Ok(Bytes::from(data))
        })
    }
    fn seek(&mut self, position: SeekFrom) -> FsFuture<'_, u64> {
        Box::pin(async move { Ok(self.file.seek(position).await?) })
    }
    fn flush(&mut self) -> FsFuture<'_, ()> {
        Box::pin(async move {
            self.file.flush().await?;
            if let Some(staged) = self.staged.take() {
                self.file.sync_all().await?;
                self.pending
                    .lock()
                    .map_err(|_| FsError::GeneralFailure)?
                    .push(staged);
            }
            Ok(())
        })
    }
}

impl DavFileSystem for Storage {
    fn open<'a>(
        &'a self,
        resource: &'a DavPath,
        options: OpenOptions,
    ) -> FsFuture<'a, Box<dyn DavFile>> {
        Box::pin(async move {
            let target = path(resource)?;
            if target == "." {
                return Err(FsError::Forbidden);
            }
            let root = self.root.clone();
            let pending = self.staged.clone();
            let atomic_put = self.atomic_put;
            tokio::task::spawn_blocking(move || {
                let (file, stats, staged) = if options.write && atomic_put {
                    if !options.truncate || options.append {
                        return Err(FsError::NotImplemented);
                    }
                    match root.symlink_metadata(&target) {
                        Ok(_) if options.create_new => return Err(FsError::Exists),
                        Ok(stats) if !stats.is_file() => return Err(FsError::Forbidden),
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound && options.create => {
                        }
                        Err(error) => return Err(error.into()),
                    }
                    let temporary = temporary_name(&target)?;
                    let file = root
                        .open_with(&temporary, FileOptions::new().write(true).create_new(true))?;
                    let stats = Metadata::from_stats(file.metadata()?, None)?;
                    (
                        file.into_std(),
                        stats,
                        Some(Staged {
                            root,
                            target,
                            temporary,
                        }),
                    )
                } else if options.write {
                    let file = root.open_with(
                        &target,
                        FileOptions::new()
                            .write(true)
                            .create(options.create)
                            .create_new(options.create_new)
                            .truncate(options.truncate),
                    )?;
                    let stats = Metadata::from_stats(file.metadata()?, None)?;
                    (file.into_std(), stats, None)
                } else {
                    let mut original = root.open(&target)?;
                    let stats = original.metadata()?;
                    if !stats.is_file() {
                        return Err(FsError::Forbidden);
                    }
                    let mut snapshot = tempfile::tempfile()?;
                    std::io::copy(&mut original, &mut snapshot)?;
                    use std::io::Seek;
                    snapshot.rewind()?;
                    let tag = digest(&mut snapshot)?;
                    snapshot.rewind()?;
                    let mut metadata = Metadata::from_stats(stats, Some(tag))?;
                    metadata.length = snapshot.metadata()?.len();
                    (snapshot, metadata, None)
                };
                Ok(Box::new(File {
                    file: tokio::fs::File::from_std(file),
                    metadata: stats,
                    staged,
                    pending,
                }) as Box<dyn DavFile>)
            })
            .await
            .map_err(|_| FsError::GeneralFailure)?
        })
    }

    fn read_dir<'a>(
        &'a self,
        resource: &'a DavPath,
        _: ReadDirMeta,
    ) -> FsFuture<'a, FsStream<Box<dyn DavDirEntry>>> {
        Box::pin(async move {
            let path = path(resource)?;
            if self.empty_delete {
                if self.root.read_dir(&path)?.next().is_some() {
                    return Err(FsError::Forbidden);
                }
                return Ok(
                    Box::pin(futures_util::stream::empty()) as FsStream<Box<dyn DavDirEntry>>
                );
            }
            let root = self.root.clone();
            let entries = tokio::task::spawn_blocking(move || {
                let mut entries = Vec::new();
                for entry in root.read_dir(&path)? {
                    let entry = entry?;
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    let kind = entry.file_type()?;
                    if !valid_path(&name) || (!kind.is_dir() && !kind.is_file()) {
                        continue;
                    }
                    let path = if path == "." {
                        name.clone()
                    } else {
                        format!("{path}/{name}")
                    };
                    entries.push(Ok(Box::new(Entry {
                        root: root.clone(),
                        name,
                        path,
                    }) as Box<dyn DavDirEntry>));
                }
                Ok::<_, FsError>(entries)
            })
            .await
            .map_err(|_| FsError::GeneralFailure)??;
            Ok(Box::pin(futures_util::stream::iter(entries)) as FsStream<Box<dyn DavDirEntry>>)
        })
    }

    fn metadata<'a>(&'a self, resource: &'a DavPath) -> FsFuture<'a, Box<dyn DavMetaData>> {
        Box::pin(async move { metadata(self.root.clone(), path(resource)?).await })
    }
    fn symlink_metadata<'a>(&'a self, resource: &'a DavPath) -> FsFuture<'a, Box<dyn DavMetaData>> {
        self.metadata(resource)
    }
    fn create_dir<'a>(&'a self, resource: &'a DavPath) -> FsFuture<'a, ()> {
        Box::pin(async move { Ok(self.root.create_dir(path(resource)?)?) })
    }
    fn remove_file<'a>(&'a self, resource: &'a DavPath) -> FsFuture<'a, ()> {
        Box::pin(async move {
            if self.empty_delete {
                return Err(FsError::Forbidden);
            }
            Ok(self.root.remove_file(path(resource)?)?)
        })
    }
    fn remove_dir<'a>(&'a self, resource: &'a DavPath) -> FsFuture<'a, ()> {
        Box::pin(async move {
            let resource = path(resource)?;
            if resource == "." {
                return Err(FsError::Forbidden);
            }
            Ok(self.root.remove_dir(resource)?)
        })
    }
    fn rename<'a>(&'a self, from: &'a DavPath, to: &'a DavPath) -> FsFuture<'a, ()> {
        Box::pin(async move {
            let (from, to) = (path(from)?, path(to)?);
            if from == "." || to == "." {
                return Err(FsError::Forbidden);
            }
            Ok(self.root.rename(from, &self.root, to)?)
        })
    }
    fn copy<'a>(&'a self, from: &'a DavPath, to: &'a DavPath) -> FsFuture<'a, ()> {
        Box::pin(async move {
            let (from, to) = (path(from)?, path(to)?);
            if from == "." || to == "." {
                return Err(FsError::Forbidden);
            }
            let root = self.root.clone();
            tokio::task::spawn_blocking(move || {
                let temporary = temporary_name(&to)?;
                let staged = Staged {
                    root,
                    temporary,
                    target: to,
                };
                staged.root.copy(from, &staged.root, &staged.temporary)?;
                Ok(staged.commit()?)
            })
            .await
            .map_err(|_| FsError::GeneralFailure)?
        })
    }
}
