//! `/login` over the real worker, a fake Platform and a fake Bot API.

#![allow(
    clippy::assert_is_empty,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use axum::{Json, Router};
use http::StatusCode;
use ratatoskr_telegram_webhook::intake::{self, QueuedUpdate, build_capture_context};
use secrecy::SecretString;
use serde_json::{Value, json};
use telegram_persistence::AdmittedUpdate;
use telegram_persistence::test_support::TestDatabase;
use telegram_persistence::{IdentityProfile, UpdateState};

#[path = "support/hashes.rs"]
mod hashes;
#[path = "support/worker.rs"]
mod worker_support;
use worker_support::never_stopped;

const BOT_ID: i64 = 700_100_200;
const OWNER: i64 = 900_700_601;
const GROUP: i64 = -100_200_300;
const CODE: &str = "7K3M-Q9TX-4HWN";
const INTERNAL_USER: &str = "018f0000-0000-7000-8000-00000000abcd";

/// What the fake Platform answers to a request for a code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codes {
    Issued,
    /// The account is linked only by a session exchange.
    AfterExchange,
    NeverLinked,
    NoWebOrigin,
    RateLimited,
    Down,
    /// An answer that names the code and cannot be read.
    Unreadable,
}

struct Harness {
    codes: Codes,
    /// How long the code lives.
    lifetime: Duration,
    /// How long Telegram thinks about a `sendMessage`, and whether it refuses it.
    send_delay: Duration,
    send_refused: bool,
    code_requests: AtomicU64,
    exchanges: AtomicU64,
    /// Whether Platform knows the account. A test clears it to unlink the account again.
    linked: std::sync::atomic::AtomicBool,
    assertions: Mutex<Vec<String>>,
    sent: Mutex<Vec<Value>>,
    deleted: Mutex<Vec<Value>>,
}

impl Harness {
    fn answering(codes: Codes) -> Self {
        Self {
            codes,
            lifetime: Duration::from_mins(5),
            send_delay: Duration::ZERO,
            send_refused: false,
            code_requests: AtomicU64::new(0),
            exchanges: AtomicU64::new(0),
            linked: std::sync::atomic::AtomicBool::new(codes != Codes::AfterExchange),
            assertions: Mutex::default(),
            sent: Mutex::default(),
            deleted: Mutex::default(),
        }
    }
}

fn error(status: StatusCode, code: &str) -> Response {
    (
        status,
        Json(json!({"code": code, "message": "synthetic", "retryable": false})),
    )
        .into_response()
}

async fn issue_code(State(harness): State<Arc<Harness>>, Json(body): Json<Value>) -> Response {
    harness.code_requests.fetch_add(1, Ordering::SeqCst);
    let assertion = body["assertion"].as_str().expect("an assertion").to_owned();
    harness.assertions.lock().unwrap().push(assertion);
    match harness.codes {
        Codes::NoWebOrigin => error(StatusCode::NOT_FOUND, "platform.route.not_found"),
        Codes::RateLimited => error(StatusCode::TOO_MANY_REQUESTS, "platform.rate_limited"),
        Codes::Down => error(StatusCode::BAD_GATEWAY, "platform.unavailable"),
        Codes::Unreadable => (
            StatusCode::CREATED,
            Json(json!({"code": "<b>x</b>", "expires_at": CODE})),
        )
            .into_response(),
        Codes::NeverLinked => error(StatusCode::NOT_FOUND, "platform.resource.not_found"),
        Codes::Issued | Codes::AfterExchange if !harness.linked.load(Ordering::SeqCst) => {
            error(StatusCode::NOT_FOUND, "platform.resource.not_found")
        }
        Codes::Issued | Codes::AfterExchange => {
            let expires_at = jiff::Timestamp::now() // wall-clock: the worker compares the expiry with real time
                + jiff::SignedDuration::try_from(harness.lifetime).expect("a small lifetime");
            (
                StatusCode::CREATED,
                Json(json!({"code": CODE, "expires_at": expires_at.to_string()})),
            )
                .into_response()
        }
    }
}

async fn exchange(State(harness): State<Arc<Harness>>) -> Response {
    harness.exchanges.fetch_add(1, Ordering::SeqCst);
    harness.linked.store(true, Ordering::SeqCst);
    (
        StatusCode::CREATED,
        Json(json!({
            "credential": "synthetic-session-credential",
            "expires_at": "2030-01-01T00:00:00Z",
            "user_id": INTERNAL_USER,
        })),
    )
        .into_response()
}

async fn bot_api(
    State(harness): State<Arc<Harness>>,
    uri: http::Uri,
    Json(body): Json<Value>,
) -> Response {
    if uri.path().ends_with("/SendMessage") {
        harness.sent.lock().unwrap().push(body);
        tokio::time::sleep(harness.send_delay).await;
        if harness.send_refused {
            return Json(json!({
                "ok": false, "error_code": 403,
                "description": "Forbidden: bot was blocked by the user",
            }))
            .into_response();
        }
        return Json(json!({"ok": true, "result": {
            "message_id": 77, "date": 1_760_000_000_i64,
            "chat": {"id": OWNER, "type": "private", "first_name": "Synthetic"},
            "text": "synthetic",
        }}))
        .into_response();
    }
    assert!(uri.path().ends_with("/DeleteMessage"), "{}", uri.path());
    harness.deleted.lock().unwrap().push(body);
    Json(json!({"ok": true, "result": true})).into_response()
}

struct Fixture {
    test: TestDatabase,
    harness: Arc<Harness>,
    wake: tokio::sync::mpsc::Sender<QueuedUpdate>,
    _blobs: tempfile::TempDir,
}

impl Fixture {
    async fn start(harness: Harness) -> Self {
        let harness = Arc::new(harness);
        let app = Router::new()
            .route("/v1/sessions/browser/codes", post(issue_code))
            .route("/v1/sessions/telegram", post(exchange))
            .fallback(bot_api)
            .with_state(Arc::clone(&harness));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin: url::Url = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });

        let test = TestDatabase::create().await.expect("a disposable database");
        test.database
            .ensure_identity(OWNER, &IdentityProfile::default())
            .await
            .unwrap();
        let platform: telegram_core::PlatformConfig = serde_json::from_value(json!({
            "base_url": origin, "audience": "edge", "timeout_seconds": 5,
            "assertion_signing_key": "07".repeat(32),
        }))
        .unwrap();
        let bot = bot_api::Client::new(
            &SecretString::new("123456:synthetic".into()),
            &origin,
            Duration::from_millis(400),
        )
        .unwrap();
        let blobs = tempfile::tempdir().unwrap();
        // The production wiring, so the link that `/login` makes is bound like every other one.
        let context =
            build_capture_context(&platform, bot, &test.database, 1024, blobs.path()).unwrap();
        let (wake, receiver) = tokio::sync::mpsc::channel(8);
        tokio::spawn(intake::run_worker(
            test.database.clone(),
            receiver,
            Some(context),
            never_stopped(),
        ));
        Self {
            test,
            harness,
            wake,
            _blobs: blobs,
        }
    }

    /// Admit one text message and wait until its update is terminal.
    async fn say(&self, update_id: i64, chat: (i64, &str), text: &str) -> String {
        let payload = json!({"update_id": update_id, "message": {
            "message_id": 55,
            "from": {"id": OWNER, "is_bot": false, "first_name": "Synthetic"},
            "date": 1_760_000_000_i64,
            "chat": {"id": chat.0, "type": chat.1, "first_name": "Synthetic", "title": "Synthetic"},
            "text": text,
        }});
        self.test
            .database
            .record_update(&AdmittedUpdate {
                bot_id: BOT_ID,
                update_id,
                kind: "message".to_owned(),
                payload: payload.to_string(),
            })
            .await
            .unwrap();
        let _ = self
            .wake
            .send(QueuedUpdate {
                bot_id: BOT_ID,
                update: serde_json::from_value(payload).unwrap(),
            })
            .await;
        for _ in 0..500 {
            let state: String =
                sqlx::query_scalar("select state from telegram.updates where update_id = $1")
                    .bind(update_id)
                    .fetch_one(self.test.pool())
                    .await
                    .unwrap();
            if !matches!(state.as_str(), "accepted" | "processing") {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("update {update_id} did not settle");
    }

    async fn login(&self, update_id: i64) -> String {
        self.say(update_id, (OWNER, "private"), "/login").await
    }

    fn sent(&self) -> Vec<Value> {
        self.harness.sent.lock().unwrap().clone()
    }

    /// The first `count` messages Telegram was asked to send. The update settles before the send.
    async fn wait_for_sent(&self, count: usize) -> Vec<Value> {
        for _ in 0..300 {
            if self.sent().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.sent()
    }

    /// The bodies of every queued reply, once there are `count`.
    async fn queued(&self, count: usize) -> Vec<String> {
        let mut bodies = Vec::new();
        for _ in 0..300 {
            bodies = sqlx::query_scalar(
                "select payload->>'text' from telegram.outbound_jobs order by created_at",
            )
            .fetch_all(self.test.pool())
            .await
            .unwrap();
            if bodies.len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        bodies
    }

    /// Fail when any row of any table of the schema holds the code.
    async fn assert_code_is_not_stored(&self) {
        let tables: Vec<String> = sqlx::query_scalar(
            "select table_name::text from information_schema.tables where table_schema = 'telegram'",
        )
        .fetch_all(self.test.pool())
        .await
        .unwrap();
        assert!(tables.len() > 5, "the scan covers the schema");
        for table in tables {
            let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "select count(*) from telegram.{table} as r where r::text like '%' || $1 || '%'"
            )))
            .bind(CODE)
            .fetch_one(self.test.pool())
            .await
            .unwrap();
            assert_eq!(rows, 0, "telegram.{table} holds the code");
        }
    }
}

/// Everything logged on this thread, which is where a current-thread test runs the worker.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logs {
    /// One subscriber for the whole test binary. `tracing` caches the interest of a callsite for the
    /// process, so with a subscriber per thread a parallel test can switch a callsite off, and an
    /// absent code would prove nothing. No test may log the code, so the tests can share the log.
    fn capture() -> Self {
        static LOGS: std::sync::OnceLock<Logs> = std::sync::OnceLock::new();
        LOGS.get_or_init(|| {
            let logs = Self::default();
            let writer = logs.clone();
            tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .init();
            logs
        })
        .clone()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// The code reaches the private chat once, says what it is, and exists nowhere else.
#[tokio::test]
async fn a_linked_user_gets_one_code_that_is_stored_nowhere() {
    let logs = Logs::capture();
    let fixture = Fixture::start(Harness::answering(Codes::Issued)).await;

    assert_eq!(fixture.login(1).await, "processed");

    let sent = fixture.wait_for_sent(1).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["chat_id"], json!(OWNER));
    assert_eq!(sent[0]["parse_mode"], json!("HTML"));
    let text = sent[0]["text"].as_str().unwrap();
    assert!(text.contains(&format!("<code>{CODE}</code>")), "{text}");
    for promise in ["five minutes", "once", "signs in as you"] {
        assert!(text.contains(promise), "{promise} is missing: {text}");
    }
    assert_eq!(fixture.harness.exchanges.load(Ordering::SeqCst), 0);
    assert!(fixture.queued(0).await.is_empty(), "no queue row");
    fixture.assert_code_is_not_stored().await;
    let logs = logs.text();
    assert!(
        logs.contains("telegram.update.process"),
        "logs are captured"
    );
    assert!(!logs.contains(CODE), "the code is in the log");
}

/// An account Platform does not know is linked by the ordinary exchange, and only then. The exchange
/// is repeated when Platform lost the link while this process still caches a session.
#[tokio::test]
async fn an_unlinked_account_is_linked_by_the_exchange_first() {
    let fixture = Fixture::start(Harness::answering(Codes::AfterExchange)).await;

    assert_eq!(fixture.login(1).await, "processed");
    assert_eq!(fixture.wait_for_sent(1).await.len(), 1);
    assert_eq!(fixture.harness.exchanges.load(Ordering::SeqCst), 1);
    let bound: Option<uuid::Uuid> = sqlx::query_scalar(
        "select internal_user_id from telegram.identities where telegram_user_id = $1",
    )
    .bind(OWNER)
    .fetch_one(fixture.test.pool())
    .await
    .unwrap();
    assert_eq!(bound, Some(INTERNAL_USER.parse().unwrap()));

    fixture.harness.linked.store(false, Ordering::SeqCst);
    assert_eq!(fixture.login(2).await, "processed");
    assert_eq!(fixture.wait_for_sent(2).await.len(), 2);
    assert_eq!(fixture.harness.exchanges.load(Ordering::SeqCst), 2);

    let mut assertions = fixture.harness.assertions.lock().unwrap().clone();
    let presented = assertions.len();
    assertions.sort();
    assertions.dedup();
    assert_eq!(assertions.len(), presented, "each assertion is used once");
}

/// The access gate stands before everything: a group gets no code, no reply and no Platform call.
#[tokio::test]
async fn a_group_never_gets_a_code() {
    let fixture = Fixture::start(Harness::answering(Codes::Issued)).await;

    let state = fixture.say(1, (GROUP, "group"), "/login").await;

    assert_eq!(state, "denied");
    assert_eq!(fixture.harness.code_requests.load(Ordering::SeqCst), 0);
    assert!(fixture.sent().is_empty());
    assert!(fixture.queued(0).await.is_empty());
}

#[tokio::test]
async fn a_disabled_user_never_gets_a_code() {
    let fixture = Fixture::start(Harness::answering(Codes::Issued)).await;
    sqlx::query("update telegram.identities set access_state = 'disabled'")
        .execute(fixture.test.pool())
        .await
        .unwrap();

    assert_eq!(fixture.login(1).await, "denied");
    assert_eq!(fixture.harness.code_requests.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.harness.exchanges.load(Ordering::SeqCst), 0);
    assert!(fixture.sent().is_empty());
}

/// A refusal of Platform ends in one static reply that names what the person can do.
#[tokio::test]
async fn every_refusal_gets_its_own_reply() {
    let logs = Logs::capture();
    for (codes, state, expected, exchanges) in [
        (Codes::NoWebOrigin, "processed", "not set up", 0),
        (Codes::RateLimited, "processed", "Wait a minute", 0),
        (Codes::Down, "failed", "temporarily unavailable", 0),
        (Codes::NeverLinked, "failed", "temporarily unavailable", 1),
        (Codes::Unreadable, "failed", "temporarily unavailable", 0),
    ] {
        let fixture = Fixture::start(Harness::answering(codes)).await;
        assert_eq!(fixture.login(1).await, state, "{codes:?}");
        let replies = fixture.queued(1).await;
        hashes::assert_content_hashes(fixture.test.pool()).await;
        assert_eq!(replies.len(), 1, "{codes:?}");
        assert!(replies[0].contains(expected), "{codes:?}: {}", replies[0]);
        assert!(fixture.sent().is_empty(), "{codes:?}");
        assert_eq!(
            fixture.harness.exchanges.load(Ordering::SeqCst),
            exchanges,
            "{codes:?}"
        );
    }
    assert!(!logs.text().contains(CODE), "an error quotes the answer");
}

/// Telegram may have delivered a message whose answer never came, so the send is not repeated.
#[tokio::test]
async fn a_slow_telegram_does_not_get_the_code_twice() {
    let logs = Logs::capture();
    let mut harness = Harness::answering(Codes::Issued);
    harness.send_delay = Duration::from_secs(2);
    let fixture = Fixture::start(harness).await;

    assert_eq!(fixture.login(1).await, "processed");
    let hints = fixture.queued(1).await;
    // Past the retry delay of a deferred update and past the slow answer itself.
    tokio::time::sleep(Duration::from_millis(2_500)).await;

    assert_eq!(fixture.sent().len(), 1);
    assert_eq!(hints.len(), 1);
    assert!(hints[0].contains("If no code arrived"), "{}", hints[0]);
    fixture.assert_code_is_not_stored().await;
    assert!(!logs.text().contains(CODE), "the code is in the log");
}

#[tokio::test]
async fn a_refused_send_tells_the_person_to_ask_again() {
    let mut harness = Harness::answering(Codes::Issued);
    harness.send_refused = true;
    let fixture = Fixture::start(harness).await;

    assert_eq!(fixture.login(1).await, "processed");
    let replies = fixture.queued(1).await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].contains("could not be sent"), "{}", replies[0]);
    assert_eq!(fixture.sent().len(), 1);
}

/// The message goes away once its code is dead, and not before.
#[tokio::test]
async fn the_message_is_deleted_after_the_code_expires() {
    let mut harness = Harness::answering(Codes::Issued);
    harness.lifetime = Duration::from_secs(2);
    let fixture = Fixture::start(harness).await;

    assert_eq!(fixture.login(1).await, "processed");
    fixture.wait_for_sent(1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(fixture.harness.deleted.lock().unwrap().is_empty());

    tokio::time::sleep(Duration::from_secs(4)).await;
    let deleted = fixture.harness.deleted.lock().unwrap().clone();
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0]["chat_id"], json!(OWNER));
    assert_eq!(deleted[0]["message_id"], json!(77));
}

/// Only the exact command asks for a code.
#[tokio::test]
async fn other_text_asks_for_no_code() {
    let fixture = Fixture::start(Harness::answering(Codes::Issued)).await;
    for (update_id, text) in [(1, "/login now"), (2, "/logins"), (3, "login")] {
        fixture.say(update_id, (OWNER, "private"), text).await;
    }
    assert_eq!(fixture.harness.code_requests.load(Ordering::SeqCst), 0);
}

/// The claim that settles an update is what permits the send, so two workers cannot both send.
#[tokio::test]
async fn only_one_settlement_of_a_claim_wins() {
    let test = TestDatabase::create().await.expect("a disposable database");
    test.database
        .record_update(&AdmittedUpdate {
            bot_id: BOT_ID,
            update_id: 9,
            kind: "message".to_owned(),
            payload: r#"{"update_id":9}"#.to_owned(),
        })
        .await
        .unwrap();
    test.database
        .claim_update()
        .await
        .unwrap()
        .expect("a claim");
    let settle = || {
        test.database
            .settle_claimed_update(BOT_ID, 9, UpdateState::Processed)
    };
    assert!(settle().await.unwrap());
    assert!(!settle().await.unwrap());
}
