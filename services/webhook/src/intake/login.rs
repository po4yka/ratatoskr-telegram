//! `/login`: a one-time code that signs the person in to the web client.
//!
//! Whoever holds the code is the user, so it takes no part in the durable queue: a queue row would
//! store it. This is the one message the webhook sends itself. The price is that a send without an
//! answer is not repeated, and the person asks again.

use std::sync::{Arc, Mutex, PoisonError};

use secrecy::ExposeSecret as _;
use telegram_persistence::{Database, UpdateState};
use telegram_telemetry::metrics::TELEGRAM_LOGIN_COMMANDS_TOTAL;

use super::worker::{CaptureContext, ProcessingOutcome, enqueue_text, now_secs};

const NOT_CONFIGURED: &str = "Web sign-in is not set up on this server.";
const RATE_LIMITED: &str = "Too many sign-in codes. Wait a minute, then send /login again.";
const UNAVAILABLE: &str = "A sign-in code is temporarily unavailable. Try /login again later.";
const REFUSED: &str = "The sign-in code could not be sent. Send /login again.";
const UNKNOWN: &str = "If no code arrived, send /login again. A new code replaces the old one.";

/// Whether the text is the command. It takes no argument, and nothing close to it counts.
pub(super) fn is_command(text: &str) -> bool {
    text.trim() == "/login"
}

/// The messages whose code dies later. In memory only: after a restart such a message stays in the
/// chat, and by then its code is worth nothing.
#[derive(Debug, Clone, Default)]
pub(super) struct ExpiringMessages(Arc<Mutex<Vec<ExpiringMessage>>>);

#[derive(Debug, Clone, Copy)]
struct ExpiringMessage {
    chat_id: bot_api::ChatId,
    message_id: bot_api::MessageId,
    expires_at: i64,
}

impl ExpiringMessages {
    fn add(&self, message: ExpiringMessage) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(message);
    }

    /// Take out every message whose code no longer works.
    fn take_expired(&self, now: i64) -> Vec<ExpiringMessage> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extract_if(.., |message| message.expires_at < now)
            .collect()
    }
}

/// Delete the messages whose code has expired, with one attempt each.
pub(super) async fn delete_expired(context: &CaptureContext) {
    for message in context.sign_in_messages.take_expired(now_secs()) {
        if context
            .bot_api
            .delete_message(message.chat_id, message.message_id)
            .await
            .is_err()
        {
            tracing::info!(
                class = "sign_in_message_not_deleted",
                "a message with an expired sign-in code stays in the chat",
            );
        }
    }
}

/// Issue a code and send it. The access gate already admitted the sender and the private chat.
///
/// The update settles between the two: a worker that dies later has a settled update and sends
/// nothing again, and one that dies earlier has sent nothing yet.
pub(super) async fn handle(
    database: &Database,
    bot_id: i64,
    update_id: i64,
    telegram_user_id: i64,
    chat_id: i64,
    context: &CaptureContext,
) -> ProcessingOutcome {
    use platform_api::PlatformError;

    let reply = async |outcome: &'static str, text: &str| {
        observe(outcome);
        enqueue_text(database, bot_id, chat_id, text).await
    };
    let issued = match context
        .sessions
        .browser_code(&telegram_user_id.to_string())
        .await
    {
        Ok(issued) => issued,
        Err(PlatformError::RouteNotFound) => {
            return reply("not_configured", NOT_CONFIGURED).await.into();
        }
        Err(PlatformError::RateLimited) => return reply("rate_limited", RATE_LIMITED).await.into(),
        Err(error) => {
            tracing::warn!(error = %error, class = "sign_in_code_unavailable", "Platform issued no sign-in code");
            reply("unavailable", UNAVAILABLE).await;
            return UpdateState::Failed.into();
        }
    };

    match database
        .settle_claimed_update(bot_id, update_id, UpdateState::Processed)
        .await
    {
        Ok(true) => {}
        Ok(false) => return ProcessingOutcome::Settled,
        Err(error) => {
            observe("storage_error");
            tracing::error!(error = %error, class = "settlement_failed", "the sign-in code was not sent");
            return UpdateState::Failed.into();
        }
    }

    let chat = bot_api::ChatId(chat_id);
    let sent = context
        .bot_api
        .send_message(
            chat,
            &body(issued.code.expose_secret()),
            Some(&bot_api::MessageOptions::html()),
        )
        .await;
    match sent {
        Ok(message) => {
            observe("sent");
            context.sign_in_messages.add(ExpiringMessage {
                chat_id: chat,
                message_id: message.id,
                expires_at: issued.expires_at.as_second(),
            });
        }
        // Telegram answered, and the answer was no: the code reached nobody.
        Err(
            bot_api::BotApiError::Api { .. }
            | bot_api::BotApiError::RateLimited { .. }
            | bot_api::BotApiError::ChatMigrated { .. },
        ) => {
            tracing::warn!(
                class = "sign_in_send_refused",
                "Telegram refused the sign-in code"
            );
            reply("delivery_refused", REFUSED).await;
        }
        Err(_) => {
            tracing::warn!(
                class = "sign_in_send_unknown",
                "the delivery of a sign-in code is unknown; it is not sent again",
            );
            reply("delivery_unknown", UNKNOWN).await;
        }
    }
    ProcessingOutcome::Settled
}

/// The code is ASCII letters, digits and dashes by the contract of the Platform client.
fn body(code: &str) -> String {
    format!(
        "<b>Web sign-in code</b>\n<code>{code}</code>\n\nIt works once and expires in five minutes. \
         Whoever gets this code signs in as you, so do not send it to anybody."
    )
}

fn observe(outcome: &'static str) {
    metrics::counter!(TELEGRAM_LOGIN_COMMANDS_TOTAL, "outcome" => outcome).increment(1);
}
