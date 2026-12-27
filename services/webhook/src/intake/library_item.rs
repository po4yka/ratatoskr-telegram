//! The buttons under an analysis (`docs/specs/library-actions.md`): analyse the item again, and delete it
//! after a question.

use capture_result::escape_html;
use platform_api::{ItemChange, PlatformError};
use telegram_persistence::capture_projection::CaptureProjection;
use telegram_persistence::item_actions::{DeletionQuestion, ItemAction, ItemPress, PressState};
use telegram_persistence::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind};
use telegram_persistence::{Database, PersistenceError, UpdateState};

use super::intent::digest;
use super::library::{CommandClass, Outcome, observe};
use super::worker::{CaptureContext, ProcessingOutcome, enqueue_text, now_secs};

/// The most of a title that the question shows.
const TITLE_CHARS: usize = 256;

const QUESTION_EXPIRED: &str = "This question ran out, and nothing was deleted. Press \u{201c}Delete\u{2026}\u{201d} under the analysis to ask again.";
const OLD: &str = "This button is too old. Send the link or the file again to get new buttons, or open the item in the web client.";
const GONE: &str =
    "This item is not in the library any more; send the link or the file again to save it.";
const NEWER: &str = "There is a newer analysis of this item already. The library shows it.";
const OPEN: &str = "A new analysis of this item is on its way already.";
const REPEATING: &str =
    "<b>Analysing again</b>\nThe analysis that is there stays until the new one is ready.";
const NOT_STARTED: &str = "<b>No new analysis was started</b>\nRatatoskr is not available right now. Try again in a few minutes.";
const REPEAT_UNKNOWN: &str = "It is not known whether a new analysis was started. Look at the item in the library in a few minutes.";
const NOT_ASKED: &str =
    "<b>Nothing was deleted</b>\nRatatoskr is not available right now. Try again in a few minutes.";
const DELETING: &str = "<b>Deletion started</b>\nThis message says so when the item is gone.";
const DELETION_UNKNOWN: &str = "It is not known whether the item is being deleted. Press the button again: that is safe, and it deletes nothing twice.";
const NOT_DELETED: &str = "<b>Nothing was deleted</b>\nRatatoskr is not available right now. Press the button again in a minute.";
const KEPT: &str = "The item stays in the library.";

/// Act on `callback` when it is a button of an item. `None` when it is something else.
pub(super) async fn handle(
    database: &Database,
    bot_id: i64,
    update_id: i64,
    callback: &bot_api::CallbackQuery,
    context: &CaptureContext,
) -> Option<ProcessingOutcome> {
    let message = callback.regular_message()?;
    let person = i64::try_from(callback.from.id.0).ok()?;
    let scope = (bot_id, person, message.chat.id.0);
    let token = callback.data.as_deref()?;
    let message_id = i64::from(message.id.0);
    let press = match find(database, token, scope, message_id).await {
        Ok(found) => found?,
        Err(error) => {
            tracing::error!(%error, class = "button_lookup_failed", "a button could not be looked up");
            return Some(ProcessingOutcome::RetryRecoverableAction);
        }
    };
    if let Err(error) = context.bot_api.answer_callback_query(&callback.id.0).await {
        tracing::warn!(%error, class = "callback_answer_failed", "callback answer failed");
    }
    let press = match press {
        Found::Button(press) => press,
        Found::Lost(text) => {
            let said = enqueue_text(database, scope.0, scope.2, text).await;
            return Some(said.into());
        }
    };
    let pressed = Pressed {
        database,
        context,
        update_id,
        press,
        message_id,
        token,
    };
    Some(match pressed.act().await {
        Ok(outcome) => outcome,
        Err(error) => {
            tracing::error!(%error, class = "button_not_recorded", "the effect of a button was not recorded");
            ProcessingOutcome::RetryRecoverableAction
        }
    })
}

/// What a press found.
enum Found {
    Button(ItemPress),
    /// The button has no record any more, and this is what the user can do.
    Lost(&'static str),
}

async fn find(
    database: &Database,
    token: &str,
    scope: (i64, i64, i64),
    message_id: i64,
) -> Result<Option<Found>, PersistenceError> {
    let press = database
        .item_press(token, scope, message_id, now_secs())
        .await?;
    if let Some(press) = press {
        return Ok(Some(Found::Button(press)));
    }
    let removed = database.is_item_removed(scope, message_id).await?;
    Ok(removed.map(|removed| Found::Lost(if removed { GONE } else { OLD })))
}

struct Pressed<'a> {
    database: &'a Database,
    context: &'a CaptureContext,
    update_id: i64,
    press: ItemPress,
    message_id: i64,
    token: &'a str,
}

impl Pressed<'_> {
    async fn act(&self) -> Result<ProcessingOutcome, PersistenceError> {
        match (self.press.state, self.press.action) {
            // The first press had its effect, and its message shows it.
            (PressState::Consumed, _) => Ok(UpdateState::Processed.into()),
            (PressState::Expired, ItemAction::Repeat | ItemAction::AskDeletion) => {
                Ok(self.say(OLD).await)
            }
            (PressState::Expired, _) => Ok(self.say(QUESTION_EXPIRED).await),
            (PressState::Live, ItemAction::Repeat) => self.repeat().await,
            (PressState::Live, ItemAction::AskDeletion) => self.ask().await,
            (PressState::Live, ItemAction::Delete) => self.delete().await,
            (PressState::Live, ItemAction::Keep) => self.close(KEPT).await,
        }
    }

    async fn repeat(&self) -> Result<ProcessingOutcome, PersistenceError> {
        let observed = |outcome| observe(CommandClass::AnalyseAgain, outcome);
        let sessions = &self.context.sessions;
        let analysis_id = self.press.analysis_id;
        // The key belongs to the analysis, so no press pays for it twice. Only a repeat that ended makes
        // room for another request, and it is read before the analysis: when a repeat ends in between, the
        // key is still its own, and Platform answers with it.
        let ended = self.database.last_ended_repeat(&self.press).await?;
        match sessions.analysis(&self.subject(), analysis_id).await {
            Ok(analysis) if analysis.newer_analysis_id.is_some() => {
                observed(Outcome::Success);
                return Ok(self.say(NEWER).await);
            }
            Ok(_) => {}
            Err(error) => {
                observed(outcome_of(&error));
                return Ok(self.say(gone_or(&error, NOT_STARTED)).await);
            }
        }
        let key = digest(&format!(
            "item-repeat.v1|{}|{analysis_id}|{}",
            self.press.scope.1,
            ended.unwrap_or_default()
        ));
        let operation_id = match sessions
            .change_item(&self.subject(), ItemChange::Repeat, analysis_id, &key)
            .await
        {
            Ok(operation_id) => operation_id,
            Err(error) => {
                observed(outcome_of(&error));
                let text = if error.is_unclear() {
                    REPEAT_UNKNOWN
                } else {
                    gone_or(&error, NOT_STARTED)
                };
                return Ok(self.say(text).await);
            }
        };
        let message = NewOutboundJob {
            operation_id: Some(operation_id),
            correlation_id: Some(format!("operation:{operation_id}")),
            ..self.message(html(REPEATING.to_owned()))?
        };
        let recorded = self
            .database
            .record_item_repeat(
                self.update_id,
                &self.press,
                operation_id,
                &message,
                now_secs(),
            )
            .await?;
        observed(Outcome::Success);
        Ok(match recorded {
            CaptureProjection::AlreadyBound => self.say(OPEN).await,
            CaptureProjection::Recorded | CaptureProjection::UpdateSettled => {
                ProcessingOutcome::Settled
            }
        })
    }

    /// Ask whether the item is to be deleted.
    async fn ask(&self) -> Result<ProcessingOutcome, PersistenceError> {
        let analysis = match self
            .context
            .sessions
            .analysis(&self.subject(), self.press.analysis_id)
            .await
        {
            Ok(analysis) => analysis,
            Err(error) => {
                observe(CommandClass::Delete, outcome_of(&error));
                return Ok(self.say(gone_or(&error, NOT_ASKED)).await);
            }
        };
        let question = DeletionQuestion::default();
        let payload = MessagePayload {
            reply_markup: Some(serde_json::json!({"inline_keyboard": [
                [{"text": "Delete for good", "callback_data": question.confirm}],
                [{"text": "Keep the item", "callback_data": question.keep}],
            ]})),
            ..html(question_text(
                analysis.title.as_deref(),
                analysis.family.as_deref(),
            ))
        };
        self.database
            .record_deletion_question(
                self.update_id,
                &self.press,
                &question,
                &self.message(payload)?,
                now_secs(),
            )
            .await?;
        Ok(ProcessingOutcome::Settled)
    }

    async fn delete(&self) -> Result<ProcessingOutcome, PersistenceError> {
        // One question is one request, however often its button is pressed.
        let key = digest(&format!("item-delete.v1|{}", self.token));
        let deleted = self
            .context
            .sessions
            .change_item(
                &self.subject(),
                ItemChange::Delete,
                self.press.analysis_id,
                &key,
            )
            .await;
        observe(
            CommandClass::Delete,
            deleted
                .as_ref()
                .map_or_else(outcome_of, |_| Outcome::Success),
        );
        match deleted {
            Ok(_) => self.close(DELETING).await,
            Err(PlatformError::NotFound) => self.close(GONE).await,
            Err(error) if error.is_unclear() => Ok(self.say(DELETION_UNKNOWN).await),
            Err(_) => Ok(self.say(NOT_DELETED).await),
        }
    }

    /// Put `text` in place of the question.
    async fn close(&self, text: &str) -> Result<ProcessingOutcome, PersistenceError> {
        self.database
            .close_deletion_question(
                self.update_id,
                &self.press,
                self.message_id,
                &html(text.to_owned()),
                now_secs(),
            )
            .await?;
        Ok(ProcessingOutcome::Settled)
    }

    fn subject(&self) -> String {
        self.press.scope.1.to_string()
    }

    async fn say(&self, text: &str) -> ProcessingOutcome {
        let (bot_id, _, chat_id) = self.press.scope;
        enqueue_text(self.database, bot_id, chat_id, text)
            .await
            .into()
    }

    fn message(&self, payload: MessagePayload) -> Result<NewOutboundJob, PersistenceError> {
        let (bot_id, _, chat_id) = self.press.scope;
        Ok(NewOutboundJob {
            bot_id,
            chat_id,
            kind: OutboundJobKind::SendMessage,
            content_hash: payload.content_hash()?,
            payload,
            operation_id: None,
            revision: None,
            correlation_id: None,
            next_attempt_at: None,
        })
    }
}

/// What the user has to know before the item goes. The source is named by its family.
fn question_text(title: Option<&str>, family: Option<&str>) -> String {
    let title = title.map_or_else(
        || "this item".to_owned(),
        |title| {
            let mut shown: String = title.chars().take(TITLE_CHARS).collect();
            if shown.len() < title.len() {
                shown.push('\u{2026}');
            }
            format!("\u{201c}{}\u{201d}", escape_html(&shown))
        },
    );
    let source = match family {
        Some("article") => "The page or the file that was saved goes too. ",
        Some("repository") => "The repository stays in your catalog and at GitHub. ",
        Some("social") => "The post stays with its service, and so does your copy of it. ",
        Some("ai_archive_conversation" | "ai_archive_project") => {
            "The imported archive keeps its copy. "
        }
        Some("note") => "The note stays in your vault. ",
        _ => "",
    };
    format!(
        "<b>Delete {title}?</b>\n\nIts analyses, tags, highlights and places in collections go for \
         good. There is no undo. {source}Answers to questions that used the item are withdrawn.\n\n\
         Forwarded copies and sent digests stay. Encrypted backups can keep the text for about 90 \
         days.\n\nThis question runs out in 5 minutes."
    )
}

fn gone_or(error: &PlatformError, other: &'static str) -> &'static str {
    if matches!(error, PlatformError::NotFound) {
        GONE
    } else {
        other
    }
}

fn outcome_of(error: &PlatformError) -> Outcome {
    match error {
        PlatformError::NotFound => Outcome::NotFound,
        PlatformError::Timeout => Outcome::Timeout,
        error if error.is_unclear() => Outcome::Unknown,
        _ => Outcome::FeatureUnavailable,
    }
}

fn html(text: String) -> MessagePayload {
    MessagePayload {
        parse_mode: Some("HTML".to_owned()),
        ..MessagePayload::text(text)
    }
}

#[cfg(test)]
mod tests {
    use super::question_text;

    #[test]
    fn the_question_says_what_stays_for_each_kind_of_source() {
        for (family, words) in [
            ("article", "that was saved goes too"),
            ("repository", "stays in your catalog"),
            ("social", "stays with its service"),
            ("ai_archive_project", "keeps its copy"),
            ("note", "stays in your vault"),
        ] {
            let text = question_text(Some("A <title>"), Some(family));
            assert!(text.contains(words), "{family}: {text}");
            assert!(text.contains("A &lt;title&gt;"), "{text}");
        }
        assert!(
            question_text(None, Some("a_later_family")).starts_with("<b>Delete this item?</b>")
        );
    }
}
