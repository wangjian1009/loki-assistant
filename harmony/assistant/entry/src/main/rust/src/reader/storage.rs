use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use loki_service_proxy::reading::ReadingDocument;
use sha2::{Digest, Sha256};

use super::{Book, BookContent, Chapter, DownloadProgress, Preferences, SyncResult, parse_book};

pub(super) struct Library {
    root: PathBuf,
    prepared: bool,
    pub(super) syncing: bool,
    pub(super) downloads: HashMap<String, DownloadProgress>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CachedKind {
    Org,
    Encrypted,
}

impl CachedKind {
    fn suffix(self) -> &'static str {
        match self {
            Self::Org => ".org",
            Self::Encrypted => ".org.gpg",
        }
    }
}

struct CachedFile {
    key: String,
    path: PathBuf,
    kind: CachedKind,
    modified: SystemTime,
}

impl Library {
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            prepared: false,
            syncing: false,
            downloads: HashMap::new(),
        }
    }

    fn prepare(&mut self) -> Result<(), String> {
        if !self.prepared {
            for name in [
                "reader.db",
                "reader.db-wal",
                "reader.db-shm",
                "reader.db-journal",
            ] {
                ignore_missing(fs::remove_file(self.root.with_file_name(name)))
                    .map_err(storage_error)?;
            }
            ignore_missing(fs::remove_dir_all(
                self.root.with_file_name("reader-ciphertext"),
            ))
            .map_err(storage_error)?;
            fs::create_dir_all(self.root.join("books")).map_err(storage_error)?;
            fs::create_dir_all(self.root.join("catalogs")).map_err(storage_error)?;
            self.prepared = true;
        }
        Ok(())
    }

    fn catalog_path(&self, endpoint: &str) -> PathBuf {
        self.root
            .join("catalogs")
            .join(format!("{}.txt", path_key(endpoint)))
    }

    pub(super) fn catalog_book(
        &mut self,
        endpoint: &str,
        id: &str,
    ) -> Result<ReadingDocument, String> {
        self.prepare()?;
        read_catalog(&self.catalog_path(endpoint))?
            .into_iter()
            .find(|book| book.id == id)
            .ok_or_else(|| "这本书当前不在电脑书目中".into())
    }

    pub(super) fn list_books(&mut self, endpoint: &str, query: &str) -> Result<Vec<Book>, String> {
        self.prepare()?;
        let catalog = read_catalog(&self.catalog_path(endpoint))?;
        let state = self.state()?;
        let cache = self.cached_books()?;
        let query = query.trim().to_lowercase();
        let mut result = Vec::new();
        for book in catalog {
            let file = cache.get(&path_key(&book.id));
            let position = state.positions.get(&book.id);
            let author = position
                .filter(|_| file.is_some())
                .map_or("", |entry| entry.author.as_str());
            if !book.title.to_lowercase().contains(&query)
                && !author.to_lowercase().contains(&query)
            {
                continue;
            }
            let progress = self.downloads.get(&book.id);
            let opened = position.map_or(0, |entry| entry.opened);
            result.push((
                opened,
                Book {
                    id: book.id,
                    title: book.title,
                    author: author.to_owned(),
                    encrypted: file.is_some_and(|file| file.kind == CachedKind::Encrypted),
                    downloaded: file.is_some() && progress.is_none(),
                    downloading: progress.is_some(),
                    downloaded_bytes: progress.map_or(0, |value| value.received),
                    download_total: progress.and_then(|value| value.total).unwrap_or(0),
                },
            ));
        }
        result.sort_by(|(left_opened, left), (right_opened, right)| {
            (Reverse(left_opened), &left.title, &left.id).cmp(&(
                Reverse(right_opened),
                &right.title,
                &right.id,
            ))
        });
        Ok(result.into_iter().map(|(_, book)| book).collect())
    }

    pub(super) fn sync_books(
        &mut self,
        endpoint: &str,
        books: &[ReadingDocument],
    ) -> Result<SyncResult, String> {
        self.prepare()?;
        let path = self.catalog_path(endpoint);
        let previous = read_catalog(&path)?;
        let previous_titles: HashMap<_, _> = previous
            .iter()
            .map(|book| (book.id.as_str(), book.title.as_str()))
            .collect();
        let mut ids = HashSet::new();
        let mut catalog = String::new();
        let mut updated = 0;
        for book in books {
            if !ids.insert(book.id.as_str()) {
                continue;
            }
            updated +=
                u32::from(previous_titles.get(book.id.as_str()) != Some(&book.title.as_str()));
            catalog.push_str(&format!("{}\t{}\n", escape(&book.id), escape(&book.title)));
        }
        let removed = previous
            .iter()
            .filter(|book| !ids.contains(book.id.as_str()))
            .count() as u32;
        // 多台电脑可索引同一 Org ID，共用的缓存随最后一个来源撤下而清理。
        let mut retained: HashSet<_> = ids.iter().map(|id| path_key(id)).collect();
        for entry in fs::read_dir(self.root.join("catalogs")).map_err(storage_error)? {
            let entry = entry.map_err(storage_error)?;
            let entry_path = entry.path();
            if entry.file_type().map_err(storage_error)?.is_file()
                && entry_path != path
                && entry_path
                    .extension()
                    .is_some_and(|extension| extension == "txt")
            {
                retained.extend(
                    read_catalog(&entry_path)?
                        .iter()
                        .map(|book| path_key(&book.id)),
                );
            }
        }
        let cached_files = self.cache_files()?;
        write_atomic(&path, catalog.as_bytes()).map_err(storage_error)?;
        let mut failed = 0;
        for file in cached_files {
            if !retained.contains(&file.key) && ignore_missing(fs::remove_file(&file.path)).is_err()
            {
                failed += 1;
            }
        }
        Ok(SyncResult {
            updated,
            removed,
            failed,
        })
    }

    fn cache_files(&self) -> Result<Vec<CachedFile>, String> {
        let mut files = Vec::new();
        for entry in fs::read_dir(self.root.join("books")).map_err(storage_error)? {
            let entry = entry.map_err(storage_error)?;
            if !entry.file_type().map_err(storage_error)?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some((key, kind)) = name.to_str().and_then(|name| {
                name.strip_suffix(CachedKind::Encrypted.suffix())
                    .map(|id| (id, CachedKind::Encrypted))
                    .or_else(|| {
                        name.strip_suffix(CachedKind::Org.suffix())
                            .map(|id| (id, CachedKind::Org))
                    })
            }) else {
                continue;
            };
            files.push(CachedFile {
                key: key.to_owned(),
                path: entry.path(),
                kind,
                modified: entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .unwrap_or(UNIX_EPOCH),
            });
        }
        Ok(files)
    }

    fn cached_books(&self) -> Result<HashMap<String, CachedFile>, String> {
        let mut files = self.cache_files()?;
        // 中断可能留下另一种文件格式的旧缓存，优先识别最后完整写入的文件。
        files.sort_by_key(|file| (file.modified, file.kind));
        Ok(files
            .into_iter()
            .map(|file| (file.key.clone(), file))
            .collect())
    }

    pub(super) fn save_book(
        &mut self,
        id: &str,
        kind: CachedKind,
        bytes: &[u8],
    ) -> Result<(), String> {
        self.prepare()?;
        let directory = self.root.join("books");
        let key = path_key(id);
        let path = directory.join(format!("{key}{}", kind.suffix()));
        write_atomic(&path, bytes).map_err(storage_error)?;
        let old_kind = match kind {
            CachedKind::Org => CachedKind::Encrypted,
            CachedKind::Encrypted => CachedKind::Org,
        };
        ignore_missing(fs::remove_file(
            directory.join(format!("{key}{}", old_kind.suffix())),
        ))
        .map_err(storage_error)
    }

    pub(super) fn open_book(&mut self, book: ReadingDocument) -> Result<BookContent, String> {
        self.prepare()?;
        let path = self
            .cached_books()?
            .remove(&path_key(&book.id))
            .ok_or("书籍尚未下载")?;
        if path.kind == CachedKind::Encrypted {
            return Err("加密文件已下载".into());
        }
        let source = fs::read_to_string(&path.path).map_err(storage_error)?;
        let (_, chapters) = parse_book(&source);
        self.book_content(book, chapters)
    }

    #[cfg(target_env = "ohos")]
    pub(super) fn open_ciphertext(&mut self, id: &str) -> Result<fs::File, String> {
        self.prepare()?;
        let file = self
            .cached_books()?
            .remove(&path_key(id))
            .filter(|file| file.kind == CachedKind::Encrypted)
            .ok_or("加密书籍尚未下载")?;
        fs::File::open(file.path).map_err(storage_error)
    }

    #[cfg(any(target_env = "ohos", test))]
    pub(super) fn open_decrypted(
        &mut self,
        book: ReadingDocument,
        plaintext: &[u8],
    ) -> Result<BookContent, String> {
        let source = std::str::from_utf8(plaintext).map_err(|_| "解密结果不是 UTF-8 Org 文档")?;
        let (_, chapters) = parse_book(source);
        self.book_content(book, chapters)
    }

    pub(super) fn book_content(
        &mut self,
        book: ReadingDocument,
        chapters: Vec<Chapter>,
    ) -> Result<BookContent, String> {
        if chapters.is_empty() {
            return Err("书籍没有正文".into());
        }
        let state = self.state()?;
        let (chapter, offset) = state
            .positions
            .get(&book.id)
            .map_or((0, 0), |position| (position.chapter, position.offset));
        Ok(BookContent {
            title: book.title,
            chapters,
            chapter,
            offset,
        })
    }

    fn state(&mut self) -> Result<ReaderState, String> {
        self.prepare()?;
        let content = read_text(&self.root.join("position.txt"))?;
        ReaderState::parse(&content).ok_or_else(|| "阅读位置文件格式有误".into())
    }

    fn save_state(&self, state: &ReaderState) -> Result<(), String> {
        write_atomic(&self.root.join("position.txt"), state.text().as_bytes())
            .map_err(storage_error)
    }

    pub(super) fn set_author(&mut self, id: &str, author: String) -> Result<(), String> {
        let mut state = self.state()?;
        let position = state.positions.entry(id.to_owned()).or_default();
        if position.author != author {
            position.author = author;
            self.save_state(&state)?;
        }
        Ok(())
    }

    pub(super) fn save_position(
        &mut self,
        id: &str,
        chapter: u32,
        offset: u32,
    ) -> Result<(), String> {
        let mut state = self.state()?;
        let position = state.positions.entry(id.to_owned()).or_default();
        position.chapter = chapter;
        position.offset = offset;
        position.opened = UNIX_EPOCH
            .elapsed()
            .map_or(0, |elapsed| elapsed.as_millis());
        self.save_state(&state)
    }

    pub(super) fn preferences(&mut self) -> Result<Preferences, String> {
        Ok(self.state()?.preferences)
    }

    pub(super) fn save_preferences(&mut self, font_size: f64, theme: u32) -> Result<(), String> {
        let mut state = self.state()?;
        if font_size.is_finite() {
            state.preferences.font_size = font_size.clamp(15.0, 32.0);
        }
        state.preferences.theme = theme.min(2);
        self.save_state(&state)
    }
}

#[derive(Default)]
struct Position {
    chapter: u32,
    offset: u32,
    opened: u128,
    author: String,
}

struct ReaderState {
    preferences: Preferences,
    positions: BTreeMap<String, Position>,
}

impl ReaderState {
    fn parse(text: &str) -> Option<Self> {
        let mut state = Self {
            preferences: Preferences {
                font_size: 22.8,
                theme: 0,
            },
            positions: BTreeMap::new(),
        };
        for line in text.lines() {
            let fields: Vec<_> = line.split('\t').collect();
            match fields.as_slice() {
                ["设置", font_size, theme] => {
                    let size: f64 = font_size.parse().ok()?;
                    if !size.is_finite() {
                        return None;
                    }
                    state.preferences = Preferences {
                        font_size: size,
                        theme: theme.parse().ok()?,
                    };
                }
                [id, chapter, offset, opened, author] => {
                    state.positions.insert(
                        unescape(id)?,
                        Position {
                            chapter: chapter.parse().ok()?,
                            offset: offset.parse().ok()?,
                            opened: opened.parse().ok()?,
                            author: unescape(author)?,
                        },
                    );
                }
                _ => return None,
            }
        }
        Some(state)
    }

    fn text(&self) -> String {
        let mut text = format!(
            "设置\t{}\t{}\n",
            self.preferences.font_size, self.preferences.theme
        );
        for (id, position) in &self.positions {
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\n",
                escape(id),
                position.chapter,
                position.offset,
                position.opened,
                escape(&position.author),
            ));
        }
        text
    }
}

fn read_catalog(path: &Path) -> Result<Vec<ReadingDocument>, String> {
    read_text(path)?
        .lines()
        .map(|line| {
            let (id, title) = line.split_once('\t').ok_or("书目文件格式有误")?;
            Ok(ReadingDocument {
                id: unescape(id).ok_or("书目文件格式有误")?,
                title: unescape(title).ok_or("书目文件格式有误")?,
            })
        })
        .collect()
}

fn escape(value: &str) -> String {
    let mut result = String::new();
    for character in value.chars() {
        match character {
            '\\' => result.push_str("\\\\"),
            '\t' => result.push_str("\\t"),
            '\r' => result.push_str("\\r"),
            '\n' => result.push_str("\\n"),
            character => result.push(character),
        }
    }
    result
}

fn unescape(value: &str) -> Option<String> {
    let mut result = String::new();
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        result.push(if character == '\\' {
            match characters.next()? {
                '\\' => '\\',
                't' => '\t',
                'r' => '\r',
                'n' => '\n',
                _ => return None,
            }
        } else {
            character
        });
    }
    Some(result)
}

fn path_key(id: &str) -> String {
    if id.is_empty()
        || id.len() > 180
        || id.starts_with('~')
        || id.contains(['/', '\\'])
        || id.chars().any(char::is_control)
    {
        format!("~{}", URL_SAFE_NO_PAD.encode(Sha256::digest(id.as_bytes())))
    } else {
        id.to_owned()
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result.map_err(storage_error),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = path.with_file_name(".write.tmp");
    let write = || {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    };
    let result = write();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn storage_error(_: io::Error) -> String {
    "无法读取或保存本地图书库".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 书目按电脑隔离且下载和进度使用文本文件() {
        let directory = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(directory.join("reader-ciphertext")).unwrap();
        fs::write(directory.join("reader.db"), "旧阅读库").unwrap();
        let root = directory.join("reader");
        let mut library = Library::new(root.clone());
        let first = ReadingDocument {
            id: "book-a".into(),
            title: "书名\t甲\n续".into(),
        };
        let second = ReadingDocument {
            id: "book-b".into(),
            title: "书名乙".into(),
        };
        library.sync_books("电脑甲", &[first]).unwrap();
        library.sync_books("电脑乙", &[second]).unwrap();
        assert!(!directory.join("reader.db").exists());
        assert!(!directory.join("reader-ciphertext").exists());
        assert!(root.join("books").read_dir().unwrap().next().is_none());
        let books = library.list_books("电脑甲", "").unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].title, "书名\t甲\n续");
        assert!(!books[0].downloaded);
        assert_eq!(library.list_books("电脑乙", "").unwrap()[0].id, "book-b");

        let cipher = [0x85, 0xff, 0x00, 0x1f];
        library
            .save_book("book-b", CachedKind::Encrypted, &cipher)
            .unwrap();
        let cipher_path = root.join("books/book-b.org.gpg");
        assert_eq!(fs::read(&cipher_path).unwrap(), cipher);
        library
            .save_book("book-a", CachedKind::Org, "正文".as_bytes())
            .unwrap();
        library.save_position("book-a", 0, 4).unwrap();
        assert!(root.join("position.txt").is_file());

        let mut library = Library::new(root.clone());
        let book = library.catalog_book("电脑甲", "book-a").unwrap();
        let opened = library.open_book(book).unwrap();
        assert_eq!(opened.offset, 4);
        assert_eq!(opened.chapters[0].text, "正文");
        assert!(library.list_books("电脑乙", "").unwrap()[0].encrypted);

        assert_eq!(library.sync_books("电脑甲", &[]).unwrap().removed, 1);
        assert!(library.list_books("电脑甲", "").unwrap().is_empty());
        assert!(!root.join("books/book-a.org").exists());
        assert!(cipher_path.is_file());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn 打开加密书籍只保留密文和阅读位置() {
        let directory = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let root = directory.join("reader");
        let mut library = Library::new(root.clone());
        let book = ReadingDocument {
            id: "private-book".into(),
            title: "书目标题".into(),
        };
        library.sync_books("电脑", &[book]).unwrap();
        let ciphertext = [0x85, 0xff, 0x00, 0x1f];
        library
            .save_book("private-book", CachedKind::Encrypted, &ciphertext)
            .unwrap();
        let source = "#+AUTHOR: 私密作者\n* 私密章节\n私密正文\n";
        let book = library.catalog_book("电脑", "private-book").unwrap();
        let content = library.open_decrypted(book, source.as_bytes()).unwrap();
        assert_eq!(content.chapters[0].title, "私密章节");
        assert_eq!(content.chapters[0].text, "私密正文");
        library.save_position("private-book", 0, 2).unwrap();

        let cache = root.join("books");
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
        assert_eq!(
            fs::read(cache.join("private-book.org.gpg")).unwrap(),
            ciphertext
        );
        let position = fs::read_to_string(root.join("position.txt")).unwrap();
        let catalog = fs::read_to_string(library.catalog_path("电脑")).unwrap();
        for text in ["私密作者", "私密章节", "私密正文"] {
            assert!(!position.contains(text));
            assert!(!catalog.contains(text));
        }
        let mut library = Library::new(root);
        let book = library.catalog_book("电脑", "private-book").unwrap();
        assert!(library.open_book(book).is_err());
        let book = library.catalog_book("电脑", "private-book").unwrap();
        assert_eq!(
            library
                .open_decrypted(book, source.as_bytes())
                .unwrap()
                .offset,
            2
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
