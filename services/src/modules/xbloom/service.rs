use std::{path::PathBuf, sync::Arc};

use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use super::{
    brew_log::BrewLog,
    protocol::{BrewEntry, Change, Failure, Reply, Request, SyncedRecipes},
};
use crate::modules::emacs::{
    json_request::{self, Endpoint, RequestError},
    service::EmacsService,
};
use crate::process::Process;

#[derive(Debug, Clone)]
pub struct XbloomService {
    emacs: Arc<EmacsService>,
    sync: Process<BrewLog>,
}

pub(super) enum Error {
    Request(RequestError),
    Business(Failure),
    BrewEntryConflict,
    BrewStorage,
}

impl XbloomService {
    pub fn new(emacs: Arc<EmacsService>, brew_log: Option<PathBuf>) -> Self {
        Self {
            emacs,
            sync: Process::start(BrewLog::new(brew_log)),
        }
    }

    pub(super) async fn call<T: DeserializeOwned + Send + 'static>(
        &self,
        request: Request,
    ) -> Result<T, Error> {
        match json_request::call(self.emacs.clone(), Endpoint::Xbloom, request).await {
            Ok(Reply::Success { result }) => Ok(result),
            Ok(Reply::Failure { error }) => Err(Error::Business(error)),
            Err(RequestError::Unavailable) => Err(Error::Business(Failure::XbloomUnavailable)),
            Err(error) => Err(Error::Request(error)),
        }
    }

    /// 经 sync wire 提交带乐观锁的配方替换，由 Emacs 核对 base_revision。
    pub(super) async fn update_recipe(&self, change: Change) -> Result<SyncedRecipes, Error> {
        let fingerprint = serde_json::to_vec(&change)
            .map(|change| format!("{:x}", Sha256::digest(change)))
            .map_err(|_| Error::Business(Failure::InvalidRequest))?;
        self.call(Request::Sync {
            change: Some(change),
            fingerprint: Some(fingerprint),
        })
        .await
    }

    /// 追加（空列表则仅加载）冲煮日志并返回全量快照。
    pub(super) async fn brew_entries(
        &self,
        entries: Vec<BrewEntry>,
    ) -> Result<Vec<BrewEntry>, Error> {
        self.sync
            .with(move |log| {
                Box::pin(async move {
                    let pending = log.prepare(entries).await?;
                    log.commit(pending).await?;
                    Ok(log.snapshot())
                })
            })
            .await
    }
}
