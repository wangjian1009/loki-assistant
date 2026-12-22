use std::sync::Arc;

use serde::de::DeserializeOwned;

use super::protocol::{Failure, Reply, Request};
use crate::modules::emacs::{
    json_request::{self, Endpoint, RequestError},
    service::{EmacsError, EmacsService},
};

#[derive(Debug, Clone)]
pub struct ElfeedService {
    emacs: Arc<EmacsService>,
}

pub(super) enum ElfeedError {
    Gateway(EmacsError),
    Business(Failure),
    Transport,
}

impl ElfeedService {
    pub fn new(emacs: Arc<EmacsService>) -> Self {
        Self { emacs }
    }

    pub(super) async fn call<T: DeserializeOwned + Send + 'static>(
        &self,
        request: Request,
    ) -> Result<T, ElfeedError> {
        let reply = if matches!(request, Request::GetEntry { .. }) {
            json_request::call_with_reply_file(self.emacs.clone(), Endpoint::Elfeed, request).await
        } else {
            json_request::call(self.emacs.clone(), Endpoint::Elfeed, request).await
        };
        match reply {
            Ok(Reply::Success { result }) => Ok(result),
            Ok(Reply::Failure { error }) => Err(ElfeedError::Business(error)),
            Err(RequestError::Gateway(error)) => Err(ElfeedError::Gateway(error)),
            Err(RequestError::Unavailable) => {
                Err(ElfeedError::Business(Failure::ElfeedUnavailable))
            }
            Err(RequestError::Transport) => Err(ElfeedError::Transport),
        }
    }
}

pub(super) fn invalid_reply() -> ElfeedError {
    ElfeedError::Gateway(EmacsError::InvalidResponse("Elfeed 响应格式无效".into()))
}
