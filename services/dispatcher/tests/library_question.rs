//! A question to the library from the waiting message to its answer: the watcher against a fake Platform
//! and a real database. Every assertion reads the queued edit, which is what the sender puts on the
//! wire.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

mod common;

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use axum::{Json, Router};
use common::{FakeClock, database};
use platform_api::session::{SessionSource, SystemClock};
use ratatoskr_telegram_dispatcher::follow::OperationFollower;
use ratatoskr_telegram_dispatcher::questions::QuestionWatcher;
use serde_json::{Value, json};
use telegram_persistence::interaction_tokens::{
    NewOperationIntent, OperationIntentPayload, TokenScope,
};
use telegram_persistence::outbound_jobs::MessagePayload;
use telegram_persistence::questions::NewQuestion;
use telegram_persistence::test_support::TestDatabase;
use telegram_persistence::updates::{AdmittedUpdate, UpdateState};
use tokio::sync::watch;
use uuid::Uuid;

const BOT: i64 = 700_100_200;
const CHAT: i64 = 900_700_601;
const T0: i64 = 1_800_000_000;
const QUESTION: Uuid = Uuid::from_u128(0x018f_0000_0000_5000_8000_0000_0000_0501);
const ANALYSIS: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0401);

/// The fake Platform: what a read of the question answers now, and the paths that were read.
struct Platform {
    question: Mutex<(StatusCode, Value)>,
    reads: Mutex<Vec<String>>,
}

impl Platform {
    fn answers(&self, status: StatusCode, body: Value) {
        *self.question.lock().unwrap() = (status, body);
    }

    fn reads(&self) -> usize {
        self.reads.lock().unwrap().len()
    }
}

async fn read(State(platform): State<Arc<Platform>>, request: Request) -> Response {
    platform
        .reads
        .lock()
        .unwrap()
        .push(request.uri().path().to_owned());
    let (status, body) = platform.question.lock().unwrap().clone();
    (status, Json(body)).into_response()
}

fn question(state: &str, more: &Value) -> Value {
    let mut body = json!({
        "question_id": QUESTION, "question": "What do cats eat?", "families": [],
        "state": state, "asked_at": "2027-01-15T08:00:00Z",
    });
    body.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    body
}

fn answered() -> Value {
    question(
        "answered",
        &json!({
            "finished_at": "2027-01-15T08:01:00Z",
            "answer": {
                "statements": [{"text": "Cats eat <fish>.", "passages": [1]}],
                "passages": [{"number": 1, "analysis_id": ANALYSIS, "family": "article",
                              "title": "Cats of example.org", "added_on": "2027-01-02",
                              "text": "A passage."}],
            },
        }),
    )
}

/// A database in which the question waits since [`T0`] under the message 42.
async fn waiting() -> TestDatabase {
    let db = database().await;
    sqlx::query(
        "insert into telegram.identities (telegram_user_id, access_state) values ($1, 'enabled')",
    )
    .bind(CHAT)
    .execute(db.pool())
    .await
    .unwrap();
    db.database.ensure_chat(CHAT).await.unwrap();
    db.database.bind_private_chat(CHAT, CHAT).await.unwrap();
    let update = AdmittedUpdate {
        bot_id: BOT,
        update_id: 1,
        kind: "message".to_owned(),
        payload: "{}".to_owned(),
    };
    db.database.record_update(&update).await.unwrap();
    db.database
        .settle_update(BOT, 1, UpdateState::Processing)
        .await
        .unwrap();
    let new = NewQuestion {
        bot_id: BOT,
        chat_id: CHAT,
        question_id: QUESTION,
    };
    db.database
        .record_question(1, new, MessagePayload::text("Looking"), T0)
        .await
        .unwrap();
    db.database
        .record_send_acknowledged(BOT, QUESTION, CHAT, 42, T0)
        .await
        .unwrap();
    db
}

struct Dispatcher {
    platform: Arc<Platform>,
    sessions: Arc<SessionSource>,
}

struct Running {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    async fn stop(self) {
        self.stop.send_replace(true);
        self.task.await.unwrap();
    }
}

impl Dispatcher {
    async fn new(status: StatusCode, body: Value) -> Self {
        let platform = Arc::new(Platform {
            question: Mutex::new((status, body)),
            reads: Mutex::default(),
        });
        let app = Router::new()
            .route(
                "/v1/sessions/telegram",
                post(|| async {
                    Json(json!({"credential": "synthetic-session",
                                "expires_at": "2100-01-01T00:00:00Z",
                                "user_id": "018f0000-0000-7000-8000-00000000abcd"}))
                }),
            )
            .fallback(read)
            .with_state(Arc::clone(&platform));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client =
            platform_api::Client::new(&base.parse().unwrap(), Duration::from_secs(5)).unwrap();
        let issuer = platform_api::assertion::AssertionIssuer::from_seed(&[7; 32], "edge").unwrap();
        let sessions = Arc::new(SessionSource::new(client, issuer, Box::new(SystemClock)));
        Self { platform, sessions }
    }

    /// Start the watcher `age` seconds after the question, with a turn of 20 ms.
    fn watch(&self, db: &TestDatabase, age: i64) -> Running {
        let watcher = QuestionWatcher::new(
            db.database.clone(),
            Arc::clone(&self.sessions),
            FakeClock::at(T0 + age),
            Some("https://web.test".parse().unwrap()),
        )
        .with_turn(Duration::from_millis(20));
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(watcher.run_until_shutdown(stopped));
        Running { stop, task }
    }

    async fn read_at_least(&self, wanted: usize) {
        for _ in 0..500 {
            if self.platform.reads() >= wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} reads instead of {wanted}", self.platform.reads());
    }
}

async fn edits(db: &TestDatabase) -> Vec<Value> {
    sqlx::query_scalar(
        "select payload from telegram.outbound_jobs
         where operation_id = $1 and kind = 'edit_message_text'",
    )
    .bind(QUESTION)
    .fetch_all(db.pool())
    .await
    .unwrap()
}

/// The one edit of the message, plus a pause that would show a second one.
async fn end(db: &TestDatabase) -> Value {
    for _ in 0..500 {
        if !edits(db).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let edits = edits(db).await;
            assert_eq!(edits.len(), 1, "{edits:?}");
            return edits[0].clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the question has no end")
}

#[derive(Clone)]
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

/// Every log line of this binary.
fn logs() -> &'static Logs {
    static LOGS: OnceLock<Logs> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Logs(Arc::default());
        let writer = logs.clone();
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .init();
        logs
    })
}

/// The message waits while the question does, and becomes the answer once.
#[tokio::test]
async fn the_answer_replaces_the_waiting_message() {
    let logs = logs();
    let db = waiting().await;
    let dispatcher = Dispatcher::new(StatusCode::OK, question("running", &json!({}))).await;
    let running = dispatcher.watch(&db, 5);
    dispatcher.read_at_least(3).await;
    assert_eq!(edits(&db).await, Vec::<Value>::new());

    dispatcher.platform.answers(StatusCode::OK, answered());
    let shown = end(&db).await;

    assert_eq!(
        shown["text"],
        format!(
            "Cats eat &lt;fish&gt;. [1]\n\n<b>Sources</b>\n\
             <a href=\"https://web.test/documents/{ANALYSIS}\">[1]</a> \
             Cats of example.\u{2060}org \u{b7} 2027-01-02"
        )
    );
    assert_eq!(shown["no_link_preview"], true);
    assert_eq!(
        shown["reply_markup"]["inline_keyboard"][0][0]["url"],
        format!("https://web.test/ask/{QUESTION}")
    );
    assert_eq!(
        dispatcher.platform.reads.lock().unwrap()[0],
        format!("/v1/library/questions/{QUESTION}")
    );
    assert_eq!(db.database.open_questions().await.unwrap(), []);
    running.stop().await;

    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("a question to the library ended"));
    for private in [
        "Cats",
        "What do",
        &QUESTION.to_string(),
        &ANALYSIS.to_string(),
    ] {
        assert!(!logged.contains(private), "a log line has {private}");
    }
}

/// The wait is a row, so a dispatcher that starts later finds it, however old it is by then.
#[tokio::test]
async fn a_question_survives_a_restart() {
    let db = waiting().await;
    let dispatcher = Dispatcher::new(StatusCode::OK, question("queued", &json!({}))).await;
    let first = dispatcher.watch(&db, 5);
    dispatcher.read_at_least(1).await;
    first.stop().await;

    dispatcher.platform.answers(StatusCode::OK, answered());
    let second = dispatcher.watch(&db, 24 * 60 * 60);

    assert!(end(&db).await["text"].as_str().unwrap().starts_with("Cats"));
    second.stop().await;
}

/// After two minutes, and after a read that failed, the next read comes some turns later.
#[tokio::test]
async fn an_old_or_unreadable_question_is_read_slowly() {
    for (status, age) in [(StatusCode::OK, 120), (StatusCode::SERVICE_UNAVAILABLE, 5)] {
        let db = waiting().await;
        let dispatcher = Dispatcher::new(status, question("running", &json!({}))).await;
        let running = dispatcher.watch(&db, age);
        dispatcher.read_at_least(1).await;
        tokio::time::sleep(Duration::from_millis(400)).await;

        assert_eq!(dispatcher.platform.reads(), 1);
        assert_eq!(edits(&db).await, Vec::<Value>::new());
        running.stop().await;
    }
}

/// A question that no longer exists, and one whose end nobody could read, do not wait for ever.
#[tokio::test]
async fn a_wait_without_an_answer_ends() {
    for (status, age, text, button) in [
        (
            StatusCode::NOT_FOUND,
            5,
            "This question is no longer there. It was probably deleted.",
            false,
        ),
        (
            StatusCode::BAD_GATEWAY,
            30 * 60 + 1,
            "The answer could not be read.",
            true,
        ),
    ] {
        let db = waiting().await;
        let dispatcher = Dispatcher::new(status, json!({})).await;
        let running = dispatcher.watch(&db, age);

        let shown = end(&db).await;

        assert_eq!(shown["text"], text);
        assert_eq!(shown.get("reply_markup").is_some(), button);
        running.stop().await;
    }
}

/// A question is no operation, so the operation follower opens no stream for it. Both have an intent
/// here, because the follower passes over what has none.
#[tokio::test]
async fn the_operation_follower_leaves_questions_alone() {
    let db = waiting().await;
    let dispatcher = Dispatcher::new(StatusCode::NOT_FOUND, json!({})).await;
    let operation = Uuid::now_v7();
    db.database
        .ensure_operation_binding(BOT, operation, CHAT)
        .await
        .unwrap();
    for operation_id in [QUESTION, operation] {
        let intent = NewOperationIntent {
            scope: TokenScope {
                bot_id: BOT,
                telegram_user_id: CHAT,
                chat_id: CHAT,
                message_id: None,
            },
            operation_id,
            payload: OperationIntentPayload {
                source_url: Some("https://example.org/a".to_owned()),
                metadata: None,
            },
            expires_at: T0 + 60,
        };
        db.database
            .issue_operation_intent(&intent, T0)
            .await
            .unwrap();
    }
    let (feed, _events) = tokio::sync::mpsc::channel(8);
    let (stop, stopped) = watch::channel(false);
    let follower = tokio::spawn(
        OperationFollower::new(db.database.clone(), feed, Arc::clone(&dispatcher.sessions))
            .run_until_shutdown(stopped, Arc::default(), Arc::default()),
    );
    dispatcher.read_at_least(1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop.send_replace(true);
    follower.await.unwrap();

    let reads = dispatcher.platform.reads.lock().unwrap().clone();
    assert_eq!(reads, [format!("/v1/operations/{operation}/events")]);
}
