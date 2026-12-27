//! The local effects of one capture update: all of them or none, and once.

#![allow(clippy::expect_used, clippy::panic, reason = "test assertions")]

use sha2::{Digest as _, Sha256};
use telegram_persistence::capture_projection::CaptureProjection;
use telegram_persistence::interaction_tokens::{
    NewOperationIntent, OperationIntentPayload, TokenScope,
};
use telegram_persistence::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind};
use telegram_persistence::test_support::TestDatabase;
use telegram_persistence::updates::{AdmittedUpdate, UpdateState};

const BOT: i64 = 700_100_200;
const OWNER: i64 = 900_700_601;
const T0: i64 = 1_800_000_000;

fn scope() -> TokenScope {
    TokenScope {
        bot_id: BOT,
        telegram_user_id: OWNER,
        chat_id: OWNER,
        message_id: None,
    }
}

fn operation_intent(operation_id: uuid::Uuid, expires_at: i64) -> NewOperationIntent {
    NewOperationIntent {
        scope: scope(),
        operation_id,
        payload: OperationIntentPayload {
            source_url: Some("https://example.test/article".to_owned()),
            metadata: None,
        },
        expires_at,
    }
}

fn acknowledgement(operation_id: uuid::Uuid) -> NewOutboundJob {
    let payload = MessagePayload::text("Capturing");
    let canonical = payload
        .canonical()
        .expect("the fixture payload is canonical");
    NewOutboundJob {
        bot_id: BOT,
        chat_id: OWNER,
        kind: OutboundJobKind::SendMessage,
        payload,
        content_hash: hex::encode(Sha256::digest(canonical.as_bytes())),
        operation_id: Some(operation_id),
        revision: None,
        correlation_id: Some(format!("operation:{operation_id}")),
        next_attempt_at: None,
    }
}

/// An update that a worker has claimed.
async fn claimed(test: &TestDatabase, update_id: i64) {
    let update = AdmittedUpdate {
        bot_id: BOT,
        update_id,
        kind: "message".to_owned(),
        payload: "{}".to_owned(),
    };
    test.database.record_update(&update).await.expect("update");
    test.database
        .settle_update(BOT, update_id, UpdateState::Processing)
        .await
        .expect("claim");
}

async fn record(
    test: &TestDatabase,
    update_id: i64,
    operation_id: uuid::Uuid,
    retry_of: Option<uuid::Uuid>,
) -> CaptureProjection {
    test.database
        .record_accepted_capture_projection(
            update_id,
            &operation_intent(operation_id, T0 + 60),
            &acknowledgement(operation_id),
            retry_of,
            T0,
        )
        .await
        .expect("the projection")
}

/// The state of the update, and the number of intents and of messages.
async fn effects(test: &TestDatabase, update_id: i64) -> (String, i64, i64) {
    sqlx::query_as(
        "select state, (select count(*) from telegram.interaction_tokens),
                (select count(*) from telegram.outbound_jobs)
         from telegram.updates where update_id = $1",
    )
    .bind(update_id)
    .fetch_one(test.pool())
    .await
    .expect("effects")
}

#[tokio::test]
async fn a_capture_is_recorded_once_and_settles_its_update() {
    let test = TestDatabase::create().await.expect("database");
    let operation_id = uuid::Uuid::now_v7();
    for update_id in [1, 2] {
        claimed(&test, update_id).await;
    }

    let first = record(&test, 1, operation_id, None).await;
    assert_eq!(first, CaptureProjection::Recorded);
    assert_eq!(effects(&test, 1).await, ("processed".to_owned(), 1, 1));

    let again = record(&test, 1, operation_id, None).await;
    assert_eq!(again, CaptureProjection::UpdateSettled);
    let other = record(&test, 2, operation_id, None).await;
    assert_eq!(other, CaptureProjection::AlreadyBound);
    assert_eq!(
        effects(&test, 2).await,
        ("processing".to_owned(), 1, 1),
        "the other update still has to be answered"
    );
    test.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_answer_is_queued_only_by_the_worker_that_settles_the_update() {
    let test = TestDatabase::create().await.expect("database");
    claimed(&test, 1).await;
    let answer = NewOutboundJob {
        operation_id: None,
        correlation_id: None,
        ..acknowledgement(uuid::Uuid::now_v7())
    };
    for _ in 0..2 {
        test.database
            .settle_update_with_answer(BOT, 1, Some(&answer), None, T0)
            .await
            .expect("the answer");
        assert_eq!(effects(&test, 1).await, ("processed".to_owned(), 0, 1));
    }
    test.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_latest_attempt_ends_the_chain_of_this_chat() {
    let test = TestDatabase::create().await.expect("database");
    let [first, second, third, elsewhere] = std::array::from_fn(|_| uuid::Uuid::now_v7());
    for (update_id, operation_id, retry_of) in [
        (1, first, None),
        (2, second, Some(first)),
        (3, third, Some(second)),
    ] {
        claimed(&test, update_id).await;
        record(&test, update_id, operation_id, retry_of).await;
    }
    sqlx::query(
        "insert into telegram.message_bindings (id, bot_id, operation_id, chat_id, retry_of)
         values ($1, $2, $1, $3, $4)",
    )
    .bind(elsewhere)
    .bind(BOT)
    .bind(OWNER + 1)
    .bind(third)
    .execute(test.pool())
    .await
    .expect("another chat");

    for start in [first, second, third] {
        let latest = test
            .database
            .latest_capture_attempt(start, OWNER)
            .await
            .expect("the latest attempt");
        assert_eq!(latest, third);
    }
    test.cleanup().await.expect("cleanup");
}
