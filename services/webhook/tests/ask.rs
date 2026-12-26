//! `/ask` over the real intake worker, a fake Platform and a real database.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ratatoskr_telegram_webhook::intake::{self, CaptureContext, Intake, IntakeSettings};
use secrecy::SecretString;
use serde_json::{Value, json};
use telegram_persistence::IdentityProfile;
use telegram_persistence::test_support::TestDatabase;
use tower::ServiceExt as _;
use uuid::Uuid;

#[path = "support/hashes.rs"]
mod hashes;
#[path = "support/worker.rs"]
mod worker_support;
use worker_support::never_stopped;

const BOT: i64 = 700_100_200;
const OWNER: i64 = 900_700_601;
const SECRET: &str = "webhook-secret-0123456789abcdef";
const QUESTION: Uuid = Uuid::from_u128(0x018f_0000_0000_5000_8000_0000_0000_0501);

/// The fake Platform answers the questions in order; the last answer repeats.
struct Platform {
    capabilities: Vec<&'static str>,
    answers: Mutex<VecDeque<(StatusCode, Value)>>,
    /// The key and the body of each question.
    asked: Mutex<Vec<(String, Value)>>,
}

async fn ask(
    State(platform): State<Arc<Platform>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let key = headers["idempotency-key"].to_str().unwrap().to_owned();
    platform.asked.lock().unwrap().push((key, body));
    let (status, body) = {
        let mut answers = platform.answers.lock().unwrap();
        let next = answers.pop_front().unwrap();
        if answers.is_empty() {
            answers.push_back(next.clone());
        }
        next
    };
    if status == StatusCode::REQUEST_TIMEOUT {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    (status, Json(body)).into_response()
}

fn taken() -> (StatusCode, Value) {
    (
        StatusCode::ACCEPTED,
        json!({"question_id": QUESTION, "question": "What do cats eat?", "families": [],
               "state": "queued", "asked_at": "2026-08-29T00:00:00Z"}),
    )
}

fn refused(status: StatusCode, code: &str) -> (StatusCode, Value) {
    (status, json!({"code": code, "message": "refused"}))
}

struct Bot {
    platform: Arc<Platform>,
    database: TestDatabase,
    app: Router,
    _blobs: tempfile::TempDir,
}

impl Bot {
    async fn start(
        capabilities: &[&'static str],
        answers: impl IntoIterator<Item = (StatusCode, Value)>,
    ) -> Self {
        let platform = Arc::new(Platform {
            capabilities: capabilities.to_vec(),
            answers: Mutex::new(answers.into_iter().collect()),
            asked: Mutex::default(),
        });
        let routes = Router::new()
            .route(
                "/v1/sessions/telegram",
                post(|| async {
                    Json(json!({"credential": "synthetic-session",
                                "expires_at": "2100-01-01T00:00:00Z",
                                "user_id": "018f0000-0000-7000-8000-00000000abcd"}))
                }),
            )
            .route(
                "/v1/capabilities",
                get(|State(platform): State<Arc<Platform>>| async move {
                    Json(json!({"api_version": "1.0", "minimum_client_versions": {},
                                "capabilities": platform.capabilities, "services": []}))
                }),
            )
            .route("/v1/library/questions", post(ask))
            .with_state(Arc::clone(&platform));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base: url::Url = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        tokio::spawn(async move { axum::serve(listener, routes).await });

        let database = TestDatabase::create().await.unwrap();
        database
            .database
            .ensure_identity(OWNER, &IdentityProfile::default())
            .await
            .unwrap();
        let client = platform_api::Client::new(&base, Duration::from_millis(400)).unwrap();
        let issuer = platform_api::assertion::AssertionIssuer::from_seed(&[7; 32], "edge").unwrap();
        let sessions = platform_api::SessionSource::new(
            client,
            issuer,
            Box::new(platform_api::session::SystemClock),
        );
        let bot_api = bot_api::Client::new(
            &SecretString::new("synthetic-bot-token".into()),
            &base,
            Duration::from_secs(3),
        )
        .unwrap();
        let blobs = tempfile::tempdir().unwrap();
        let store = ratatoskr_telegram_blob_store::BlobStore::open(blobs.path()).unwrap();
        let settings = IntakeSettings {
            secret: SecretString::new(SECRET.into()),
            max_body_bytes: 65_536,
            bot_id: BOT,
            queue_capacity: 32,
        };
        let (intake, receiver) = Intake::new(settings, database.database.clone());
        tokio::spawn(intake::run_worker(
            intake.database.clone(),
            receiver,
            Some(CaptureContext::new(
                Arc::new(sessions),
                bot_api,
                store,
                1024,
            )),
            never_stopped(),
        ));
        Self {
            platform,
            database,
            app: intake.router(),
            _blobs: blobs,
        }
    }

    /// Deliver one update with a message of the owner, and wait for its final state.
    async fn receive(&self, update_id: i64, kind: &str, text: &str, more: &Value) -> String {
        let mut message = json!({
            "message_id": 42,
            "from": {"id": OWNER, "is_bot": false, "first_name": "Owner"},
            "date": 1_760_000_000_i64,
            "chat": {"id": OWNER, "type": "private", "first_name": "Owner"},
            "text": text
        });
        message
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let update = json!({"update_id": update_id, kind: message});
        let request = axum::http::Request::post("/webhook")
            .header("content-type", "application/json")
            .header("x-telegram-bot-api-secret-token", SECRET)
            .body(axum::body::Body::from(update.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        for _ in 0..200 {
            let state: Option<String> =
                sqlx::query_scalar("select state from telegram.updates where update_id = $1")
                    .bind(update_id)
                    .fetch_optional(self.database.pool())
                    .await
                    .unwrap();
            if let Some(state) = state
                && !matches!(state.as_str(), "accepted" | "processing")
            {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("update {update_id} did not settle")
    }

    async fn message(&self, update_id: i64, text: &str) -> String {
        self.receive(update_id, "message", text, &json!({})).await
    }

    async fn replies(&self) -> Vec<Value> {
        sqlx::query_scalar("select payload from telegram.outbound_jobs order by created_at, id")
            .fetch_all(self.database.pool())
            .await
            .unwrap()
    }

    fn asked(&self) -> Vec<(String, Value)> {
        self.platform.asked.lock().unwrap().clone()
    }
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

/// The question is taken once, its message answers it, and the binding waits for the dispatcher.
#[tokio::test]
async fn a_question_is_asked_and_waits_with_one_reply() {
    let logs = logs();
    let bot = Bot::start(&["library.ask"], [taken()]).await;

    let state = bot.message(1001, "/ask   What do cats eat? ").await;

    assert_eq!(state, "processed");
    assert_eq!(
        bot.asked(),
        [(
            format!("telegram-question:{BOT}:1001"),
            json!({"question": "What do cats eat?"})
        )]
    );
    let replies = bot.replies().await;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["text"], "Looking in your library\u{2026}");
    assert_eq!(replies[0]["reply_to_message_id"], 42);
    let open = bot.database.database.open_questions().await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(
        (
            open[0].question_id,
            open[0].chat_id,
            open[0].telegram_user_id
        ),
        (QUESTION, OWNER, OWNER)
    );
    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("library command settled"));
    for private in ["cats eat", &QUESTION.to_string(), &OWNER.to_string()] {
        assert!(!logged.contains(private), "a log line has {private}");
    }
}

/// The limit counts characters after the outer white space is cut.
#[tokio::test]
async fn a_question_needs_one_to_a_thousand_characters() {
    let bot = Bot::start(&["library.ask"], [taken()]).await;

    bot.message(1101, "/ask").await;
    bot.message(1102, "/ask  \n ").await;
    bot.message(1103, &format!("/ask {}", "я".repeat(1001)))
        .await;
    assert_eq!(bot.asked(), []);
    let replies = bot.replies().await;
    assert_eq!(replies.len(), 3);
    assert!(
        replies
            .iter()
            .all(|reply| reply["text"].as_str().unwrap().starts_with("Usage: "))
    );
    hashes::assert_content_hashes(bot.database.pool()).await;

    bot.message(1104, &format!("/ask\n{}  ", "я".repeat(1000)))
        .await;
    assert_eq!(bot.asked().len(), 1);
}

/// A question costs money, so only a message that the person wrote to the bot is one. Telegram also
/// reports edits that nobody made.
#[tokio::test]
async fn a_forwarded_or_edited_message_is_no_question() {
    let bot = Bot::start(&["library.ask"], [taken()]).await;
    let forwarded = json!({"forward_origin": {"type": "hidden_user", "date": 1_760_000_000_i64,
                                              "sender_user_name": "Somebody"}});

    bot.receive(1201, "message", "/ask What do cats eat?", &forwarded)
        .await;
    bot.receive(
        1202,
        "edited_message",
        "/ask What do cats eat?",
        &json!({"edit_date": 1_760_000_100_i64}),
    )
    .await;
    bot.message(1203, "/asking for a friend").await;

    assert_eq!(bot.asked(), []);
    assert_eq!(bot.replies().await, Vec::<Value>::new());
}

#[tokio::test]
async fn questions_that_are_off_are_not_asked() {
    let bot = Bot::start(&["library.search"], [taken()]).await;

    assert_eq!(bot.message(1301, "/ask What?").await, "processed");

    assert_eq!(bot.asked(), []);
    assert_eq!(
        bot.replies().await[0]["text"],
        "Questions to the library are off in this installation."
    );
}

/// An unclear outcome is asked once more under the same key, which is the same question.
#[tokio::test]
async fn an_unclear_outcome_is_asked_again_as_the_same_question() {
    let bot = Bot::start(
        &["library.ask"],
        [(StatusCode::REQUEST_TIMEOUT, json!({})), taken()],
    )
    .await;

    bot.message(1401, "/ask What?").await;

    let asked = bot.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0], asked[1]);
    assert_eq!(bot.replies().await.len(), 1);
    assert_eq!(
        bot.database.database.open_questions().await.unwrap().len(),
        1
    );
}

/// Every refusal says what the person can do, and leaves nothing to wait for.
#[tokio::test]
async fn each_refusal_has_its_reply() {
    let cases = [
        (
            refused(
                StatusCode::TOO_MANY_REQUESTS,
                "platform.library.open_question_limit_reached",
            ),
            "Too many of your questions wait for an answer. Ask again when one of them has it.",
        ),
        (
            refused(
                StatusCode::TOO_MANY_REQUESTS,
                "platform.limit.rate_exceeded",
            ),
            "Too many questions. Wait a minute, then ask again.",
        ),
        (
            refused(StatusCode::SERVICE_UNAVAILABLE, "edge.upstream_unavailable"),
            "Questions are temporarily unavailable. Ask again later.",
        ),
        (
            refused(StatusCode::GATEWAY_TIMEOUT, "edge.upstream_timeout"),
            "It is not known whether the question was taken. Asked again, it is a new question.",
        ),
        (
            refused(StatusCode::BAD_REQUEST, "platform.request.invalid"),
            "The question was not accepted.",
        ),
    ];
    for (answer, reply) in cases {
        let bot = Bot::start(&["library.ask"], [answer]).await;

        assert_eq!(bot.message(1501, "/ask What?").await, "processed");

        let replies = bot.replies().await;
        assert_eq!(replies.len(), 1, "{reply}");
        assert_eq!(replies[0]["text"], reply);
        assert_eq!(bot.database.database.open_questions().await.unwrap(), []);
    }
}
