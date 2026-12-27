//! Generalized dialogue and opaque interaction-token schema.

#![allow(clippy::expect_used, clippy::panic, reason = "test assertions")]

use telegram_persistence::test_support::TestDatabase;

#[tokio::test]
async fn fresh_schema_contains_generalized_dialogue_and_token_authority() {
    let test = TestDatabase::create().await.expect("database");

    let tables: Vec<String> = sqlx::query_scalar(
        "select table_name
         from information_schema.tables
         where table_schema = 'telegram'
           and table_name in ('dialog_states', 'interaction_tokens')
         order by table_name",
    )
    .fetch_all(test.pool())
    .await
    .expect("schema catalogue");
    assert_eq!(
        tables,
        ["dialog_states", "interaction_tokens"],
        "the current schema must expose both generalized interaction tables",
    );

    let dialogue_columns: Vec<String> = sqlx::query_scalar(
        "select column_name
         from information_schema.columns
         where table_schema = 'telegram' and table_name = 'dialog_states'",
    )
    .fetch_all(test.pool())
    .await
    .expect("dialogue columns");
    for required in [
        "id",
        "kind",
        "bot_id",
        "telegram_user_id",
        "chat_id",
        "expected_message_id",
        "step",
        "version",
        "lifecycle",
        "payload",
        "expires_at",
        "terminal_at",
    ] {
        assert!(dialogue_columns.iter().any(|column| column == required));
    }

    let token_columns: Vec<String> = sqlx::query_scalar(
        "select column_name
         from information_schema.columns
         where table_schema = 'telegram' and table_name = 'interaction_tokens'",
    )
    .fetch_all(test.pool())
    .await
    .expect("token columns");
    for required in [
        "token",
        "surface",
        "action",
        "bot_id",
        "telegram_user_id",
        "chat_id",
        "expected_message_id",
        "dialogue_id",
        "expected_dialogue_version",
        "operation_id",
        "payload",
        "expires_at",
        "consumed_at",
        "consumed_by_user",
    ] {
        assert!(token_columns.iter().any(|column| column == required));
    }

    let constrained: i64 = sqlx::query_scalar(
        "select count(*)
         from pg_constraint c
         join pg_class t on t.oid = c.conrelid
         join pg_namespace n on n.oid = t.relnamespace
         where n.nspname = 'telegram'
           and t.relname in ('dialog_states', 'interaction_tokens')
           and c.contype in ('c', 'f', 'p')",
    )
    .fetch_one(test.pool())
    .await
    .expect("interaction constraints");
    assert!(
        constrained >= 12,
        "scope, vocabulary, version, expiry, linkage, and consumption must be constrained",
    );
}

#[tokio::test]
async fn legacy_item_specific_interaction_tables_are_absent() {
    let test = TestDatabase::create().await.expect("database");
    let legacy: Vec<String> = sqlx::query_scalar(
        "select table_name from information_schema.tables
         where table_schema = 'telegram'
           and table_name in ('callback_flows', 'callback_tokens', 'interaction_intents')
         order by table_name",
    )
    .fetch_all(test.pool())
    .await
    .expect("schema catalogue");
    assert!(
        legacy.is_empty(),
        "superseded interaction tables remain: {legacy:?}"
    );
}

#[tokio::test]
async fn library_read_tokens_have_action_specific_command_scope() {
    let test = TestDatabase::create().await.expect("database");
    let internal_user = uuid::Uuid::now_v7();
    let analysis = uuid::Uuid::now_v7();
    let operation = uuid::Uuid::now_v7();

    sqlx::query(
        "insert into telegram.interaction_tokens
         (token, surface, action, bot_id, telegram_user_id, internal_user_id, chat_id,
          analysis_id, created_at, expires_at)
         values ($1, 'command', 'library_read', 7, 11, $2, 11, $3,
                 to_timestamp(100), to_timestamp(1000))",
    )
    .bind("A".repeat(64))
    .bind(internal_user)
    .bind(analysis)
    .execute(test.pool())
    .await
    .expect("a command-scoped library read token");

    let invalid = [
        sqlx::query(
            "insert into telegram.interaction_tokens
             (token, surface, action, bot_id, telegram_user_id, chat_id, analysis_id,
              created_at, expires_at)
             values ($1, 'command', 'library_read', 7, 11, 11, $2,
                     to_timestamp(100), to_timestamp(1000))",
        )
        .bind("B".repeat(64))
        .bind(analysis)
        .execute(test.pool())
        .await,
        sqlx::query(
            "insert into telegram.interaction_tokens
             (token, surface, action, bot_id, telegram_user_id, internal_user_id, chat_id,
              analysis_id, operation_id, created_at, expires_at)
             values ($1, 'command', 'library_read', 7, 11, $2, 11, $3, $4,
                     to_timestamp(100), to_timestamp(1000))",
        )
        .bind("C".repeat(64))
        .bind(internal_user)
        .bind(analysis)
        .bind(operation)
        .execute(test.pool())
        .await,
        sqlx::query(
            "insert into telegram.interaction_tokens
             (token, surface, action, bot_id, telegram_user_id, internal_user_id, chat_id,
              expected_message_id, analysis_id, created_at, expires_at)
             values ($1, 'command', 'library_read', 7, 11, $2, 11, 99, $3,
                     to_timestamp(100), to_timestamp(1000))",
        )
        .bind("D".repeat(64))
        .bind(internal_user)
        .bind(analysis)
        .execute(test.pool())
        .await,
    ];
    assert!(
        invalid.iter().all(Result::is_err),
        "every forbidden payload combination must be constrained"
    );
}

#[tokio::test]
async fn a_button_of_an_item_names_the_capture_and_the_analysis_only() {
    let test = TestDatabase::create().await.expect("a test database");
    let id = uuid::Uuid::now_v7();
    let insert = |token: &'static str, action: &'static str, operation, analysis, user| {
        sqlx::query(
            "insert into telegram.interaction_tokens
             (token, surface, action, bot_id, telegram_user_id, chat_id, operation_id, analysis_id,
              internal_user_id, created_at, expires_at)
             values ($1, 'callback', $2, 7, 11, 11, $3, $4, $5,
                     to_timestamp(100), to_timestamp(1000))",
        )
        .bind(token.repeat(64))
        .bind(action)
        .bind(operation)
        .bind(analysis)
        .bind(user)
        .execute(test.pool())
    };
    for (token, action) in [
        ("A", "item_repeat"),
        ("B", "item_delete"),
        ("C", "item_delete_confirm"),
        ("D", "item_keep"),
    ] {
        let stored = insert(token, action, Some(id), Some(id), None).await;
        stored.expect("a button of an item");
    }
    for (action, operation, analysis, user) in [
        ("item_keep", None, Some(id), None),
        ("item_keep", Some(id), None, None),
        ("item_keep", Some(id), Some(id), Some(id)),
        // A message that is shown again gets the button that is there.
        ("item_repeat", Some(id), Some(id), None),
    ] {
        let stored = insert("E", action, operation, analysis, user).await;
        assert!(
            stored.is_err(),
            "{action} {operation:?} {analysis:?} {user:?}"
        );
    }
}
