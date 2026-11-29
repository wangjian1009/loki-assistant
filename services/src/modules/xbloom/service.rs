use std::{path::PathBuf, sync::Arc};

use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use super::{
    brew_log::BrewLog,
    protocol::{Failure, Reply, Request, Sync, Synced, SyncedRecipes},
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

    pub(super) async fn sync(&self, sync: Sync) -> Result<Synced, Error> {
        let fingerprint = sync
            .change
            .as_ref()
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|_| Error::Business(Failure::InvalidRequest))?
            .map(|change| format!("{:x}", Sha256::digest(change)));
        let service = self.clone();
        self.sync
            .with(move |log| {
                Box::pin(async move {
                    let pending = log.prepare(sync.entries).await?;
                    let recipes: SyncedRecipes = service
                        .call(Request::Sync {
                            change: sync.change,
                            fingerprint,
                        })
                        .await?;
                    log.commit(pending).await?;
                    Ok(Synced {
                        recipes,
                        entries: log.snapshot(),
                    })
                })
            })
            .await
    }
}
