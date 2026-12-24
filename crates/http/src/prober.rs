//! The background question whether the database is still there.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::lifecycle::RuntimeState;
use crate::public::BackgroundRuntime;

/// How often the database prober asks whether the dependency is still there.
///
/// Five seconds: long enough that the probe is not itself load, short enough that a readiness state
/// is never more than one scrape interval stale.
const DATABASE_PROBE_INTERVAL: Duration = Duration::from_secs(5);

/// Probe the database on a fixed interval until shutdown, as an owned worker: a prober that died
/// would leave readiness on its last answer.
pub(crate) fn spawn_database_prober<P, F>(
    background: &mut BackgroundRuntime,
    runtime: Arc<RuntimeState>,
    probe: P,
) where
    P: Fn() -> F + Send + Sync + 'static,
    F: Future<Output = bool> + Send,
{
    let mut shutdown = background.cancel_receiver();
    background.spawn("database_prober", async move {
        let mut ticker = tokio::time::interval(DATABASE_PROBE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick fires immediately; the pre-bind probe already covered it.
        ticker.tick().await;
        loop {
            // cancel-safe: a dropped probe returns its connection to the pool, and nothing reads its
            // answer once readiness fails for the shutdown.
            tokio::select! {
                biased;
                _ = shutdown.wait_for(|requested| *requested) => return,
                reachable = async {
                    ticker.tick().await;
                    probe().await
                } => runtime.set_database_reachable(reachable),
            }
        }
    });
}

#[cfg(test)]
#[allow(
    clippy::panic,
    clippy::expect_used,
    reason = "assertions inside the in-crate test module"
)]
mod tests {
    use std::future::pending;
    use std::sync::Arc;
    use std::time::Duration;

    use telegram_core::RuntimeRole;
    use telegram_core::config::ShutdownConfig;
    use tokio::sync::watch;

    use super::spawn_database_prober;
    use crate::{BackgroundRuntime, RuntimeState, StopCause, serve_until_stopped};

    const CONFIG: ShutdownConfig = ShutdownConfig {
        drain_seconds: 0,
        grace_seconds: 1,
    };

    #[tokio::test(start_paused = true)]
    async fn a_dead_database_prober_stops_the_process() {
        let state = Arc::new(RuntimeState::new(RuntimeRole::Webhook));
        state.mark_startup_complete();
        let mut background = BackgroundRuntime::new(watch::channel(false).0);
        spawn_database_prober(&mut background, Arc::clone(&state), || async {
            panic!("the probe died")
        });

        let cause = tokio::time::timeout(
            Duration::from_secs(60),
            serve_until_stopped(
                &state,
                &CONFIG,
                Vec::new(),
                background,
                pending(),
                pending(),
            ),
        )
        .await
        .expect("the process stops when the prober dies");

        assert_eq!(cause, StopCause::WorkerStopped);
        assert!(!state.is_ready());
    }

    #[tokio::test(start_paused = true)]
    async fn a_shutdown_does_not_wait_for_a_slow_probe() {
        let state = Arc::new(RuntimeState::new(RuntimeRole::Webhook));
        let mut background = BackgroundRuntime::new(watch::channel(false).0);
        spawn_database_prober(&mut background, Arc::clone(&state), pending::<bool>);
        tokio::time::sleep(Duration::from_secs(6)).await;

        let outcome =
            crate::drain_and_close(&state, &CONFIG, Vec::new(), Some(background), pending()).await;

        assert!(outcome.graceful);
    }
}
