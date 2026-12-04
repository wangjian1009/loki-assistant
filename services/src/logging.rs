use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

use log::{LevelFilter, Log, Metadata, Record};
use time::{OffsetDateTime, format_description::well_known::Iso8601};

const MAX_ENTRIES: usize = 500;
const SYNC_TARGET: &str = "loki_services::webdav_sync";
/// 密码更新审计日志 target，写入追加式的 password.log。
pub const PASSWORD_UPDATES_TARGET: &str = "loki_services::password_updates";

/// 日志行归属的目标文件。
enum LogKind {
    Services,
    Sync,
    /// 审计日志只追加、永不裁剪，豁免 MAX_ENTRIES 轮转。
    Password,
}

struct Entry {
    kind: LogKind,
    line: String,
}

struct FileLogger(mpsc::Sender<Option<Entry>>);

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= LevelFilter::Info
            && (metadata.target() == "loki_services"
                || metadata.target().starts_with("loki_services::"))
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            let now = OffsetDateTime::now_utc();
            let date = now.date().format(&Iso8601::DATE).expect("日期可格式化");
            let timestamp = format!(
                "{date} {:02}:{:02}:{:02}.{:03}",
                now.hour(),
                now.minute(),
                now.second(),
                now.millisecond(),
            );
            let target = record
                .target()
                .strip_prefix("loki_services::")
                .unwrap_or("main");
            let thread = thread::current();
            let thread = single_line(thread.name().unwrap_or("worker")).replace(']', "_");
            let message = single_line(&record.args().to_string());
            let kind = if record.target() == SYNC_TARGET {
                LogKind::Sync
            } else if record.target() == PASSWORD_UPDATES_TARGET {
                LogKind::Password
            } else {
                LogKind::Services
            };
            let _ = self.0.send(Some(Entry {
                kind,
                line: format!(
                    "{timestamp} [{thread}] {} services.{} - {message}",
                    record.level().as_str(),
                    target.replace("::", "."),
                ),
            }));
        }
    }

    fn flush(&self) {}
}

pub struct LogWorker {
    sender: mpsc::Sender<Option<Entry>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LogWorker {
    pub fn start(path: PathBuf) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("loki-file-log".into())
            .spawn(move || write_logs(&path, receiver))?;
        let worker = Self {
            sender,
            worker: Some(worker),
        };
        log::set_boxed_logger(Box::new(FileLogger(worker.sender.clone())))
            .map_err(io::Error::other)?;
        log::set_max_level(LevelFilter::Info);
        Ok(worker)
    }
}

impl Drop for LogWorker {
    fn drop(&mut self) {
        let _ = self.sender.send(None);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn write_logs(services_path: &Path, receiver: mpsc::Receiver<Option<Entry>>) {
    let sync_path = services_path.with_file_name("sync.log");
    let password_path = services_path.with_file_name("password.log");
    while let Ok(Some(entry)) = receiver.recv() {
        let (path, result) = match entry.kind {
            LogKind::Services => (services_path, write_entry(services_path, &entry.line)),
            LogKind::Sync => (sync_path.as_path(), write_entry(&sync_path, &entry.line)),
            LogKind::Password => (
                password_path.as_path(),
                append_entry(&password_path, &entry.line),
            ),
        };
        if let Err(error) = result {
            eprintln!("写入 {} 日志失败：{error}", path.display());
            eprintln!("{}", entry.line);
        }
    }
}

/// 审计日志以 O_APPEND 追加写入，不读取旧内容、不裁剪历史。
fn append_entry(path: &Path, entry: &str) -> io::Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path.parent().expect("日志路径包含目录"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    writeln!(file, "{entry}")
}

fn single_line(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\r' | '\n' | '\u{2028}' | '\u{2029}' => ' ',
            character if character.is_control() => ' ',
            character => character,
        })
        .collect()
}

fn write_entry(path: &Path, entry: &str) -> io::Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path.parent().expect("日志路径包含目录"))?;
    let previous = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut entries: Vec<_> = previous.lines().rev().take(MAX_ENTRIES - 1).collect();
    entries.reverse();
    let temporary = path.with_extension(format!("log.{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        for line in entries {
            writeln!(file, "{line}")?;
        }
        writeln!(file, "{entry}")?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Level;

    #[test]
    fn routes_only_the_sync_target_and_retains_recent_sync_entries() {
        let directory = tempfile::tempdir().unwrap();
        let services = directory.path().join("services.log");
        let sync = directory.path().join("sync.log");

        let (sender, receiver) = mpsc::channel();
        let logger = FileLogger(sender);
        logger.log(
            &Record::builder()
                .level(Level::Info)
                .target("loki_services::webdav_sync::other")
                .args(format_args!("普通事件"))
                .build(),
        );
        logger.0.send(None).unwrap();
        write_logs(&services, receiver);
        assert!(!sync.exists());
        let ordinary = fs::read_to_string(&services).unwrap();
        assert!(ordinary.ends_with("INFO services.webdav_sync.other - 普通事件\n"));

        let previous = (0..MAX_ENTRIES)
            .map(|index| format!("记录 {index}\n"))
            .collect::<String>();
        fs::write(&sync, previous).unwrap();
        let (sender, receiver) = mpsc::channel();
        let logger = FileLogger(sender);
        logger.log(
            &Record::builder()
                .level(Level::Debug)
                .target(SYNC_TARGET)
                .args(format_args!("调试事件"))
                .build(),
        );
        logger.log(
            &Record::builder()
                .level(Level::Info)
                .target(SYNC_TARGET)
                .args(format_args!("已同步\n目录"))
                .build(),
        );
        logger.0.send(None).unwrap();
        write_logs(&services, receiver);

        let history = fs::read_to_string(sync).unwrap();
        let lines: Vec<_> = history.lines().collect();
        assert_eq!(lines.len(), MAX_ENTRIES);
        assert_eq!(lines[0], "记录 1");
        assert!(lines[MAX_ENTRIES - 1].ends_with("INFO services.webdav_sync - 已同步 目录"));
        assert_eq!(fs::read_to_string(services).unwrap(), ordinary);
    }

    #[test]
    fn appends_password_audit_entries_without_trimming_history() {
        let directory = tempfile::tempdir().unwrap();
        let services = directory.path().join("services.log");
        let password = directory.path().join("password.log");

        // 预置超过轮转上限的历史，审计日志必须原样保留。
        let previous = (0..MAX_ENTRIES + 10)
            .map(|index| format!("历史 {index}\n"))
            .collect::<String>();
        fs::write(&password, previous).unwrap();

        let (sender, receiver) = mpsc::channel();
        let logger = FileLogger(sender);
        logger.log(
            &Record::builder()
                .level(Level::Info)
                .target(PASSWORD_UPDATES_TARGET)
                .args(format_args!(
                    "action=create file=example.com/alice.gpg sha256=ab device=local"
                ))
                .build(),
        );
        logger.0.send(None).unwrap();
        write_logs(&services, receiver);

        let history = fs::read_to_string(&password).unwrap();
        let lines: Vec<_> = history.lines().collect();
        assert_eq!(lines.len(), MAX_ENTRIES + 11);
        assert_eq!(lines[0], "历史 0");
        assert_eq!(lines[MAX_ENTRIES + 9], "历史 509");
        assert!(lines[MAX_ENTRIES + 10].ends_with(
            "INFO services.password_updates - action=create file=example.com/alice.gpg sha256=ab device=local"
        ));
        assert!(!services.exists());
    }
}
