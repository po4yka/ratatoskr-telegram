//! The processing worker under the process lifecycle: who owns it, and what a shutdown does to it.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use http::{Request, StatusCode};
use ratatoskr_telegram_webhook::intake::{self, Intake, IntakeSettings};
use secrecy::SecretString;
use telegram_persistence::IdentityProfile;
use telegram_persistence::test_support::TestDatabase;
use tower::ServiceExt as _;

const BOT_ID: i64 = 700_100_200;
const OWNER: i64 = 900_700_601;
const SECRET: &str = "webhook-secret-0123456789abcdef";

fn delivery(update_id: i64) -> Request<Body> {
    let update = serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": 55,
            "from": {"id": OWNER, "is_bot": false, "first_name": "Synthetic"},
            "date": 1_760_000_000_i64,
            "chat": {"id": OWNER, "type": "private", "first_name": "Synthetic"},
            "text": "https://example.test/article",
        },
    });
    Request::post("/webhook")
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", SECRET)
        .body(Body::from(update.to_string()))
        .expect("a well-formed delivery")
}

async fn state_of(test: &TestDatabase, update_id: i64) -> String {
    sqlx::query_scalar("select state from telegram.updates where update_id = $1")
        .bind(update_id)
        .fetch_one(test.pool())
        .await
        .expect("the admitted row")
}

/// The listener keeps serving through the drain window. The worker claims nothing new then, but an
/// update that arrives is still accepted and stored, so Telegram sees no 503 on every deploy.
#[tokio::test]
async fn a_draining_worker_claims_nothing_and_leaves_admission_open() {
    let test = TestDatabase::create().await.expect("a disposable database");
    test.database
        .ensure_identity(OWNER, &IdentityProfile::default())
        .await
        .expect("the fixture owner identity");
    let (intake, receiver) = Intake::new(
        IntakeSettings {
            secret: SecretString::new(SECRET.into()),
            max_body_bytes: 4096,
            bot_id: BOT_ID,
            // One slot: a drain that stopped emptying the queue would refuse the second delivery.
            queue_capacity: 1,
        },
        test.database.clone(),
    );
    let app = intake.router();
    drop(intake);
    let (cancel, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(intake::run_worker(
        test.database.clone(),
        receiver,
        None,
        shutdown,
    ));

    cancel.send_replace(true);
    // Long enough for a worker that ignored the request to claim: it polls every second.
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    for update_id in [4_201, 4_202] {
        let answer = app
            .clone()
            .oneshot(delivery(update_id))
            .await
            .expect("the router answers");
        assert_eq!(answer.status(), StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(state_of(&test, 4_201).await, "accepted");
    assert_eq!(state_of(&test, 4_202).await, "accepted");

    // The worker ends once the listener is gone, which is what the grace window waits for.
    drop(app);
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .expect("the worker ends with the listener")
        .expect("the worker does not panic");
    test.cleanup().await.expect("cleanup");
}

/// Production hands the worker to the lifecycle, which is what makes its death visible.
#[tokio::test]
async fn the_production_worker_is_owned_by_the_lifecycle() {
    let test = TestDatabase::create().await.expect("a disposable database");
    let bot_api = axum::Router::new().fallback(|| async {
        (
            [("content-type", "application/json")],
            include_str!("../../../crates/bot-api/tests/fixtures/get_me.json"),
        )
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the fake Bot API");
    let address = listener.local_addr().expect("the fake address");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, bot_api).await;
    });
    let blobs = tempfile::tempdir().expect("a temporary blob root");
    let config: telegram_core::TelegramConfig = serde_json::from_value(serde_json::json!({
        "admin": {"bind": "127.0.0.1:0"},
        "webhook": {"bind": "127.0.0.1:0", "secret_token": SECRET},
        "bot_api": {"base_url": format!("http://{address}"), "token": "123456:synthetic"},
        "access": {"owner_telegram_user_id": OWNER},
        "ingestion": {"blob_root": blobs.path()},
        "platform": {
            "base_url": "http://127.0.0.1:9",
            "audience": "lifecycle-test",
            "assertion_signing_key": "00".repeat(32)
        },
        "shutdown": {},
        "telemetry": {}
    }))
    .expect("a synthetic configuration");

    let built = intake::build(telegram_http::PublicContext {
        config: Arc::new(config),
        database: Some(test.database.clone()),
        runtime: Arc::new(telegram_http::RuntimeState::new(
            telegram_core::RuntimeRole::Webhook,
        )),
    })
    .await
    .expect("the production composition builds");

    assert!(built.public.is_some());
    assert_eq!(built.background.task_count(), 1, "the update worker");
    server.abort();
    test.cleanup().await.expect("cleanup");
}
