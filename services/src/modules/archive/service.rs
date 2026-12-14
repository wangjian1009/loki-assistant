use std::{
    fs,
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use axum::body::Bytes;
use cap_std::fs::{
    Dir, DirBuilder, DirBuilderExt as _, File, MetadataExt, OpenOptions, OpenOptionsExt as _,
};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use sha2::{Digest, Sha256};

use crate::{http::error::API_VERSION, process::Process};

use super::protocol::{
    INCOMING, Item, ListQuery, ListResponse, MAX_CHUNK_BYTES, MAX_LIST_ITEMS, Preview, UploadQuery,
    UploadResponse, classify, valid_digest, valid_name,
};

const TEXT_PREVIEW_BYTES: u64 = 16 * 1024;
const IMAGE_INPUT_BYTES: u64 = 32 * 1024 * 1024;
const IMAGE_MEMORY_BYTES: u64 = 128 * 1024 * 1024;
const IMAGE_PREVIEW_EDGE: u32 = 640;

#[derive(Debug, thiserror::Error)]
pub(super) enum ArchiveError {
    #[error("归档路径或请求参数无效。")]
    InvalidRequest,
    #[error("单个归档块不得超过 4 MiB。")]
    ChunkTooLarge,
    #[error("归档块与已收到的偏移、字节或文件大小冲突。")]
    UploadConflict,
    #[error("已有同名归档，内容与本次上传不同。")]
    NameConflict,
    #[error("归档内容的 SHA-256 校验失败。")]
    DigestMismatch,
    #[error("找不到归档文件。")]
    NotFound,
    #[error("此文件无法生成快速预览。")]
    PreviewUnavailable,
    #[error("无法访问归档目录。")]
    Storage(#[from] io::Error),
}

#[derive(Clone, Debug)]
pub(super) struct ArchiveService {
    directory: Option<PathBuf>,
    writer: Process<()>,
}

impl ArchiveService {
    pub fn new(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            writer: Process::start(()),
        }
    }

    pub async fn upload(
        &self,
        name: String,
        offset: u64,
        query: UploadQuery,
        body: Bytes,
    ) -> Result<UploadResponse, ArchiveError> {
        if body.len() > MAX_CHUNK_BYTES {
            return Err(ArchiveError::ChunkTooLarge);
        }
        let size = query.size;
        if !valid_digest(&query.sha256)
            || (size > 0 && body.is_empty())
            || offset > size
            || body.len() as u64 > size - offset
        {
            return Err(ArchiveError::InvalidRequest);
        }
        let directory = self.directory.clone();
        self.writer
            .blocking(move |()| upload(directory.as_deref(), &name, offset, query, &body))
            .await
    }

    pub async fn list(&self, query: ListQuery) -> Result<ListResponse, ArchiveError> {
        let limit = query.limit.unwrap_or(MAX_LIST_ITEMS);
        if !(1..=MAX_LIST_ITEMS).contains(&limit) {
            return Err(ArchiveError::InvalidRequest);
        }
        if query
            .before
            .as_deref()
            .is_some_and(|name| !valid_name(name))
        {
            return Err(ArchiveError::InvalidRequest);
        }
        self.read(move |directory| list(directory, query, limit))
            .await
    }

    pub async fn original(&self, name: String) -> Result<(fs::File, u64), ArchiveError> {
        self.read(move |directory| {
            let file = read_item(directory, &name)?;
            let size = file.metadata()?.len();
            Ok((file.into_std(), size))
        })
        .await
    }

    pub async fn delete(&self, name: String) -> Result<(), ArchiveError> {
        let directory = self.directory.clone();
        self.writer
            .blocking(move |()| {
                if let Some(root) = open_root(directory.as_deref(), false)?
                    && optional(root.symlink_metadata(&name))?.is_some_and(|entry| entry.is_file())
                {
                    optional(root.remove_file(&name))?;
                    sync_dir(&root)?;
                }
                Ok(())
            })
            .await
    }

    pub async fn preview(&self, name: String) -> Result<(Preview, Vec<u8>), ArchiveError> {
        self.read(move |directory| {
            let file = read_item(directory, &name)?;
            match classify(&name).1 {
                Some(Preview::Text) => text_preview(file).map(|bytes| (Preview::Text, bytes)),
                Some(Preview::Image) => image_preview(file).map(|bytes| (Preview::Image, bytes)),
                None => Err(ArchiveError::PreviewUnavailable),
            }
        })
        .await
    }

    async fn read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(Option<&Path>) -> Result<T, ArchiveError> + Send + 'static,
    ) -> Result<T, ArchiveError> {
        let directory = self.directory.clone();
        tokio::task::spawn_blocking(move || operation(directory.as_deref()))
            .await
            .map_err(io::Error::other)?
    }
}

fn upload(
    directory: Option<&Path>,
    name: &str,
    offset: u64,
    query: UploadQuery,
    body: &[u8],
) -> Result<UploadResponse, ArchiveError> {
    let root = open_root(directory, offset == 0)?.ok_or(ArchiveError::UploadConflict)?;
    let UploadQuery { size, sha256 } = query;
    let stage_name = format!("{}-{sha256}-{size}", hex::encode(Sha256::digest(name)));
    if let Some(metadata) = optional(root.symlink_metadata(name))? {
        if let Ok(incoming) = open_dir(&root, INCOMING) {
            let _ = incoming.remove_file(&stage_name);
        }
        if !metadata.is_file() || metadata.len() != size {
            return Err(ArchiveError::NameConflict);
        }
        let mut file = open_file(&root, name, false, false)?;
        if hex::encode(sha256_file(&mut file)?) != sha256 {
            return Err(ArchiveError::NameConflict);
        }
        verify_prefix(&mut file, offset, body)?;
        sync_dir(&root)?;
        return Ok(upload_response(size, true));
    }

    let incoming = if offset == 0 {
        ensure_dir(&root, INCOMING)?
    } else {
        optional(open_dir(&root, INCOMING))?.ok_or(ArchiveError::UploadConflict)?
    };
    let mut file = optional(open_file(&incoming, &stage_name, true, offset == 0))?
        .ok_or(ArchiveError::UploadConflict)?;
    let received = file.metadata()?.len();
    if offset > received || received > size {
        return Err(ArchiveError::UploadConflict);
    }
    let overlap = (received - offset).min(body.len() as u64) as usize;
    verify_prefix(&mut file, offset, &body[..overlap])?;
    if overlap < body.len() {
        file.write_all(&body[overlap..])?;
    }
    file.sync_all()?;
    let received = received.max(offset + body.len() as u64);
    if received == size {
        if hex::encode(sha256_file(&mut file)?) != sha256 {
            incoming.remove_file(&stage_name)?;
            return Err(ArchiveError::DigestMismatch);
        }
        // 创建终态文件是列表可见的提交点。硬链接保证同名原件不会被覆盖。
        match incoming.hard_link(&stage_name, &root, name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let _ = incoming.remove_file(&stage_name);
                return Err(ArchiveError::NameConflict);
            }
            Err(error) => return Err(error.into()),
        }
        sync_dir(&root)?;
        let _ = incoming.remove_file(&stage_name);
    } else {
        sync_dir(&incoming)?;
    }
    Ok(upload_response(received, received == size))
}

fn sha256_file(file: &mut File) -> io::Result<[u8; 32]> {
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut chunk = [0; 64 * 1024];
    loop {
        let filled = file.read(&mut chunk)?;
        if filled == 0 {
            return Ok(digest.finalize().into());
        }
        digest.update(&chunk[..filled]);
    }
}

fn verify_prefix(file: &mut File, offset: u64, expected: &[u8]) -> Result<(), ArchiveError> {
    file.seek(SeekFrom::Start(offset))?;
    let mut stored = vec![0; expected.len()];
    file.read_exact(&mut stored)?;
    if stored == expected {
        Ok(())
    } else {
        Err(ArchiveError::UploadConflict)
    }
}

fn upload_response(received: u64, complete: bool) -> UploadResponse {
    UploadResponse {
        api_version: API_VERSION,
        received,
        complete,
    }
}

fn open_root(directory: Option<&Path>, create: bool) -> Result<Option<Dir>, ArchiveError> {
    let path = directory.ok_or_else(|| io::Error::other("无法确定用户主目录"))?;
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
    }
    let file = optional(
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path),
    )?;
    Ok(file.map(Dir::from_std_file))
}

fn open_dir(root: &Dir, name: &str) -> io::Result<Dir> {
    let file = root.open_with(
        name,
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW),
    )?;
    Ok(Dir::from_std_file(file.into_std()))
}

fn ensure_dir(root: &Dir, name: &str) -> io::Result<Dir> {
    match root.create_dir_with(name, DirBuilder::new().mode(0o700)) {
        Ok(()) => sync_dir(root)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    open_dir(root, name)
}

fn sync_dir(directory: &Dir) -> io::Result<()> {
    directory.try_clone()?.into_std_file().sync_all()
}

fn open_file(directory: &Dir, name: &str, write: bool, create: bool) -> io::Result<File> {
    let file = directory.open_with(
        name,
        OpenOptions::new()
            .read(true)
            .write(write)
            .create(create)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK),
    )?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "归档路径不是普通文件",
        ))
    }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_item(directory: Option<&Path>, name: &str) -> Result<File, ArchiveError> {
    let root = open_root(directory, false)?.ok_or(ArchiveError::NotFound)?;
    let metadata = optional(root.symlink_metadata(name))?.ok_or(ArchiveError::NotFound)?;
    if !metadata.is_file() {
        return Err(ArchiveError::NotFound);
    }
    optional(open_file(&root, name, false, false))?.ok_or(ArchiveError::NotFound)
}

fn list(
    directory: Option<&Path>,
    query: ListQuery,
    limit: usize,
) -> Result<ListResponse, ArchiveError> {
    let mut items = Vec::new();
    if let Some(root) = open_root(directory, false)? {
        let mut names = Vec::new();
        for child in root.entries()? {
            let child = child?;
            let Ok(name) = child.file_name().into_string() else {
                continue;
            };
            if valid_name(&name)
                && query.before.as_ref().is_none_or(|before| name < *before)
                && optional(child.file_type())?.is_some_and(|kind| kind.is_file())
            {
                names.push(name);
            }
        }
        names.sort_unstable_by(|left, right| right.cmp(left));
        for name in names {
            let (kind, preview) = classify(&name);
            if query.kind.is_some_and(|filter| filter != kind) {
                continue;
            }
            let Some(metadata) = optional(root.symlink_metadata(&name))? else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            items.push(Item {
                name,
                kind,
                size: metadata.len(),
                modified_at: metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.into_std().duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |duration| duration.as_millis() as u64),
                revision: format!(
                    "{}:{}:{}:{}:{}:{}",
                    metadata.ino(),
                    metadata.len(),
                    metadata.mtime(),
                    metadata.mtime_nsec(),
                    metadata.ctime(),
                    metadata.ctime_nsec()
                ),
                preview,
            });
            if items.len() > limit {
                break;
            }
        }
    }
    let has_more = items.len() > limit;
    items.truncate(limit);
    Ok(ListResponse {
        api_version: API_VERSION,
        items,
        has_more,
    })
}

fn text_preview(file: File) -> Result<Vec<u8>, ArchiveError> {
    let mut bytes = Vec::new();
    file.take(TEXT_PREVIEW_BYTES + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() as u64 > TEXT_PREVIEW_BYTES;
    bytes.truncate(TEXT_PREVIEW_BYTES as usize);
    if let Err(error) = std::str::from_utf8(&bytes) {
        if !truncated || error.error_len().is_some() {
            return Err(ArchiveError::PreviewUnavailable);
        }
        bytes.truncate(error.valid_up_to());
    }
    Ok(bytes)
}

fn image_preview(file: File) -> Result<Vec<u8>, ArchiveError> {
    if file.metadata()?.len() > IMAGE_INPUT_BYTES {
        return Err(ArchiveError::PreviewUnavailable);
    }
    let mut reader = ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif)
    ) {
        return Err(ArchiveError::PreviewUnavailable);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(IMAGE_MEMORY_BYTES);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| ArchiveError::PreviewUnavailable)?;
    if decoder.total_bytes() > IMAGE_MEMORY_BYTES {
        return Err(ArchiveError::PreviewUnavailable);
    }
    let orientation = decoder
        .orientation()
        .map_err(|_| ArchiveError::PreviewUnavailable)?;
    let mut image =
        DynamicImage::from_decoder(decoder).map_err(|_| ArchiveError::PreviewUnavailable)?;
    image.apply_orientation(orientation);
    let mut png = Cursor::new(Vec::new());
    image
        .thumbnail(IMAGE_PREVIEW_EDGE, IMAGE_PREVIEW_EDGE)
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|_| ArchiveError::PreviewUnavailable)?;
    Ok(png.into_inner())
}
