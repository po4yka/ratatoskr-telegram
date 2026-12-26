//! Worker-owned cleanup scheduling.

#![allow(clippy::expect_used, clippy::panic, reason = "test assertions")]

use ratatoskr_telegram_webhook::intake;
use telegram_persistence::dialogues::{
    DialogueLifecycle, DialogueScope, GitHubRepositoryDialogue, NewGitHubDialogue,
};
use telegram_persistence::test_support::TestDatabase;

#[path = "support/worker.rs"]
mod worker_support;
use worker_support::never_stopped;

const BOT: i64 = 42;
const OWNER: i64 = 900_700_601;
// `run_interaction_cleanup` has no injectable clock; it reads the real wall clock. A fixture
// already expired at this fixed, permanently-past instant stays expired at any real time this
// suite will ever run, so the test never has to read the wall clock itself.
const T0: i64 = 1_600_000_000;

fn scope() -> DialogueScope {
    DialogueScope {
        bot_id: BOT,
        telegram_user_id: OWNER,
        chat_id: OWNER,
    }
}

fn payload() -> GitHubRepositoryDialogue {
    serde_json::from_value(serde_json::json!({
        "target": {
            "github_repository_numeric_id": 42,
            "repository_full_name": "owner/repository",
            "canonical_url": "https://github.com/owner/repository"
        },
        "account_ref": "github-account:018f0000-0000-7000-8000-000000000604"
    }))
    .expect("closed dialogue payload")
}

#[tokio::test]
async fn worker_runs_cleanup_on_startup() {
    let test = TestDatabase::create().await.expect("database");
    let dialogue_id = test
        .database
        .create_github_dialogue(
            &NewGitHubDialogue {
                scope: scope(),
                payload: payload(),
                expires_at: T0 - 1,
            },
            T0 - 10,
        )
        .await
        .expect("stale dialogue");
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    drop(sender);

    intake::run_worker(test.database.clone(), receiver, None, never_stopped()).await;

    let dialogue = test
        .database
        .find_github_dialogue(dialogue_id, scope())
        .await
        .expect("dialogue read")
        .expect("expired dialogue retained");
    assert_eq!(dialogue.lifecycle, DialogueLifecycle::Expired);
    assert_eq!(dialogue.version, 1);
}

/// Seven days after its end a message is only a row without content.
#[tokio::test]
async fn worker_empties_messages_that_ended_a_week_ago() {
    let test = TestDatabase::create().await.expect("database");
    for (chat, days) in [(1_i64, 6), (2, 8)] {
        sqlx::query(
            "insert into telegram.outbound_jobs
                 (id, bot_id, chat_id, kind, payload, content_hash, state, updated_at)
             values ($1, $2, $3, 'send_message', '{\"text\": \"private\"}', 'hash', 'sent',
                     now() - make_interval(days => $4))",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(BOT)
        .bind(chat)
        .bind(days)
        .execute(test.pool())
        .await
        .expect("job");
    }
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    drop(sender);

    intake::run_worker(test.database.clone(), receiver, None, never_stopped()).await;

    let left: Vec<String> =
        sqlx::query_scalar("select payload::text from telegram.outbound_jobs order by chat_id")
            .fetch_all(test.pool())
            .await
            .expect("payloads");
    assert_eq!(left, ["{\"text\": \"private\"}", "{}"]);
}
