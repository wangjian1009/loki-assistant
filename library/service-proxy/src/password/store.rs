use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

/// 手机侧密码库本地状态：整库密文镜像 + 同步清单 + 待上传队列。
/// 目录布局（root 为 filesDir/password）：
/// - `store/**`：与电脑 pass 库同构的密文镜像（可落盘，均为密文）
/// - `manifest.json`：最近一次成功同步的服务端清单
/// - `pending.json`：本机创建、尚未上传成功的条目队列
/// - `key.enc`：HUKS 包裹的私钥密文，由 ArkTS 侧读写，Rust 只感知其存在
#[derive(Clone)]
pub(crate) struct Store {
    root: PathBuf,
}

/// 与服务端清单同构的本地快照。
#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct LocalManifest {
    pub generated_at: u64,
    pub recipients: Vec<String>,
    pub files: BTreeMap<String, FileMeta>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct FileMeta {
    pub sha256: String,
    pub size: u64,
}

/// 待上传条目。`base_etag` 为 None 表示本机新建（If-None-Match: *），
/// Some 表示编辑覆盖（If-Match 携带编辑时的服务端基线 ETag）。
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct PendingItem {
    pub file: String,
    pub sha256: String,
    /// 编辑时的服务端基线 ETag（64 位 sha256 hex 裸值）。
    /// 旧版 pending.json 无该字段，serde 默认 None，按新建降级处理。
    #[serde(default)]
    pub base_etag: Option<String>,
    /// 服务端返回 412（前置条件失败），等待用户在界面上处理。
    pub conflict: bool,
}

/// 一次同步的结果摘要，直接序列化给 ArkTS 界面。
#[derive(Clone, Deserialize, Serialize)]
pub struct SyncReport {
    pub downloaded: u32,
    pub deleted: u32,
    pub uploaded: u32,
    pub conflicts: Vec<String>,
    pub total_files: u32,
}

impl Store {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub(crate) fn load_manifest(&self) -> LocalManifest {
        read_json(&self.root.join("manifest.json")).unwrap_or_default()
    }

    pub(crate) fn save_manifest(&self, manifest: &LocalManifest) -> io::Result<()> {
        write_json(&self.root.join("manifest.json"), manifest)
    }

    pub(crate) fn load_pending(&self) -> Vec<PendingItem> {
        read_json(&self.root.join("pending.json")).unwrap_or_default()
    }

    pub(crate) fn save_pending(&self, pending: &[PendingItem]) -> io::Result<()> {
        write_json(&self.root.join("pending.json"), pending)
    }

    /// key.enc 是否存在（HUKS 包裹的私钥已落盘）。
    pub(crate) fn wrapped_key_exists(&self) -> bool {
        self.root.join("key.enc").is_file()
    }

    /// 把相对路径安全映射进镜像目录；拒绝绝对路径、空段与 `..` 逃逸。
    pub(crate) fn mirror_path(&self, file: &str) -> Option<PathBuf> {
        if file.is_empty() {
            return None;
        }
        let mut path = self.root.join("store");
        for segment in file.split('/') {
            if segment.is_empty() {
                return None;
            }
            let candidate = path.join(segment);
            match candidate.components().next_back() {
                Some(Component::Normal(_)) => path = candidate,
                _ => return None,
            }
        }
        Some(path)
    }

    pub(crate) fn read_file(&self, file: &str) -> io::Result<Vec<u8>> {
        let path = self.mirror_path(file).ok_or(io::ErrorKind::InvalidInput)?;
        fs::read(path)
    }

    /// 原子写入镜像文件：同目录临时文件 + rename，权限 0600（密文也按敏感数据对待）。
    pub(crate) fn write_file(&self, file: &str, bytes: &[u8]) -> io::Result<()> {
        let path = self.mirror_path(file).ok_or(io::ErrorKind::InvalidInput)?;
        write_atomic(&path, bytes)
    }

    pub(crate) fn remove_file(&self, file: &str) -> io::Result<()> {
        let path = self.mirror_path(file).ok_or(io::ErrorKind::InvalidInput)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        prune_empty_dirs(&self.root.join("store"), &path);
        Ok(())
    }

    /// 枚举镜像内全部文件的相对路径（`/` 分隔），按字典序返回。
    pub(crate) fn list_mirror(&self) -> Vec<String> {
        let mut files = Vec::new();
        let store = self.root.join("store");
        collect_files(&store, &store, &mut files);
        files.sort();
        files
    }
}

fn collect_files(root: &Path, directory: &Path, output: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, output);
        } else if let Ok(relative) = path.strip_prefix(root) {
            output.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// 自底向上删除文件遗留的空目录（止步于镜像根）。
fn prune_empty_dirs(store: &Path, removed: &Path) {
    let mut current = removed.parent();
    while let Some(directory) = current {
        if directory == store {
            break;
        }
        let empty = fs::read_dir(directory).is_ok_and(|mut entries| entries.next().is_none());
        if !empty || fs::remove_dir(directory).is_err() {
            break;
        }
        current = directory.parent();
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    set_private_permissions(file.path());
    file.persist(path)?;
    Ok(())
}

fn write_json(path: &Path, value: &(impl Serialize + ?Sized)) -> io::Result<()> {
    write_atomic(
        path,
        &serde_json::to_vec_pretty(value).map_err(|_| io::ErrorKind::InvalidData)?,
    )
}

/// 收紧文件权限为仅本用户可读写；平台不支持时静默忽略。
fn set_private_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::new(directory.path().to_path_buf());
        (directory, store)
    }

    #[test]
    fn mirror_path_rejects_escapes() {
        let (_guard, store) = temp_store();
        assert!(store.mirror_path("").is_none());
        assert!(store.mirror_path("/etc/passwd").is_none());
        assert!(store.mirror_path("../escape.gpg").is_none());
        assert!(store.mirror_path("a/../../escape.gpg").is_none());
        assert!(store.mirror_path("a//b.gpg").is_none());
        let path = store.mirror_path("apple.com/汪键.gpg").unwrap();
        assert!(path.starts_with(store.root.join("store")));
    }

    #[test]
    fn write_read_remove_roundtrip() {
        let (_guard, store) = temp_store();
        store.write_file("a/b/c.gpg", b"ciphertext").unwrap();
        assert_eq!(store.read_file("a/b/c.gpg").unwrap(), b"ciphertext");
        assert_eq!(store.list_mirror(), vec!["a/b/c.gpg".to_owned()]);

        store.remove_file("a/b/c.gpg").unwrap();
        assert!(!store.mirror_path("a/b/c.gpg").unwrap().exists());
        // 空目录应被逐级清理
        assert!(!store.root.join("store/a").exists());
        // 重复删除不报错
        store.remove_file("a/b/c.gpg").unwrap();
    }

    #[test]
    fn manifest_and_pending_persist() {
        let (_guard, store) = temp_store();
        assert_eq!(store.load_manifest().generated_at, 0);
        assert!(store.load_pending().is_empty());

        let manifest = LocalManifest {
            generated_at: 123,
            recipients: vec!["ABCDEF".into()],
            files: BTreeMap::from([(
                "x.gpg".to_owned(),
                FileMeta {
                    sha256: "aa".into(),
                    size: 1,
                },
            )]),
        };
        store.save_manifest(&manifest).unwrap();
        let loaded = store.load_manifest();
        assert_eq!(loaded.generated_at, 123);
        assert_eq!(loaded.files["x.gpg"].sha256, "aa");

        store
            .save_pending(&[PendingItem {
                file: "y.gpg".into(),
                sha256: "bb".into(),
                base_etag: Some("cc".into()),
                conflict: false,
            }])
            .unwrap();
        let loaded = store.load_pending();
        assert_eq!(loaded[0].file, "y.gpg");
        assert_eq!(loaded[0].base_etag.as_deref(), Some("cc"));
        // 旧版 pending.json 缺 base_etag 字段时按新建降级
        let legacy: PendingItem =
            serde_json::from_str(r#"{"file":"z.gpg","sha256":"dd","conflict":false}"#).unwrap();
        assert!(legacy.base_etag.is_none());
    }

    #[test]
    fn mirror_files_are_owner_only() {
        let (_guard, store) = temp_store();
        store.write_file("secret.gpg", b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.mirror_path("secret.gpg").unwrap())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
