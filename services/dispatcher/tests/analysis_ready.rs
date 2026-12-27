//! The notification that a deferred analysis is ready: a new message with the analysis itself.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use platform_api::session::{SessionSource, SystemClock};
use ratatoskr_telegram_dispatcher::notifications::{
    AnalysisReader, Delivery, TransportDisposition, process_delivery,
};
use serde_json::{Value, json};
use telegram_persistence::test_support::TestDatabase;
use uuid::Uuid;

const BOT: i64 = 700_100_200;
const PERSON: i64 = 900_700_601;
const T0: i64 = 1_800_000_000;
const USER: &str = "018f0000-0000-7000-8000-000000000005";
const OPERATION: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0302);
const ANALYSIS: &str = "018f0000-0000-7000-8000-000000000401";

/// The fake Platform does not know the operation.
async fn reader(analysis: StatusCode) -> AnalysisReader {
    reader_with(analysis, StatusCode::NOT_FOUND, json!({})).await
}

async fn reader_with(status: StatusCode, known: StatusCode, operation: Value) -> AnalysisReader {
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
            &format!("/v1/operations/{OPERATION}"),
            get(move || async move { (known, Json(operation)) }),
        )
        .route(
            &format!("/v1/library/items/{ANALYSIS}"),
            get(move || async move {
                (
                    status,
                    Json(
                        json!({"analysis_id": ANALYSIS, "title": "Cats & dogs", "result": {
                        "summary": "They coexist.", "key_points": [{"text": "Dogs bark"}]}}),
                    ),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let client = platform_api::Client::new(&base.parse().unwrap(), Duration::from_secs(5)).unwrap();
    let issuer = platform_api::assertion::AssertionIssuer::from_seed(&[7; 32], "edge").unwrap();
    AnalysisReader {
        sessions: Arc::new(SessionSource::new(client, issuer, Box::new(SystemClock))),
        web_base_url: Some("https://web.test".parse().unwrap()),
    }
}

/// A linked person with an open private chat; the message of the capture is 42 when `known`.
async fn person(known: bool) -> TestDatabase {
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
    if known {
        test.database
            .ensure_operation_binding(BOT, OPERATION, PERSON)
            .await
            .unwrap();
        test.database
            .record_send_acknowledged(BOT, OPERATION, PERSON, 42, T0)
            .await
            .unwrap();
    }
    test
}

fn raised() -> Vec<u8> {
    let id = "018f0000-0000-7000-8000-000000000703";
    json!({
        "event_id": "018f0000-0000-7000-8000-000000000603",
        "event_type": "platform.notification.raised.v1",
        "occurred_at": "2026-08-25T12:00:00Z",
        "producer": "ratatoskr-knowledge",
        "aggregate_id": format!("notification:{id}"),
        "correlation_id": format!("operation:{OPERATION}"),
        "tenant_id": format!("user:{USER}"),
        "schema_version": 1,
        "payload": {
            "notification_id": id, "class_registry_version": 1, "class": "analysis_ready",
            "recipient": format!("user:{USER}"), "title": "Analysis ready",
            "operation_ref": format!("operation:{OPERATION}"),
            "analysis_ref": format!("analysis:{ANALYSIS}"),
        }
    })
    .to_string()
    .into_bytes()
}

async fn deliver(
    test: &TestDatabase,
    reader: &AnalysisReader,
    attempt: i64,
) -> TransportDisposition {
    let delivery = Delivery {
        stream_sequence: Some(1),
        attempt,
    };
    process_delivery(&test.database, BOT, Some(reader), delivery, &raised(), T0).await
}

async fn queued(test: &TestDatabase) -> Vec<Value> {
    sqlx::query_scalar("select payload from telegram.outbound_jobs where kind = 'send_message'")
        .fetch_all(test.pool())
        .await
        .unwrap()
}

fn button(payload: &Value) -> Option<&str> {
    payload["reply_markup"]["inline_keyboard"][0][0]["url"].as_str()
}

#[tokio::test]
async fn a_deferred_analysis_arrives_as_an_answer_to_its_capture() {
    let test = person(true).await;

    assert_eq!(
        deliver(&test, &reader(StatusCode::OK).await, 1).await,
        TransportDisposition::Ack
    );

    let sent = queued(&test).await;
    assert_eq!(sent.len(), 1);
    let shown = sent[0]["text"].as_str().unwrap();
    for part in ["<b>Cats &amp; dogs</b>", "They coexist.", "Dogs bark"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    let page = format!("https://web.test/documents/{ANALYSIS}");
    assert_eq!(button(&sent[0]), Some(page.as_str()));
    assert_eq!(sent[0]["reply_to_message_id"], json!(42));
}

#[tokio::test]
async fn a_deferred_analysis_stands_alone_when_its_capture_is_unknown() {
    let test = person(false).await;

    deliver(&test, &reader(StatusCode::OK).await, 1).await;

    let sent = queued(&test).await;
    assert!(sent[0]["text"].as_str().unwrap().contains("Dogs bark"));
    assert!(sent[0].get("reply_to_message_id").is_none(), "{}", sent[0]);
}

/// The analysis is worth waiting for, but not for ever: the last attempt sends the notification.
#[tokio::test]
async fn an_unreadable_analysis_is_tried_again_with_a_bound() {
    let test = person(true).await;
    let reader = reader(StatusCode::SERVICE_UNAVAILABLE).await;

    for attempt in 1..5 {
        assert_eq!(
            deliver(&test, &reader, attempt).await,
            TransportDisposition::Later
        );
        assert_eq!(queued(&test).await, [] as [Value; 0]);
    }
    assert_eq!(deliver(&test, &reader, 5).await, TransportDisposition::Ack);

    let sent = queued(&test).await;
    assert_eq!(sent[0]["text"], json!("<b>Analysis ready</b>"));
    assert!(button(&sent[0]).unwrap().ends_with(ANALYSIS));
}

#[tokio::test]
async fn an_unknown_analysis_sends_the_notification_alone() {
    let test = person(true).await;

    let disposition = deliver(&test, &reader(StatusCode::NOT_FOUND).await, 1).await;

    assert_eq!(disposition, TransportDisposition::Ack);
    let sent = queued(&test).await;
    assert_eq!(sent[0]["text"], json!("<b>Analysis ready</b>"));
    assert_eq!(button(&sent[0]), None);
}

fn operation(origin: &Value) -> Value {
    json!({"operation_id": OPERATION, "status": "succeeded", "origin": origin})
}

/// The daily summary names the new entries of the feeds, so no entry gets a message of its own.
#[tokio::test]
async fn an_entry_of_a_feed_is_suppressed_like_a_disabled_class() {
    let test = person(false).await;
    let feed = operation(&json!("feed"));
    let reader = reader_with(StatusCode::OK, StatusCode::OK, feed).await;

    assert_eq!(deliver(&test, &reader, 1).await, TransportDisposition::Ack);

    assert_eq!(queued(&test).await, [] as [Value; 0]);
    let decisions: Vec<(String, String, bool)> = sqlx::query_as(
        "select class, outcome, release_at is null and outbound_job_id is null
         from telegram.notification_decisions",
    )
    .fetch_all(test.pool())
    .await
    .unwrap();
    assert_eq!(
        decisions,
        [("analysis_ready".to_owned(), "suppressed".to_owned(), true)]
    );
}

/// The analysis was ready before the user deleted the item, and the message about it comes after.
#[tokio::test]
async fn an_item_that_was_deleted_since_is_not_announced() {
    let test = person(true).await;
    let mut removed = operation(&Value::Null);
    removed["item_removed"] = json!(true);
    let reader = reader_with(StatusCode::OK, StatusCode::OK, removed).await;
    assert_eq!(deliver(&test, &reader, 1).await, TransportDisposition::Ack);
    assert_eq!(queued(&test).await, Vec::<Value>::new());
}

/// `origin` is null for what a person sent, and a word that this build does not know is no feed.
#[tokio::test]
async fn an_operation_of_another_origin_is_announced() {
    for origin in [Value::Null, json!("a_later_origin")] {
        let test = person(true).await;
        let reader = reader_with(StatusCode::OK, StatusCode::OK, operation(&origin)).await;

        assert_eq!(deliver(&test, &reader, 1).await, TransportDisposition::Ack);

        assert_eq!(queued(&test).await.len(), 1);
    }
}

/// One message too many is better than one that is lost.
#[tokio::test]
async fn an_unreadable_operation_is_tried_again_and_then_announced() {
    let test = person(true).await;
    let reader = reader_with(StatusCode::OK, StatusCode::BAD_GATEWAY, json!({})).await;

    for attempt in 1..5 {
        assert_eq!(
            deliver(&test, &reader, attempt).await,
            TransportDisposition::Later
        );
        assert_eq!(queued(&test).await, [] as [Value; 0]);
    }
    assert_eq!(deliver(&test, &reader, 5).await, TransportDisposition::Ack);

    let sent = queued(&test).await;
    assert!(sent[0]["text"].as_str().unwrap().contains("Dogs bark"));
}

/// Platform announces the daily summary of the feeds. Its address is the page of the feeds, so it is
/// part of the text.
#[tokio::test]
async fn the_daily_summary_of_the_feeds_shows_its_text_and_link_as_they_are() {
    let test = person(true).await;
    let read = "Read them in Ratatoskr: https://ratatoskr.example/feeds";
    let mut raised: Value = serde_json::from_slice(&raised()).unwrap();
    raised["producer"] = json!("ratatoskr-platform");
    raised["correlation_id"] = json!("event:018f0000-0000-7000-8000-000000000603");
    let notification = raised["payload"].as_object_mut().unwrap();
    notification.remove("operation_ref");
    notification.remove("analysis_ref");
    notification.insert("class".into(), json!("watch_triggered"));
    notification.insert("title".into(), json!("New entries in your feeds"));
    notification.insert(
        "message".into(),
        json!(format!(
            "4 new entries came from 2 feeds: <b>*Two*</b> & co (3), One (1). {read}"
        )),
    );
    // A read of an operation or an analysis would be tried again instead of sent.
    let down = StatusCode::SERVICE_UNAVAILABLE;
    let reader = reader_with(down, down, json!({})).await;
    let delivery = Delivery {
        stream_sequence: Some(1),
        attempt: 1,
    };

    let bytes = raised.to_string().into_bytes();
    let disposition =
        process_delivery(&test.database, BOT, Some(&reader), delivery, &bytes, T0).await;

    assert_eq!(disposition, TransportDisposition::Ack);
    let sent = queued(&test).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["text"],
        json!(format!(
            "<b>New entries in your feeds</b>\n4 new entries came from 2 feeds: \
             &lt;b&gt;*Two*&lt;/b&gt; &amp; co (3), One (1). {read}"
        ))
    );
    assert_eq!(button(&sent[0]), None);
}

/// Channel Digests announces a scheduled digest: it belongs to no operation and names no analysis,
/// because its address is a page of the web client and not a document.
#[tokio::test]
async fn a_ready_digest_shows_its_text_and_link_as_they_are() {
    let test = person(true).await;
    let link = "https://web.test/digests/018f0000-0000-7000-8000-000000000501";
    let mut raised: Value = serde_json::from_slice(&raised()).unwrap();
    raised["producer"] = json!("ratatoskr-channel-digests");
    raised["correlation_id"] = json!("event:018f0000-0000-7000-8000-000000000603");
    let notification = raised["payload"].as_object_mut().unwrap();
    notification.remove("operation_ref");
    notification.remove("analysis_ref");
    notification.insert("title".into(), json!("Your channel digest is ready"));
    notification.insert("message".into(), json!(format!("Read it: {link}")));
    // A read of an analysis would be tried again instead of sent.
    let reader = reader(StatusCode::SERVICE_UNAVAILABLE).await;
    let delivery = Delivery {
        stream_sequence: Some(1),
        attempt: 1,
    };

    let bytes = raised.to_string().into_bytes();
    let disposition =
        process_delivery(&test.database, BOT, Some(&reader), delivery, &bytes, T0).await;

    assert_eq!(disposition, TransportDisposition::Ack);
    let sent = queued(&test).await;
    assert_eq!(sent.len(), 1);
    let shown = sent[0]["text"].as_str().unwrap();
    assert!(shown.starts_with("<b>Your channel digest is ready</b>"));
    assert!(shown.ends_with(&format!("Read it: {link}")), "{shown}");
    assert_eq!(button(&sent[0]), None);
    assert!(sent[0].get("reply_to_message_id").is_none(), "{}", sent[0]);
}

/// A class that the person switched off is not worth a read.
#[tokio::test]
async fn a_switched_off_class_sends_nothing() {
    let test = person(true).await;
    sqlx::query(
        "insert into telegram.notification_class_preferences
             (telegram_user_id, chat_id, class, enabled) values ($1, $1, 'analysis_ready', false)",
    )
    .bind(PERSON)
    .execute(test.pool())
    .await
    .unwrap();

    let disposition = deliver(&test, &reader(StatusCode::OK).await, 1).await;

    assert_eq!(disposition, TransportDisposition::Ack);
    assert_eq!(queued(&test).await, [] as [Value; 0]);
}
