//! `/ask`: a question to the library of the person.
//!
//! The worker only hands the question over. Knowledge answers in the background, and the dispatcher
//! reads the question until it is finished and puts the answer in place of the message sent here.

use platform_api::{LibraryQuestion, PlatformError};
use secrecy::ExposeSecret as _;
use telegram_persistence::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind};
use telegram_persistence::questions::NewQuestion;
use telegram_persistence::{Database, UpdateState};
use telegram_telemetry::metrics::TELEGRAM_LIBRARY_COMMANDS_TOTAL;

use super::worker::{CaptureContext, ProcessingOutcome, now_secs};

const CAPABILITY: &str = "library.ask";
/// The bound of Platform, in characters after the outer white space is cut.
pub(super) const MAX_CHARS: usize = 1000;
/// The second attempt carries the same key, so it is the same question.
const ATTEMPTS: usize = 2;

const LOOKING: &str = "Looking in your library\u{2026}";

/// The message that asked.
pub(super) struct Asking<'a> {
    pub(super) bot_id: i64,
    pub(super) update_id: i64,
    pub(super) telegram_user_id: i64,
    pub(super) chat_id: i64,
    pub(super) message_id: i64,
    pub(super) edited: bool,
    /// What follows the command.
    pub(super) question: &'a str,
}

/// Why no question waits for an answer now.
#[derive(Debug, Clone, Copy)]
enum Refusal {
    Usage,
    Off,
    Unavailable,
    OpenLimit,
    RateLimited,
    NotAccepted,
    Unclear,
}

impl Refusal {
    const fn outcome(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::Off => "feature_unavailable",
            Self::Unavailable => "unavailable",
            Self::OpenLimit => "open_limit",
            Self::RateLimited => "rate_limited",
            Self::NotAccepted => "not_accepted",
            Self::Unclear => "unknown",
        }
    }

    const fn reply(self) -> &'static str {
        match self {
            Self::Usage => "Usage: <code>/ask &lt;question&gt;</code>, with 1 to 1000 characters.",
            Self::Off => "Questions to the library are off in this installation.",
            Self::Unavailable => "Questions are temporarily unavailable. Ask again later.",
            Self::OpenLimit => {
                "Too many of your questions wait for an answer. Ask again when one of them has it."
            }
            Self::RateLimited => "Too many questions. Wait a minute, then ask again.",
            Self::NotAccepted => "The question was not accepted.",
            Self::Unclear => {
                "It is not known whether the question was taken. Asked again, it is a new question."
            }
        }
    }
}

/// What follows the command, without its outer white space; `None` when the text is something else.
pub(super) fn parse(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/ask")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

/// Ask Platform and start to wait. The access gate already admitted the sender and the private chat.
pub(super) async fn handle(
    database: &Database,
    asking: &Asking<'_>,
    context: &CaptureContext,
) -> ProcessingOutcome {
    // Telegram also reports edits that nobody made, and a question costs money.
    if asking.edited {
        return UpdateState::Processed.into();
    }
    match take(asking, context).await {
        Ok(question) => {
            let recorded = database
                .record_question(
                    asking.update_id,
                    NewQuestion {
                        bot_id: asking.bot_id,
                        chat_id: asking.chat_id,
                        question_id: question.question_id,
                    },
                    reply_to(asking, LOOKING),
                    now_secs(),
                )
                .await;
            match recorded {
                Ok(()) => {
                    observe("accepted");
                    ProcessingOutcome::Settled
                }
                Err(error) => {
                    observe("storage_error");
                    tracing::error!(
                        error = %error,
                        class = "question_not_recorded",
                        "a question was taken but not recorded; the update asks it again",
                    );
                    ProcessingOutcome::RetryRecoverableAction
                }
            }
        }
        Err(refusal) => refuse(database, asking, refusal).await,
    }
}

async fn take(asking: &Asking<'_>, context: &CaptureContext) -> Result<LibraryQuestion, Refusal> {
    if !(1..=MAX_CHARS).contains(&asking.question.chars().count()) {
        return Err(Refusal::Usage);
    }
    let subject = asking.telegram_user_id.to_string();
    let sessions = &context.sessions;
    let session = sessions
        .session(&subject)
        .await
        .map_err(|_| Refusal::Unavailable)?;
    let capabilities = sessions
        .client()
        .capabilities(session.credential.expose_secret())
        .await
        .map_err(|_| Refusal::Unavailable)?;
    if !capabilities.contains(CAPABILITY) {
        return Err(Refusal::Off);
    }

    let key = format!("telegram-question:{}:{}", asking.bot_id, asking.update_id);
    let mut unclear = false;
    for _ in 0..ATTEMPTS {
        match sessions.ask_question(&subject, asking.question, &key).await {
            Ok(question) => return Ok(question),
            Err(PlatformError::OpenQuestionLimit) => return Err(Refusal::OpenLimit),
            Err(PlatformError::RateLimited) if unclear => return Err(Refusal::Unclear),
            Err(PlatformError::RateLimited) => return Err(Refusal::RateLimited),
            Err(PlatformError::Unauthenticated | PlatformError::ServerError { status: 503 }) => {}
            Err(PlatformError::Network(error)) => unclear |= !error.is_connect(),
            Err(
                PlatformError::Timeout
                | PlatformError::ServerError { .. }
                | PlatformError::Json(_)
                | PlatformError::MalformedFrame,
            ) => unclear = true,
            Err(
                PlatformError::NotFound
                | PlatformError::RouteNotFound
                | PlatformError::Conflict
                | PlatformError::ClientError { .. },
            ) => return Err(Refusal::NotAccepted),
        }
    }
    Err(if unclear {
        Refusal::Unclear
    } else {
        Refusal::Unavailable
    })
}

/// Settle the update and queue the reply, together.
async fn refuse(database: &Database, asking: &Asking<'_>, refusal: Refusal) -> ProcessingOutcome {
    let payload = reply_to(asking, refusal.reply());
    let answered = match payload.content_hash() {
        Ok(content_hash) => {
            let reply = NewOutboundJob {
                bot_id: asking.bot_id,
                chat_id: asking.chat_id,
                kind: OutboundJobKind::SendMessage,
                payload,
                content_hash,
                operation_id: None,
                revision: None,
                correlation_id: None,
                next_attempt_at: None,
            };
            database
                .settle_update_with_answer(
                    asking.bot_id,
                    asking.update_id,
                    Some(&reply),
                    None,
                    now_secs(),
                )
                .await
        }
        Err(error) => Err(error),
    };
    if let Err(error) = answered {
        observe("storage_error");
        tracing::error!(error = %error, class = "settlement_failed", "a question got no reply");
        return UpdateState::Failed.into();
    }
    observe(refusal.outcome());
    ProcessingOutcome::Settled
}

fn reply_to(asking: &Asking<'_>, text: &str) -> MessagePayload {
    MessagePayload {
        text: text.to_owned(),
        parse_mode: Some("HTML".to_owned()),
        reply_markup: None,
        reply_to_message_id: Some(asking.message_id),
        no_link_preview: false,
    }
}

fn observe(outcome: &'static str) {
    metrics::counter!(
        TELEGRAM_LIBRARY_COMMANDS_TOTAL,
        "command" => "ask",
        "outcome" => outcome,
    )
    .increment(1);
    tracing::info!(command = "ask", outcome, "library command settled");
}
