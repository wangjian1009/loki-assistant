use std::{fs, path::PathBuf, sync::Arc};

use loki_service_proxy::{
    download::DownloadProgress, network::Network, reading::ReadingClient,
    service_proxy::ServiceProxy,
};
use orgize::{
    Org,
    ast::{Headline, Section},
};
use serde::{Deserialize, Serialize};

use crate::{
    actor::Actor,
    doc::{Doc, GpgDecryptor},
};

mod layout;
mod storage;

use storage::{CachedKind, Library};

#[derive(Serialize)]
pub struct Book {
    pub id: String,
    pub title: String,
    pub author: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Chapter {
    pub title: String,
    pub text: String,
}

#[derive(Clone, Serialize)]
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

#[derive(Clone)]
pub struct Reader {
    library: Arc<Actor<Library>>,
    client: ReadingClient,
    doc: Doc,
    network: Arc<Network>,
}

struct SyncGuard(Arc<Actor<Library>>);

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.0.post(|library| library.syncing = false);
    }
}

struct StagedBook(PathBuf);

impl Drop for StagedBook {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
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
            client: ReadingClient::new(proxy.clone()),
            doc: Doc::new(proxy),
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

    pub async fn cached_books(&self) -> Result<Vec<String>, String> {
        let Some(service) = self.network.service() else {
            return Ok(Vec::new());
        };
        self.library
            .request_async(move |library| library.cached_book_ids(&service.endpoint_id))
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub async fn open(
        &self,
        id: String,
        decryptor: &GpgDecryptor,
        mut on_progress: impl FnMut(DownloadProgress) + Send,
    ) -> Result<Arc<BookContent>, String> {
        let endpoint = self.endpoint()?;
        let (request, cached, staged) = self
            .library
            .request_async({
                let endpoint = endpoint.clone();
                let id = id.clone();
                move |library| library.begin_open(&endpoint, &id)
            })
            .await
            .ok_or("本地图书库已关闭")??;
        let (kind, downloaded_content) = match cached {
            Some(kind) => (kind, None),
            None => {
                let mut refreshed = false;
                loop {
                    let staged = StagedBook(staged.clone());
                    let target = staged.0.clone();
                    let download = self
                        .doc
                        .download(&endpoint, &id, |_| target, &mut on_progress)
                        .await
                        .map_err(|error| error.to_string())?;
                    let verified = self
                        .library
                        .request_async({
                            let endpoint = endpoint.clone();
                            let id = id.clone();
                            move |library| {
                                let _staged = staged;
                                library.check_open(request)?;
                                library.accept_download(&endpoint, &id, download)
                            }
                        })
                        .await
                        .ok_or("本地图书库已关闭")??;
                    if let Some(book) = verified {
                        break book;
                    }
                    if refreshed {
                        return Err("书籍校验失败，请稍后重试".into());
                    }
                    // 书目同步与分段下载之间，电脑上的文件可能再次变化。
                    self.sync_endpoint(&endpoint).await?;
                    self.library
                        .request_async({
                            let endpoint = endpoint.clone();
                            let id = id.clone();
                            move |library| {
                                library.check_open(request)?;
                                library.catalog_book(&endpoint, &id)
                            }
                        })
                        .await
                        .ok_or("本地图书库已关闭")??;
                    refreshed = true;
                }
            }
        };
        let plaintext = match kind {
            CachedKind::Org => None,
            CachedKind::Encrypted => {
                let ciphertext = self
                    .library
                    .request_async({
                        let id = id.clone();
                        move |library| {
                            library.check_open(request)?;
                            library.open_ciphertext(&id)
                        }
                    })
                    .await
                    .ok_or("本地图书库已关闭")??;
                Some(decryptor.decrypt(ciphertext).await?)
            }
        };
        self.library
            .request_async(move |library| {
                library.check_open(request)?;
                let book = library.catalog_book(&endpoint, &id)?;
                let content = match (downloaded_content, plaintext) {
                    (Some(content), _) => Ok(content),
                    (None, Some(plaintext)) => library.open_decrypted(book, &plaintext),
                    (None, None) => library.open_book(book),
                }?;
                Ok(library.set_current(id, content))
            })
            .await
            .ok_or("本地图书库已关闭")?
    }

    pub async fn current(&self) -> Result<Option<Arc<BookContent>>, String> {
        self.library
            .request_async(|library| library.current())
            .await
            .ok_or_else(|| "本地图书库已关闭".into())
    }

    pub fn close(&self) {
        self.library.post(Library::close);
    }

    pub fn position(&self, id: String, chapter: u32, offset: u32) {
        self.library.post(move |library| {
            let _ = library.record_position(&id, chapter, offset);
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
        self.sync_endpoint(&endpoint).await
    }

    async fn sync_endpoint(&self, endpoint: &str) -> Result<SyncResult, String> {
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
            .list(endpoint)
            .await
            .map_err(|error| error.to_string())?;
        let endpoint = endpoint.to_owned();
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
