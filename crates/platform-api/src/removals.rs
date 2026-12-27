//! Which captures lost their item, because the user deleted it from the library.

use serde::Deserialize;
use uuid::Uuid;

use crate::session::SessionSource;
use crate::{Client, PlatformError, bounded_json};

/// The most captures of one page, which is the limit of Platform.
const PAGE: usize = 100;

/// The captures whose item left the library after a cursor, in the order in which the items left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalPage {
    /// The operations of the captures.
    pub operation_ids: Vec<Uuid>,
    /// Where the next read goes on, also when the page is empty. Absent before the first removal.
    pub next_cursor: Option<String>,
    /// Whether there can be more now.
    pub full: bool,
}

#[derive(Deserialize)]
struct PageWire {
    items: Vec<RemovalWire>,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct RemovalWire {
    operation_id: Uuid,
}

impl Client {
    async fn read_removals(
        &self,
        session: &str,
        cursor: Option<&str>,
    ) -> Result<RemovalPage, PlatformError> {
        let mut url = self.url("/v1/library/removals");
        url.query_pairs_mut()
            .append_pair("limit", &PAGE.to_string())
            .extend_pairs(cursor.map(|cursor| ("cursor", cursor)));
        let page: PageWire =
            bounded_json(self.send(self.http.get(url).bearer_auth(session)).await?).await?;
        Ok(RemovalPage {
            full: page.items.len() >= PAGE,
            operation_ids: page.items.iter().map(|item| item.operation_id).collect(),
            next_cursor: page.next_cursor,
        })
    }
}

impl SessionSource {
    /// Read the captures of `subject` whose item left the library after `cursor`.
    ///
    /// # Errors
    ///
    /// [`PlatformError::NotFound`] from a Platform without this list, and the rest of the taxonomy. A
    /// refused credential is dropped, so the next attempt exchanges a new one.
    pub async fn removals(
        &self,
        subject: &str,
        cursor: Option<&str>,
    ) -> Result<RemovalPage, PlatformError> {
        let session = self.credential(subject).await?;
        let read = self.client().read_removals(&session, cursor).await;
        if matches!(read, Err(PlatformError::Unauthenticated)) {
            self.invalidate_credential(subject, &session).await;
        }
        read
    }
}
