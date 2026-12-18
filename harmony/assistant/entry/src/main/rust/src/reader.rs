use std::{collections::HashMap, path::PathBuf, sync::Arc};

use loki_service_proxy::{network::Network, reading::ReadingClient, service_proxy::ServiceProxy};
use orgize::{
    Org,
    ast::{Headline, Section},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::actor::Actor;

mod layout;

#[derive(Serialize)]
pub struct Book {
    pub id: String,
    pub title: String,
    pub author: String,
    pub file_name: String,
    pub downloaded: bool,
    pub downloading: bool,
    pub downloaded_bytes: u64,
    pub download_total: u64,
}

#[derive(Deserialize, Serialize)]
pub struct Chapter {
    pub title: String,
    pub text: String,
}

#[derive(Serialize)]
pub struct BookContent {
    pub title: String,
    pub chapters: Vec<Chapter>,
    pub chapter: u32,
    pub offset: u32,
}

#[derive(Serialize)]
pub struct Preferences {
    pub font_size: f64,
    pub theme: u32,
}

#[derive(Serialize)]
pub struct SyncResult {
    pub updated: u32,
    pub failed: u32,
}

struct Library {
    path: PathBuf,
    connection: Option<Connection>,
    syncing: bool,
    downloads: HashMap<String, DownloadProgress>,
}

#[derive(Clone, Copy)]
struct DownloadProgress {
    received: u64,
    total: Option<u64>,
}

impl Library {
    fn database(&mut self) -> Result<&Connection, String> {
        if self.connection.is_none() {
            let connection = Connection::open(&self.path).map_err(db_error)?;
            connection
                .execute_batch(
                    "CREATE TABLE IF NOT EXISTS book (
                    id TEXT PRIMARY KEY, title TEXT NOT NULL, author TEXT NOT NULL,
                    chapters TEXT NOT NULL, chapter INTEGER NOT NULL DEFAULT 0,
                    offset INTEGER NOT NULL DEFAULT 0, opened INTEGER NOT NULL DEFAULT 0,
                    file_name TEXT NOT NULL DEFAULT '', layout_version INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE IF NOT EXISTS preferences (
                    id INTEGER PRIMARY KEY, font_size REAL NOT NULL, theme INTEGER NOT NULL
                );",
                )
                .map_err(db_error)?;
            let columns: Vec<String> = connection
                .prepare("PRAGMA table_info(book)")
                .map_err(db_error)?
                .query_map([], |row| row.get(1))
                .map_err(db_error)?
                .collect::<Result<_, _>>()
                .map_err(db_error)?;
            if !columns.iter().any(|column| column == "file_name") {
                connection
                    .execute(
                        "ALTER TABLE book ADD COLUMN file_name TEXT NOT NULL DEFAULT ''",
                        [],
                    )
                    .map_err(db_error)?;
            }
            if !columns.iter().any(|column| column == "layout_version") {
                connection
                    .execute(
                        "ALTER TABLE book ADD COLUMN layout_version INTEGER NOT NULL DEFAULT 0",
                        [],
                    )
                    .map_err(db_error)?;
            }
            self.connection = Some(connection);
        }
        Ok(self.connection.as_ref().expect("书库已打开"))
    }

    fn open_book(&mut self, id: &str) -> Result<BookContent, String> {
        let database = self.database()?;
        let (title, chapters, chapter, mut offset, layout_version): (
            String,
            String,
            u32,
            u32,
            u32,
        ) = database
            .query_row(
                "SELECT title, chapters, chapter, offset, layout_version FROM book WHERE id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(db_error)?
            .ok_or("本地书籍不存在")?;
        if chapters.is_empty() {
            return Err("书籍尚未下载".into());
        }
        let mut chapters: Vec<Chapter> =
            serde_json::from_str(&chapters).map_err(|_| "本地正文已损坏")?;
        if chapters.is_empty() {
            return Err("书籍尚未下载".into());
        }
        if layout_version == 0 {
            for (index, entry) in chapters.iter_mut().enumerate() {
                let reading = index == chapter as usize;
                let (formatted, position) =
                    layout::format_chapter(&entry.text, if reading { offset } else { 0 }, false);
                entry.text = formatted;
                if reading {
                    offset = position;
                }
            }
            let cached = serde_json::to_string(&chapters).map_err(|_| "无法保存正文")?;
            database
                .execute(
                    "UPDATE book SET chapters = ?2, offset = ?3, layout_version = 1 WHERE id = ?1",
                    params![id, cached, offset],
                )
                .map_err(db_error)?;
        }
        Ok(BookContent {
            title,
            chapters,
            chapter,
            offset,
        })
    }
}

fn db_error(_: rusqlite::Error) -> String {
    "无法读取或保存本地图书库".into()
}

#[derive(Clone)]
pub struct Reader {
    library: Arc<Actor<Library>>,
    client: ReadingClient,
    network: Arc<Network>,
}

struct SyncGuard(Arc<Actor<Library>>);

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.0.post(|library| library.syncing = false);
    }
}

impl Reader {
    pub fn start(
        path: PathBuf,
        network: Arc<Network>,
        proxy: Arc<ServiceProxy>,
    ) -> Result<Self, String> {
        let library = Actor::start(
            "loki-reader",
            Library {
                path,
                connection: None,
                syncing: false,
                downloads: HashMap::new(),
            },
        )
        .map_err(|_| "无法启动本地图书库")?;
        Ok(Self {
            library: Arc::new(library),
            client: ReadingClient::new(proxy),
            network,
        })
    }

    pub async fn list(&self, query: String) -> Result<Vec<Book>, String> {
        self.library
            .request_async(move |library| {
                let downloads = library.downloads.clone();
                let mut statement = library
                    .database()?
                    .prepare("SELECT id, title, author, file_name, chapters FROM book ORDER BY opened DESC, title, id")
                    .map_err(db_error)?;
                let query = query.trim().to_lowercase();
                let rows = statement
                    .query_map([], |row| {
                        let id: String = row.get(0)?;
                        let file_name: String = row.get(3)?;
                        let chapters: String = row.get(4)?;
                        Ok((
                            id,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            file_name,
                            !chapters.is_empty(),
                        ))
                    })
                    .map_err(db_error)?;
                let mut result = Vec::new();
                for row in rows {
                    let (id, title, author, mut file_name, downloaded) = row.map_err(db_error)?;
                    if title.to_lowercase().contains(&query)
                        || author.to_lowercase().contains(&query)
                    {
                        if file_name.is_empty() && downloaded {
                            file_name = cache_file_name(&title);
                        }
                        let progress = downloads.get(&id).copied();
                        result.push(Book {
                            id,
                            title,
                            author,
                            file_name,
                            downloaded: downloaded && progress.is_none(),
                            downloading: progress.is_some(),
                            downloaded_bytes: progress.map_or(0, |value| value.received),
                            download_total: progress.and_then(|value| value.total).unwrap_or(0),
                        });
                    }
                }
                Ok(result)
            })
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub async fn open(&self, id: String) -> Result<BookContent, String> {
        self.library
            .request_async(move |library| library.open_book(&id))
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub async fn download(&self, id: String) -> Result<BookContent, String> {
        let endpoint = self
            .network
            .service()
            .ok_or("请在手机助手中选择已绑定的电脑")?
            .endpoint_id;
        let title = self
            .library
            .request_async({
                let id = id.clone();
                move |library| {
                    let database = library.database().ok()?;
                    let title: String = database
                        .query_row("SELECT title FROM book WHERE id = ?1", [&id], |row| {
                            row.get(0)
                        })
                        .optional()
                        .ok()??;
                    if library.downloads.contains_key(&id) {
                        return None;
                    }
                    library.downloads.insert(
                        id,
                        DownloadProgress {
                            received: 0,
                            total: None,
                        },
                    );
                    Some(title)
                }
            })
            .await
            .ok_or("本地图书库已关闭")?
            .ok_or("书籍正在下载或不存在")?;
        let library = self.library.clone();
        let download_id = id.clone();
        let source = self
            .client
            .download_with_progress(&endpoint, &id, move |received, total| {
                let progress_id = download_id.clone();
                let _ = library.post(move |state| {
                    if let Some(progress) = state.downloads.get_mut(&progress_id) {
                        progress.received = received;
                        progress.total = total;
                    }
                });
            })
            .await;
        let source = match source {
            Ok(source) => source,
            Err(error) => {
                self.library.post(move |library| {
                    library.downloads.remove(&id);
                });
                return Err(error.to_string());
            }
        };
        let file_name = cache_file_name(&title);
        let save_id = id.clone();
        let saved = self
            .library
            .request_async(move |library| {
                let result = (|| {
                    let (author, chapters) = parse_book(&source);
                    if chapters.is_empty() {
                        return Err("书籍没有正文".to_owned());
                    }
                    let chapters = serde_json::to_string(&chapters).map_err(|_| "无法保存正文")?;
                    library
                        .database()?
                        .execute(
                            "UPDATE book SET author = ?2, chapters = ?3, file_name = ?4,
                                layout_version = 1 WHERE id = ?1",
                            params![save_id, author, chapters, file_name],
                        )
                        .map_err(db_error)?;
                    Ok(())
                })();
                library.downloads.remove(&save_id);
                result
            })
            .await
            .ok_or("本地图书库已关闭")?;
        saved?;
        self.open(id).await
    }

    pub fn position(&self, id: String, chapter: u32, offset: u32) {
        self.library.post(move |library| {
            let _ = library.database().and_then(|db| {
                db.execute(
                    "UPDATE book SET chapter = ?2, offset = ?3, opened = unixepoch() WHERE id = ?1",
                    params![id, chapter, offset],
                )
                .map_err(db_error)
            });
        });
    }

    pub async fn preferences(&self) -> Result<Preferences, String> {
        self.library
            .request_async(|library| {
                library
                    .database()?
                    .query_row(
                        "SELECT font_size, theme FROM preferences WHERE id = 1",
                        [],
                        |row| {
                            Ok(Preferences {
                                font_size: row.get(0)?,
                                theme: row.get(1)?,
                            })
                        },
                    )
                    .optional()
                    .map_err(db_error)
                    .map(|value| {
                        value.unwrap_or(Preferences {
                            font_size: 22.8,
                            theme: 0,
                        })
                    })
            })
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub fn set_preferences(&self, font_size: f64, theme: u32) {
        self.library.post(move |library| {
            let _ = library.database().and_then(|db| db.execute(
                "INSERT INTO preferences (id, font_size, theme) VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET font_size = excluded.font_size, theme = excluded.theme",
                params![font_size.clamp(15.0, 32.0), theme.min(2)],
            ).map_err(db_error));
        });
    }

    pub async fn sync(&self) -> Result<SyncResult, String> {
        let endpoint = self
            .network
            .service()
            .ok_or("请在手机助手中选择已绑定的电脑")?
            .endpoint_id;
        if !self
            .library
            .request_async(|library| {
                if library.syncing {
                    return false;
                }
                library.syncing = true;
                true
            })
            .await
            .ok_or("本地图书库已关闭")?
        {
            return Err("书籍正在同步".into());
        }
        let _guard = SyncGuard(self.library.clone());
        let books = self
            .client
            .list(&endpoint)
            .await
            .map_err(|error| error.to_string())?;
        let mut result = SyncResult {
            updated: 0,
            failed: 0,
        };
        for book in books {
            let changed =
                self.library
                    .request_async(move |library| {
                        library.database()?.execute(
                            "INSERT INTO book (id, title, author, chapters, file_name) VALUES (?1, ?2, '', '', ?3)
                             ON CONFLICT(id) DO UPDATE SET title = excluded.title, file_name = excluded.file_name
                             WHERE book.title <> excluded.title",
                            params![book.id, book.title, cache_file_name(&book.title)],
                        ).map_err(db_error)
                    })
                    .await
                    .ok_or("本地图书库已关闭")?;
            match changed {
                Ok(count) => result.updated += count as u32,
                Err(_) => result.failed += 1,
            }
        }
        Ok(result)
    }
}

fn cache_file_name(title: &str) -> String {
    let safe: String = title
        .chars()
        .filter(|character| !character.is_control() && !matches!(character, '/' | '\\' | ':' | '"'))
        .take(120)
        .collect();
    format!(
        "{}.org",
        if safe.trim().is_empty() {
            "document"
        } else {
            safe.trim()
        }
    )
}

fn parse_book(source: &str) -> (String, Vec<Chapter>) {
    let org = Org::parse(source);
    let document = org.document();
    let author = document
        .keywords()
        .find(|item| item.key().eq_ignore_ascii_case("AUTHOR"))
        .map(|item| item.value().trim().to_owned())
        .unwrap_or_default();
    let preserve_breaks = document
        .keywords()
        .filter(|item| item.key().eq_ignore_ascii_case("OPTIONS"))
        .filter_map(|item| {
            item.value()
                .split_whitespace()
                .filter_map(|option| option.strip_prefix(r"\n:"))
                .last()
                .map(|value| value == "t")
        })
        .last()
        .unwrap_or(false);
    let mut chapters = Vec::new();
    append_section(&mut chapters, "正文".into(), document.section());
    for headline in document.headlines() {
        add_headline(&mut chapters, headline);
    }
    for chapter in &mut chapters {
        chapter.text = layout::format_chapter(&chapter.text, 0, preserve_breaks).0;
    }
    (author, chapters)
}

fn add_headline(chapters: &mut Vec<Chapter>, headline: Headline) {
    append_section(
        chapters,
        headline.title_raw().trim().to_owned(),
        headline.section(),
    );
    for child in headline.headlines() {
        add_headline(chapters, child);
    }
}

fn append_section(chapters: &mut Vec<Chapter>, title: String, section: Option<Section>) {
    use orgize::{SyntaxKind, rowan::ast::AstNode};
    let Some(section) = section else {
        return;
    };
    let mut text = String::new();
    for element in section.syntax().children() {
        if !matches!(
            element.kind(),
            SyntaxKind::KEYWORD
                | SyntaxKind::PROPERTY_DRAWER
                | SyntaxKind::DRAWER
                | SyntaxKind::COMMENT
                | SyntaxKind::COMMENT_BLOCK
                | SyntaxKind::PLANNING
        ) {
            text.push_str(&element.to_string());
        }
    }
    let text = text.trim_matches(['\r', '\n']);
    if !text.trim().is_empty() {
        chapters.push(Chapter {
            title,
            text: text.to_owned(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 文档换行选项适用于各章() {
        let (_, chapters) = parse_book("#+OPTIONS: \\n:t\n甲\n乙\n\n* 下一章\n丙\n丁");
        assert_eq!(chapters[0].text, "甲\n乙");
        assert_eq!(chapters[1].text, "丙\n丁");
    }

    #[test]
    fn 打开已有缓存时同时更新正文和进度() {
        let mut library = Library {
            path: ":memory:".into(),
            connection: None,
            syncing: false,
            downloads: HashMap::new(),
        };
        let chapters = r#"[{"title":"第一章","text":"📖中文\n  接续。"}]"#;
        library
            .database()
            .unwrap()
            .execute(
                "INSERT INTO book (id, title, author, chapters, offset) VALUES ('book', '书', '', ?1, 7)",
                [chapters],
            )
            .unwrap();
        for _ in 0..2 {
            let book = library.open_book("book").unwrap();
            assert_eq!(book.chapters[0].text, "📖中文接续。");
            assert_eq!(book.offset, 4);
        }
    }
}
