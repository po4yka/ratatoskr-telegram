//! The answer to an input that was already sent: what its operation has become, in one new message.

use capture_result::{CaptureResult, Resolved, compose_summary, item_keyboard, read_result};
use platform_api::OperationStatus;
use platform_api::session::SessionSource;
use telegram_persistence::item_actions::ItemMessage;
use telegram_persistence::outbound_jobs::MessagePayload;
use telegram_persistence::{Database, PersistenceError};
use url::Url;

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

/// Read what the operation of `shown` has become for `owner`, whose access the worker has just checked.
///
/// Platform is asked, not the local binding: the binding learns the end of an operation only when the
/// dispatcher follows it.
///
/// # Errors
///
/// [`PersistenceError`] when the buttons of the item cannot be stored.
pub(crate) async fn decide(
    (database, sessions): (&Database, &SessionSource),
    owner: &str,
    shown: ItemMessage,
    source_url: Option<&str>,
    web_base_url: Option<&Url>,
) -> Result<Resend, PersistenceError> {
    let operation = match sessions.operation(owner, shown.operation_id).await {
        Ok(operation) => operation,
        Err(error) => {
            tracing::warn!(
                %error,
                class = "resend_state_unavailable",
                "the state of an earlier capture could not be read"
            );
            return Ok(Resend::Answer(html(UNKNOWN)));
        }
    };
    // The user deleted the item. Nobody else knows that a sent link is meant to bring it back.
    if operation.item_removed || capture_result::analysis_failed(&operation) {
        return Ok(Resend::StartAgain);
    }
    let partially = match operation.status {
        OperationStatus::Accepted | OperationStatus::Queued | OperationStatus::Running => {
            return Ok(Resend::Answer(html(IN_PROGRESS)));
        }
        OperationStatus::Failed | OperationStatus::Cancelled => return Ok(Resend::StartAgain),
        OperationStatus::Succeeded => false,
        OperationStatus::PartiallySucceeded => true,
    };
    let (Resolved::Settled(result) | Resolved::Unavailable(result)) =
        read_result(sessions, owner, &operation, partially).await;
    let now = jiff::Timestamp::now().as_second();
    let buttons = async |analysis_id| database.item_buttons(shown, analysis_id, now).await;
    Ok(match result {
        CaptureResult::Analysis(analysis) => {
            let buttons = buttons(analysis.analysis_id).await?;
            Resend::Item(compose_summary(
                &analysis,
                source_url,
                web_base_url,
                buttons.as_ref(),
            ))
        }
        CaptureResult::AnalysisUnread(analysis_id) => {
            let buttons = buttons(analysis_id).await?;
            Resend::Item(MessagePayload {
                reply_markup: item_keyboard(web_base_url, analysis_id, buttons.as_ref()),
                ..html(UNREAD_ANALYSIS)
            })
        }
        CaptureResult::Unstated
        | CaptureResult::AnalysisDeferred
        | CaptureResult::TextOnly
        | CaptureResult::PostOnly => Resend::Answer(html(SAVED)),
    })
}

fn html(text: &str) -> MessagePayload {
    MessagePayload {
        parse_mode: Some("HTML".to_owned()),
        ..MessagePayload::text(text)
    }
}
