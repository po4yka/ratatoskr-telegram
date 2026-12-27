//! The removal watcher: learns which items the user deleted from the library, in whatever client, and
//! says so in their messages.
//!
//! Platform lists the deletions behind a cursor, and the cursor of each chat is stored with the edits
//! that it led to. So a restart repeats nothing and loses nothing.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use platform_api::{PlatformError, SessionSource};
use telegram_persistence::Database;
use telegram_persistence::outbound_jobs::MessagePayload;
use telegram_persistence::removals::RemovalReader;

use crate::outbound::clock::Clock;

/// How often each chat asks.
const TURN: Duration = Duration::from_mins(1);
/// The most chats that ask at once.
const MAX_READS: usize = 16;
/// The most pages that one chat reads in a turn.
const MAX_PAGES: usize = 20;

const DELETED: &str =
    "<b>Deleted from the library</b>\nSend the link or the file again to have it back.";
const UNEDITABLE: &str = "<b>The item of this message was deleted from the library</b>\nTelegram does not let me change the message, so delete it yourself.";

/// What is said when Telegram refuses to change the message of a deleted item.
pub(crate) fn uneditable() -> MessagePayload {
    html(UNEDITABLE)
}

fn html(text: &str) -> MessagePayload {
    MessagePayload {
        parse_mode: Some("HTML".to_owned()),
        ..MessagePayload::text(text)
    }
}

/// Follows the deletions of every person with messages in a private chat.
pub struct RemovalWatcher {
    database: Database,
    sessions: Arc<SessionSource>,
    clock: Arc<dyn Clock>,
    turn: Duration,
}

impl std::fmt::Debug for RemovalWatcher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemovalWatcher")
            .field("turn", &self.turn)
            .finish_non_exhaustive()
    }
}

impl RemovalWatcher {
    /// Build a watcher.
    #[must_use]
    pub fn new(database: Database, sessions: Arc<SessionSource>, clock: Arc<dyn Clock>) -> Self {
        Self {
            database,
            sessions,
            clock,
            turn: TURN,
        }
    }

    /// Replace the time between two turns.
    #[must_use]
    pub const fn with_turn(mut self, turn: Duration) -> Self {
        self.turn = turn;
        self
    }

    /// Ask until shutdown. A read in hand is dropped: the next process asks with the same cursor.
    pub async fn run_until_shutdown(self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let turns = async {
            let mut turns = tokio::time::interval(self.turn);
            turns.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                turns.tick().await;
                self.take_turn().await;
            }
        };
        tokio::select! {
            _ = shutdown.wait_for(|stopped| *stopped) => {}
            () = turns => {}
        }
    }

    async fn take_turn(&self) {
        let now = self.clock.now_secs();
        if let Err(error) = self.database.retry_removal_edits(now).await {
            tracing::warn!(error = %error, class = "removal_retry_failed", "the edits of deleted items could not be tried again");
        }
        let readers = match self.database.removal_readers().await {
            Ok(readers) => readers,
            Err(error) => {
                tracing::warn!(error = %error, class = "removal_scan_failed", "the chats could not be read");
                return;
            }
        };
        futures_util::stream::iter(readers)
            .for_each_concurrent(MAX_READS, |reader| self.follow(reader))
            .await;
    }

    /// Read what is new for one chat, page by page.
    async fn follow(&self, mut reader: RemovalReader) {
        let subject = reader.telegram_user_id.to_string();
        let last = html(DELETED);
        for _ in 0..MAX_PAGES {
            let cursor = reader.cursor.as_deref();
            let page = match self.sessions.removals(&subject, cursor).await {
                Ok(page) => page,
                Err(PlatformError::NotFound) => {
                    tracing::debug!(
                        class = "removals_unknown",
                        "Platform has no list of deleted items"
                    );
                    return;
                }
                Err(error) => {
                    tracing::warn!(error = %error, class = "removals_unread", "the deleted items could not be read");
                    return;
                }
            };
            if page.operation_ids.is_empty() && page.next_cursor == reader.cursor {
                return;
            }
            let recorded = self.database.record_removals(
                reader.chat_id,
                &page.operation_ids,
                page.next_cursor.as_deref(),
                &last,
                self.clock.now_secs(),
            );
            match recorded.await {
                Ok(0) => {}
                Ok(messages) => {
                    tracing::info!(
                        messages,
                        "the messages of deleted items get their last edit"
                    );
                }
                Err(error) => {
                    tracing::error!(error = %error, class = "removals_not_recorded", "the messages of deleted items could not be changed");
                    return;
                }
            }
            if !page.full {
                return;
            }
            reader.cursor = page.next_cursor;
        }
    }
}
