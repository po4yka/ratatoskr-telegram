//! The processing worker: the asynchronous half of admission.
//!
//! One task uses the bounded queue as a wake-up hint and claims work from `PostgreSQL`. For every
//! accepted update it walks the row through `processing` to a terminal state — `processed` for
//! kinds this build acts on,
//! `unsupported` for kinds it does not, `denied` when the authorization gate refuses the sender
//! or chat — unless an already-accepted capture still needs its local projection, in which case
//! the durable payload remains processable. Settlement failures are logged by safe class.
//!
//! The process lifecycle owns the task. After a shutdown request it finishes the update in hand and
//! claims no other; what is still accepted stays processable in the database for the next process.

mod attachment;
mod capture_run;

use std::sync::Arc;
use std::time::Duration;

use ratatoskr_telegram_blob_store::BlobStore;
use telegram_persistence::{Database, UpdateState};
use telegram_telemetry::metrics::{
    TELEGRAM_DIALOGUE_TRANSITIONS_TOTAL, TELEGRAM_INTERACTION_CLEANUP_ROWS_TOTAL,
    TELEGRAM_INTERACTION_TOKEN_PRESENTATIONS_TOTAL, TELEGRAM_UPDATES_DENIED_TOTAL,
};
use tracing::Instrument as _;

use crate::intake::QueuedUpdate;
use crate::intake::access;
use crate::intake::ask;
use crate::intake::capture::CaptureRequest;
use crate::intake::classify::supported;
use crate::intake::github;
use crate::intake::intent;
use crate::intake::library;
use crate::intake::library_item;
use crate::intake::login;
use crate::intake::settings::{self, SettingsResult};
use attachment::{MessageAttachment, handle_attachment, message_attachment};

const INTERACTION_CLEANUP_BATCH: u32 = 100;
const INTERACTION_CLEANUP_INTERVAL: Duration = Duration::from_mins(1);
const TERMINAL_DIALOGUE_RETENTION_SECS: i64 = 7 * 24 * 60 * 60;
/// How long the content of a finished message stays in the queue.
const FINISHED_MESSAGE_RETENTION_SECS: i64 = 7 * 24 * 60 * 60;

const ATTACHMENT_SWEEP_INTERVAL: Duration = Duration::from_hours(24);
/// How long a stored attachment stays. The extractor copies it while the capture runs, and a command
/// that waits is gone from the bus after seven days.
const ATTACHMENT_RETENTION: Duration = Duration::from_hours(8 * 24);

/// Everything the capture arm needs, built once at startup and shared across claims.
#[derive(Clone)]
pub struct CaptureContext {
    pub(super) sessions: Arc<platform_api::session::SessionSource>,
    pub(super) bot_api: bot_api::Client,
    blobs: BlobStore,
    max_attachment_bytes: u64,
    /// Where the web client lives, when configured; the button of an analysis needs it.
    pub(super) web_base_url: Option<url::Url>,
    /// Sent sign-in codes that are to be deleted once they are dead.
    pub(super) sign_in_messages: login::ExpiringMessages,
}

impl std::fmt::Debug for CaptureContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CaptureContext")
            .finish_non_exhaustive()
    }
}

impl CaptureContext {
    /// Wire a context over an authenticated Platform session source.
    #[must_use]
    pub fn new(
        sessions: Arc<platform_api::session::SessionSource>,
        bot_api: bot_api::Client,
        blobs: BlobStore,
        max_attachment_bytes: u64,
    ) -> Self {
        Self {
            sessions,
            bot_api,
            blobs,
            max_attachment_bytes,
            web_base_url: None,
            sign_in_messages: login::ExpiringMessages::default(),
        }
    }

    /// Link an analysis that is shown again to its page under `web_base_url`.
    #[must_use]
    pub fn with_web_base_url(mut self, web_base_url: Option<url::Url>) -> Self {
        self.web_base_url = web_base_url;
        self
    }
}

/// Claim and process updates until `shutdown` is raised or every admission handle is gone. Spawned
/// once per process and owned by its lifecycle, which stops the process if this ever returns early.
pub async fn run_worker(
    database: Database,
    mut receiver: tokio::sync::mpsc::Receiver<QueuedUpdate>,
    capture_context: Option<CaptureContext>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    run_interaction_cleanup(&database).await;
    let mut next_cleanup = tokio::time::Instant::now() + INTERACTION_CLEANUP_INTERVAL;
    let mut next_sweep = tokio::time::Instant::now();
    while !*shutdown.borrow() {
        let monotonic_now = tokio::time::Instant::now();
        if monotonic_now >= next_cleanup {
            run_interaction_cleanup(&database).await;
            while next_cleanup <= monotonic_now {
                next_cleanup += INTERACTION_CLEANUP_INTERVAL;
            }
        }
        if let Some(context) = &capture_context {
            login::delete_expired(context).await;
            if monotonic_now >= next_sweep {
                sweep_attachments(&context.blobs).await;
                next_sweep = monotonic_now + ATTACHMENT_SWEEP_INTERVAL;
            }
        }
        match database.claim_update().await {
            Ok(Some(pending)) => match serde_json::from_str(&pending.payload) {
                Ok(update) => {
                    process_one_with_recovery(
                        &database,
                        &QueuedUpdate {
                            bot_id: pending.bot_id,
                            update,
                        },
                        capture_context.as_ref(),
                    )
                    .await;
                }
                Err(error) => {
                    tracing::error!(
                        error = %error,
                        class = "stored_payload_invalid",
                        update_id = pending.update_id,
                        bot_id = pending.bot_id,
                        "a durable update payload could not be parsed",
                    );
                    let _ = database
                        .settle_update(pending.bot_id, pending.update_id, UpdateState::Failed)
                        .await;
                }
            },
            Ok(None) => {
                // cancel-safe: `mpsc::Receiver::recv`, `watch::Receiver::changed` and `sleep_until`
                // do not lose state when another branch wins. Database transactions never appear inside this select.
                tokio::select! {
                    item = receiver.recv() => {
                        if item.is_none() {
                            return;
                        }
                    }
                    result = shutdown.changed() => {
                        if result.is_err() {
                            break;
                        }
                    }
                    () = tokio::time::sleep_until(next_cleanup) => {}
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
            }
            Err(error) => {
                tracing::error!(error = %error, class = "claim_failed", "pending updates could not be claimed");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
    // The listener stays open through the drain window, and a closed queue would make it answer 503.
    // Each hint is dropped: the admitted row waits in the database for the next process.
    while receiver.recv().await.is_some() {}
}

/// Remove the attachments that no capture reads any more.
async fn sweep_attachments(blobs: &BlobStore) {
    let Some(before) = std::time::SystemTime::now().checked_sub(ATTACHMENT_RETENTION) else {
        return;
    };
    match blobs.sweep(before).await {
        Ok(removed) => metrics::counter!(
            TELEGRAM_INTERACTION_CLEANUP_ROWS_TOTAL,
            "kind" => "attachment_files_deleted",
        )
        .increment(removed),
        Err(error) => tracing::error!(
            error = %error,
            class = "attachment_sweep_failed",
            "old attachments could not be removed",
        ),
    }
}

async fn run_interaction_cleanup(database: &Database) {
    let now = now_secs();
    match database
        .cleanup_interactions(
            now,
            now.saturating_sub(TERMINAL_DIALOGUE_RETENTION_SECS),
            INTERACTION_CLEANUP_BATCH,
        )
        .await
    {
        Ok(counts) => {
            metrics::counter!(
                TELEGRAM_INTERACTION_CLEANUP_ROWS_TOTAL,
                "kind" => "dialogues_expired",
            )
            .increment(counts.dialogues_expired);
            metrics::counter!(
                TELEGRAM_INTERACTION_CLEANUP_ROWS_TOTAL,
                "kind" => "tokens_deleted",
            )
            .increment(counts.tokens_deleted);
            metrics::counter!(
                TELEGRAM_INTERACTION_CLEANUP_ROWS_TOTAL,
                "kind" => "dialogues_deleted",
            )
            .increment(counts.dialogues_deleted);
            metrics::counter!(
                TELEGRAM_DIALOGUE_TRANSITIONS_TOTAL,
                "kind" => "github_repository",
                "outcome" => "expired",
            )
            .increment(counts.dialogues_expired);
            tracing::debug!(
                dialogues_expired = counts.dialogues_expired,
                tokens_deleted = counts.tokens_deleted,
                dialogues_deleted = counts.dialogues_deleted,
                "interaction cleanup pass completed",
            );
        }
        Err(error) => tracing::error!(
            error = %error,
            class = "interaction_cleanup_failed",
            "interaction cleanup pass failed",
        ),
    }
    match database
        .empty_finished_messages(
            now.saturating_sub(FINISHED_MESSAGE_RETENTION_SECS),
            INTERACTION_CLEANUP_BATCH,
        )
        .await
    {
        Ok(emptied) => {
            metrics::counter!(
                TELEGRAM_INTERACTION_CLEANUP_ROWS_TOTAL,
                "kind" => "messages_emptied",
            )
            .increment(emptied);
        }
        Err(error) => tracing::error!(
            error = %error,
            class = "message_cleanup_failed",
            "message cleanup pass failed",
        ),
    }
}

/// Process one queued update through its terminal state when no recovery remains.
///
/// `capture` carries the Platform half of the domain action; admission-contract tests drive
/// processing with `None`, which keeps the pre-item-5 behavior of settling supported updates as
/// processed without acting. Production always wires a context.
///
/// Errors are logged with their class and leave the row in its last honest state.
pub async fn process_one(
    database: &Database,
    item: &QueuedUpdate,
    capture_context: Option<&CaptureContext>,
) {
    process_one_with_recovery(database, item, capture_context).await;
}

/// Process one update, durably scheduling recoverable projection work after backoff.
async fn process_one_with_recovery(
    database: &Database,
    item: &QueuedUpdate,
    capture_context: Option<&CaptureContext>,
) {
    let span = tracing::info_span!("telegram.update.process", update_id = item.update.id.0,);

    async {
        if let Err(error) = database
            .settle_update(
                item.bot_id,
                i64::from(item.update.id.0),
                UpdateState::Processing,
            )
            .await
        {
            tracing::error!(
                error = %error,
                class = "settlement_failed",
                "the update could not enter processing",
            );
            return;
        }

        // The gate runs between the two settlement writes: a refusal is an ordinary terminal
        // transition from here, and an unreadable policy is recorded as a failure rather than
        // improvised into a verdict.
        let outcome = if supported(&item.update.kind) {
            match access::authorize(database, &item.update).await {
                Ok(None) => self_domain_action(database, item, capture_context).await,
                Ok(Some(denial)) => {
                    metrics::counter!(TELEGRAM_UPDATES_DENIED_TOTAL, "class" => denial.as_str())
                        .increment(1);
                    // Class and correlation ids only — never the sender, the chat, or content
                    // (design D6): the three classes are externally indistinguishable.
                    tracing::info!(
                        class = denial.as_str(),
                        "the access policy refused the sender or chat",
                    );
                    ProcessingOutcome::Settle(UpdateState::Denied)
                }
                Err(error) => {
                    tracing::error!(
                        error = %error,
                        class = "authorization_check_failed",
                        "the access policy could not be evaluated",
                    );
                    ProcessingOutcome::Settle(UpdateState::Failed)
                }
            }
        } else {
            ProcessingOutcome::Settle(UpdateState::Unsupported)
        };

        let terminal = match outcome {
            ProcessingOutcome::Settle(terminal) => terminal,
            ProcessingOutcome::Settled => return,
            ProcessingOutcome::RetryRecoverableAction => {
                tracing::warn!(
                    class = "action_recovery_pending",
                    "the update remains processable"
                );
                if let Err(error) = database
                    .defer_update_retry(
                        item.bot_id,
                        i64::from(item.update.id.0),
                        now_secs().saturating_add(1),
                    )
                    .await
                {
                    tracing::error!(
                        error = %error,
                        class = "recovery_schedule_failed",
                        "the accepted capture retry could not be scheduled",
                    );
                }
                return;
            }
        };

        match database
            .settle_update(item.bot_id, i64::from(item.update.id.0), terminal)
            .await
        {
            Ok(()) => {
                tracing::debug!(terminal = terminal.as_str(), "the update settled");
            }
            Err(error) => {
                tracing::error!(
                    error = %error,
                    class = "settlement_failed",
                    "the update could not settle",
                );
                // Leave `processing` evidence behind; a `failed` row is written only when the
                // database can record it.
                let _ = database
                    .settle_update(
                        item.bot_id,
                        i64::from(item.update.id.0),
                        UpdateState::Failed,
                    )
                    .await;
            }
        }
    }
    .instrument(span)
    .await;
}

/// Whether an authorized action reached a terminal state or retained its durable source payload.
pub(crate) enum ProcessingOutcome {
    /// Settle and minimize the update in the named terminal state.
    Settle(UpdateState),
    /// The action settled the update itself, because an effect had to come after the settlement.
    Settled,
    /// Released external work whose required local projection has not committed yet.
    RetryRecoverableAction,
}

impl From<UpdateState> for ProcessingOutcome {
    fn from(state: UpdateState) -> Self {
        Self::Settle(state)
    }
}

/// The authorized-update arm: parse an intent, act on it, and answer with one terminal state.
///
/// A forwarded message loosens the grammar: its first http(s) link - in text or caption - becomes
/// a capture intent with the forward origin preserved as provenance, and a linkless forward is
/// unsupported. Non-forwarded text keeps the strict grammar: one bare URL or `/summarize <url>`;
/// anything else is unsupported, silently as every other kind this build does not act on. With no
/// capture context wired (admission tests only) a supported update keeps settling processed
/// without acting.
async fn self_domain_action(
    database: &Database,
    item: &QueuedUpdate,
    capture_context: Option<&CaptureContext>,
) -> ProcessingOutcome {
    if let bot_api::UpdateKind::CallbackQuery(callback) = &item.update.kind {
        return callback_action(database, item, callback, capture_context).await;
    }
    let Some(parts) = message_parts(&item.update.kind) else {
        return UpdateState::Processed.into();
    };
    if let Some(token) = parts.text.and_then(intent::parse_start_token) {
        return handle_start_token(database, item.bot_id, &parts, &token)
            .await
            .into();
    }
    if let Some(text) = parts.text {
        match settings::handle(database, item.bot_id, parts.sender_id, parts.chat_id, text).await {
            SettingsResult::Processed => return UpdateState::Processed.into(),
            SettingsResult::Failed => return UpdateState::Failed.into(),
            SettingsResult::NotSettings => {}
        }
        if let Some(state) = library::handle(
            database,
            item.bot_id,
            parts.sender_id,
            parts.chat_id,
            text,
            capture_context,
        )
        .await
        {
            return state.into();
        }
    }
    let Some(context) = capture_context else {
        // Test-only arm: no Platform half wired, nothing to act on.
        return UpdateState::Processed.into();
    };

    let update_id = i64::from(item.update.id.0);
    // A forwarded message is somebody else's text, not a command of the sender.
    if parts.forward.is_none()
        && let Some(question) = parts.text.and_then(ask::parse)
    {
        let asking = ask::Asking {
            bot_id: item.bot_id,
            update_id,
            telegram_user_id: parts.sender_id,
            chat_id: parts.chat_id,
            message_id: parts.message_id,
            edited: parts.edited,
            question,
        };
        return ask::handle(database, &asking, context).await;
    }
    if parts.forward.is_none() && parts.text.is_some_and(login::is_command) {
        return login::handle(
            database,
            item.bot_id,
            update_id,
            parts.sender_id,
            parts.chat_id,
            context,
        )
        .await;
    }

    if parts.forward.is_some() {
        let link = parts.text.or(parts.caption).and_then(first_https_link);
        let metadata = parts.forward.clone().map(url_metadata);
        return match link {
            Some(url) => {
                let source = platform_api::CaptureSource::Url(url);
                let request = parts.capture(item.bot_id, update_id, source, metadata);
                capture_run::run_capture(database, context, request).await
            }
            None => handle_attachment(database, item.bot_id, update_id, &parts, context).await,
        };
    }

    if let Some(repository_url) = parts.text.and_then(github::parse_repository_url) {
        return if github::preview(
            database,
            item.bot_id,
            parts.chat_id,
            parts.sender_id,
            repository_url,
            context,
            now_secs(),
        )
        .await
        {
            UpdateState::Processed.into()
        } else {
            UpdateState::Failed.into()
        };
    }

    if let Some(intent) = parts.text.and_then(intent::parse) {
        let source = platform_api::CaptureSource::Url(intent.url);
        let request = parts.capture(item.bot_id, update_id, source, None);
        return capture_run::run_capture(database, context, request).await;
    }
    handle_attachment(database, item.bot_id, update_id, &parts, context).await
}

/// The callback half of [`self_domain_action`]: a button of an item, or else the GitHub flow.
async fn callback_action(
    database: &Database,
    item: &QueuedUpdate,
    callback: &bot_api::CallbackQuery,
    capture_context: Option<&CaptureContext>,
) -> ProcessingOutcome {
    let Some(context) = capture_context else {
        return UpdateState::Processed.into();
    };
    let update_id = i64::from(item.update.id.0);
    if let Some(outcome) =
        library_item::handle(database, item.bot_id, update_id, callback, context).await
    {
        return outcome;
    }
    match github::handle_callback(
        database,
        item.bot_id,
        update_id,
        callback,
        context,
        now_secs(),
    )
    .await
    {
        github::CallbackOutcome::Processed => UpdateState::Processed.into(),
        github::CallbackOutcome::Failed => UpdateState::Failed.into(),
        github::CallbackOutcome::Recoverable => ProcessingOutcome::RetryRecoverableAction,
    }
}

/// Resolve opaque start authority without creating or changing a domain operation.
async fn handle_start_token(
    database: &Database,
    bot_id: i64,
    parts: &MessageParts<'_>,
    token: &intent::DeepLinkToken,
) -> UpdateState {
    let presentation = telegram_persistence::interaction_tokens::TokenPresentation {
        token: token.as_str(),
        surface: telegram_persistence::interaction_tokens::TokenSurface::DeepLink,
        scope: telegram_persistence::interaction_tokens::TokenScope {
            bot_id,
            telegram_user_id: parts.sender_id,
            chat_id: parts.chat_id,
            message_id: None,
        },
        now: now_secs(),
    };
    match database.resolve_operation_intent(presentation).await {
        Ok(Ok(_)) => {
            metrics::counter!(
                TELEGRAM_INTERACTION_TOKEN_PRESENTATIONS_TOTAL,
                "surface" => "deep_link",
                "outcome" => "released",
            )
            .increment(1);
            UpdateState::Processed
        }
        Ok(Err(refusal)) => {
            metrics::counter!(
                TELEGRAM_INTERACTION_TOKEN_PRESENTATIONS_TOTAL,
                "surface" => "deep_link",
                "outcome" => token_refusal_name(refusal),
            )
            .increment(1);
            // A valid-shaped forwarded, expired, or replayed token is intentionally
            // indistinguishable and releases no operation action.
            UpdateState::Processed
        }
        Err(error) => {
            metrics::counter!(
                TELEGRAM_INTERACTION_TOKEN_PRESENTATIONS_TOTAL,
                "surface" => "deep_link",
                "outcome" => "storage_error",
            )
            .increment(1);
            tracing::warn!(error = %error, class = "deep_link_resolution_failed", "deep-link authority could not be evaluated");
            UpdateState::Failed
        }
    }
}

const fn token_refusal_name(
    refusal: telegram_persistence::interaction_tokens::TokenRefusal,
) -> &'static str {
    use telegram_persistence::interaction_tokens::TokenRefusal;
    match refusal {
        TokenRefusal::Invalid => "invalid",
        TokenRefusal::Expired => "expired",
        TokenRefusal::ScopeMismatch => "scope_mismatch",
        TokenRefusal::Consumed => "consumed",
        TokenRefusal::StaleState => "stale_state",
    }
}

/// Persist one bounded HTML reply without touching Telegram directly.
pub(super) async fn enqueue_text(
    database: &Database,
    bot_id: i64,
    chat_id: i64,
    text: &str,
) -> UpdateState {
    let payload = telegram_persistence::outbound_jobs::MessagePayload {
        text: text.to_owned(),
        parse_mode: Some("HTML".to_owned()),
        reply_markup: None,
        reply_to_message_id: None,
        no_link_preview: false,
    };
    let Ok(content_hash) = payload.content_hash() else {
        return UpdateState::Failed;
    };
    let result = database
        .enqueue_outbound_job(
            &telegram_persistence::outbound_jobs::NewOutboundJob {
                bot_id,
                chat_id,
                kind: telegram_persistence::outbound_jobs::OutboundJobKind::SendMessage,
                payload,
                content_hash,
                operation_id: None,
                revision: None,
                correlation_id: None,
                next_attempt_at: None,
            },
            now_secs(),
        )
        .await;
    if result.is_ok() {
        UpdateState::Processed
    } else {
        UpdateState::Failed
    }
}

/// A worker timestamp only schedules a ready outbound job; no Telegram request occurs here.
pub(super) fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// The pieces of a message update the domain action reads: its text, sender, chat, caption, and
/// minimized forward origin when the message is one.
struct MessageParts<'a> {
    text: Option<&'a str>,
    caption: Option<&'a str>,
    sender_id: i64,
    chat_id: i64,
    message_id: i64,
    forward: Option<telegram_persistence::interaction_tokens::CaptureOrigin>,
    attachment: Option<MessageAttachment>,
    /// The update reports an edit of a message.
    edited: bool,
}

impl MessageParts<'_> {
    /// The capture of `source`, sent by this message.
    fn capture(
        &self,
        bot_id: i64,
        update_id: i64,
        source: platform_api::CaptureSource,
        metadata: Option<telegram_persistence::interaction_tokens::IntentMetadata>,
    ) -> CaptureRequest {
        CaptureRequest {
            bot_id,
            update_id,
            chat_id: self.chat_id,
            telegram_user_id: self.sender_id,
            edited: self.edited,
            source,
            metadata,
        }
    }
}

fn message_parts(kind: &bot_api::UpdateKind) -> Option<MessageParts<'_>> {
    let (bot_api::UpdateKind::Message(message) | bot_api::UpdateKind::EditedMessage(message)) =
        kind
    else {
        return None;
    };
    let sender = message.from.as_ref()?;
    Some(MessageParts {
        text: message.text(),
        caption: message.caption(),
        sender_id: i64::try_from(sender.id.0).ok()?,
        chat_id: message.chat.id.0,
        message_id: i64::from(message.id.0),
        forward: message.forward_origin().and_then(minimize_origin),
        attachment: message_attachment(message),
        edited: matches!(kind, bot_api::UpdateKind::EditedMessage(_)),
    })
}

/// Provenance for a URL capture contains only the forward facts and never a blob marker.
fn url_metadata(
    forward: telegram_persistence::interaction_tokens::CaptureOrigin,
) -> telegram_persistence::interaction_tokens::IntentMetadata {
    telegram_persistence::interaction_tokens::IntentMetadata {
        forward: Some(forward),
        blob: None,
    }
}

/// Minimize a forwarded post's origin to identifiers, kind, and original date. Sender fields are
/// untrusted input; nothing beyond these facts is stored or submitted.
fn minimize_origin(
    origin: &bot_api::MessageOrigin,
) -> Option<telegram_persistence::interaction_tokens::CaptureOrigin> {
    use bot_api::MessageOrigin as Origin;
    use telegram_persistence::interaction_tokens::CaptureOrigin;

    let sent_at_secs = origin.date().timestamp();
    match origin {
        Origin::User { sender_user, .. } => Some(CaptureOrigin::User {
            user_id: i64::try_from(sender_user.id.0).ok()?,
            sent_at_secs,
        }),
        Origin::HiddenUser {
            sender_user_name, ..
        } => Some(CaptureOrigin::HiddenUser {
            sender_name: sender_user_name.clone(),
            sent_at_secs,
        }),
        Origin::Chat { sender_chat, .. } => Some(CaptureOrigin::Chat {
            chat_id: sender_chat.id.0,
            sent_at_secs,
        }),
        Origin::Channel {
            chat, message_id, ..
        } => Some(CaptureOrigin::Channel {
            chat_id: chat.id.0,
            message_id: i64::from(message_id.0),
            sent_at_secs,
        }),
    }
}

/// The first external http(s) link in untrusted free text, if any. The link ends at whitespace or
/// a common enclosing punctuation character; trailing sentence punctuation is trimmed.
fn first_https_link(text: &str) -> Option<String> {
    for (start, _) in text.match_indices("http") {
        let Some(candidate) = text.get(start..) else {
            continue;
        };
        let scheme_len = if candidate.starts_with("https://") {
            "https://".len()
        } else if candidate.starts_with("http://") {
            "http://".len()
        } else {
            continue;
        };
        let end = candidate
            .find([' ', '\t', '\n', '\r', '"', '\'', '>', ')'])
            .unwrap_or(candidate.len());
        let Some(raw) = candidate.get(..end) else {
            continue;
        };
        let trimmed = raw.trim_end_matches(['.', ',', ';', '!', '?']);
        if trimmed.len() > scheme_len {
            return Some(trimmed.to_owned());
        }
    }
    None
}
