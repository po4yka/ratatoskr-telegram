//! The question watcher: reads each question that waits for its answer, and puts the answer in place
//! of its message.
//!
//! The waiting questions are rows, so a restart loses none. What this process remembers is only when it
//! read a question last.

mod render;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use platform_api::{PlatformError, QuestionState, SessionSource};
use telegram_persistence::Database;
use telegram_persistence::questions::OpenQuestion;
use telegram_telemetry::metrics::TELEGRAM_LIBRARY_QUESTIONS_TOTAL;
use tokio::time::Instant;
use url::Url;
use uuid::Uuid;

use crate::outbound::clock::Clock;

/// How often a question is read. Platform allows a user 120 requests in a minute, so a chat has one read
/// in a turn, however many of its questions wait.
const TURN: Duration = Duration::from_secs(2);
/// The pause between two reads of an old question, and after a read that failed.
const SLOW: Duration = Duration::from_secs(10);
/// The age from which a question is read slowly.
const OLD_SECS: i64 = 2 * 60;
/// Twice the time in which Knowledge ends every question.
const GIVE_UP_SECS: i64 = 30 * 60;
/// The most questions read at once.
const MAX_READS: usize = 16;

/// When a question was read last, and how long it rests after that.
#[derive(Debug, Clone, Copy)]
struct LastRead {
    at: Instant,
    pause: Duration,
}

/// Follows the open questions of every chat.
pub struct QuestionWatcher {
    database: Database,
    sessions: Arc<SessionSource>,
    clock: Arc<dyn Clock>,
    web_base_url: Option<Url>,
    turn: Duration,
}

impl std::fmt::Debug for QuestionWatcher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("QuestionWatcher")
            .field("turn", &self.turn)
            .finish_non_exhaustive()
    }
}

impl QuestionWatcher {
    /// Build a watcher. `web_base_url` is where the web client lives, for the links to it.
    #[must_use]
    pub fn new(
        database: Database,
        sessions: Arc<SessionSource>,
        clock: Arc<dyn Clock>,
        web_base_url: Option<Url>,
    ) -> Self {
        Self {
            database,
            sessions,
            clock,
            web_base_url,
            turn: TURN,
        }
    }

    /// Replace the time between two turns.
    #[must_use]
    pub const fn with_turn(mut self, turn: Duration) -> Self {
        self.turn = turn;
        self
    }

    /// Read until shutdown. A read in hand is dropped: the question still waits for the next process.
    pub async fn run_until_shutdown(self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let turns = async {
            let mut reads = HashMap::new();
            let mut turns = tokio::time::interval(self.turn);
            turns.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                turns.tick().await;
                self.take_turn(&mut reads).await;
            }
        };
        tokio::select! {
            _ = shutdown.wait_for(|stopped| *stopped) => {}
            () = turns => {}
        }
    }

    async fn take_turn(&self, reads: &mut HashMap<Uuid, LastRead>) {
        let open = match self.database.open_questions().await {
            Ok(open) => open,
            Err(error) => {
                tracing::warn!(error = %error, class = "question_scan_failed", "open questions could not be read");
                return;
            }
        };
        reads.retain(|id, _| open.iter().any(|question| question.question_id == *id));
        let due = due(&open, reads, Instant::now());
        let done: Vec<_> = futures_util::stream::iter(due)
            .map(|question| async move {
                let pause = self.read(&question).await;
                (question.question_id, pause)
            })
            .buffer_unordered(MAX_READS)
            .collect()
            .await;
        let at = Instant::now();
        reads.extend(
            done.into_iter()
                .map(|(id, pause)| (id, LastRead { at, pause })),
        );
    }

    /// Read one question, show its end, and say how long it may rest.
    async fn read(&self, question: &OpenQuestion) -> Duration {
        let id = question.question_id;
        let web = self.web_base_url.as_ref();
        let subject = question.telegram_user_id.to_string();
        let read = self.sessions.question(&subject, id).await;
        let now = self.clock.now_secs();
        let age = now.saturating_sub(question.asked_at);
        if let Err(error) = &read
            && !matches!(error, PlatformError::NotFound)
        {
            tracing::warn!(error = %error, class = "question_unread", "a question could not be read");
        }

        let (outcome, message) = match read {
            Ok(read) if read.finished => {
                (outcome(&read.state), render::finished(&read.state, id, web))
            }
            // Nothing is left that the web client could show.
            Err(PlatformError::NotFound) => {
                ("gone", render::message(render::GONE.to_owned(), id, None))
            }
            _ if age > GIVE_UP_SECS => (
                "unread",
                render::message(render::UNREAD.to_owned(), id, web),
            ),
            Ok(_) if age < OLD_SECS => return Duration::ZERO,
            _ => return SLOW,
        };
        match self.database.finish_question(question, &message, now).await {
            Ok(true) => {
                metrics::counter!(TELEGRAM_LIBRARY_QUESTIONS_TOTAL, "outcome" => outcome)
                    .increment(1);
                tracing::info!(outcome, "a question to the library ended");
            }
            Ok(false) => {}
            Err(error) => {
                tracing::error!(error = %error, class = "question_not_finished", "an answer could not be queued");
            }
        }
        SLOW
    }
}

const fn outcome(state: &QuestionState) -> &'static str {
    match state {
        QuestionState::Answered(_) => "answered",
        QuestionState::NothingFound => "nothing_found",
        QuestionState::Failed(_) => "failed",
        QuestionState::Withdrawn => "withdrawn",
        QuestionState::Waiting | QuestionState::Other => "other",
    }
}

/// The questions to read now: of each chat the one that has waited longest for a read, when its rest is
/// over.
fn due(open: &[OpenQuestion], reads: &HashMap<Uuid, LastRead>, now: Instant) -> Vec<OpenQuestion> {
    let mut chosen: HashMap<i64, (Option<Instant>, OpenQuestion)> = HashMap::new();
    for question in open {
        let last = reads.get(&question.question_id);
        if last.is_some_and(|last| now.duration_since(last.at) < last.pause) {
            continue;
        }
        let candidate = (last.map(|last| last.at), *question);
        chosen
            .entry(question.chat_id)
            .and_modify(|best| {
                if candidate.0 < best.0 {
                    *best = candidate;
                }
            })
            .or_insert(candidate);
    }
    chosen.into_values().map(|(_, question)| question).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(id: u128, chat_id: i64) -> OpenQuestion {
        OpenQuestion {
            question_id: Uuid::from_u128(id),
            bot_id: 1,
            chat_id,
            telegram_user_id: chat_id,
            asked_at: 0,
        }
    }

    /// Five waiting questions of one person cost as many requests as one.
    #[tokio::test(start_paused = true)]
    async fn the_questions_of_a_chat_take_turns() {
        let open = [
            question(1, 7),
            question(2, 7),
            question(3, 7),
            question(4, 8),
        ];
        let mut reads = HashMap::new();
        let mut order = Vec::new();
        for _ in 0..4 {
            let due = due(&open, &reads, Instant::now());
            assert_eq!(due.len(), 2, "one for each chat");
            let at = Instant::now();
            let pause = Duration::ZERO;
            reads.extend(
                due.iter()
                    .map(|question| (question.question_id, LastRead { at, pause })),
            );
            order.extend(
                due.iter()
                    .filter(|question| question.chat_id == 7)
                    .map(|question| question.question_id.as_u128()),
            );
            tokio::time::advance(TURN).await;
        }
        assert_eq!(order, [1, 2, 3, 1]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_resting_question_leaves_its_turn_to_another() {
        let open = [question(1, 7), question(2, 7)];
        let at = Instant::now();
        let reads = HashMap::from([
            (Uuid::from_u128(1), LastRead { at, pause: SLOW }),
            (
                Uuid::from_u128(2),
                LastRead {
                    at,
                    pause: Duration::ZERO,
                },
            ),
        ]);

        tokio::time::advance(TURN).await;
        assert_eq!(due(&open, &reads, Instant::now()), [question(2, 7)]);
        tokio::time::advance(SLOW).await;
        assert_eq!(due(&open, &reads, Instant::now()).len(), 1);
    }
}
