//! 数据库操作由 Process 串行交给阻塞线程。缓存不可用时仍能完成在线翻译。
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

use rusqlite::Connection;

use super::engine::Translated;

const BUDGET: i64 = 1024 * 1024 * 1024;

pub(super) struct Cache {
    directory: Option<PathBuf>,
    db: Option<Connection>,
}

impl Cache {
    pub fn new(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            db: None,
        }
    }

    fn db(&mut self) -> Option<&mut Connection> {
        if self.db.is_none() {
            let directory = self.directory.as_ref()?;
            fs::create_dir_all(directory).ok()?;
            let path = directory.join("translations.sqlite3");
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&path)
                .ok()?;
            let db = Connection::open(path).ok()?;
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS batches (
                     key BLOB PRIMARY KEY, result BLOB NOT NULL, touched REAL NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS batches_touched ON batches(touched);",
            )
            .ok()?;
            self.db = Some(db);
        }
        self.db.as_mut()
    }

    pub fn get(&mut self, key: &[u8; 32]) -> Option<Vec<Translated>> {
        let encoded: Vec<u8> = self
            .db()?
            .query_row(
                "UPDATE batches SET touched=julianday('now') WHERE key=? RETURNING result",
                [key],
                |row| row.get(0),
            )
            .ok()?;
        serde_json::from_slice(&encoded).ok()
    }

    pub fn put(&mut self, key: &[u8; 32], translations: &[Translated]) -> Option<()> {
        let encoded = serde_json::to_vec(translations).ok()?;
        let db = self.db()?;
        let tx = db.transaction().ok()?;
        tx.execute(
            "INSERT OR REPLACE INTO batches VALUES (?, ?, julianday('now'))",
            (key, encoded),
        )
        .ok()?;
        // 用 SQLite 页面计数控制容量，避免每次写入都扫描全部译文。
        let used: i64 = tx
            .query_row("SELECT (page_count - freelist_count) * page_size FROM pragma_page_count, pragma_freelist_count, pragma_page_size", [], |r| r.get(0))
            .ok()?;
        if used > BUDGET {
            tx.execute(
                "DELETE FROM batches WHERE rowid IN (
                     SELECT rowid FROM batches ORDER BY touched ASC LIMIT 256
                 )",
                [],
            )
            .ok()?;
        }
        tx.commit().ok()
    }
}
