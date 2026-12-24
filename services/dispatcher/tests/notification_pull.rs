//! How the dispatcher takes notifications from the bus: one at a time, with progress while it works
//! on one, and again after the connection was lost. Against a real `nats-server` and database.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

#[path = "common/broker.rs"]
mod broker;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::jetstream::{self, consumer::pull};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use broker::{Broker, connect_admin, start_broker, write_seed};
use platform_api::session::{SessionSource, SystemClock};
use ratatoskr_telegram_dispatcher::notifications::{
    AnalysisReader, consume_until_interrupted, supervise_until_shutdown,
};
use serde_json::json;
use telegram_core::RuntimeRole;
use telegram_core::config::NotificationBusConfig;
use telegram_http::RuntimeState;
use telegram_persistence::test_support::TestDatabase;
use uuid::Uuid;

const BOT: i64 = 700_100_200;
const PERSON: i64 = 900_700_601;
const USER: &str = "018f0000-0000-7000-8000-000000000005";

type Reads = Arc<Mutex<Vec<String>>>;

/// A Platform that needs `pause` for each analysis and notes which one was asked for.
async fn reader(pause: Duration, reads: &Reads) -> AnalysisReader {
    let app = Router::new()
        .route(
            "/v1/sessions/telegram",
            post(|| async {
                (
                    StatusCode::CREATED,
                    Json(json!({"credential": "synthetic", "user_id": USER,
                                "expires_at": "2100-01-01T00:00:00Z"})),
                )
            }),
        )
        .route(
            "/v1/library/items/{id}",
            get(
                move |State(reads): State<Reads>, Path(id): Path<String>| async move {
                    reads.lock().unwrap().push(id.clone());
                    tokio::time::sleep(pause).await;
                    Json(json!({"analysis_id": id, "title": "A title", "result": {
                        "summary": "A summary.", "key_points": []}}))
                },
            ),
        )
        .with_state(Arc::clone(reads));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let client =
        platform_api::Client::new(&base.parse().unwrap(), Duration::from_secs(10)).unwrap();
    let issuer = platform_api::assertion::AssertionIssuer::from_seed(&[7; 32], "edge").unwrap();
    AnalysisReader {
        sessions: Arc::new(SessionSource::new(client, issuer, Box::new(SystemClock))),
        web_base_url: None,
    }
}

async fn person() -> TestDatabase {
    let test = TestDatabase::create().await.unwrap();
    sqlx::query(
        "insert into telegram.identities (telegram_user_id, internal_user_id, access_state)
         values ($1, $2::uuid, 'enabled')",
    )
    .bind(PERSON)
    .bind(USER)
    .execute(test.pool())
    .await
    .unwrap();
    test.database.ensure_chat(PERSON).await.unwrap();
    sqlx::query("update telegram.chats set access_state = 'enabled'")
        .execute(test.pool())
        .await
        .unwrap();
    test.database
        .bind_private_chat(PERSON, PERSON)
        .await
        .unwrap();
    test
}

/// The announcement of one ready analysis.
fn raised(analysis: Uuid) -> Vec<u8> {
    let id = Uuid::now_v7();
    json!({
        "event_id": Uuid::now_v7(),
        "event_type": "platform.notification.raised.v1",
        "occurred_at": "2026-08-25T12:00:00Z",
        "producer": "ratatoskr-knowledge",
        "aggregate_id": format!("notification:{id}"),
        "correlation_id": "operation:018f0000-0000-7000-8000-000000000302",
        "tenant_id": format!("user:{USER}"),
        "schema_version": 1,
        "payload": {
            "notification_id": id, "class_registry_version": 1, "class": "analysis_ready",
            "recipient": format!("user:{USER}"), "title": "Analysis ready",
            "analysis_ref": format!("analysis:{analysis}"),
        }
    })
    .to_string()
    .into_bytes()
}

/// A broker, the bus settings of the dispatcher for it, and Edge's side of the stream.
struct Bus {
    broker: Broker,
    config: NotificationBusConfig,
    edge: jetstream::Context,
    _seeds: tempfile::TempDir,
}

/// Edge creates the stream and the durable, with the wait `ack_wait`.
async fn bus(ack_wait: Duration) -> Bus {
    let telegram = nkeys::KeyPair::new_user();
    let admin = nkeys::KeyPair::new_user();
    let broker = start_broker(&telegram.public_key(), &admin.public_key());
    let seeds = tempfile::tempdir().unwrap();
    let mut config =
        telegram_core::TelegramConfig::defaults(RuntimeRole::Dispatcher).notification_bus;
    config.endpoint = broker.url.parse().unwrap();
    config.credentials_file = Some(write_seed(
        seeds.path(),
        "telegram.nkey",
        &telegram.seed().unwrap(),
    ));
    let edge = jetstream::new(connect_admin(&broker.url, &admin.seed().unwrap()).await);
    edge.create_stream(jetstream::stream::Config {
        name: config.stream.clone(),
        subjects: vec!["evt.>".to_owned()],
        ..jetstream::stream::Config::default()
    })
    .await
    .unwrap()
    .create_consumer(pull::Config {
        durable_name: Some(config.durable.clone()),
        filter_subject: config.subject.clone(),
        ack_policy: jetstream::consumer::AckPolicy::Explicit,
        ack_wait,
        ..pull::Config::default()
    })
    .await
    .unwrap();
    Bus {
        broker,
        config,
        edge,
        _seeds: seeds,
    }
}

impl Bus {
    async fn announce(&self, analysis: Uuid) {
        self.edge
            .publish(self.config.subject.clone(), raised(analysis).into())
            .await
            .unwrap()
            .await
            .unwrap();
    }

    async fn durable(&self) -> jetstream::consumer::PullConsumer {
        self.edge
            .get_consumer_from_stream(&self.config.durable, &self.config.stream)
            .await
            .unwrap()
    }
}

/// Wait until `state` reports `ready`.
async fn readiness(state: &RuntimeState, ready: bool, limit: Duration) {
    let deadline = tokio::time::Instant::now() + limit;
    while state.is_ready() != ready {
        assert!(
            tokio::time::Instant::now() < deadline,
            "ready never became {ready}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Platform needs longer for each message than the bus waits for an answer. Each one is delivered
/// once all the same, so its delivery count is the count of its own tries.
#[tokio::test]
async fn a_slow_platform_causes_no_second_delivery() {
    let bus = bus(Duration::from_secs(1)).await;
    let analyses: Vec<Uuid> = (0..4).map(|_| Uuid::now_v7()).collect();
    for analysis in &analyses {
        bus.announce(*analysis).await;
    }
    let test = person().await;
    let reads = Reads::default();
    let reader = reader(Duration::from_millis(1_500), &reads).await;
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let consumer = bus.durable().await;
    let database = test.database.clone();
    let worker = tokio::spawn(async move {
        let state = Arc::new(RuntimeState::new(RuntimeRole::Dispatcher));
        consume_until_interrupted(consumer, database, BOT, &reader, state, &mut stopped).await
    });

    let mut durable = bus.durable().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let info = loop {
        let info = durable.info().await.unwrap().clone();
        if info.ack_floor.stream_sequence == 4 {
            break info;
        }
        assert!(tokio::time::Instant::now() < deadline, "{info:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    assert_eq!(info.delivered.consumer_sequence, 4, "one delivery for each");
    let wanted: Vec<String> = analyses.iter().map(ToString::to_string).collect();
    assert_eq!(
        *reads.lock().unwrap(),
        wanted,
        "one read for each, in order"
    );
    stop.send_replace(true);
    assert!(worker.await.unwrap(), "the shutdown ended the loop");
}

/// The bus goes away while the dispatcher waits for a message: readiness says so within seconds, and
/// after the return of the bus the next notification arrives without a restart of the process.
#[tokio::test]
async fn a_lost_bus_withdraws_readiness_until_it_returns() {
    let mut bus = bus(Duration::from_secs(30)).await;
    let test = person().await;
    let reads = Reads::default();
    let reader = reader(Duration::ZERO, &reads).await;
    let state = Arc::new(RuntimeState::new(RuntimeRole::Dispatcher));
    state.mark_startup_complete();
    state.mark_notification_configured();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(supervise_until_shutdown(
        bus.config.clone(),
        test.database.clone(),
        BOT,
        reader,
        Arc::clone(&state),
        stopped,
    ));
    readiness(&state, true, Duration::from_secs(10)).await;

    bus.broker.stop();
    readiness(&state, false, Duration::from_secs(15)).await;
    bus.broker.start();
    readiness(&state, true, Duration::from_secs(20)).await;

    let analysis = Uuid::now_v7();
    bus.announce(analysis).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while reads.lock().unwrap().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "nothing arrived");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(*reads.lock().unwrap(), [analysis.to_string()]);
    stop.send_replace(true);
    worker.await.unwrap();
}
