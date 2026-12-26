//! What stays of a message after its end: the row, without the content.

#![allow(clippy::expect_used, clippy::panic, reason = "test assertions")]

use std::process::{Command, Output};

use telegram_persistence::test_support::TestDatabase;
use uuid::Uuid;

const T0: i64 = 1_800_000_000;
const CONTENT: &str = r#"{"text": "private"}"#;

async fn job(test: &TestDatabase, chat: i64, state: &str, changed_at: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into telegram.outbound_jobs
             (id, bot_id, chat_id, kind, payload, content_hash, state, next_attempt_at,
              lease_expires_at, updated_at)
         values ($1, 42, $2, 'send_message', $3::jsonb, 'hash', $4, to_timestamp($5),
                 case when $4 = 'sending' then to_timestamp($5 + 1000000) end, to_timestamp($5))",
    )
    .bind(id)
    .bind(chat)
    .bind(CONTENT)
    .bind(state)
    .bind(changed_at)
    .execute(test.pool())
    .await
    .expect("job");
    id
}

async fn content(test: &TestDatabase, id: Uuid) -> String {
    sqlx::query_scalar("select payload::text from telegram.outbound_jobs where id = $1")
        .bind(id)
        .fetch_one(test.pool())
        .await
        .expect("payload")
}

#[tokio::test]
async fn only_finished_messages_lose_their_content_and_none_is_sent_again() {
    let test = TestDatabase::create().await.expect("database");
    let finished = [
        "sent",
        "superseded",
        "failed_permanent",
        "outcome_unknown",
        "cancelled",
    ];
    let open = ["planned", "ready", "retry_wait", "sending"];
    let mut emptied = Vec::new();
    for (chat, state) in (1..).zip(finished) {
        emptied.push(job(&test, chat, state, T0 - 1).await);
    }
    let mut kept = vec![job(&test, 10, "sent", T0).await];
    for (chat, state) in (20..).zip(open) {
        kept.push(job(&test, chat, state, T0 - 1).await);
    }

    let count = test.database.empty_finished_messages(T0, 100).await;

    assert_eq!(count.expect("cleanup"), 5);
    for id in &emptied {
        assert_eq!(content(&test, *id).await, "{}");
    }
    for id in &kept {
        assert_eq!(content(&test, *id).await, CONTENT);
    }
    let again = test.database.empty_finished_messages(T0, 100).await;
    assert_eq!(again.expect("second pass"), 0, "an empty row is no work");

    // Only the ready and the waiting job, and the send whose lease ended is quarantined.
    let much_later = T0 + 10_000_000;
    let mut claimed = Vec::new();
    while let Some(job) = test
        .database
        .claim_due_outbound_job(much_later, 60)
        .await
        .expect("claim")
    {
        claimed.push(job.id);
    }
    claimed.sort_unstable();
    assert_eq!(claimed, [kept[2], kept[3]]);
}

#[tokio::test]
async fn one_pass_is_bounded_and_takes_the_oldest_first() {
    let test = TestDatabase::create().await.expect("database");
    let newer = job(&test, 1, "sent", T0 - 10).await;
    let older = job(&test, 2, "sent", T0 - 20).await;

    let count = test.database.empty_finished_messages(T0, 1).await;

    assert_eq!(count.expect("cleanup"), 1);
    assert_eq!(content(&test, older).await, "{}");
    assert_eq!(content(&test, newer).await, CONTENT);
}

/// Run the script of the operator as `deploy/bin/telegram-ops recover-unknown-send` does.
fn recover(test: &TestDatabase, id: Uuid) -> Output {
    Command::new("psql")
        .arg(test.url())
        .args(["--no-psqlrc", "--set=ON_ERROR_STOP=1", "--tuples-only"])
        .arg(format!("--set=job_id={id}"))
        .arg("--set=expected_state=outcome_unknown")
        .arg(concat!(
            "--file=",
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/sql/recover-unknown-send.sql"
        ))
        .output()
        .expect("psql runs")
}

#[tokio::test]
async fn an_unknown_send_can_be_recovered_until_its_content_is_gone() {
    let test = TestDatabase::create().await.expect("database");
    let unknown = job(&test, 1, "outcome_unknown", T0 - 1).await;

    let output = recover(&test, unknown);
    assert!(output.status.success(), "{output:?}");
    let copy: String = sqlx::query_scalar(
        "select payload::text from telegram.outbound_jobs where recovery_of = $1",
    )
    .bind(unknown)
    .fetch_one(test.pool())
    .await
    .expect("recovery job");
    assert_eq!(copy, CONTENT);

    let emptied = job(&test, 2, "outcome_unknown", T0 - 1).await;
    test.database
        .empty_finished_messages(T0, 100)
        .await
        .expect("cleanup");
    let output = recover(&test, emptied);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("content was removed"), "{message}");
    let recovered: i64 =
        sqlx::query_scalar("select count(*) from telegram.outbound_jobs where recovery_of = $1")
            .bind(emptied)
            .fetch_one(test.pool())
            .await
            .expect("count");
    assert_eq!(recovered, 0);
}

/// A refusal is a failure of the command, so an operator or a script notices it.
#[tokio::test]
async fn a_job_that_is_no_unknown_send_is_refused_and_stays() {
    let test = TestDatabase::create().await.expect("database");
    let sent = job(&test, 1, "sent", T0).await;
    let edit = job(&test, 2, "outcome_unknown", T0).await;
    sqlx::query("update telegram.outbound_jobs set kind = 'edit_message_text' where id = $1")
        .bind(edit)
        .execute(test.pool())
        .await
        .expect("an edit");
    let rows = "select string_agg(job::text, ';' order by id) from telegram.outbound_jobs job";
    let before: String = sqlx::query_scalar(rows)
        .fetch_one(test.pool())
        .await
        .expect("rows");

    for id in [sent, edit, Uuid::now_v7()] {
        let output = recover(&test, id);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains("no longer matches"), "{message}");
    }

    let after: String = sqlx::query_scalar(rows)
        .fetch_one(test.pool())
        .await
        .expect("rows");
    assert_eq!(after, before);
}
