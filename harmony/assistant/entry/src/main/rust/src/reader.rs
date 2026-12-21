use std::{path::PathBuf, sync::Arc};

use loki_service_proxy::{
    network::Network,
    reading::{ReadingClient, ReadingDownload},
    service_proxy::ServiceProxy,
};
use orgize::{
    Org,
    ast::{Headline, Section},
};
use serde::{Deserialize, Serialize};

use crate::actor::Actor;

mod layout;
mod storage;

use storage::{CachedKind, Library};

#[derive(Serialize)]
pub struct Book {
    pub id: String,
    pub title: String,
    pub author: String,
    pub encrypted: bool,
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

#[derive(Clone, Copy, Serialize)]
pub struct Preferences {
    pub font_size: f64,
    pub theme: u32,
}

#[derive(Serialize)]
pub struct SyncResult {
    pub updated: u32,
    pub removed: u32,
    pub failed: u32,
}

#[derive(Clone, Copy)]
struct DownloadProgress {
    received: u64,
    total: Option<u64>,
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

struct DownloadGuard {
    library: Arc<Actor<Library>>,
    id: String,
}

impl Drop for DownloadGuard {
    fn drop(&mut self) {
        let id = self.id.clone();
        self.library.post(move |library| {
            library.downloads.remove(&id);
        });
    }
}

impl Reader {
    pub fn start(
        path: PathBuf,
        network: Arc<Network>,
        proxy: Arc<ServiceProxy>,
    ) -> Result<Self, String> {
        let library =
            Actor::start("loki-reader", Library::new(path)).map_err(|_| "无法启动本地图书库")?;
        Ok(Self {
            library: Arc::new(library),
            client: ReadingClient::new(proxy),
            network,
        })
    }

    pub async fn list(&self, query: String) -> Result<Vec<Book>, String> {
        let Some(service) = self.network.service() else {
            return Ok(Vec::new());
        };
        self.library
            .request_async(move |library| library.list_books(&service.endpoint_id, &query))
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub async fn open(&self, id: String) -> Result<BookContent, String> {
        let endpoint = self.endpoint()?;
        self.library
            .request_async(move |library| {
                let book = library.catalog_book(&endpoint, &id)?;
                library.open_book(book)
            })
            .await
            .ok_or("本地图书库已关闭")?
    }

    #[cfg(target_env = "ohos")]
    pub async fn open_ciphertext(&self, id: String) -> Result<std::fs::File, String> {
        let endpoint = self.endpoint()?;
        self.library
            .request_async(move |library| {
                library.catalog_book(&endpoint, &id)?;
                library.open_ciphertext(&id)
            })
            .await
            .ok_or("本地图书库已关闭")?
    }

    #[cfg(target_env = "ohos")]
    pub async fn open_decrypted(
        &self,
        id: String,
        plaintext_pipe: std::fs::File,
    ) -> Result<BookContent, String> {
        let endpoint = self.endpoint()?;
        let plaintext = tokio::task::spawn_blocking(move || {
            crate::password::gpg::read_plaintext(plaintext_pipe)
        })
        .await
        .map_err(|_| "无法读取解密结果")??;
        self.library
            .request_async(move |library| {
                let book = library.catalog_book(&endpoint, &id)?;
                library.open_decrypted(book, &plaintext)
            })
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub async fn download(&self, id: String) -> Result<Option<BookContent>, String> {
        let endpoint = self.endpoint()?;
        let guard_library = self.library.clone();
        let _guard = self
            .library
            .request_async({
                let endpoint = endpoint.clone();
                let id = id.clone();
                move |library| {
                    library.catalog_book(&endpoint, &id)?;
                    if library.downloads.contains_key(&id) {
                        return Err("书籍正在下载".into());
                    }
                    library.downloads.insert(
                        id.clone(),
                        DownloadProgress {
                            received: 0,
                            total: None,
                        },
                    );
                    Ok::<_, String>(DownloadGuard {
                        library: guard_library,
                        id,
                    })
                }
            })
            .await
            .ok_or("本地图书库已关闭")??;
        let library = self.library.clone();
        let download_id = id.clone();
        let source = self
            .client
            .download_file_with_progress(&endpoint, &id, move |received, total| {
                let id = download_id.clone();
                library.post(move |library| {
                    if let Some(progress) = library.downloads.get_mut(&id) {
                        *progress = DownloadProgress { received, total };
                    }
                });
            })
            .await
            .map_err(|error| error.to_string())?;
        self.library
            .request_async(move |library| {
                let book = library.catalog_book(&endpoint, &id)?;
                match source {
                    ReadingDownload::Encrypted { bytes, .. } => {
                        library.save_book(&id, CachedKind::Encrypted, &bytes)?;
                        library.set_author(&id, String::new())?;
                        Ok(None)
                    }
                    ReadingDownload::Org(source) => {
                        let (author, chapters) = parse_book(&source);
                        if chapters.is_empty() {
                            return Err("书籍没有正文".into());
                        }
                        library.save_book(&id, CachedKind::Org, source.as_bytes())?;
                        library.set_author(&id, author)?;
                        library.book_content(book, chapters).map(Some)
                    }
                }
            })
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub fn position(&self, id: String, chapter: u32, offset: u32) {
        self.library.post(move |library| {
            let _ = library.save_position(&id, chapter, offset);
        });
    }

    pub async fn preferences(&self) -> Result<Preferences, String> {
        self.library
            .request_async(|library| library.preferences())
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub fn set_preferences(&self, font_size: f64, theme: u32) {
        self.library.post(move |library| {
            let _ = library.save_preferences(font_size, theme);
        });
    }

    fn endpoint(&self) -> Result<String, String> {
        self.network
            .service()
            .map(|service| service.endpoint_id)
            .ok_or_else(|| "请在手机助手中选择已绑定的电脑".into())
    }

    pub async fn sync(&self) -> Result<SyncResult, String> {
        let endpoint = self.endpoint()?;
        let guard_library = self.library.clone();
        let _guard = self
            .library
            .request_async(move |library| {
                if library.syncing {
                    return Err("书籍正在同步".to_owned());
                }
                library.syncing = true;
                Ok(SyncGuard(guard_library))
            })
            .await
            .ok_or("本地图书库已关闭")??;
        let books = self
            .client
            .list(&endpoint)
            .await
            .map_err(|error| error.to_string())?;
        self.library
            .request_async(move |library| library.sync_books(&endpoint, &books))
            .await
            .ok_or("本地图书库已关闭")?
    }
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
}
