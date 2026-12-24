//! The shutdown flag of a worker that a test never asks to stop.

/// A flag nobody raises. The sender is leaked on purpose: a dropped one reads as a lifecycle that is
/// gone, and the worker would stop claiming.
pub(crate) fn never_stopped() -> tokio::sync::watch::Receiver<bool> {
    let (cancel, shutdown) = tokio::sync::watch::channel(false);
    std::mem::forget(cancel);
    shutdown
}
