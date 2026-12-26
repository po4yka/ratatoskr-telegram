//! A question to the library waits in its message binding: written once with the update, listed until
//! it has its answer.

#![allow(clippy::expect_used, clippy::unwrap_used, reason = "test assertions")]

use telegram_persistence::outbound_jobs::MessagePayload;
use telegram_persistence::questions::{NewQuestion, OpenQuestion};
use telegram_persistence::test_support::TestDatabase;
use telegram_persistence::updates::{AdmittedUpdate, UpdateState};
use uuid::Uuid;

const BOT: i64 = 700_100_200;
const OWNER: i64 = 900_700_601;
const T0: i64 = 1_800_000_000;
const QUESTION: Uuid = Uuid::from_u128(0x018f_0000_0000_5000_8000_0000_0000_0501);

async fn database() -> TestDatabase {
    let test = TestDatabase::create().await.expect("disposable database");
    sqlx::query(
        "insert into telegram.identities (telegram_user_id, access_state) values ($1, 'enabled')",
    )
    .bind(OWNER)
    .execute(test.pool())
    .await
    .unwrap();
    test.database.ensure_chat(OWNER).await.unwrap();
    test.database.bind_private_chat(OWNER, OWNER).await.unwrap();
    test
}

async fn claimed(test: &TestDatabase, update_id: i64) {
    test.database
        .record_update(&AdmittedUpdate {
            bot_id: BOT,
            update_id,
            kind: "message".to_owned(),
            payload: "{}".to_owned(),
        })
        .await
        .unwrap();
    test.database
        .settle_update(BOT, update_id, UpdateState::Processing)
        .await
        .unwrap();
}

async fn record(test: &TestDatabase, update_id: i64) {
    test.database
        .record_question(
            update_id,
            NewQuestion {
                bot_id: BOT,
                chat_id: OWNER,
                question_id: QUESTION,
            },
            MessagePayload::text("Looking"),
            T0,
        )
        .await
        .unwrap();
}

async fn jobs(test: &TestDatabase) -> Vec<(String, String, Option<Uuid>, Option<i64>)> {
    sqlx::query_as(
        "select kind, payload->>'text', operation_id, revision
         from telegram.outbound_jobs order by created_at, id",
    )
    .fetch_all(test.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_question_waits_with_one_message_until_its_answer() {
    let test = database().await;
    claimed(&test, 1).await;

    record(&test, 1).await;
    // A worker that lost the update to another one adds nothing.
    record(&test, 1).await;

    let open = OpenQuestion {
        question_id: QUESTION,
        bot_id: BOT,
        chat_id: OWNER,
        telegram_user_id: OWNER,
        asked_at: T0,
    };
    assert_eq!(test.database.open_questions().await.unwrap(), [open]);

    let answer = MessagePayload::text("Answer");
    assert!(
        test.database
            .finish_question(&open, &answer, T0 + 9)
            .await
            .unwrap()
    );
    assert!(
        !test
            .database
            .finish_question(&open, &answer, T0 + 9)
            .await
            .unwrap()
    );

    assert_eq!(test.database.open_questions().await.unwrap(), []);
    assert_eq!(
        jobs(&test).await,
        [
            (
                "send_message".to_owned(),
                "Looking".to_owned(),
                Some(QUESTION),
                None
            ),
            (
                "edit_message_text".to_owned(),
                "Answer".to_owned(),
                Some(QUESTION),
                Some(1)
            ),
        ]
    );
}

/// Access is checked for the answer again: a person who lost it gets none until it is given back.
#[tokio::test]
async fn a_question_of_a_disabled_person_is_not_followed() {
    let test = database().await;
    claimed(&test, 1).await;
    record(&test, 1).await;

    for (off, on) in [
        (
            "update telegram.identities set access_state = 'disabled'",
            "update telegram.identities set access_state = 'enabled'",
        ),
        (
            "update telegram.chats set access_state = 'disabled'",
            "update telegram.chats set access_state = 'enabled'",
        ),
    ] {
        sqlx::query(off).execute(test.pool()).await.unwrap();
        assert_eq!(test.database.open_questions().await.unwrap(), []);
        sqlx::query(on).execute(test.pool()).await.unwrap();
        assert_eq!(test.database.open_questions().await.unwrap().len(), 1);
    }
}
