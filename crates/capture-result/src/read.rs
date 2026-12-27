//! What a finished operation left behind, read with the session of the person who asked for it.
//!
//! The progress stream names no result. The operation does, and when it names an analysis, that analysis
//! is read too.

use platform_api::session::SessionSource;
use platform_api::{OperationSnapshotView, OperationStatus, PlatformError};
use uuid::Uuid;

use crate::CaptureResult;

/// The result kind of an analysis, whose target is `analysis:<uuid>`.
const ANALYSIS_RESULT: &str = "knowledge.analysis";
/// The result kind of a saved text.
const DOCUMENT_RESULT: &str = "content.document";
/// The result kind of a post in the library of its provider.
const POST_RESULT: &str = "social.post";
/// What the code of every warning about a missing analysis starts with.
const ANALYSIS_WARNINGS: &str = "knowledge.analysis.";
/// The one warning that promises an analysis later.
const DEFERRED_WARNING: &str = "knowledge.analysis.deferred";

/// The result of one attempt.
#[derive(Debug)]
pub enum Resolved {
    /// Another read would say the same.
    Settled(CaptureResult),
    /// Platform could not answer; what is known so far, and another read may say more.
    Unavailable(CaptureResult),
}

/// Learn what the finished `operation` left behind for `owner`. The caller has checked the access of that
/// person, and that the operation succeeded, at least in part.
pub async fn read_result(
    sessions: &SessionSource,
    owner: &str,
    operation: &OperationSnapshotView,
    partially: bool,
) -> Resolved {
    let Some(analysis_id) = analysis_of(operation) else {
        return Resolved::Settled(without_analysis(operation, partially));
    };
    match sessions.analysis(owner, analysis_id).await {
        Ok(analysis) => Resolved::Settled(CaptureResult::Analysis(analysis)),
        Err(PlatformError::NotFound) => Resolved::Settled(CaptureResult::Unstated),
        Err(error) => unavailable(&error, CaptureResult::AnalysisUnread(analysis_id)),
    }
}

/// Record that the result could not be read, and keep what is `known`.
pub fn unavailable(error: &dyn std::fmt::Display, known: CaptureResult) -> Resolved {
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

/// Whether the text was saved and its analysis failed for good, so that only a new capture can bring one.
#[must_use]
pub fn analysis_failed(operation: &OperationSnapshotView) -> bool {
    operation.status == OperationStatus::PartiallySucceeded
        && analysis_of(operation).is_none()
        && operation.warnings.iter().any(|warning| {
            warning.code.starts_with(ANALYSIS_WARNINGS) && warning.code != DEFERRED_WARNING
        })
}

/// The identity in a reference `analysis:<uuid>`.
#[must_use]
pub fn analysis_id(reference: &str) -> Option<Uuid> {
    reference.strip_prefix("analysis:")?.parse().ok()
}

/// A plain success with a document comes from services that do not report the analysis yet, so only
/// a partial success says something about the analysis of a document. A post is different: its service
/// ends the operation itself only when nothing was sent to the analysis.
fn without_analysis(operation: &OperationSnapshotView, partially: bool) -> CaptureResult {
    let has = |kind: &str| {
        operation
            .results
            .iter()
            .any(|result| result.result_kind == kind)
    };
    if !partially {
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
