//! What the message of a finished capture shows: the follower and the projection consumer against a
//! fake Platform and a real database. Every assertion reads the queued edits, which is what the
//! sender puts on the wire.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use common::{FakeClock, database};
use futures_util::StreamExt as _;
use platform_api::session::{SessionSource, SystemClock};
use ratatoskr_telegram_dispatcher::follow::OperationFollower;
use ratatoskr_telegram_dispatcher::projection::ProjectionConsumer;
use serde_json::{Value, json};
use telegram_persistence::interaction_tokens::{
    NewOperationIntent, OperationIntentPayload, TokenScope,
};
use telegram_persistence::test_support::TestDatabase;
use tokio::sync::watch;
use uuid::Uuid;

const BOT: i64 = 700_100_200;
const CHAT: i64 = 900_700_601;
const T0: i64 = 1_800_000_000;
const OPERATION: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0030);
const ANALYSIS: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0401);
const SEED: [u8; 32] = [7; 32];

/// The fake Platform. The operation runs in the stage `analysis` until `finished`.
struct Platform {
    finished: AtomicBool,
    streams: AtomicUsize,
    snapshot: Value,
    /// Answers of the analysis route in order; the last one repeats.
    analysis: Vec<(StatusCode, Value)>,
    reads: AtomicUsize,
    paths: Mutex<Vec<String>>,
}

impl Platform {
    fn finished(snapshot: Value, analysis: Vec<(StatusCode, Value)>) -> Arc<Self> {
        Arc::new(Self {
            finished: AtomicBool::new(true),
            streams: AtomicUsize::new(0),
            snapshot,
            analysis,
            reads: AtomicUsize::new(0),
            paths: Mutex::default(),
        })
    }
}

async fn events(State(platform): State<Arc<Platform>>) -> Response {
    platform.streams.fetch_add(1, Ordering::SeqCst);
    let running = "id: 018f0000-0000-7000-8000-0000000000b1\nevent: progress\n\
                   data: {\"status\":\"running\",\"stage\":\"analysis\",\
                   \"observed_at\":\"2026-08-29T00:00:00Z\"}\n\n"
        .to_owned();
    let headers = [("content-type", "text/event-stream")];
    if !platform.finished.load(Ordering::SeqCst) {
        let open = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(running)])
            .chain(futures_util::stream::pending());
        return (headers, axum::body::Body::from_stream(open)).into_response();
    }
    let status = platform.snapshot["status"].as_str().unwrap();
    let end = format!(
        "id: 018f0000-0000-7000-8000-0000000000b2\nevent: progress\n\
         data: {{\"status\":\"{status}\",\"observed_at\":\"2026-08-29T00:05:00Z\"}}\n\n"
    );
    (headers, running + &end).into_response()
}

async fn analysis(
    State(platform): State<Arc<Platform>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    platform.paths.lock().unwrap().push(id);
    let read = platform.reads.fetch_add(1, Ordering::SeqCst);
    let (status, body) = platform
        .analysis
        .get(read)
        .or_else(|| platform.analysis.last())
        .cloned()
        .unwrap_or((StatusCode::NOT_FOUND, json!({})));
    (status, Json(body)).into_response()
}

fn session() -> (StatusCode, Json<Value>) {
    (
        StatusCode::CREATED,
        Json(json!({
            "credential": "synthetic-session",
            "expires_at": "2100-01-01T00:00:00Z",
            "user_id": "018f0000-0000-7000-8000-00000000abcd",
        })),
    )
}

async fn sessions(platform: &Arc<Platform>) -> Arc<SessionSource> {
    let app =
        Router::new()
            .route("/v1/sessions/telegram", post(|| async { session() }))
            .route("/v1/operations/{id}/events", get(events))
            .route(
                "/v1/operations/{id}",
                get(|State(platform): State<Arc<Platform>>| async move {
                    Json(platform.snapshot.clone())
                }),
            )
            .route("/v1/library/items/{id}", get(analysis))
            .with_state(Arc::clone(platform));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let client = platform_api::Client::new(&base.parse().unwrap(), Duration::from_secs(5)).unwrap();
    let issuer = platform_api::assertion::AssertionIssuer::from_seed(&SEED, "edge").unwrap();
    Arc::new(SessionSource::new(client, issuer, Box::new(SystemClock)))
}

/// One dispatcher life: the follower and the consumer, as `build` wires them.
struct Dispatcher {
    stop: watch::Sender<bool>,
    follower: tokio::task::JoinHandle<()>,
    consumer: tokio::task::JoinHandle<()>,
}

impl Dispatcher {
    fn start(db: &TestDatabase, sessions: Arc<SessionSource>, web: Option<&str>) -> Self {
        let (feed, mut events) = tokio::sync::mpsc::channel(64);
        let consumer = ProjectionConsumer::new(
            db.database.clone(),
            FakeClock::at(T0),
            4,
            Some("ratatoskr_test_bot".to_owned()),
        )
        .with_web_base_url(web.map(|web| web.parse().unwrap()));
        let consumer = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                consumer.accept(&event).await.unwrap();
            }
        });
        let (stop, stopped) = watch::channel(false);
        let follower = tokio::spawn(
            OperationFollower::new(db.database.clone(), feed, sessions)
                .with_result_retries(&[Duration::from_millis(50); 3])
                .run_until_shutdown(stopped, Arc::default(), Arc::default()),
        );
        Self {
            stop,
            follower,
            consumer,
        }
    }

    async fn stop(self) {
        self.stop.send_replace(true);
        self.follower.await.unwrap();
        self.consumer.await.unwrap();
    }
}

async fn capture() -> TestDatabase {
    let db = database().await;
    sqlx::query(
        "insert into telegram.identities (telegram_user_id, access_state) values ($1, 'enabled')",
    )
    .bind(CHAT)
    .execute(db.pool())
    .await
    .unwrap();
    db.database.ensure_chat(CHAT).await.unwrap();
    sqlx::query("update telegram.chats set access_state = 'enabled'")
        .execute(db.pool())
        .await
        .unwrap();
    db.database.bind_private_chat(CHAT, CHAT).await.unwrap();
    db.database
        .ensure_operation_binding(BOT, OPERATION, CHAT)
        .await
        .unwrap();
    db.database
        .record_send_acknowledged(BOT, OPERATION, CHAT, 42, T0)
        .await
        .unwrap();
    db.database
        .issue_operation_intent(
            &NewOperationIntent {
                scope: TokenScope {
                    bot_id: BOT,
                    telegram_user_id: CHAT,
                    chat_id: CHAT,
                    message_id: None,
                },
                operation_id: OPERATION,
                payload: OperationIntentPayload {
                    source_url: Some("https://example.test/a?b=1&c=2".to_owned()),
                    metadata: None,
                },
                expires_at: 2_000_000_000,
            },
            T0,
        )
        .await
        .unwrap();
    db
}

/// Every queued edit of the capture message, oldest first.
async fn edits(db: &TestDatabase) -> Vec<Value> {
    sqlx::query_scalar(
        "select payload from telegram.outbound_jobs
         where operation_id = $1 and kind = 'edit_message_text' order by revision",
    )
    .bind(OPERATION)
    .fetch_all(db.pool())
    .await
    .unwrap()
}

/// The newest edit once `wanted` edits exist, plus a pause that would show one edit too many.
async fn edit_number(db: &TestDatabase, wanted: usize) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while edits(db).await.len() < wanted {
        assert!(
            tokio::time::Instant::now() < deadline,
            "edit {wanted} did not appear: {:?}",
            edits(db).await
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    let all = edits(db).await;
    assert_eq!(all.len(), wanted, "{all:?}");
    all.last().unwrap().clone()
}

fn snapshot(status: &str, results: &Value, warnings: &Value) -> Value {
    json!({"status": status, "results": results, "warnings": warnings, "errors": []})
}

fn document() -> Value {
    json!({"result_kind": "content.document",
           "target": "document:018f0000-0000-7000-8000-000000000201"})
}

fn analysed() -> Value {
    snapshot(
        "succeeded",
        &json!([document(), {"result_kind": "knowledge.analysis",
                             "target": format!("analysis:{ANALYSIS}")}]),
        &json!([]),
    )
}

fn article() -> (StatusCode, Value) {
    (
        StatusCode::OK,
        json!({
            "analysis_id": ANALYSIS, "family": "article", "contract_version": "article_v1",
            "title": "Cats & <dogs>",
            "result": {
                "summary": "They <b>coexist</b>.",
                "key_points": [
                    {"text": "Cats sleep & purr", "source_block_indexes": [0]},
                    {"text": "Dogs bark", "source_block_indexes": [1]},
                ],
            },
            "citations": [], "a_later_member": true,
        }),
    )
}

fn button(payload: &Value) -> Option<&str> {
    payload["reply_markup"]["inline_keyboard"][0][0]["url"].as_str()
}

fn text(payload: &Value) -> &str {
    payload["text"].as_str().unwrap()
}

/// The one message of the capture becomes the analysis, escaped, with a button to its page.
#[tokio::test]
async fn a_finished_analysis_becomes_the_capture_message() {
    let platform = Platform::finished(analysed(), vec![article()]);
    let db = capture().await;
    let dispatcher = Dispatcher::start(
        &db,
        sessions(&platform).await,
        Some("https://web.test/app/"),
    );

    let shown = edit_number(&db, 2).await;

    assert_eq!(shown["parse_mode"], json!("HTML"));
    for part in [
        "<b>Cats &amp; &lt;dogs&gt;</b>",
        "They &lt;b&gt;coexist&lt;/b&gt;.",
        "Cats sleep &amp; purr",
        "Dogs bark",
        "https://example.test/a?b=1&amp;c=2",
    ] {
        assert!(text(&shown).contains(part), "{part}: {}", text(&shown));
    }
    assert_eq!(
        button(&shown),
        Some(format!("https://web.test/app/documents/{ANALYSIS}").as_str())
    );
    assert_eq!(*platform.paths.lock().unwrap(), [ANALYSIS.to_string()]);
    dispatcher.stop().await;
}

/// Without the address of the web client there is no page to open.
#[tokio::test]
async fn a_summary_has_no_button_without_a_web_address() {
    let platform = Platform::finished(analysed(), vec![article()]);
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, None);

    let shown = edit_number(&db, 2).await;

    assert!(text(&shown).contains("Dogs bark"));
    assert_eq!(button(&shown), None);
    dispatcher.stop().await;
}

/// The stage of the analysis has its own words, and an analysis of several minutes survives a restart.
#[tokio::test]
async fn a_restart_during_the_analysis_still_ends_with_the_summary() {
    let platform = Platform::finished(analysed(), vec![article()]);
    platform.finished.store(false, Ordering::SeqCst);
    let db = capture().await;
    let sessions = sessions(&platform).await;
    let dispatcher = Dispatcher::start(&db, Arc::clone(&sessions), None);

    let waiting = edit_number(&db, 1).await;
    assert!(
        text(&waiting).contains("Text saved, analysing"),
        "{}",
        text(&waiting)
    );
    assert_eq!(
        waiting["parse_mode"],
        json!("HTML"),
        "the tags are no text of the message"
    );
    dispatcher.stop().await;

    platform.finished.store(true, Ordering::SeqCst);
    let dispatcher = Dispatcher::start(&db, sessions, None);
    let shown = edit_number(&db, 2).await;

    assert!(text(&shown).contains("Dogs bark"), "{}", text(&shown));
    assert_eq!(platform.streams.load(Ordering::SeqCst), 2);
    dispatcher.stop().await;
}

/// The deferral promises an analysis, and every other warning says that none comes.
#[tokio::test]
async fn a_capture_without_an_analysis_says_whether_one_comes() {
    for (code, promise) in [
        ("knowledge.analysis.deferred", "The analysis follows."),
        ("knowledge.analysis.refused", "without an analysis"),
        ("a.code.of.tomorrow", "without an analysis"),
    ] {
        let warnings = json!([{"code": code, "message": "internal <detail>"}]);
        let platform = Platform::finished(
            snapshot("partially_succeeded", &json!([document()]), &warnings),
            Vec::new(),
        );
        let db = capture().await;
        let dispatcher =
            Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));

        let shown = edit_number(&db, 2).await;

        assert!(text(&shown).contains("text is saved"), "{}", text(&shown));
        assert!(text(&shown).contains(promise), "{code}: {}", text(&shown));
        assert_eq!(button(&shown), None, "{code}: no page exists");
        dispatcher.stop().await;
    }
}

/// A capture whose services do not report an analysis yet ends as before.
#[tokio::test]
async fn a_capture_with_only_a_document_ends_as_before() {
    let platform = Platform::finished(
        snapshot("succeeded", &json!([document()]), &json!([])),
        Vec::new(),
    );
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));

    let shown = edit_number(&db, 2).await;

    assert!(text(&shown).starts_with("<b>Completed</b>"));
    assert!(button(&shown).unwrap().starts_with("https://t.me/"));
    assert_eq!(platform.reads.load(Ordering::SeqCst), 0);
    dispatcher.stop().await;
}

fn saved_post() -> Value {
    json!({"result_kind": "social.post",
           "target": "social_source:018f0000-0000-7000-8000-000000000a31"})
}

/// A saved post without an analysis has nothing to read here, and the message says how to get one.
#[tokio::test]
async fn a_saved_post_without_an_analysis_says_how_to_get_one() {
    let platform = Platform::finished(
        snapshot("succeeded", &json!([saved_post()]), &json!([])),
        Vec::new(),
    );
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));

    let shown = edit_number(&db, 2).await;

    for part in [
        "The post is saved, without an analysis",
        "open the post in the browser",
        "Ratatoskr extension",
        "https://example.test/a?b=1&amp;c=2",
    ] {
        assert!(text(&shown).contains(part), "{part}: {}", text(&shown));
    }
    assert_eq!(button(&shown), None, "there is no page to open");
    assert_eq!(platform.reads.load(Ordering::SeqCst), 0);
    dispatcher.stop().await;
}

/// A post whose operation names an analysis is shown like every other analysis.
#[tokio::test]
async fn a_saved_post_with_an_analysis_shows_the_analysis() {
    let analysis = json!({"result_kind": "knowledge.analysis",
                          "target": format!("analysis:{ANALYSIS}")});
    let platform = Platform::finished(
        snapshot("succeeded", &json!([saved_post(), analysis]), &json!([])),
        vec![article()],
    );
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));

    let shown = edit_number(&db, 2).await;

    assert!(text(&shown).contains("Dogs bark"), "{}", text(&shown));
    assert!(!text(&shown).contains("without an analysis"));
    dispatcher.stop().await;
}

/// An outage delays the summary, not the news that the capture is done.
#[tokio::test]
async fn an_unavailable_analysis_is_shown_when_it_can_be_read() {
    let down = (StatusCode::SERVICE_UNAVAILABLE, json!({}));
    let platform = Platform::finished(analysed(), vec![down.clone(), down, article()]);
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));

    let shown = edit_number(&db, 3).await;

    let all = edits(&db).await;
    assert!(text(&all[1]).starts_with("<b>Completed</b>"));
    let page = format!("https://web.test/documents/{ANALYSIS}");
    assert_eq!(button(&all[1]), Some(page.as_str()));
    assert!(text(&shown).contains("Dogs bark"));
    assert_eq!(button(&shown), Some(page.as_str()));
    dispatcher.stop().await;
}

/// The reads end at their bound, and "Completed" with the button stays.
#[tokio::test]
async fn an_analysis_that_stays_unavailable_is_not_read_forever() {
    let platform = Platform::finished(analysed(), vec![(StatusCode::BAD_GATEWAY, json!({}))]);
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));

    let shown = edit_number(&db, 2).await;

    assert!(text(&shown).starts_with("<b>Completed</b>"));
    assert!(button(&shown).unwrap().contains("/documents/"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while platform.reads.load(Ordering::SeqCst) < 4 {
        assert!(tokio::time::Instant::now() < deadline, "the reads stopped");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        platform.reads.load(Ordering::SeqCst),
        4,
        "one and three more"
    );
    edit_number(&db, 2).await;
    dispatcher.stop().await;
}

/// An analysis that Platform does not know leaves the ordinary final message.
#[tokio::test]
async fn an_unknown_analysis_leaves_the_ordinary_message() {
    let platform = Platform::finished(analysed(), vec![(StatusCode::NOT_FOUND, json!({}))]);
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));

    let shown = edit_number(&db, 2).await;

    assert!(text(&shown).starts_with("<b>Completed</b>"));
    assert!(button(&shown).unwrap().starts_with("https://t.me/"));
    assert_eq!(platform.reads.load(Ordering::SeqCst), 1);
    dispatcher.stop().await;
}

/// The longest analysis that the contract allows, full of characters that grow when escaped, still
/// fits a message, and what does not fit is counted instead of cut.
#[tokio::test]
async fn a_long_analysis_stays_below_the_message_limit() {
    let points: Vec<Value> = (0..10)
        .map(|index| json!({"text": format!("{index}{}", "&".repeat(499))}))
        .collect();
    let long = json!({
        "analysis_id": ANALYSIS, "title": "😀".repeat(400),
        "result": {"summary": "<".repeat(2_000), "key_points": points},
    });
    let platform = Platform::finished(analysed(), vec![(StatusCode::OK, long)]);
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, None);

    let shown = edit_number(&db, 2).await;

    let mut visible = String::new();
    let mut in_tag = false;
    for character in text(&shown).chars() {
        match character {
            '<' => in_tag = true,
            '>' => in_tag = false,
            other if !in_tag => visible.push(other),
            _ => {}
        }
    }
    let visible = visible.replace("&lt;", "<").replace("&amp;", "&");
    assert!(visible.encode_utf16().count() <= 4_096);
    let whole = visible.matches(&"&".repeat(499)).count();
    assert!(whole >= 1, "a key point that fits is shown");
    assert!(
        visible.contains(&format!("+{} more", 10 - whole)),
        "{visible}"
    );
    dispatcher.stop().await;
}

/// The access is checked again for the result: a person or a chat that lost it reads no analysis.
#[tokio::test]
async fn a_result_is_not_shown_after_the_access_ended() {
    for ended in [
        "update telegram.identities set access_state = 'disabled'",
        "update telegram.chats set access_state = 'disabled'",
    ] {
        let platform = Platform::finished(analysed(), vec![article()]);
        let db = capture().await;
        sqlx::query(ended).execute(db.pool()).await.unwrap();
        let dispatcher =
            Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));

        let shown = edit_number(&db, 2).await;

        assert!(text(&shown).starts_with("<b>Completed</b>"), "{ended}");
        assert_eq!(platform.reads.load(Ordering::SeqCst), 0, "{ended}");
        dispatcher.stop().await;
    }
}

/// The data of the two buttons in the last row.
fn actions(payload: &Value) -> Vec<(&str, &str)> {
    let rows = payload["reply_markup"]["inline_keyboard"].as_array();
    let last = rows.and_then(|rows| rows.last()).expect("a row of buttons");
    last.as_array()
        .unwrap()
        .iter()
        .map(|button| {
            (
                button["text"].as_str().unwrap(),
                button["callback_data"].as_str().unwrap_or_default(),
            )
        })
        .collect()
}

#[tokio::test]
async fn an_analysis_has_the_buttons_of_its_item() {
    let platform = Platform::finished(analysed(), vec![article()]);
    let db = capture().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, Some("https://web.test"));
    let shown = edit_number(&db, 2).await;
    dispatcher.stop().await;

    let buttons = actions(&shown);
    assert_eq!(
        buttons.iter().map(|(label, _)| *label).collect::<Vec<_>>(),
        ["Analyse again", "Delete…"]
    );
    for (_, data) in buttons {
        let bound: (i64, i64, i64, Uuid, Uuid) = sqlx::query_as(
            "select bot_id, telegram_user_id, chat_id, operation_id, analysis_id
             from telegram.interaction_tokens where token = $1",
        )
        .bind(data)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(bound, (BOT, CHAT, CHAT, OPERATION, ANALYSIS));
    }
}

/// The operation is a new analysis of the item of another capture, and nobody sent a link for it.
async fn repeated() -> (TestDatabase, Uuid) {
    let db = capture().await;
    let captured = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0031);
    sqlx::query("update telegram.message_bindings set capture_id = $1")
        .bind(captured)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("delete from telegram.interaction_tokens")
        .execute(db.pool())
        .await
        .unwrap();
    (db, captured)
}

#[tokio::test]
async fn a_new_analysis_of_an_item_replaces_its_progress() {
    let (status, mut again) = article();
    again["source_url"] = json!("https://example.test/again");
    let platform = Platform::finished(analysed(), vec![(status, again)]);
    let (db, captured) = repeated().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, None);
    let shown = edit_number(&db, 2).await;
    dispatcher.stop().await;

    assert!(text(&edits(&db).await[0]).contains("Analysing again"));
    for part in ["Dogs bark", "https://example.test/again"] {
        assert!(text(&shown).contains(part), "{part}: {}", text(&shown));
    }
    assert_eq!(actions(&shown).len(), 2);
    let named: Vec<Uuid> =
        sqlx::query_scalar("select distinct operation_id from telegram.interaction_tokens")
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(named, [captured], "a deletion names the capture");
}

#[tokio::test]
async fn a_failed_repeat_says_why_and_that_the_old_analysis_stays() {
    let mut failed = snapshot("failed", &json!([]), &json!([]));
    failed["errors"] = json!([{"code": "knowledge.reanalysis.limit_reached",
                               "message": "The limit of <today> is used up."}]);
    let platform = Platform::finished(failed, Vec::new());
    let (db, _) = repeated().await;
    let dispatcher = Dispatcher::start(&db, sessions(&platform).await, None);
    let shown = edit_number(&db, 2).await;
    dispatcher.stop().await;

    for part in [
        "There is no new analysis",
        "The limit of &lt;today&gt; is used up.",
        "did not change",
    ] {
        assert!(text(&shown).contains(part), "{part}: {}", text(&shown));
    }
    assert!(!text(&shown).contains("Resend"), "{}", text(&shown));
}
