//! The capture domain action: one parsed intent becomes one idempotent Platform operation, one
//! pre-created binding, one deep-link intent record, and one acknowledgment send job.
//!
//! Everything here runs inside the webhook worker after the access gate — never in the admission
//! path. Platform failures are classified once (transient classes retry within a small bound,
//! everything else settles immediately) and an unaccepted capture sends no acknowledgement.

use telegram_persistence::Database;
use telegram_persistence::capture_projection::CaptureProjection;
use telegram_persistence::item_actions::ItemMessage;
use telegram_persistence::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind};

use crate::intake::intent;
use crate::intake::resend::{self, Resend};
use crate::intake::worker::CaptureContext;

/// How many attempts one capture gets against transient Platform classes.
const SUBMIT_ATTEMPTS: usize = 2;
/// How long a deep-link intent stays resolvable: thirty days, then it expires silently.
pub(crate) const INTENT_TTL_SECS: i64 = 30 * 24 * 3_600;
/// How many operations one update may go through. The second round starts the new attempt, and a third
/// is needed only when another update starts it at the same moment.
const RESEND_ROUNDS: usize = 3;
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

/// One input to capture, and where it came from.
pub(crate) struct CaptureRequest {
    pub bot_id: i64,
    pub update_id: i64,
    pub chat_id: i64,
    pub telegram_user_id: i64,
    /// The update reports an edit. Telegram also sends one when nobody edited the message, so an edit
    /// of a known input is no request to answer or to try again.
    pub edited: bool,
    pub source: platform_api::CaptureSource,
    pub metadata: Option<telegram_persistence::interaction_tokens::IntentMetadata>,
}

/// Submit one capture and settle its update together with everything that the chat gets for it.
/// Returns the operation that stands for the input.
///
/// A new operation gets its binding, its intent and its acknowledgement. The binding is written before
/// any progress can arrive, so early frames are applied rather than dropped unbound. An operation that
/// this chat already knows gets an answer instead, or a new attempt when it failed or was cancelled.
pub(crate) async fn submit(
    context: &CaptureContext,
    database: &Database,
    request: &CaptureRequest,
) -> Result<uuid::Uuid, SubmitClass> {
    let sessions = &context.sessions;
    let subject = request.telegram_user_id.to_string();
    let origin =
        origin_of(request.metadata.as_ref()).map_err(|_| SubmitClass::TransientExhausted)?;
    let source_url = source_url(&request.source);
    let mut retry_of = None;
    for _ in 0..RESEND_ROUNDS {
        let submission = intent::capture_submission(
            request.telegram_user_id,
            request.source.clone(),
            origin.clone(),
            retry_of,
        );
        let operation_id = submit_with_session(sessions, &subject, &submission)
            .await?
            .operation_id;
        match project(database, request, operation_id, retry_of).await? {
            CaptureProjection::Recorded | CaptureProjection::UpdateSettled => {
                return Ok(operation_id);
            }
            CaptureProjection::AlreadyBound => {}
        }
        if request.edited {
            settle(database, request, None, None).await?;
            return Ok(operation_id);
        }
        let latest = database
            .latest_capture_attempt(operation_id, request.chat_id)
            .await
            .map_err(|_| SubmitClass::AcceptedProjectionPending)?;
        let shown = ItemMessage {
            bot_id: request.bot_id,
            telegram_user_id: request.telegram_user_id,
            chat_id: Some(request.chat_id),
            operation_id: latest,
        };
        let decided = resend::decide(
            (database, sessions),
            &subject,
            shown,
            source_url.as_deref(),
            context.web_base_url.as_ref(),
        )
        .await
        .map_err(|_| SubmitClass::AcceptedProjectionPending)?;
        match decided {
            Resend::Answer(answer) => {
                settle(database, request, Some(answer), None).await?;
                return Ok(latest);
            }
            Resend::Item(item) => {
                settle(database, request, Some(item), Some(latest)).await?;
                return Ok(latest);
            }
            Resend::StartAgain => retry_of = Some(latest),
        }
    }
    Err(SubmitClass::AcceptedProjectionPending)
}

/// Record a new operation in this chat, unless the chat already knows it.
async fn project(
    database: &Database,
    request: &CaptureRequest,
    operation_id: uuid::Uuid,
    retry_of: Option<uuid::Uuid>,
) -> Result<CaptureProjection, SubmitClass> {
    let now = now_secs();
    let intent = telegram_persistence::interaction_tokens::NewOperationIntent {
        scope: telegram_persistence::interaction_tokens::TokenScope {
            bot_id: request.bot_id,
            telegram_user_id: request.telegram_user_id,
            chat_id: request.chat_id,
            message_id: None,
        },
        operation_id,
        payload: telegram_persistence::interaction_tokens::OperationIntentPayload {
            source_url: source_url(&request.source),
            metadata: request.metadata.clone(),
        },
        expires_at: now + INTENT_TTL_SECS,
    };
    let payload = MessagePayload {
        parse_mode: Some(HTML.to_owned()),
        ..MessagePayload::text(ack_body(&request.source))
    };
    let acknowledgement = NewOutboundJob {
        operation_id: Some(operation_id),
        correlation_id: Some(format!("operation:{operation_id}")),
        ..message(request, payload)?
    };
    database
        .record_accepted_capture_projection(
            request.update_id,
            &intent,
            &acknowledgement,
            retry_of,
            now,
        )
        .await
        .map_err(|_| SubmitClass::AcceptedProjectionPending)
}

/// Settle the update with an answer that stands alone, because the message of the operation is the one
/// that its progress edits. `item_of` is the capture whose item the answer shows.
async fn settle(
    database: &Database,
    request: &CaptureRequest,
    answer: Option<MessagePayload>,
    item_of: Option<uuid::Uuid>,
) -> Result<(), SubmitClass> {
    let answer = answer
        .map(|payload| message(request, payload))
        .transpose()?;
    database
        .settle_update_with_answer(
            request.bot_id,
            request.update_id,
            answer.as_ref(),
            item_of,
            now_secs(),
        )
        .await
        .map_err(|_| SubmitClass::AcceptedProjectionPending)
}

fn message(
    request: &CaptureRequest,
    payload: MessagePayload,
) -> Result<NewOutboundJob, SubmitClass> {
    let content_hash = payload
        .content_hash()
        .map_err(|_| SubmitClass::AcceptedProjectionPending)?;
    Ok(NewOutboundJob {
        bot_id: request.bot_id,
        chat_id: request.chat_id,
        kind: OutboundJobKind::SendMessage,
        payload,
        content_hash,
        operation_id: None,
        revision: None,
        correlation_id: None,
        next_attempt_at: None,
    })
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
