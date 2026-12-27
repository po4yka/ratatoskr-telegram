//! The answer to an input that was already sent: what its operation has become, in one new message.

use capture_result::{CaptureResult, Resolved, analysis_button, compose_summary, read_result};
use platform_api::OperationStatus;
use platform_api::session::SessionSource;
use telegram_persistence::outbound_jobs::MessagePayload;
use url::Url;
use uuid::Uuid;

const IN_PROGRESS: &str =
    "<b>Already being worked on</b>\nThe earlier message of this item shows its progress.";
const SAVED: &str = "<b>Already saved</b>";
const UNREAD_ANALYSIS: &str =
    "<b>Already saved</b>\nIts analysis cannot be shown right now. Send it again in a few minutes.";
const UNKNOWN: &str = "<b>Already sent to Ratatoskr</b>\nIts state is not available right now. Send it again in a few minutes.";

/// What a resend leads to.
pub(crate) enum Resend {
    /// The earlier operation left nothing that the user can still get, so a new one may start.
    StartAgain,
    /// The earlier operation stands, and this message says what it has become.
    Answer(MessagePayload),
    /// The earlier operation stands, and this message shows its item.
    Item(MessagePayload),
}

/// Read what `operation_id` has become for `owner`, whose access the worker has just checked.
///
/// Platform is asked, not the local binding: the binding learns the end of an operation only when the
/// dispatcher follows it.
pub(crate) async fn decide(
    sessions: &SessionSource,
    owner: &str,
    operation_id: Uuid,
    source_url: Option<&str>,
    web_base_url: Option<&Url>,
) -> Resend {
    let operation = match sessions.operation(owner, operation_id).await {
        Ok(operation) => operation,
        Err(error) => {
            tracing::warn!(
                %error,
                class = "resend_state_unavailable",
                "the state of an earlier capture could not be read"
            );
            return Resend::Answer(html(UNKNOWN));
        }
    };
    // The user deleted the item. Nobody else knows that a sent link is meant to bring it back.
    if operation.item_removed || capture_result::analysis_failed(&operation) {
        return Resend::StartAgain;
    }
    let partially = match operation.status {
        OperationStatus::Accepted | OperationStatus::Queued | OperationStatus::Running => {
            return Resend::Answer(html(IN_PROGRESS));
        }
        OperationStatus::Failed | OperationStatus::Cancelled => return Resend::StartAgain,
        OperationStatus::Succeeded => false,
        OperationStatus::PartiallySucceeded => true,
    };
    let (Resolved::Settled(result) | Resolved::Unavailable(result)) =
        read_result(sessions, owner, &operation, partially).await;
    match result {
        CaptureResult::Analysis(analysis) => {
            Resend::Item(compose_summary(&analysis, source_url, web_base_url))
        }
        CaptureResult::AnalysisUnread(analysis_id) => Resend::Item(MessagePayload {
            reply_markup: web_base_url.map(|web| analysis_button(web, analysis_id)),
            ..html(UNREAD_ANALYSIS)
        }),
        CaptureResult::Unstated
        | CaptureResult::AnalysisDeferred
        | CaptureResult::TextOnly
        | CaptureResult::PostOnly => Resend::Answer(html(SAVED)),
    }
}

fn html(text: &str) -> MessagePayload {
    MessagePayload {
        parse_mode: Some("HTML".to_owned()),
        ..MessagePayload::text(text)
    }
}
