use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use crate::{
    error::{Failure, InvalidRequestReason, NetworkReason, Outcome, ResponsError},
    service_proxy::ServiceProxy,
};

use super::{
    client::{self, SyncFileWire},
    store::{FileMeta, LocalManifest, PendingItem, Store, SyncReport},
};

/// 服务端 412 前置条件失败的错误码，与 services 契约一致。
const CONFLICT_CODE: &str = "password-sync-conflict";

/// 执行一次增量同步：拉清单 → 下载变更 → 清理服务端已删除的文件 → 推送本机新建/编辑条目。
pub(crate) async fn run(
    proxy: &ServiceProxy,
    endpoint: &str,
    store: &Store,
) -> Result<SyncReport, ResponsError> {
    let remote = client::fetch_files(proxy, endpoint).await?;
    let local = store.load_manifest();
    let mut pending = store.load_pending();
    let pending_files: BTreeSet<String> = pending.iter().map(|item| item.file.clone()).collect();

    let mirror = store.list_mirror();
    let mut downloaded = 0u32;
    for file in diff_downloads(&remote.files, &local, store, &pending_files) {
        let (bytes, etag) = client::fetch_file(proxy, endpoint, &file.path).await?;
        if etag != file.etag || sha256_hex(&bytes) != file.etag {
            return Err(NetworkReason::InvalidResponse.into());
        }
        if bytes.len() as u64 != file.size {
            return Err(NetworkReason::InvalidResponse.into());
        }
        store
            .write_file(&file.path, &bytes)
            .map_err(|error| local_error(format!("写入本地镜像失败：{error}")))?;
        downloaded += 1;
    }

    let mut deleted = 0u32;
    for file in diff_deletions(&remote.files, &mirror, &pending_files) {
        store
            .remove_file(&file)
            .map_err(|error| local_error(format!("清理本地镜像失败：{error}")))?;
        deleted += 1;
    }

    // 推送本机新建/编辑条目；网络类失败中止本轮但保留已成功项，412 标记冲突继续其余条目。
    let mut uploaded = 0u32;
    let mut remaining: Vec<PendingItem> = Vec::new();
    let mut aborted: Option<ResponsError> = None;
    for item in pending.drain(..) {
        if aborted.is_some() {
            remaining.push(item);
            continue;
        }
        let bytes = match store.read_file(&item.file) {
            Ok(bytes) => bytes,
            Err(_) => {
                // 镜像文件已丢失，丢弃该待上传项
                continue;
            }
        };
        match client::upload_file(
            proxy,
            endpoint,
            &item.file,
            &bytes,
            item.base_etag.as_deref(),
        )
        .await
        {
            Ok(etag) if etag == sha256_hex(&bytes) => uploaded += 1,
            Ok(_) => return Err(NetworkReason::InvalidResponse.into()),
            Err(error) if is_conflict(&error) => {
                remaining.push(PendingItem {
                    conflict: true,
                    ..item
                });
            }
            Err(error) => {
                aborted = Some(error);
                remaining.push(item);
            }
        }
    }
    if let Some(error) = aborted {
        // 即便中止也要把「已成功上传/已标冲突」后的队列落盘，避免下轮重复上传
        let _ = store.save_pending(&remaining);
        return Err(error);
    }

    let conflicts = remaining
        .iter()
        .filter(|item| item.conflict)
        .map(|item| item.file.clone())
        .collect();
    let manifest = LocalManifest {
        generated_at: remote.generated_at,
        recipients: remote.recipients,
        files: remote
            .files
            .into_iter()
            .map(|file| {
                (
                    file.path,
                    FileMeta {
                        sha256: file.etag,
                        size: file.size,
                    },
                )
            })
            .collect(),
    };
    let total_files = manifest.files.len() as u32;
    store
        .save_manifest(&manifest)
        .map_err(|error| local_error(format!("保存同步清单失败：{error}")))?;
    store
        .save_pending(&remaining)
        .map_err(|error| local_error(format!("保存待上传队列失败：{error}")))?;

    Ok(SyncReport {
        downloaded,
        deleted,
        uploaded,
        conflicts,
        total_files,
    })
}

fn is_conflict(error: &ResponsError) -> bool {
    matches!(error, ResponsError::Services(failure) if failure.status == 412 && failure.code == CONFLICT_CODE)
}

/// 需要下载的条目：本地清单无记录、etag 变化，或镜像文件缺失；
/// 待上传队列中的文件以本机版本为准，跳过下载避免覆盖未推送的新建/编辑内容。
fn diff_downloads<'a>(
    remote: &'a [SyncFileWire],
    local: &LocalManifest,
    store: &Store,
    pending_files: &BTreeSet<String>,
) -> Vec<&'a SyncFileWire> {
    remote
        .iter()
        .filter(|file| !pending_files.contains(&file.path))
        .filter(|file| match local.files.get(&file.path) {
            Some(meta) => {
                meta.sha256 != file.etag
                    || store
                        .mirror_path(&file.path)
                        .is_none_or(|path| !path.is_file())
            }
            None => true,
        })
        .collect()
}

/// 需要删除的本地文件：服务端清单已不含，且不是待上传的本机新建条目。
fn diff_deletions(
    remote: &[SyncFileWire],
    mirror: &[String],
    pending_files: &BTreeSet<String>,
) -> Vec<String> {
    let remote_paths: BTreeSet<&str> = remote.iter().map(|file| file.path.as_str()).collect();
    mirror
        .iter()
        .filter(|file| !remote_paths.contains(file.as_str()) && !pending_files.contains(*file))
        .cloned()
        .collect()
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 本地存储故障复用 InvalidRequest 联合分支，message 给出中文说明。
pub(super) fn local_error(message: String) -> ResponsError {
    ResponsError::InvalidRequest(Failure {
        reason: InvalidRequestReason::InvalidBody,
        message,
        request_id: None,
        outcome: Outcome::NotSent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(path: &str, sha: &str) -> SyncFileWire {
        SyncFileWire {
            path: path.into(),
            etag: sha.into(),
            size: 1,
        }
    }

    fn temp_store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::new(directory.path().to_path_buf());
        (directory, store)
    }

    #[test]
    fn downloads_cover_new_changed_and_missing() {
        let (_guard, store) = temp_store();
        // unchanged.gpg：清单一致且镜像存在 → 跳过
        store.write_file("unchanged.gpg", b"x").unwrap();
        // missing.gpg：清单一致但镜像丢失 → 重下
        // changed.gpg：sha 变化 → 下载
        let local = LocalManifest {
            generated_at: 1,
            recipients: vec![],
            files: [
                (
                    "unchanged.gpg".to_owned(),
                    FileMeta {
                        sha256: "a".into(),
                        size: 1,
                    },
                ),
                (
                    "missing.gpg".to_owned(),
                    FileMeta {
                        sha256: "b".into(),
                        size: 1,
                    },
                ),
                (
                    "changed.gpg".to_owned(),
                    FileMeta {
                        sha256: "old".into(),
                        size: 1,
                    },
                ),
            ]
            .into_iter()
            .collect(),
        };
        let remote = vec![
            wire("unchanged.gpg", "a"),
            wire("missing.gpg", "b"),
            wire("changed.gpg", "new"),
            wire("brand-new.gpg", "c"),
            wire("edited-here.gpg", "remote-new"),
        ];
        // edited-here.gpg 在待上传队列中：即便远端 etag 变化也跳过下载，保留本机编辑
        let pending: BTreeSet<String> = ["edited-here.gpg".to_owned()].into();
        let downloads = diff_downloads(&remote, &local, &store, &pending);
        let paths: Vec<&str> = downloads.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, vec!["missing.gpg", "changed.gpg", "brand-new.gpg"]);
    }

    #[test]
    fn deletions_skip_pending_files() {
        let remote = vec![wire("keep.gpg", "a")];
        let mirror = vec![
            "keep.gpg".to_owned(),
            "gone.gpg".to_owned(),
            "created-here.gpg".to_owned(),
        ];
        let pending: BTreeSet<String> = ["created-here.gpg".to_owned()].into();
        assert_eq!(
            diff_deletions(&remote, &mirror, &pending),
            vec!["gone.gpg".to_owned()]
        );
    }

    #[test]
    fn sha256_is_lowercase_hex() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
