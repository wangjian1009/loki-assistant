//! 按电脑隔离授权和译文，订阅偏好不保存可能含令牌的原始订阅地址。
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::path::Path;

use crate::actor::Actor;

pub(super) fn key(fields: &[&[u8]]) -> Vec<u8> {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    hash.finalize().to_vec()
}

pub(crate) struct Store(Actor<Option<Connection>>);

fn open(directory: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(directory.join("rss-translation.sqlite3"))?;
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS preferences (key BLOB PRIMARY KEY, enabled INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS translations (key BLOB PRIMARY KEY, texts BLOB NOT NULL, accessed INTEGER NOT NULL);
    ")?;
    Ok(db)
}

impl Store {
    pub fn new(directory: Option<&Path>) -> Self {
        let db = Actor::start(None, "rss-translation-cache");
        if let Some(path) = directory.map(Path::to_owned) {
            db.post(move |slot| *slot = open(&path).ok());
        }
        Self(db)
    }

    pub fn enabled(&self, key: Vec<u8>) -> bool {
        self.0.call(move |db| {
            db.as_ref()
                .and_then(|db| {
                    db.query_row(
                        "SELECT enabled FROM preferences WHERE key=?1",
                        [key],
                        |row| row.get(0),
                    )
                    .ok()
                })
                .unwrap_or(false)
        })
    }

    pub fn set(&self, key: Vec<u8>, enabled: bool) -> bool {
        self.0.call(move |db| {
            db.as_ref().is_some_and(|db| {
                db.execute(
                    "INSERT OR REPLACE INTO preferences(key,enabled) VALUES(?1,?2)",
                    params![key, enabled],
                )
                .is_ok()
            })
        })
    }

    pub fn load(&self, key: Vec<u8>) -> Option<Vec<String>> {
        self.0.call(move |db| {
            let bytes: Vec<u8> = db
                .as_ref()?
                .query_row(
                    "UPDATE translations SET accessed=unixepoch() WHERE key=?1 RETURNING texts",
                    [key],
                    |row| row.get(0),
                )
                .ok()?;
            serde_json::from_slice(&bytes).ok()
        })
    }

    pub fn save(&self, key: Vec<u8>, texts: Vec<String>) {
        self.0.post(move |db| {
            let (Some(db), Ok(data)) = (db, serde_json::to_vec(&texts)) else { return };
            if db.execute("INSERT OR REPLACE INTO translations(key,texts,accessed) VALUES(?1,?2,unixepoch())", params![key, data]).is_ok() {
                // 按最近阅读顺序保留最多 100 MiB 的译文，偏好不参与淘汰。
                let _ = db.execute("DELETE FROM translations WHERE rowid IN (
                    SELECT id FROM (SELECT rowid AS id, SUM(length(texts)) OVER (
                        ORDER BY accessed DESC, rowid DESC) AS bytes FROM translations) WHERE bytes > ?1
                )", [100 * 1024 * 1024]);
            }
        });
    }
}
