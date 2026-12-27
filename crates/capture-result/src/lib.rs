//! What a finished capture left behind, and the message that shows its analysis.
//!
//! The dispatcher shows it when the operation ends, and the webhook when the same thing is sent again.
//! Both read it with the session of the person who asked, and both show the same message.

mod read;
mod summary;

pub use read::{Resolved, analysis_failed, analysis_id, read_result, unavailable};
pub use summary::{analysis_button, compose_summary, escape_html, url_button};

use uuid::Uuid;

/// What a finished capture left behind, as far as its message shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CaptureResult {
    /// Nothing beyond the status is known or worth saying.
    #[default]
    Unstated,
    /// The text is saved and its analysis comes later.
    AnalysisDeferred,
    /// The text is saved and no analysis comes.
    TextOnly,
    /// A post is saved and no analysis comes. Whether its text is known is not said.
    PostOnly,
    /// The analysis exists, but it could not be read yet.
    AnalysisUnread(Uuid),
    /// The analysis to show.
    Analysis(platform_api::Analysis),
}
