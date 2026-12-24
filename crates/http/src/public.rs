//! The seam between one lifecycle and two roles: what a role's factory receives and what it hands back.
//!
//! The factory receives the validated configuration and the prepared database and returns a
//! [`RoleRuntime`] — or a [`telegram_core::TelegramError`], which becomes the standard startup
//! failure: logged once at the boundary, everything that opened gets closed, exit `1`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;

use axum::Router;
use telegram_core::TelegramConfig;
use telegram_persistence::Database;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// What a route factory receives: the whole validated configuration and, when one was configured
/// and reached, the database handle. The factory owns every further decision.
#[derive(Debug)]
pub struct PublicContext {
    /// The validated configuration. Shared, because the lifecycle keeps reading it after the
    /// factory returns.
    pub config: Arc<TelegramConfig>,
    /// The prepared database, when one is configured and reachable. A role whose factory needs one
    /// has already refused to start without it.
    pub database: Option<Database>,
    /// Shared operator-plane state for role-specific dependencies.
    pub runtime: Arc<crate::RuntimeState>,
}

/// What a role's factory assembled: the router it serves, when it serves one, and every worker it
/// started. Both go to the shared lifecycle together, so a role cannot start a worker the lifecycle
/// does not watch.
#[derive(Debug)]
pub struct RoleRuntime {
    /// The public router. The dispatcher sends and does not receive, so it has none.
    pub public: Option<Router>,
    /// The role's workers.
    pub background: BackgroundRuntime,
}

/// One owned worker task and the name the log gives it.
struct Worker {
    name: &'static str,
    task: JoinHandle<()>,
}

/// A worker that ended while the process still needed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoppedWorker {
    /// The name it was registered under.
    pub(crate) name: &'static str,
    /// Whether it panicked rather than returned.
    pub(crate) panicked: bool,
}

/// The owned background tasks a role starts.
///
/// The shared lifecycle is the only consumer of this value. Cancellation stops new admission;
/// the owned handles prove every registered task has either completed or been aborted and reaped
/// before shared resources are closed.
pub struct BackgroundRuntime {
    cancel: watch::Sender<bool>,
    admission: Arc<tokio::sync::RwLock<()>>,
    admission_closed: Arc<AtomicBool>,
    tasks: Vec<Worker>,
    shutdown_started: bool,
}

impl BackgroundRuntime {
    /// Create one owned runtime with no worker yet. `cancel` is the root cancellation state.
    #[must_use]
    pub fn new(cancel: watch::Sender<bool>) -> Self {
        Self {
            cancel,
            admission: Arc::new(tokio::sync::RwLock::new(())),
            admission_closed: Arc::new(AtomicBool::new(false)),
            tasks: Vec::new(),
            shutdown_started: false,
        }
    }

    /// Start the admission-fenced cancellation request without waiting outside the grace budget.
    pub fn request_shutdown(&mut self) {
        if self.shutdown_started {
            return;
        }
        self.shutdown_started = true;
        self.admission_closed.store(true, Ordering::Release);
        self.cancel.send_replace(true);
        let admission = Arc::clone(&self.admission);
        self.spawn("admission_fence", async move {
            let _exclusive = admission.write().await;
        });
    }

    /// Subscribe a newly registered worker to the same root cancellation state.
    #[must_use]
    pub fn cancel_receiver(&self) -> watch::Receiver<bool> {
        self.cancel.subscribe()
    }

    /// Fence the instant at which a worker may admit one new unit of work.
    #[must_use]
    pub fn admission_fence(&self) -> Arc<tokio::sync::RwLock<()>> {
        Arc::clone(&self.admission)
    }

    /// Synchronously sealed admission state checked inside each fenced worker section.
    #[must_use]
    pub fn admission_closed(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.admission_closed)
    }

    /// Number of directly owned workers, exposed for lifecycle composition tests.
    #[must_use]
    pub fn task_count(&self) -> usize {
        self.tasks.len()
    }

    /// Register one directly owned worker task. `name` is what a log line calls it when it ends on
    /// its own.
    pub fn spawn<F>(&mut self, name: &'static str, worker: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.tasks.push(Worker {
            name,
            task: tokio::spawn(worker),
        });
    }

    /// Resolves when any worker ends, and forgets that worker so a later join does not wait for it
    /// again. Pending forever while every worker runs, and for a runtime that has none.
    pub(crate) async fn first_stopped(&mut self) -> StoppedWorker {
        std::future::poll_fn(|context| {
            let stopped = self
                .tasks
                .iter_mut()
                .enumerate()
                .find_map(
                    |(index, worker)| match Pin::new(&mut worker.task).poll(context) {
                        Poll::Ready(result) => {
                            Some((index, result.is_err_and(|error| error.is_panic())))
                        }
                        Poll::Pending => None,
                    },
                );
            match stopped {
                Some((index, panicked)) => Poll::Ready(StoppedWorker {
                    name: self.tasks.swap_remove(index).name,
                    panicked,
                }),
                None => Poll::Pending,
            }
        })
        .await
    }

    /// Wait until every worker has completed after cancellation was requested.
    pub async fn join(mut self) {
        self.join_all().await;
    }

    pub(crate) fn abort_all(&mut self) {
        for worker in &self.tasks {
            worker.task.abort();
        }
    }

    pub(crate) async fn join_all(&mut self) {
        for worker in &mut self.tasks {
            let _ = (&mut worker.task).await;
        }
    }
}

impl std::fmt::Debug for BackgroundRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BackgroundRuntime")
            .field("tasks", &self.tasks.len())
            .finish_non_exhaustive()
    }
}
