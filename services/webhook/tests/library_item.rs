//! The two buttons under an analysis, from the message of the bot to the requests that reach a fake
//! Platform.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use http::Request;
use ratatoskr_telegram_webhook::intake::{self, CaptureContext, Intake, IntakeSettings};
use secrecy::SecretString;
use serde_json::{Value, json};
use telegram_persistence::IdentityProfile;
use telegram_persistence::outbound_jobs::MessagePayload;
use telegram_persistence::test_support::TestDatabase;
use tower::ServiceExt as _;
use uuid::Uuid;

#[path = "support/worker.rs"]
mod worker_support;
use worker_support::never_stopped;

const BOT: i64 = 700_100_200;
const OWNER: i64 = 900_700_601;
const STRANGER: i64 = 900_700_602;
const SECRET: &str = "webhook-secret-0123456789abcdef";
const USER: &str = "018f0000-0000-7000-8000-00000000abcd";
const CAPTURE: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0701);
/// The capture of the same page by another address.
const SECOND: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0703);
const REPEAT: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0702);
const ANALYSIS: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0401);
const GONE: &str = "This item is not in the library any more; send the link or the file again to \
                    save it.";
const OLD: &str = "This button is too old. Send the link or the file again to get new buttons, or \
                   open the item in the web client.";
/// The message of the bot whose buttons are pressed.
const SHOWN: i64 = 99;
const QUESTION: i64 = 100;

/// What Platform answers, and what it was asked to change: the method, the key.
#[derive(Default)]
struct Platform {
    analysis: Mutex<Value>,
    /// The answers to a change in order, then `202`.
    refusals: Mutex<VecDeque<u16>>,
    changes: Mutex<Vec<(&'static str, String)>>,
    callback_answers: Mutex<usize>,
}

impl Platform {
    fn change(&self, method: &'static str, headers: &HeaderMap) -> (StatusCode, Json<Value>) {
        let key = headers["idempotency-key"].to_str().unwrap().to_owned();
        self.changes.lock().unwrap().push((method, key));
        let refusal = self.refusals.lock().unwrap().pop_front();
        let status = refusal.map_or(StatusCode::ACCEPTED, |status| {
            StatusCode::from_u16(status).unwrap()
        });
        (
            status,
            Json(json!({"operation_id": REPEAT, "status": "accepted"})),
        )
    }

    fn changes(&self) -> Vec<(&'static str, String)> {
        self.changes.lock().unwrap().clone()
    }
}

type Shared = State<Arc<Platform>>;

fn router(platform: Arc<Platform>) -> Router {
    Router::new()
        .route(
            "/v1/sessions/telegram",
            post(|| async {
                Json(json!({"credential": "synthetic", "user_id": USER,
                            "expires_at": "2100-01-01T00:00:00Z"}))
            }),
        )
        .route(
            "/v1/captures",
            post(|body: String| async move {
                let capture = if body.contains("utm_source") {
                    SECOND
                } else {
                    CAPTURE
                };
                (
                    StatusCode::ACCEPTED,
                    Json(json!({"operation_id": capture, "status": "accepted"})),
                )
            }),
        )
        .route(
            "/v1/operations/{id}",
            get(|| async {
                Json(json!({"status": "succeeded", "errors": [], "warnings": [], "results": [
                    {"result_kind": "knowledge.analysis", "target": format!("analysis:{ANALYSIS}")}
                ]}))
            }),
        )
        .route(
            "/v1/library/items/{id}",
            get(|State(platform): Shared, Path(id): Path<Uuid>| async move {
                assert_eq!(id, ANALYSIS);
                let analysis = platform.analysis.lock().unwrap().clone();
                let status = if analysis.is_null() {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::OK
                };
                (status, Json(analysis))
            })
            .delete(|State(platform): Shared, headers: HeaderMap| async move {
                platform.change("DELETE", &headers)
            }),
        )
        .route(
            "/v1/library/items/{id}/reanalysis",
            post(|State(platform): Shared, headers: HeaderMap| async move {
                platform.change("POST", &headers)
            }),
        )
        .route(
            "/botsynthetic-bot-token/AnswerCallbackQuery",
            post(|State(platform): Shared| async move {
                *platform.callback_answers.lock().unwrap() += 1;
                Json(json!({"ok": true, "result": true}))
            }),
        )
        .with_state(platform)
}

fn analysis() -> Value {
    json!({"analysis_id": ANALYSIS, "family": "article", "title": "Ravens & <memory>",
           "result": {"summary": "They remember.", "key_points": []}})
}

struct World {
    db: TestDatabase,
    platform: Arc<Platform>,
    app: Router,
    updates: Mutex<i64>,
}

impl World {
    /// The owner sent a link before, and sends it again: the message 99 shows its analysis.
    async fn new() -> Self {
        let platform = Arc::new(Platform {
            analysis: Mutex::new(analysis()),
            ..Platform::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base: url::Url = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let app = router(Arc::clone(&platform));
        tokio::spawn(async move { axum::serve(listener, app).await });

        let db = TestDatabase::create().await.unwrap();
        for person in [OWNER, STRANGER] {
            db.database
                .ensure_identity(person, &IdentityProfile::default())
                .await
                .unwrap();
        }
        let limit = Duration::from_secs(5);
        let client = platform_api::Client::new(&base, limit).unwrap();
        let issuer = platform_api::assertion::AssertionIssuer::from_seed(&[7; 32], "edge").unwrap();
        let sessions = platform_api::session::SessionSource::new(
            client,
            issuer,
            Box::new(platform_api::session::SystemClock),
        );
        let token = SecretString::new("synthetic-bot-token".into());
        let bot = bot_api::Client::new(&token, &base, limit).unwrap();
        let root = tempfile::tempdir().unwrap().keep();
        let blobs = ratatoskr_telegram_blob_store::BlobStore::open(&root).unwrap();
        let context = CaptureContext::new(Arc::new(sessions), bot, blobs, 1024)
            .with_web_base_url(Some("https://web.test".parse().unwrap()));
        let (intake, receiver) = Intake::new(
            IntakeSettings {
                secret: SecretString::new(SECRET.into()),
                max_body_bytes: 8192,
                bot_id: BOT,
                queue_capacity: 32,
            },
            db.database.clone(),
        );
        tokio::spawn(intake::run_worker(
            db.database.clone(),
            receiver,
            Some(context),
            never_stopped(),
        ));
        let world = Self {
            db,
            platform,
            app: intake.router(),
            updates: Mutex::new(0),
        };
        world.save(55, "https://example.test/ravens", SHOWN).await;
        world
    }

    /// The owner sends a link twice, and Telegram shows the analysis as `shown`.
    async fn save(&self, message_id: i64, link: &str, shown: i64) {
        for _ in 0..2 {
            self.deliver(|id| {
                json!({"update_id": id, "message": {
                    "message_id": message_id, "date": 1_760_000_000, "from": person(OWNER),
                    "chat": {"id": OWNER, "type": "private", "first_name": "Owner"},
                    "text": link}})
            })
            .await;
        }
        self.sent(shown).await;
    }

    async fn deliver(&self, update: impl FnOnce(i64) -> Value) {
        let id = {
            let mut updates = self.updates.lock().unwrap();
            *updates += 1;
            *updates
        };
        let request = Request::builder()
            .method("POST")
            .uri("/webhook")
            .header("content-type", "application/json")
            .header("x-telegram-bot-api-secret-token", SECRET)
            .body(axum::body::Body::from(update(id).to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        for _ in 0..600 {
            let state: Option<String> =
                sqlx::query_scalar("select state from telegram.updates where update_id = $1")
                    .bind(id)
                    .fetch_optional(self.db.pool())
                    .await
                    .unwrap();
            if state.is_some_and(|state| !matches!(state.as_str(), "accepted" | "processing")) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the update did not settle");
    }

    /// Press the button with `data` under the message `message_id`.
    async fn press_as(&self, actor: i64, message_id: i64, data: &str) {
        self.deliver(|id| {
            json!({"update_id": id, "callback_query": {
                "id": format!("callback-{id}"), "from": person(actor), "chat_instance": "private",
                "message": {
                    "message_id": message_id, "date": 1_760_000_001, "from": person(BOT),
                    "chat": {"id": actor, "type": "private", "first_name": "Owner"},
                    "text": "synthetic"},
                "data": data}})
        })
        .await;
    }

    async fn press(&self, message_id: i64, data: &str) {
        self.press_as(OWNER, message_id, data).await;
    }

    /// Telegram showed the newest message as `message_id`.
    async fn sent(&self, message_id: i64) {
        let operation_id = self.newest().await.0.expect("a bound message");
        self.db
            .database
            .record_send_acknowledged(BOT, operation_id, OWNER, message_id, 1_800_000_000)
            .await
            .unwrap();
    }

    /// The newest job: what it belongs to and what it says.
    async fn newest(&self) -> (Option<Uuid>, Value) {
        sqlx::query_as(
            "select operation_id, payload from telegram.outbound_jobs order by id desc limit 1",
        )
        .fetch_one(self.db.pool())
        .await
        .unwrap()
    }

    async fn text(&self) -> String {
        self.newest().await.1["text"].as_str().unwrap().to_owned()
    }

    async fn jobs(&self) -> i64 {
        sqlx::query_scalar("select count(*) from telegram.outbound_jobs")
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    /// The data of the button `label` of the newest message.
    async fn button(&self, label: &str) -> String {
        let (_, payload) = self.newest().await;
        payload["reply_markup"]["inline_keyboard"]
            .as_array()
            .unwrap_or_else(|| panic!("no buttons: {payload}"))
            .iter()
            .flat_map(|row| row.as_array().unwrap())
            .find(|button| button["text"] == label)
            .unwrap_or_else(|| panic!("no button {label}: {payload}"))["callback_data"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Ask for the deletion, and return the buttons of the question: delete, keep.
    async fn ask(&self, delete: &str) -> (String, String) {
        self.press(SHOWN, delete).await;
        self.sent(QUESTION).await;
        (
            self.button("Delete for good").await,
            self.button("Keep the item").await,
        )
    }
}

fn person(id: i64) -> Value {
    json!({"id": id, "is_bot": id == BOT, "first_name": "Synthetic"})
}

#[tokio::test]
async fn a_deletion_asks_first_and_is_sent_once() {
    let world = World::new().await;
    let delete = world.button("Delete…").await;
    let (confirm, _) = world.ask(&delete).await;

    let question = world.text().await;
    for part in [
        "Ravens &amp; &lt;memory&gt;",
        "The page or the file that was saved goes too.",
        "no undo",
        "Forwarded copies",
        "withdrawn",
        "backups",
        "5 minutes",
    ] {
        assert!(question.contains(part), "{part}: {question}");
    }
    assert_eq!(world.platform.changes(), [], "nothing is deleted yet");

    // The same button again does not ask twice.
    let jobs = world.jobs().await;
    world.press(SHOWN, &delete).await;
    assert_eq!(world.jobs().await, jobs);

    world.press(QUESTION, &confirm).await;
    let (operation_id, edit) = world.newest().await;
    assert!(edit["text"].as_str().unwrap().contains("Deletion started"));
    assert!(edit.get("reply_markup").is_none(), "{edit}");
    let capture: Option<Uuid> = sqlx::query_scalar(
        "select capture_id from telegram.message_bindings where operation_id = $1",
    )
    .bind(operation_id)
    .fetch_one(world.db.pool())
    .await
    .unwrap();
    assert_eq!(
        capture,
        Some(CAPTURE),
        "the deletion reaches the question too"
    );

    let jobs = world.jobs().await;
    world.press(QUESTION, &confirm).await;
    assert_eq!(world.jobs().await, jobs, "a second press says nothing");
    let changes = world.platform.changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].0, "DELETE");
    assert_eq!(*world.platform.callback_answers.lock().unwrap(), 4);
}

#[tokio::test]
async fn an_item_that_is_kept_can_be_deleted_later() {
    let world = World::new().await;
    let delete = world.button("Delete…").await;
    let (_, keep) = world.ask(&delete).await;
    world.press(QUESTION, &keep).await;
    assert_eq!(world.text().await, "The item stays in the library.");

    world.ask(&delete).await;
    assert_eq!(world.platform.changes(), []);
}

#[tokio::test]
async fn a_question_runs_out() {
    let world = World::new().await;
    let delete = world.button("Delete…").await;
    let (confirm, _) = world.ask(&delete).await;
    sqlx::query(
        "update telegram.interaction_tokens
         set created_at = now() - interval '10 minutes', expires_at = now() - interval '5 minutes'
         where token = $1",
    )
    .bind(&confirm)
    .execute(world.db.pool())
    .await
    .unwrap();
    world.press(QUESTION, &confirm).await;
    let text = world.text().await;
    assert!(text.contains("nothing was deleted"), "{text}");
    assert!(
        text.contains("Press \u{201c}Delete\u{2026}\u{201d}"),
        "{text}"
    );
    assert_eq!(world.platform.changes(), []);
}

/// The access of the person counts at the press, and the button only under a message of its item.
#[tokio::test]
async fn a_button_needs_access_and_its_own_message() {
    let world = World::new().await;
    let (delete, repeat) = (
        world.button("Delete…").await,
        world.button("Analyse again").await,
    );
    let (confirm, _) = world.ask(&delete).await;
    for data in [&confirm, &repeat] {
        world.press(77, data).await;
        assert!(world.text().await.contains("expired"));
    }
    sqlx::query("update telegram.identities set access_state = 'disabled'")
        .execute(world.db.pool())
        .await
        .unwrap();
    let jobs = world.jobs().await;
    for (message_id, data) in [(QUESTION, &confirm), (SHOWN, &repeat)] {
        world.press(message_id, data).await;
    }
    assert_eq!(world.jobs().await, jobs);
    assert_eq!(world.platform.changes(), []);
}

/// The record of a button goes after 90 days, or with the item in whatever client it was deleted.
#[tokio::test]
async fn a_button_without_a_record_says_what_to_do() {
    let world = World::new().await;
    let (delete, repeat) = (
        world.button("Delete…").await,
        world.button("Analyse again").await,
    );
    sqlx::query(
        "update telegram.interaction_tokens
         set created_at = now() - interval '91 days', expires_at = now() - interval '1 day'",
    )
    .execute(world.db.pool())
    .await
    .unwrap();
    world.press(SHOWN, &repeat).await;
    assert_eq!(world.text().await, OLD);
    sqlx::query("delete from telegram.interaction_tokens")
        .execute(world.db.pool())
        .await
        .unwrap();
    world.press(SHOWN, &delete).await;
    assert_eq!(world.text().await, OLD);

    let last = MessagePayload::text("Deleted");
    world
        .db
        .database
        .record_removals(OWNER, &[CAPTURE], None, &last, 1_800_000_000)
        .await
        .unwrap();
    world.press(SHOWN, &repeat).await;
    assert_eq!(world.text().await, GONE);
    assert_eq!(world.platform.changes(), []);
}

/// Platform may have taken the first request, so the second one has the same key.
#[tokio::test]
async fn a_deletion_without_an_answer_is_sent_again_with_the_same_key() {
    let world = World::new().await;
    let delete = world.button("Delete…").await;
    let (confirm, _) = world.ask(&delete).await;
    for (refusals, words) in [
        ([503, 503], "Nothing was deleted"),
        ([504, 503], "not known"),
    ] {
        world.platform.refusals.lock().unwrap().extend(refusals);
        world.press(QUESTION, &confirm).await;
        let text = world.text().await;
        assert!(text.contains(words), "{text}");
        assert!(text.contains("Press the button again"), "{text}");
    }
    world.press(QUESTION, &confirm).await;
    assert!(world.text().await.contains("Deletion started"));

    let changes = world.platform.changes();
    assert_eq!(changes.len(), 5);
    assert!(
        changes.iter().all(|change| *change == changes[0]),
        "{changes:?}"
    );
}

#[tokio::test]
async fn a_button_works_only_for_its_user() {
    let world = World::new().await;
    let (delete, repeat) = (
        world.button("Delete…").await,
        world.button("Analyse again").await,
    );
    let (confirm, _) = world.ask(&delete).await;
    for data in [&delete, &repeat, &confirm] {
        world.press_as(STRANGER, SHOWN, data).await;
    }
    assert_eq!(world.platform.changes(), []);
    let foreign: i64 = sqlx::query_scalar(
        "select count(*) from telegram.outbound_jobs
         where chat_id = $1 and payload::text like '%Ravens%'",
    )
    .bind(STRANGER)
    .fetch_one(world.db.pool())
    .await
    .unwrap();
    assert_eq!(foreign, 0);
}

#[tokio::test]
async fn an_item_that_is_gone_says_so() {
    let world = World::new().await;
    let (delete, repeat) = (
        world.button("Delete…").await,
        world.button("Analyse again").await,
    );
    let (confirm, _) = world.ask(&delete).await;
    *world.platform.analysis.lock().unwrap() = Value::Null;
    world
        .platform
        .refusals
        .lock()
        .unwrap()
        .extend([404, 404, 404]);
    for (message_id, data) in [(SHOWN, &repeat), (QUESTION, &confirm), (SHOWN, &delete)] {
        world.press(message_id, data).await;
        assert_eq!(world.text().await, GONE);
    }
}

#[tokio::test]
async fn a_repeat_gets_a_message_that_follows_it() {
    let world = World::new().await;
    let repeat = world.button("Analyse again").await;
    world.press(SHOWN, &repeat).await;

    let (operation_id, payload) = world.newest().await;
    assert_eq!(operation_id, Some(REPEAT));
    assert!(
        payload["text"]
            .as_str()
            .unwrap()
            .contains("Analysing again")
    );
    let bound: (String, Option<Uuid>, bool) = sqlx::query_as(
        "select kind, capture_id, terminal from telegram.message_bindings where operation_id = $1",
    )
    .bind(REPEAT)
    .fetch_one(world.db.pool())
    .await
    .unwrap();
    assert_eq!(bound, ("operation".to_owned(), Some(CAPTURE), false));
    let owner = world.db.database.find_operation_intent_owner(REPEAT).await;
    assert_eq!(
        owner.unwrap(),
        Some(OWNER),
        "the dispatcher can follow the operation"
    );

    // Platform joins the open repeat, so the second press starts nothing and gets no second message.
    world.press(SHOWN, &repeat).await;
    assert!(world.text().await.contains("on its way already"));
    let bindings: i64 = sqlx::query_scalar(
        "select count(*) from telegram.message_bindings where operation_id = $1",
    )
    .bind(REPEAT)
    .fetch_one(world.db.pool())
    .await
    .unwrap();
    assert_eq!(bindings, 1);

    // Only a repeat that ended without a new analysis makes room for another request.
    let ended = world
        .db
        .database
        .mark_terminal(REPEAT, OWNER, 1_800_000_000);
    ended.await.unwrap();
    world.press(SHOWN, &repeat).await;
    let changes = world.platform.changes();
    assert_eq!(changes[0], changes[1]);
    assert_ne!(changes[1], changes[2]);
}

#[tokio::test]
async fn an_old_analysis_is_not_repeated() {
    let world = World::new().await;
    let repeat = world.button("Analyse again").await;
    world.platform.analysis.lock().unwrap()["newer_analysis_id"] = json!(REPEAT);
    world.press(SHOWN, &repeat).await;
    assert!(world.text().await.contains("newer analysis"));
    assert_eq!(world.platform.changes(), []);
}

#[tokio::test]
async fn a_repeat_that_cannot_start_says_so() {
    let world = World::new().await;
    let repeat = world.button("Analyse again").await;
    world.platform.refusals.lock().unwrap().extend([503; 2]);
    world.press(SHOWN, &repeat).await;
    let text = world.text().await;
    assert!(text.contains("No new analysis was started"), "{text}");
    world.platform.refusals.lock().unwrap().extend([504, 503]);
    world.press(SHOWN, &repeat).await;
    let text = world.text().await;
    assert!(text.contains("not known"), "{text}");

    let changes = world.platform.changes();
    assert_eq!(changes[0], changes[1], "one press has one key");
    assert_eq!(changes[1], changes[2], "a later press asks for the same");
}

/// Two addresses of one page are two captures of one item, and each message has buttons that work.
#[tokio::test]
async fn a_second_capture_of_the_item_has_its_own_buttons() {
    let world = World::new().await;
    let first = world.button("Analyse again").await;
    world
        .save(56, "https://example.test/ravens?utm_source=chat", 120)
        .await;
    let (repeat, delete) = (
        world.button("Analyse again").await,
        world.button("Delete…").await,
    );

    world.press(120, &repeat).await;
    assert!(world.text().await.contains("Analysing again"));
    // The key belongs to the analysis, whichever message is pressed, and a repeat that ended counts for
    // both messages.
    world.press(SHOWN, &first).await;
    let ended = world
        .db
        .database
        .mark_terminal(REPEAT, OWNER, 1_800_000_000);
    ended.await.unwrap();
    world.press(SHOWN, &first).await;
    world.press(120, &repeat).await;
    let changes = world.platform.changes();
    assert_eq!(changes[0], changes[1]);
    assert_ne!(changes[1], changes[2]);
    assert_eq!(changes[2], changes[3]);

    world.press(120, &delete).await;
    assert!(world.text().await.contains("Ravens"));

    // Platform lists both captures of a deleted item.
    let last = MessagePayload::text("Deleted");
    let edited = world
        .db
        .database
        .record_removals(OWNER, &[CAPTURE, SECOND], None, &last, 1_900_000_000)
        .await;
    assert!(edited.unwrap() >= 2);
    let left: i64 = sqlx::query_scalar("select count(*) from telegram.interaction_tokens")
        .fetch_one(world.db.pool())
        .await
        .unwrap();
    assert_eq!(left, 0);
    for (message_id, data) in [(SHOWN, &first), (120, &repeat)] {
        world.press(message_id, data).await;
        assert_eq!(world.text().await, GONE);
    }
}
