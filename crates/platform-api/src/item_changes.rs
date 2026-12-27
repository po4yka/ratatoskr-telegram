//! A new analysis of an item of the library, and its deletion.

use std::time::Duration;

use uuid::Uuid;

use crate::session::SessionSource;
use crate::{CaptureAcceptedWire, Client, PlatformError, bounded_json};

/// How often a request is sent while no clear answer comes. The key makes that safe.
const ATTEMPTS: usize = 2;
const PAUSE: Duration = Duration::from_millis(250);

/// One change of an item, which Platform carries out as an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemChange {
    /// Analyse the item again. A second request while it runs gets the operation of the first.
    Repeat,
    /// Delete the item for good.
    Delete,
}

impl Client {
    async fn change_item(
        &self,
        session: &str,
        change: ItemChange,
        analysis_id: Uuid,
        key: &str,
    ) -> Result<Uuid, PlatformError> {
        let item = format!("/v1/library/items/{analysis_id}");
        let request = match change {
            ItemChange::Repeat => self.http.post(self.url(&format!("{item}/reanalysis"))),
            ItemChange::Delete => self.http.delete(self.url(&item)),
        };
        let request = request.bearer_auth(session).header("idempotency-key", key);
        let accepted: CaptureAcceptedWire = bounded_json(self.send(request).await?).await?;
        Ok(accepted.operation_id)
    }
}

impl PlatformError {
    /// Whether Platform can have taken the request that got this error. A `503` says that it did not.
    #[must_use]
    pub fn is_unclear(&self) -> bool {
        match self {
            Self::Network(error) => !error.is_connect(),
            Self::Timeout | Self::Json(_) => true,
            Self::ServerError { status } => *status != 503,
            _ => false,
        }
    }
}

impl SessionSource {
    /// Ask for `change` of the item that `analysis_id` shows, as `subject`, and return the operation. The
    /// same `key` always means the same request.
    ///
    /// # Errors
    ///
    /// [`PlatformError::NotFound`] when the library of `subject` does not have the item, and the rest of
    /// the taxonomy. [`PlatformError::is_unclear`] tells whether Platform can have taken the request, also
    /// when only the first attempt left that open.
    pub async fn change_item(
        &self,
        subject: &str,
        change: ItemChange,
        analysis_id: Uuid,
        key: &str,
    ) -> Result<Uuid, PlatformError> {
        let mut is_renewed = false;
        let mut attempt = 1;
        let mut unclear = None;
        loop {
            let session = self.credential(subject).await?;
            let error = match self
                .client()
                .change_item(&session, change, analysis_id, key)
                .await
            {
                Ok(operation_id) => return Ok(operation_id),
                Err(error) => error,
            };
            match error {
                PlatformError::Unauthenticated => {
                    self.invalidate_credential(subject, &session).await;
                    if is_renewed {
                        return Err(error);
                    }
                    is_renewed = true;
                }
                PlatformError::Network(_)
                | PlatformError::Timeout
                | PlatformError::Json(_)
                | PlatformError::ServerError { .. }
                    if attempt < ATTEMPTS =>
                {
                    attempt += 1;
                    unclear = error.is_unclear().then_some(error);
                    tokio::time::sleep(PAUSE).await;
                }
                // The key of an accepted request gets its operation, so a missing item is an answer.
                PlatformError::NotFound => return Err(error),
                error => return Err(unclear.unwrap_or(error)),
            }
        }
    }
}
