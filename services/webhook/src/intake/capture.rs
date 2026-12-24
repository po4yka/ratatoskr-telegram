//! The capture domain action: one parsed intent becomes one idempotent Platform operation, one
//! pre-created binding, one deep-link intent record, and one acknowledgment send job.
//!
//! Everything here runs inside the webhook worker after the access gate — never in the admission
//! path. Platform failures are classified once (transient classes retry within a small bound,
//! everything else settles immediately) and an unaccepted capture sends nothing.

use crate::intake::intent;

/// How many attempts one capture gets against transient Platform classes.
const SUBMIT_ATTEMPTS: usize = 2;
/// How long a deep-link intent stays resolvable: thirty days, then it expires silently.
pub(crate) const INTENT_TTL_SECS: i64 = 30 * 24 * 3_600;
/// The parse mode label every composed body carries.
const HTML: &str = "HTML";

/// Why one capture could not be submitted. A closed safe vocabulary for telemetry; no variant
/// carries the URL or any identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmitClass {
    /// Transient classes persisted through the whole attempt bound.
    TransientExhausted,
    /// Platform refused the credential or request outright.
    PermanentRefusal,
    /// Platform accepted the command, but its local projection did not commit.
    AcceptedProjectionPending,
}

impl SubmitClass {
    /// The metric label value.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::TransientExhausted => "transient_exhausted",
            Self::PermanentRefusal => "permanent_refusal",
            Self::AcceptedProjectionPending => "accepted_projection_pending",
        }
    }
}

/// What one accepted capture produced.
pub(crate) struct AcceptedCapture {
    /// The Platform operation to follow.
    pub operation_id: uuid::Uuid,
}

/// Submit one capture intent on behalf of `telegram_user_id`, and on acceptance write the
/// binding, the intent record, and the acknowledgment job.
///
/// The binding is written BEFORE any progress can arrive so early frames are applied rather than
/// dropped unbound; the acknowledgment send stamps its message id only after the Bot API
/// acknowledges (the sender owns that write).
pub(crate) async fn submit(
    sessions: &platform_api::session::SessionSource,
    database: &telegram_persistence::Database,
    bot_id: i64,
    chat_id: i64,
    telegram_user_id: i64,
    source: platform_api::CaptureSource,
    metadata: Option<telegram_persistence::interaction_tokens::IntentMetadata>,
) -> Result<AcceptedCapture, SubmitClass> {
    let subject = telegram_user_id.to_string();

    // Resending a link whose operation is already tracked must not duplicate the message:
    // Platform replays the original operation, and an existing live binding means the chat
    // already holds the acknowledgment for it.
    let origin = origin_of(metadata.as_ref()).map_err(|_| SubmitClass::TransientExhausted)?;
    let submission = intent::capture_submission(telegram_user_id, source.clone(), origin);
    let accepted = submit_with_session(sessions, &subject, &submission).await?;
    let operation_id = accepted.operation_id;

    let now = now_secs();
    let intent = telegram_persistence::interaction_tokens::NewOperationIntent {
        scope: telegram_persistence::interaction_tokens::TokenScope {
            bot_id,
            telegram_user_id,
            chat_id,
            message_id: None,
        },
        operation_id,
        payload: telegram_persistence::interaction_tokens::OperationIntentPayload {
            source_url: source_url(&source),
            metadata,
        },
        expires_at: now + INTENT_TTL_SECS,
    };
    let payload = telegram_persistence::outbound_jobs::MessagePayload {
        text: ack_body(&source),
        parse_mode: Some(HTML.to_owned()),
        reply_markup: None,
        reply_to_message_id: None,
    };
    let content_hash = payload
        .canonical()
        .map_err(|_| SubmitClass::AcceptedProjectionPending)?;
    database
        .record_accepted_capture_projection(
            &intent,
            &telegram_persistence::outbound_jobs::NewOutboundJob {
                bot_id,
                chat_id,
                kind: telegram_persistence::outbound_jobs::OutboundJobKind::SendMessage,
                payload,
                content_hash,
                operation_id: Some(operation_id),
                revision: None,
                correlation_id: Some(format!("operation:{operation_id}")),
                next_attempt_at: None,
            },
            now,
        )
        .await
        .map_err(|_| SubmitClass::AcceptedProjectionPending)?;

    Ok(AcceptedCapture { operation_id })
}

/// The `origin` member of a submission: the forward provenance and nothing else.
///
/// Blob facts are the capture source itself, not provenance, so they cross the Platform boundary
/// only as the `blob` member; the attachment metadata stays in Telegram-owned intent persistence
/// (XR-021 CONTRACTS R2-17). A capture without a forward sends no `origin`.
fn origin_of(
    metadata: Option<&telegram_persistence::interaction_tokens::IntentMetadata>,
) -> Result<Option<serde_json::Value>, serde_json::Error> {
    metadata
        .and_then(|metadata| metadata.forward.as_ref())
        .map(|forward| {
            serde_json::to_value(std::collections::BTreeMap::from([("forward", forward)]))
        })
        .transpose()
}

/// An attachment has no address; persisting one would make an opaque Bot API detail look like a
/// user-visible source URL and would violate the intent schema's pairing constraint.
fn source_url(source: &platform_api::CaptureSource) -> Option<String> {
    match source {
        platform_api::CaptureSource::Url(url) => Some(url.clone()),
        platform_api::CaptureSource::Blob { .. } => None,
    }
}

/// How one bounded submission pass ended without an acceptance.
enum Pass {
    /// Platform rejected the bearer credential itself.
    CredentialRejected,
    /// Any other failure, already classified.
    Failed(SubmitClass),
}

/// Submit under the sender's cached Platform session. When Platform rejects that credential (it
/// was revoked, or lost with a Platform database), drop it, but only while it is still the
/// current cache entry, exchange a fresh session and submit once more before calling the refusal
/// permanent (XR-021 CONTRACTS R4-08 rule 3). The second pass is separate from the
/// transient-class bound, and URL and blob captures both go through here.
async fn submit_with_session(
    sessions: &platform_api::session::SessionSource,
    subject: &str,
    submission: &platform_api::CaptureSubmission,
) -> Result<platform_api::OperationAccepted, SubmitClass> {
    let session = sessions
        .credential(subject)
        .await
        .map_err(|error| classify(&error))?;
    match submit_with_retries(sessions.client(), &session, submission).await {
        Ok(accepted) => return Ok(accepted),
        Err(Pass::Failed(class)) => return Err(class),
        Err(Pass::CredentialRejected) => {}
    }
    sessions.invalidate_credential(subject, &session).await;
    let fresh = sessions
        .credential(subject)
        .await
        .map_err(|error| classify(&error))?;
    submit_with_retries(sessions.client(), &fresh, submission)
        .await
        .map_err(|pass| match pass {
            Pass::CredentialRejected => SubmitClass::PermanentRefusal,
            Pass::Failed(class) => class,
        })
}

/// One submission with the transient-class retry bound around it.
async fn submit_with_retries(
    client: &platform_api::Client,
    session: &str,
    submission: &platform_api::CaptureSubmission,
) -> Result<platform_api::OperationAccepted, Pass> {
    let mut last = SubmitClass::TransientExhausted;
    for attempt in 0..SUBMIT_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        match client.submit_capture(session, submission).await {
            Ok(accepted) => return Ok(accepted),
            Err(platform_api::PlatformError::Unauthenticated) => {
                return Err(Pass::CredentialRejected);
            }
            Err(error) if is_transient(&error) => last = SubmitClass::TransientExhausted,
            Err(_) => return Err(Pass::Failed(SubmitClass::PermanentRefusal)),
        }
    }
    Err(Pass::Failed(last))
}

/// The closed split between "wait and try again" and "stop now".
fn is_transient(error: &platform_api::PlatformError) -> bool {
    matches!(
        error,
        platform_api::PlatformError::Network(_)
            | platform_api::PlatformError::Timeout
            | platform_api::PlatformError::ServerError { .. }
            | platform_api::PlatformError::RateLimited
            // With the key tied to the exact body, Platform can only answer a conflict for a
            // request that is still in flight; waiting and asking again is the honest response.
            | platform_api::PlatformError::Conflict
    )
}

fn classify(error: &platform_api::PlatformError) -> SubmitClass {
    if is_transient(error) {
        SubmitClass::TransientExhausted
    } else {
        SubmitClass::PermanentRefusal
    }
}

fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// The acknowledgment body: the status lead, then the captured address as the fallback link.
fn ack_body(source: &platform_api::CaptureSource) -> String {
    match source {
        platform_api::CaptureSource::Url(url) => format!(
            "<b>Capturing</b>\n<a href=\"{}\">{}</a>",
            escape(url),
            escape(url)
        ),
        platform_api::CaptureSource::Blob {
            media_type,
            length_bytes,
            ..
        } => format!(
            "<b>Capturing attachment</b>\n{} ({} bytes)",
            escape(media_type),
            length_bytes
        ),
    }
}

/// Escape the five characters Telegram's HTML parse mode treats specially.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
