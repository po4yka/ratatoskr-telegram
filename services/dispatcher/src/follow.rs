//! The operation follower: the transport seam's first real producer.
//!
//! A scan loop watches non-terminal bindings - restart recovery IS the table - opens Platform's
//! per-operation SSE stream for each, maps frames onto the internal projection seam, resumes with
//! `Last-Event-ID`, and stops at terminal states. Authentication rides the same per-sender
//! session source submissions use; the operation's owning Telegram user comes from its deep-link
//! intent record, which every accepted capture wrote.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use capture_result::Resolved;
use tokio::sync::mpsc::Sender;
use uuid::Uuid;

use crate::projection::event::{CaptureResult, OperationEvent, OperationStatus, SafeLine};

/// How long between binding scans. Small enough that a capture's first frames arrive well within
/// a human's patience; large enough that an idle deployment issues no meaningful load.
const SCAN_INTERVAL_SECS: u64 = 5;
/// The most operations followed at once. A single-owner deployment holds tens, not thousands;
/// the bound keeps a pathological backlog from becoming unbounded fan-out.
const MAX_STREAMS: usize = 64;
/// Reconnect pause after a transport failure. One step, not arithmetic: at this cadence a fixed
/// pause is honest and testable where jitter would be theater.
const RESUME_PAUSE_SECS: u64 = 2;
/// How often the reason of a failed analysis is read, before the message ends without it.
const FAILURE_READS: usize = 3;
/// The pauses before each further read of a result that Platform could not give: about four minutes
/// in all, which outlasts a restart of Edge or Knowledge.
const RESULT_RETRY_PAUSES: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_mins(1),
    Duration::from_mins(2),
];

/// Watches live Platform operations and feeds their progress into the projection seam.
#[derive(Clone)]
pub struct OperationFollower {
    // Manual `Debug`: the handles are large and their state is database-shaped, so the derived
    // form would either leak nothing useful or drag Debug bounds through every dependency.
    database: telegram_persistence::Database,
    feed: Sender<OperationEvent>,
    sessions: Arc<platform_api::session::SessionSource>,
    /// Operations currently owned by a child task. Durable binding state, not this set, decides
    /// whether a later scan may follow an operation again.
    in_flight: Arc<tokio::sync::Mutex<HashMap<Uuid, tokio::task::AbortHandle>>>,
    /// The pauses before each further read of a result that Platform could not give yet.
    result_retries: Arc<[Duration]>,
}

impl OperationFollower {
    /// Build a follower over the pool, the projection feed, and the session source.
    #[must_use]
    pub fn new(
        database: telegram_persistence::Database,
        feed: Sender<OperationEvent>,
        sessions: Arc<platform_api::session::SessionSource>,
    ) -> Self {
        Self {
            database,
            feed,
            sessions,
            in_flight: Arc::new(tokio::sync::Mutex::default()),
            result_retries: RESULT_RETRY_PAUSES.into(),
        }
    }

    /// Replace the pauses between the reads of an unavailable result.
    #[must_use]
    pub fn with_result_retries(mut self, pauses: &[Duration]) -> Self {
        self.result_retries = pauses.into();
        self
    }

    /// Scan and follow until shutdown, owning every per-operation task in one join set.
    pub async fn run_until_shutdown(
        self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
        admission: Arc<tokio::sync::RwLock<()>>,
        admission_closed: Arc<std::sync::atomic::AtomicBool>,
    ) {
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            if *shutdown.borrow() || admission_closed.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            while let Some(ended) = tasks.try_join_next() {
                if ended.is_err_and(|error| error.is_panic()) {
                    tracing::error!(
                        class = "follow_panicked",
                        "an operation follow panicked; a later scan follows it again",
                    );
                }
            }
            self.scan_once(&mut tasks, &shutdown, &admission, &admission_closed)
                .await;
            tokio::select! {
                biased;
                result = shutdown.changed() => {
                    if result.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                () = tokio::time::sleep(Duration::from_secs(SCAN_INTERVAL_SECS)) => {}
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        // An aborted child cannot run its post-await cleanup. Clear the process-local guard only
        // after every owned child has joined so a sequential restart of this follower can resume
        // the same durable nonterminal bindings.
        self.in_flight.lock().await.clear();
    }

    /// Diff the non-terminal bindings against the in-flight set and open what is missing.
    async fn scan_once(
        &self,
        tasks: &mut tokio::task::JoinSet<()>,
        shutdown: &tokio::sync::watch::Receiver<bool>,
        admission: &tokio::sync::RwLock<()>,
        admission_closed: &std::sync::atomic::AtomicBool,
    ) {
        let rows = match sqlx::query_scalar::<_, Uuid>(
            "select operation_id
             from (
                 select distinct on (operation_id) operation_id, terminal
                 from telegram.message_bindings
                 where kind = 'operation'
                 order by operation_id, chat_id
             ) as canonical_bindings
             where not terminal",
        )
        .fetch_all(self.database.pool())
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(class = "follow_scan_failed", error = %error, "live bindings could not be read");
                return;
            }
        };

        if *shutdown.borrow() || admission_closed.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }

        let mut inflight = self.in_flight.lock().await;
        // The task itself is the evidence, not a cleanup it runs at its end: a follow that panicked
        // runs none, and its operation would never be followed again by this process.
        inflight.retain(|_, follow| !follow.is_finished());
        for operation_id in rows {
            let _admission = admission.read().await;
            if *shutdown.borrow() || admission_closed.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            if inflight.len() >= MAX_STREAMS {
                break;
            }
            if inflight.contains_key(&operation_id) {
                continue;
            }
            let follower = self.clone();
            let follow = tasks.spawn(async move {
                metrics::counter!(
                    telegram_telemetry::metrics::TELEGRAM_OPERATION_FOLLOWS_TOTAL,
                    "event" => "started",
                )
                .increment(1);
                follower.follow_one(operation_id).await;
            });
            inflight.insert(operation_id, follow);
        }
    }

    /// Whether three consecutive clean closes with no terminal frame mean an operation Platform
    /// is not advancing should stop being polled.
    fn give_up(clean_closes: u32, operation_id: Uuid) -> bool {
        if clean_closes < 3 {
            return false;
        }
        tracing::warn!(
            operation = %operation_id,
            class = "follow_stream_stalled",
            "the stream kept closing without progress; giving up"
        );
        true
    }

    /// Follow one operation for one bounded attempt, reconnecting with `Last-Event-ID`.
    /// Any nonterminal exit remains eligible for a later database scan.
    async fn follow_one(&self, operation_id: Uuid) {
        let mut last_event_id: Option<Uuid> = None;
        // Three consecutive clean closes with no terminal frame mean an operation Platform is
        // not advancing; stop rather than poll it forever.
        let mut clean_closes = 0u32;
        loop {
            let owner = match self
                .database
                .find_operation_intent_owner(operation_id)
                .await
            {
                Ok(Some(owner)) => owner.to_string(),
                Ok(None) => {
                    // A binding without an intent has no principal to authenticate as. Return it
                    // to the bounded scan loop rather than inventing ownership or completion.
                    tracing::debug!(
                        operation = %operation_id,
                        class = "follow_no_owner",
                        "no intent names this operation's owner; follow deferred"
                    );
                    return;
                }
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        class = "follow_owner_lookup_failed",
                        "the intent lookup failed"
                    );
                    return;
                }
            };
            let session = match self.sessions.credential(&owner).await {
                Ok(session) => session,
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        class = "follow_session_failed",
                        "a session could not be exchanged"
                    );
                    return;
                }
            };
            let resume = last_event_id.map(|id| id.to_string());
            let opened = self
                .sessions
                .client()
                .stream_events(&session, operation_id, resume.as_deref())
                .await;
            let mut stream = match opened {
                Ok(stream) => stream,
                Err(error) => {
                    if matches!(&error, platform_api::PlatformError::Unauthenticated) {
                        self.sessions.invalidate_credential(&owner, &session).await;
                    }
                    tracing::warn!(
                        error = %error,
                        class = "follow_open_failed",
                        "the progress stream could not be opened; retrying"
                    );
                    clean_closes += 1;
                    if Self::give_up(clean_closes, operation_id) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_secs(RESUME_PAUSE_SECS)).await;
                    continue;
                }
            };
            match self
                .pump(
                    operation_id,
                    &mut stream,
                    &mut last_event_id,
                    &mut clean_closes,
                    &owner,
                )
                .await
            {
                Pump::KeepFollowing => {}
                Pump::Stop => return,
                Pump::ObservedTerminal(unread) => {
                    self.wait_for_durable_terminal(operation_id).await;
                    if let Some(terminal) = unread {
                        self.bring_late_result(&owner, *terminal).await;
                    }
                    return;
                }
            }
            tokio::time::sleep(Duration::from_secs(RESUME_PAUSE_SECS)).await;
        }
    }

    /// Retain in-flight ownership after enqueueing a terminal frame until the projection
    /// consumer makes that outcome durable. This follower task is owned by the dispatcher and is
    /// force-cancelled on shutdown, so a failed consumer cannot leak a detached task.
    async fn wait_for_durable_terminal(&self, operation_id: Uuid) {
        loop {
            let terminal = sqlx::query_scalar::<_, bool>(
                "select terminal
                 from telegram.message_bindings
                 where operation_id = $1
                 order by chat_id
                 limit 1",
            )
            .bind(operation_id)
            .fetch_optional(self.database.pool())
            .await;
            match terminal {
                Ok(Some(true) | None) => return,
                Ok(Some(false)) => {}
                Err(error) => tracing::warn!(
                    error = %error,
                    operation = %operation_id,
                    class = "follow_terminal_confirmation_failed",
                    "durable terminal state could not be confirmed"
                ),
            }
            tokio::time::sleep(Duration::from_secs(RESUME_PAUSE_SECS)).await;
        }
    }

    /// Read the result of a finished operation again, a bounded number of times, and show it when it
    /// arrives. The list of attempts lives in memory: after a restart the final message stays as it is.
    async fn bring_late_result(&self, owner: &str, terminal: OperationEvent) {
        for pause in self.result_retries.iter() {
            tokio::time::sleep(*pause).await;
            let operation_id = terminal.operation_id;
            let Resolved::Settled(result) = resolve_result(
                &self.database,
                &self.sessions,
                owner,
                operation_id,
                terminal.status,
            )
            .await
            else {
                continue;
            };
            if result != CaptureResult::Unstated {
                let late = OperationEvent {
                    event_id: Uuid::now_v7(),
                    result,
                    late_result: true,
                    ..terminal
                };
                // A closed feed means that the dispatcher is shutting down.
                let _ = self.feed.send(late).await;
            }
            return;
        }
    }

    /// Why a new analysis of an item failed. The stream does not say it. Empty for every other operation,
    /// and when Platform cannot say it.
    async fn failure_of_repeat(&self, operation_id: Uuid, owner: &str) -> Vec<SafeLine> {
        let followed = self.database.followed_message(operation_id).await;
        if !matches!(followed, Ok(Some(message)) if message.is_repeat) {
            return Vec::new();
        }
        for attempt in 0..FAILURE_READS {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(RESUME_PAUSE_SECS)).await;
            }
            match self.sessions.operation(owner, operation_id).await {
                Ok(operation) => {
                    return operation
                        .errors
                        .into_iter()
                        .map(|error| SafeLine {
                            code: error.code,
                            message: error.message,
                        })
                        .collect();
                }
                Err(error) => tracing::warn!(
                    %error,
                    class = "repeat_failure_unread",
                    "the reason of a failed analysis could not be read"
                ),
            }
        }
        Vec::new()
    }

    /// Drain one opened stream until it ends, breaks, or reaches a terminal frame.
    async fn pump(
        &self,
        operation_id: Uuid,
        stream: &mut platform_api::EventStream,
        last_event_id: &mut Option<Uuid>,
        clean_closes: &mut u32,
        owner: &str,
    ) -> Pump {
        loop {
            let Some(frame) = stream.next_frame().await.unwrap_or_else(|error| {
                tracing::warn!(
                    error = %error,
                    class = "follow_frame_failed",
                    "the progress stream broke; resuming"
                );
                None
            }) else {
                // Clean close before a terminal frame: a bounded run of these gives up.
                *clean_closes += 1;
                return if Self::give_up(*clean_closes, operation_id) {
                    Pump::Stop
                } else {
                    Pump::KeepFollowing
                };
            };
            *last_event_id = Some(frame.event_id);
            *clean_closes = 0;
            let terminal = frame.status.is_terminal();
            let mut event = map_frame(operation_id, frame);
            let mut unread = None;
            if terminal {
                let status = event.status;
                match resolve_result(&self.database, &self.sessions, owner, operation_id, status)
                    .await
                {
                    Resolved::Settled(result) => event.result = result,
                    Resolved::Unavailable(known) => {
                        event.result = known;
                        unread = Some(Box::new(event.clone()));
                    }
                }
                if status == OperationStatus::Failed {
                    event.errors = self.failure_of_repeat(operation_id, owner).await;
                }
            }
            if self.feed.send(event).await.is_err() {
                return Pump::Stop; // the dispatcher is shutting down
            }
            if terminal {
                tracing::debug!(operation = %operation_id, "a followed operation reached terminal");
                return Pump::ObservedTerminal(unread);
            }
        }
    }
}

/// Learn what `operation_id` left behind for `owner`.
async fn resolve_result(
    database: &telegram_persistence::Database,
    sessions: &platform_api::session::SessionSource,
    owner: &str,
    operation_id: Uuid,
    status: OperationStatus,
) -> Resolved {
    let partially = match status {
        OperationStatus::Succeeded => false,
        OperationStatus::PartiallySucceeded => true,
        _ => return Resolved::Settled(CaptureResult::Unstated),
    };
    // The access may have ended since the capture, and what follows is private content.
    let allowed = match owner.parse() {
        Ok(person) => database.may_see_result(person, operation_id).await,
        Err(_) => Ok(false),
    };
    match allowed {
        Ok(true) => {}
        Ok(false) => return Resolved::Settled(CaptureResult::Unstated),
        Err(error) => return capture_result::unavailable(&error, CaptureResult::Unstated),
    }
    match sessions.operation(owner, operation_id).await {
        Ok(operation) => capture_result::read_result(sessions, owner, &operation, partially).await,
        Err(platform_api::PlatformError::NotFound) => Resolved::Settled(CaptureResult::Unstated),
        Err(error) => capture_result::unavailable(&error, CaptureResult::Unstated),
    }
}

/// What [`OperationFollower::pump`] decided after draining one stream.
enum Pump {
    /// Reopen the stream and keep following.
    KeepFollowing,
    /// This bounded attempt ended. Durable binding state decides whether a later scan resumes it.
    Stop,
    /// A terminal frame was admitted to the projection feed and awaits durable confirmation. It
    /// carries the event when its result could not be read.
    ObservedTerminal(Option<Box<OperationEvent>>),
}

/// Map one wire frame onto the internal projection event. Status vocabularies are identical by
/// contract; the mapping exists so neither side imports the other's types.
#[must_use]
pub(crate) fn map_frame(operation_id: Uuid, frame: platform_api::ProgressFrame) -> OperationEvent {
    OperationEvent {
        event_id: frame.event_id,
        occurred_at_secs: frame.observed_at_secs,
        correlation_id: format!("operation:{operation_id}"),
        operation_id,
        status: match frame.status {
            platform_api::OperationStatus::Accepted => OperationStatus::Accepted,
            platform_api::OperationStatus::Queued => OperationStatus::Queued,
            platform_api::OperationStatus::Running => OperationStatus::Running,
            platform_api::OperationStatus::Succeeded => OperationStatus::Succeeded,
            platform_api::OperationStatus::PartiallySucceeded => {
                OperationStatus::PartiallySucceeded
            }
            platform_api::OperationStatus::Failed => OperationStatus::Failed,
            platform_api::OperationStatus::Cancelled => OperationStatus::Cancelled,
        },
        stage: frame.stage,
        progress_percent: frame.progress_percent,
        errors: Vec::new(),
        warnings: Vec::new(),
        message: frame.message,
        result: CaptureResult::Unstated,
        late_result: false,
    }
}

impl std::fmt::Debug for OperationFollower {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OperationFollower")
            .finish_non_exhaustive()
    }
}
