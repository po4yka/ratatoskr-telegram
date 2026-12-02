//! Per-chat claim order: a job waiting in `retry_wait` keeps its place at the head of its chat and
//! delivery class, and concurrent claims never take two jobs of one chat. Each test runs against
//! its own disposable database.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use telegram_persistence::outbound_jobs::{
    DeliveryOutcome, MessagePayload, NewOutboundJob, OutboundJobKind,
};
use telegram_persistence::test_support::TestDatabase;

/// A fixed synthetic instant: whole seconds since the Unix epoch, never read from a wall clock.
const T0: i64 = 1_800_000_000;
const BOT: i64 = 700_100_200;
const CHAT_A: i64 = 100;
const MAX_ATTEMPTS: i32 = 5;

/// A direct send job for `chat_id`, due at the enqueue instant.
fn send_job(chat_id: i64, body: &str) -> NewOutboundJob {
    NewOutboundJob {
        bot_id: BOT,
        chat_id,
        kind: OutboundJobKind::SendMessage,
        payload: MessagePayload::text(body),
        content_hash: format!("hash-{body}"),
        operation_id: None,
        revision: None,
        correlation_id: None,
        next_attempt_at: None,
    }
}

/// A1 fails transiently and waits in `retry_wait` until `T0 + 60`. A2 is due the whole time, but
/// chat A must not be claimable until A1's backoff ends, and then A1 goes before A2.
#[tokio::test]
async fn claim_holds_a_chat_behind_its_retrying_head() {
    let test = TestDatabase::create().await.expect("disposable database");
    let db = &test.database;
    let a1 = db
        .enqueue_outbound_job(&send_job(CHAT_A, "a1"), T0)
        .await
        .expect("enqueue a1");
    let a2 = db
        .enqueue_outbound_job(&send_job(CHAT_A, "a2"), T0)
        .await
        .expect("enqueue a2");

    let first = db
        .claim_due_outbound_job(T0, 30)
        .await
        .expect("the first claim")
        .expect("chat A's head");
    assert_eq!(first.id, a1);
    db.settle_outbound_job(
        a1,
        first.attempts,
        T0,
        MAX_ATTEMPTS,
        &DeliveryOutcome::RetryWithBackoff { delay_secs: 60 },
    )
    .await
    .expect("the retry settlement of a1");

    let during_backoff = db
        .claim_due_outbound_job(T0 + 1, 30)
        .await
        .expect("the claim during a1's backoff");
    assert_eq!(
        during_backoff.map(|job| job.id),
        None,
        "a2 must not overtake a1 while a1 waits to retry"
    );

    let after_backoff = db
        .claim_due_outbound_job(T0 + 60, 30)
        .await
        .expect("the claim after a1's backoff")
        .expect("a1 again");
    assert_eq!(after_backoff.id, a1, "a1 must keep its place");
    db.settle_outbound_job(
        a1,
        after_backoff.attempts,
        T0 + 60,
        MAX_ATTEMPTS,
        &DeliveryOutcome::Sent,
    )
    .await
    .expect("the settlement of a1");

    let tail = db
        .claim_due_outbound_job(T0 + 61, 30)
        .await
        .expect("the claim after a1 settled")
        .expect("a2");
    assert_eq!(tail.id, a2, "a2 follows once a1 settled");

    test.cleanup().await.expect("cleanup");
}

/// A `ready` job scheduled in the future has not entered delivery: a later due job of the same
/// chat and class is claimed first.
#[tokio::test]
async fn future_ready_job_does_not_block_a_later_due_job() {
    let test = TestDatabase::create().await.expect("disposable database");
    let db = &test.database;
    db.enqueue_outbound_job(
        &NewOutboundJob {
            next_attempt_at: Some(T0 + 60),
            ..send_job(CHAT_A, "scheduled")
        },
        T0,
    )
    .await
    .expect("enqueue the scheduled job");
    let due = db
        .enqueue_outbound_job(&send_job(CHAT_A, "due"), T0)
        .await
        .expect("enqueue the due job");

    let claimed = db
        .claim_due_outbound_job(T0, 30)
        .await
        .expect("the claim")
        .expect("the due job");
    assert_eq!(claimed.id, due, "a future ready job must block nothing");

    test.cleanup().await.expect("cleanup");
}

/// A retrying head that is superseded frees its chat. An edit of revision 1 waits to retry and
/// holds back a later send; revision 2 of the same operation supersedes it, and the send becomes
/// the head.
#[tokio::test]
async fn superseded_head_frees_its_chat() {
    let test = TestDatabase::create().await.expect("disposable database");
    let db = &test.database;
    let operation = uuid::Uuid::now_v7();
    let edit = |revision: i64| NewOutboundJob {
        kind: OutboundJobKind::EditMessageText,
        operation_id: Some(operation),
        revision: Some(revision),
        ..send_job(CHAT_A, &format!("render {revision}"))
    };
    let revision_1 = db
        .enqueue_outbound_job(&edit(1), T0)
        .await
        .expect("enqueue revision 1");
    let claimed = db
        .claim_due_outbound_job(T0, 30)
        .await
        .expect("the claim")
        .expect("revision 1");
    assert_eq!(claimed.id, revision_1);
    db.settle_outbound_job(
        revision_1,
        claimed.attempts,
        T0,
        MAX_ATTEMPTS,
        &DeliveryOutcome::RetryWithBackoff { delay_secs: 60 },
    )
    .await
    .expect("the retry settlement of revision 1");
    let send = db
        .enqueue_outbound_job(&send_job(CHAT_A, "send"), T0)
        .await
        .expect("enqueue the send");
    let blocked = db
        .claim_due_outbound_job(T0 + 1, 30)
        .await
        .expect("the blocked claim");
    assert_eq!(
        blocked.map(|job| job.id),
        None,
        "revision 1 still holds the chat"
    );
    db.enqueue_outbound_job(&edit(2), T0 + 2)
        .await
        .expect("enqueue revision 2");
    let freed = db
        .claim_due_outbound_job(T0 + 2, 30)
        .await
        .expect("the claim after supersession")
        .expect("the send");
    assert_eq!(freed.id, send, "a superseded head must free its chat");

    test.cleanup().await.expect("cleanup");
}

/// A retrying head that reaches the attempt bound dead-letters and frees its chat.
#[tokio::test]
async fn dead_lettered_head_frees_its_chat() {
    let test = TestDatabase::create().await.expect("disposable database");
    let db = &test.database;
    let head = db
        .enqueue_outbound_job(&send_job(CHAT_A, "head"), T0)
        .await
        .expect("enqueue the head");
    let tail = db
        .enqueue_outbound_job(&send_job(CHAT_A, "tail"), T0)
        .await
        .expect("enqueue the tail");
    for (now, expected_state) in [(T0, "retry_wait"), (T0 + 60, "failed_permanent")] {
        let claimed = db
            .claim_due_outbound_job(now, 30)
            .await
            .expect("the head claim")
            .expect("the head");
        assert_eq!(claimed.id, head);
        db.settle_outbound_job(
            head,
            claimed.attempts,
            now,
            2,
            &DeliveryOutcome::RetryWithBackoff { delay_secs: 60 },
        )
        .await
        .expect("the retry settlement of the head");
        let state: String =
            sqlx::query_scalar("select state from telegram.outbound_jobs where id = $1")
                .bind(head)
                .fetch_one(test.pool())
                .await
                .expect("the head row");
        assert_eq!(state, expected_state);
    }
    let after_dead_letter = db
        .claim_due_outbound_job(T0 + 61, 30)
        .await
        .expect("the claim after the dead letter")
        .expect("the tail");
    assert_eq!(
        after_dead_letter.id, tail,
        "a dead-lettered head must free its chat"
    );

    test.cleanup().await.expect("cleanup");
}

/// Two claims race on one chat that has three due jobs, and nothing settles. One job in flight per
/// chat means the pair returns exactly one job. Each round uses a fresh chat; earlier rounds stay
/// `sending` on a long lease and are never candidates again.
///
/// The defect this pins is a timing window, so the test repeats the race. Before the fix, a claim
/// whose statement snapshot predates the other claim's commit missed that chat's `sending` row and
/// took the chat's second job.
#[tokio::test]
async fn concurrent_claims_never_take_two_jobs_of_one_chat() {
    const ROUNDS: i64 = 200;
    let test = TestDatabase::create().await.expect("disposable database");
    let db = &test.database;
    let mut doubled = Vec::new();
    for round in 0..ROUNDS {
        let chat = 10_000 + round;
        for body in ["first", "second", "third"] {
            db.enqueue_outbound_job(&send_job(chat, body), T0)
                .await
                .expect("enqueue");
        }
        let (left, right) = tokio::join!(
            db.claim_due_outbound_job(T0, 3600),
            db.claim_due_outbound_job(T0, 3600),
        );
        let claimed = [left.expect("left claim"), right.expect("right claim")]
            .into_iter()
            .flatten()
            .filter(|job| job.chat_id == chat)
            .count();
        if claimed != 1 {
            doubled.push((round, claimed));
        }
    }
    assert!(
        doubled.is_empty(),
        "each round must claim exactly one job of its chat; (round, claimed): {doubled:?}"
    );

    test.cleanup().await.expect("cleanup");
}

/// The block holds only within one delivery class: a notification waiting to retry does not hold
/// back a later direct response of the same chat.
#[tokio::test]
async fn retrying_notification_does_not_hold_back_a_direct_response() {
    let test = TestDatabase::create().await.expect("disposable database");
    let db = &test.database;
    sqlx::query(
        "insert into telegram.outbound_jobs
             (id, bot_id, chat_id, kind, payload, content_hash, delivery_class,
              notification_id, notification_created_at, next_attempt_at, created_at, updated_at)
         values ($1, $2, $3, 'send_message', '{\"text\":\"notification\"}', 'n',
                 'notification', $4, to_timestamp($5), to_timestamp($5), to_timestamp($5),
                 to_timestamp($5))",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(BOT)
    .bind(CHAT_A)
    .bind(uuid::Uuid::now_v7())
    .bind(T0)
    .execute(test.pool())
    .await
    .expect("notification job");

    let notification = db
        .claim_due_outbound_job(T0, 30)
        .await
        .expect("the notification claim")
        .expect("the notification");
    assert_eq!(notification.payload.text, "notification");
    db.settle_outbound_job(
        notification.id,
        notification.attempts,
        T0,
        MAX_ATTEMPTS,
        &DeliveryOutcome::RetryWithBackoff { delay_secs: 60 },
    )
    .await
    .expect("the retry settlement of the notification");

    db.enqueue_outbound_job(&send_job(CHAT_A, "direct"), T0 + 1)
        .await
        .expect("enqueue the direct response");
    let direct = db
        .claim_due_outbound_job(T0 + 1, 30)
        .await
        .expect("the direct claim")
        .expect("the direct response");
    assert_eq!(
        direct.payload.text, "direct",
        "a retrying notification must not hold back a direct response"
    );

    test.cleanup().await.expect("cleanup");
}
