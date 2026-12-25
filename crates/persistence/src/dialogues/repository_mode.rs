//! Closed GitHub repository action names used by callback token rows.

use ratatoskr_github_contracts::RepositoryActionCapability;

/// The name of a mode that this bot offers, and `None` for every other one, such as an undo.
const fn repository_mode_name(mode: RepositoryActionCapability) -> Option<&'static str> {
    match mode {
        RepositoryActionCapability::Metadata => Some("metadata"),
        RepositoryActionCapability::Track => Some("track"),
        RepositoryActionCapability::Star => Some("star"),
        _ => None,
    }
}

pub(super) fn repository_mode(value: &str) -> Option<RepositoryActionCapability> {
    match value {
        "metadata" => Some(RepositoryActionCapability::Metadata),
        "track" => Some(RepositoryActionCapability::Track),
        "star" => Some(RepositoryActionCapability::Star),
        _ => None,
    }
}

pub(super) fn selection_action(mode: RepositoryActionCapability) -> Option<String> {
    repository_mode_name(mode).map(|name| format!("select_{name}"))
}
