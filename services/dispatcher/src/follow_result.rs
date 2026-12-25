//! What a finished operation left behind, read with the session of the person who asked for it.
//!
//! The progress stream names no result, so the terminal frame is followed by a read of the operation
//! and, when it names an analysis, by a read of that analysis.

use platform_api::session::SessionSource;
use platform_api::{OperationSnapshotView, PlatformError};
use telegram_persistence::Database;
use uuid::Uuid;

use crate::projection::event::{CaptureResult, OperationStatus};

/// The result kind of an analysis, whose target is `analysis:<uuid>`.
const ANALYSIS_RESULT: &str = "knowledge.analysis";
/// The result kind of a saved text.
const DOCUMENT_RESULT: &str = "content.document";
/// The result kind of a post in the library of its provider.
const POST_RESULT: &str = "social.post";
/// The one warning that promises an analysis later.
const DEFERRED_WARNING: &str = "knowledge.analysis.deferred";

/// The result of one attempt.
pub(crate) enum Resolved {
    /// Another read would say the same.
    Settled(CaptureResult),
    /// Platform could not answer; what is known so far, and another read may say more.
    Unavailable(CaptureResult),
}

/// Learn what `operation_id` left behind for `owner`.
pub(crate) async fn resolve(
    database: &Database,
    sessions: &SessionSource,
    owner: &str,
    operation_id: Uuid,
    status: OperationStatus,
) -> Resolved {
    if !matches!(
        status,
        OperationStatus::Succeeded | OperationStatus::PartiallySucceeded
    ) {
        return Resolved::Settled(CaptureResult::Unstated);
    }
    // The access may have ended since the capture, and what follows is private content.
    let allowed = match owner.parse() {
        Ok(person) => database.may_see_result(person, operation_id).await,
        Err(_) => Ok(false),
    };
    match allowed {
        Ok(true) => {}
        Ok(false) => return Resolved::Settled(CaptureResult::Unstated),
        Err(error) => return unavailable(&error, CaptureResult::Unstated),
    }
    let operation = match sessions.operation(owner, operation_id).await {
        Ok(operation) => operation,
        Err(PlatformError::NotFound) => return Resolved::Settled(CaptureResult::Unstated),
        Err(error) => return unavailable(&error, CaptureResult::Unstated),
    };
    let Some(analysis_id) = analysis_of(&operation) else {
        return Resolved::Settled(without_analysis(&operation, status));
    };
    match sessions.analysis(owner, analysis_id).await {
        Ok(analysis) => Resolved::Settled(CaptureResult::Analysis(analysis)),
        Err(PlatformError::NotFound) => Resolved::Settled(CaptureResult::Unstated),
        Err(error) => unavailable(&error, CaptureResult::AnalysisUnread(analysis_id)),
    }
}

fn unavailable(error: &dyn std::fmt::Display, known: CaptureResult) -> Resolved {
    tracing::warn!(
        %error,
        class = "capture_result_unavailable",
        "the result of a finished operation could not be read"
    );
    Resolved::Unavailable(known)
}

fn analysis_of(operation: &OperationSnapshotView) -> Option<Uuid> {
    operation
        .results
        .iter()
        .filter(|result| result.result_kind == ANALYSIS_RESULT)
        .find_map(|result| analysis_id(&result.target))
}

/// The identity in a reference `analysis:<uuid>`.
pub(crate) fn analysis_id(reference: &str) -> Option<Uuid> {
    reference.strip_prefix("analysis:")?.parse().ok()
}

/// A plain success with a document comes from services that do not report the analysis yet, so only
/// a partial success says something about the analysis of a document. A post is different: its service
/// ends the operation itself only when nothing was sent to the analysis.
fn without_analysis(operation: &OperationSnapshotView, status: OperationStatus) -> CaptureResult {
    let has = |kind: &str| {
        operation
            .results
            .iter()
            .any(|result| result.result_kind == kind)
    };
    if status != OperationStatus::PartiallySucceeded {
        return if has(POST_RESULT) {
            CaptureResult::PostOnly
        } else {
            CaptureResult::Unstated
        };
    }
    if operation
        .warnings
        .iter()
        .any(|warning| warning.code == DEFERRED_WARNING)
    {
        return CaptureResult::AnalysisDeferred;
    }
    if has(DOCUMENT_RESULT) {
        return CaptureResult::TextOnly;
    }
    CaptureResult::Unstated
}
