//! The embedded `telegram` schema: applied fresh, idempotent, all-or-nothing.
//!
//! It replaces nothing and precedes every table: what is worth checking before any table exists is
//! the one branch everything later depends on. [`Database::apply_schema`] knows a database is up to
//! date by asking whether `telegram` exists, under an advisory lock. Get that wrong and the second
//! start of a process fails with `schema "telegram" already exists` — which is every restart, on
//! the one host there is.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use secrecy::SecretString;
use sqlx::Executor as _;
use sqlx::postgres::PgPoolOptions;
use telegram_core::DatabaseConfig;
use telegram_persistence::{Database, PersistenceError};

/// Where the disposable database is created.
///
/// The same variable and the same default the rest of the suite uses, so `docker compose up -d`
/// followed by `cargo test` needs no further setup.
#[expect(
    clippy::disallowed_methods,
    reason = "the workspace bans direct environment reads so that configuration has exactly one \
              loader. This is a test binary choosing where it may create and drop a database."
)]
fn admin_url() -> String {
    std::env::var("TELEGRAM_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://telegram:telegram@127.0.0.1:5432/telegram".to_owned())
}

/// A pool configuration for `url`, bounded the way a test is.
fn config(url: &str) -> DatabaseConfig {
    DatabaseConfig {
        url: SecretString::from(url.to_owned()),
        max_connections: 2,
        acquire_timeout_seconds: 5,
    }
}

/// Creates a uniquely named empty database and hands back `(url, name)`; the caller drops it.
///
/// The same three clauses `test_support` uses: template0 so no cluster-local objects come along,
/// ICU with the fixed locale CI and `compose.yaml` create their clusters with, UTF8 encoding.
async fn create_database() -> (String, String) {
    let admin = admin_url();
    let name = format!("telegram_schema_{}", uuid::Uuid::now_v7().simple());

    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&admin)
        .await
        .expect("the test database server must be reachable");
    // `name` is generated from a UUID above, so it cannot carry an injection; PostgreSQL has no
    // bind parameters for an identifier in DDL. That is the proof `AssertSqlSafe` asserts.
    pool.execute(sqlx::AssertSqlSafe(format!(
        r#"create database "{name}" template template0
           locale_provider icu icu_locale 'und-x-icu' encoding 'UTF8'"#
    )))
    .await
    .expect("a fresh database must be creatable");
    pool.close().await;

    let url = match admin.rsplit_once('/') {
        Some((prefix, _)) => format!("{prefix}/{name}"),
        None => format!("{admin}/{name}"),
    };
    (url, name)
}

/// Drops the named database, even when the test that created it failed halfway.
async fn drop_database(name: &str) {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&admin_url())
        .await
        .expect("the test database server must stay reachable");
    // `name` is the UUID-derived name `create_database` generated.
    pool.execute(sqlx::AssertSqlSafe(format!(
        r#"drop database if exists "{name}" with (force)"#
    )))
    .await
    .expect("cleanup must succeed");
    pool.close().await;
}

/// A fresh database receives the whole file in one application, and applying it again is a no-op:
/// the branch a restart takes, every time.
#[tokio::test]
async fn the_schema_applies_once_and_tolerates_being_applied_again() {
    let (url, name) = create_database().await;

    let database = Database::connect(&config(&url))
        .await
        .expect("a fresh database must be connectable");

    database
        .apply_schema()
        .await
        .expect("the first application succeeds");

    let present: Option<String> = sqlx::query_scalar("select to_regnamespace('telegram')::text")
        .fetch_one(database.pool())
        .await
        .expect("the catalogue is readable");
    assert_eq!(present.as_deref(), Some("telegram"));

    // The second application is what a concurrent or restarted process does. It must succeed and
    // change nothing: not re-run the file, not leave a second copy of anything.
    database
        .apply_schema()
        .await
        .expect("a second application is idempotent");

    let schemas: i64 = sqlx::query_scalar(
        "select count(*) from information_schema.schemata where schema_name = 'telegram'",
    )
    .fetch_one(database.pool())
    .await
    .expect("the catalogue is readable");
    assert_eq!(schemas, 1, "exactly one telegram schema exists");

    // And the round trip the readiness probe makes answers on the same pool.
    database.ping().await.expect("a live pool answers ping");

    database.close().await;
    drop_database(&name).await;
}

/// The single-`bigint` advisory-lock keys the other Ratatoskr services hold, as surveyed across the
/// fleet on 2026-12-03. All services share one database, so a service that holds one of these keys
/// must not stop this one from applying its schema.
const OTHER_SERVICES_LOCK_KEYS: [i64; 12] = [
    0x7261_7461_736b_7201,     // platform and chatgpt schema
    0x7261_7461_736b_7202,     // extractor schema
    0x7261_7461_736b_7203,     // github schema
    0x7261_7461_736b_7204,     // knowledge schema and threads relation
    0x7261_7461_736b_7205,     // instagram schema
    0x7261_7461_736b_7206,     // threads and claude schema
    0x7261_7461_7369_7401,     // sites schema
    0x7261_7461_6e6f_7401,     // notes schema
    0x7261_7461_7661_7501,     // vault schema
    0x7261_7461_7661_7504,     // vault mirror lifecycle
    0x596f_7574_7562_654d,     // extractor media budget
    6_941_023_317_588_530_517, // x schema
];

/// Another service that holds its own advisory-lock key does not block this schema application.
#[tokio::test]
async fn another_services_advisory_lock_does_not_block_the_schema() {
    let (url, name) = create_database().await;

    // A separate session in the same database holds every other service's key, the way a
    // neighbour's long `apply_schema` or claim would. Advisory locks are scoped to a database, so
    // the keys must be held in the one this test applies to.
    let neighbour = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("a fresh database must be connectable");
    let mut held = neighbour.acquire().await.expect("a connection is free");
    sqlx::query("select pg_advisory_lock(key) from unnest($1::bigint[]) as key")
        .bind(OTHER_SERVICES_LOCK_KEYS.as_slice())
        .execute(&mut *held)
        .await
        .expect("the neighbour takes its keys");

    let database = Database::connect(&config(&url))
        .await
        .expect("a fresh database must be connectable");
    let applied =
        tokio::time::timeout(std::time::Duration::from_secs(10), database.apply_schema()).await;

    database.close().await;
    drop(held);
    neighbour.close().await;
    drop_database(&name).await;

    applied
        .expect("apply_schema must not wait on another service's advisory-lock key")
        .expect("the schema applies");
}

/// An existing namespace without evidence for this binary's embedded definition is stale, not a
/// schema that startup may silently bless.
#[tokio::test]
async fn existing_schema_without_current_fingerprint_is_rejected() {
    let (url, name) = create_database().await;
    let database = Database::connect(&config(&url))
        .await
        .expect("a fresh database must be connectable");

    sqlx::query("create schema telegram")
        .execute(database.pool())
        .await
        .expect("the stale namespace fixture must be creatable");

    let result = database.apply_schema().await;

    database.close().await;
    drop_database(&name).await;

    assert!(
        matches!(result, Err(PersistenceError::SchemaMismatch)),
        "startup accepted an existing schema without current-definition evidence"
    );
}

/// Dispatcher verification must reject a database whose recorded definition differs from the
/// schema embedded in the running binary.
#[tokio::test]
async fn different_schema_fingerprint_is_rejected_by_verify() {
    let (url, name) = create_database().await;
    let database = Database::connect(&config(&url))
        .await
        .expect("a fresh database must be connectable");
    database
        .apply_schema()
        .await
        .expect("the current schema must apply before its evidence is corrupted");

    sqlx::query("update telegram.schema_fingerprint set sha256 = $1 where singleton = true")
        .bind([0_u8; 32].as_slice())
        .execute(database.pool())
        .await
        .expect("the mismatched fingerprint fixture must be writable");

    let result = database.verify_schema().await;

    database.close().await;
    drop_database(&name).await;

    assert!(
        matches!(result, Err(PersistenceError::SchemaMismatch)),
        "dispatcher verification accepted a different schema fingerprint"
    );
}

/// A database whose URL is wrong fails at CONNECT, with an error that carries no credential.
#[tokio::test]
async fn an_unreachable_database_fails_at_connect_without_leaking_the_url() {
    let error = Database::connect(&config("postgres://nobody:nope@127.0.0.1:5/nowhere"))
        .await
        .expect_err("nothing listens there");
    let rendered = format!("{error}");
    assert!(
        !rendered.contains("nope") && !rendered.contains("nowhere"),
        "the connect error echoed configuration: {rendered}",
    );
}

/// Notification delivery has explicit actor/chat authority, normalized preferences, and a
/// notification identity independent from the transport envelope id.
#[tokio::test]
async fn notification_schema_enforces_bindings_preferences_and_decision_uniqueness() {
    let (url, name) = create_database().await;
    let database = Database::connect(&config(&url))
        .await
        .expect("a fresh database must be connectable");
    database.apply_schema().await.expect("schema applies");

    for table in [
        "private_chat_bindings",
        "notification_preferences",
        "notification_class_preferences",
        "notification_decisions",
        "notification_transport_failures",
    ] {
        let present: bool =
            sqlx::query_scalar("select to_regclass(format('telegram.%s', $1)) is not null")
                .bind(table)
                .fetch_one(database.pool())
                .await
                .expect("catalog query");
        assert!(present, "telegram.{table} must exist");
    }

    sqlx::query(
        "insert into telegram.identities (telegram_user_id, internal_user_id)
         values (700100200, '018f65d8-25a1-7f59-aaf8-72941f37c031')",
    )
    .execute(database.pool())
    .await
    .expect("identity fixture");
    sqlx::query("insert into telegram.chats (chat_id, type) values (900700600, 'private')")
        .execute(database.pool())
        .await
        .expect("chat fixture");
    sqlx::query(
        "insert into telegram.private_chat_bindings
             (telegram_user_id, chat_id, bound_at)
         values (700100200, 900700600, to_timestamp(1800000000))",
    )
    .execute(database.pool())
    .await
    .expect("binding fixture");

    let equal_window = sqlx::query(
        "insert into telegram.notification_preferences
             (telegram_user_id, chat_id, quiet_start_minute, quiet_end_minute)
         values (700100200, 900700600, 120, 120)",
    )
    .execute(database.pool())
    .await;
    assert!(
        equal_window.is_err(),
        "equal quiet-hours endpoints are invalid"
    );

    sqlx::query(
        "insert into telegram.notification_preferences
             (telegram_user_id, chat_id, quiet_policy, quiet_start_minute, quiet_end_minute)
         values (700100200, 900700600, 'custom', 1320, 420)",
    )
    .execute(database.pool())
    .await
    .expect("wrapping quiet window is valid");

    let decision_id = uuid::Uuid::now_v7();
    let notification_id = uuid::Uuid::now_v7();
    sqlx::query(
        "insert into telegram.notification_decisions
             (id, notification_id, chat_id, class, outcome, decided_at)
         values ($1, $2, 900700600, 'operation_completed', 'enqueued',
                 to_timestamp(1800000000))",
    )
    .bind(decision_id)
    .bind(notification_id)
    .execute(database.pool())
    .await
    .expect("first decision");
    let duplicate = sqlx::query(
        "insert into telegram.notification_decisions
             (id, notification_id, chat_id, class, outcome, decided_at)
         values ($1, $2, 900700600, 'operation_completed', 'suppressed',
                 to_timestamp(1800000001))",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(notification_id)
    .execute(database.pool())
    .await;
    assert!(
        duplicate.is_err(),
        "(notification_id, chat_id) is the decision key"
    );

    database.close().await;
    drop_database(&name).await;
}
