//! The dispatcher's notification connection against a broker that enforces its own NATS stanza
//! (XR-021 CONTRACTS.md section R3-01).
//!
//! The broker is a real `nats-server` whose only service user is the stanza of
//! `deploy/nats/identity.conf`, so a reply subject outside `_INBOX_telegram.>` is never delivered
//! to the dispatcher. `nats-server` must be on `PATH`; a missing binary fails the test.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

#[path = "common/broker.rs"]
mod broker;

use std::time::Duration;

use async_nats::jetstream;
use broker::{connect_admin, start_broker, write_seed};
use telegram_core::RuntimeRole;

#[tokio::test]
async fn the_notification_consumer_completes_jetstream_requests_under_its_inbox_prefix() {
    let telegram = nkeys::KeyPair::new_user();
    let admin = nkeys::KeyPair::new_user();
    let admin_seed = admin.seed().expect("admin seed");
    let broker = start_broker(&telegram.public_key(), &admin.public_key());
    let seeds = tempfile::tempdir().expect("seed directory");
    let telegram_seed = write_seed(
        seeds.path(),
        "telegram.nkey",
        &telegram.seed().expect("telegram seed"),
    );

    let mut config =
        telegram_core::TelegramConfig::defaults(RuntimeRole::Dispatcher).notification_bus;
    config.endpoint = broker.url.parse().expect("broker URL");
    config.credentials_file = Some(telegram_seed);

    // Edge's part: create the stream and the fixed durable, then publish one fact.
    let admin_client = connect_admin(&broker.url, &admin_seed).await;
    let context = jetstream::new(admin_client);
    let stream = context
        .create_stream(jetstream::stream::Config {
            name: config.stream.clone(),
            subjects: vec!["evt.>".to_owned()],
            ..jetstream::stream::Config::default()
        })
        .await
        .expect("fixture stream");
    stream
        .create_consumer(jetstream::consumer::pull::Config {
            durable_name: Some(config.durable.clone()),
            filter_subject: config.subject.clone(),
            ack_policy: jetstream::consumer::AckPolicy::Explicit,
            ack_wait: Duration::from_secs(config.ack_wait_seconds),
            ..jetstream::consumer::pull::Config::default()
        })
        .await
        .expect("fixture durable");
    context
        .publish(config.subject.clone(), "one fact".into())
        .await
        .expect("publish")
        .await
        .expect("stream acknowledgment");

    // The dispatcher's part, through its real connection function.
    let consumer = tokio::time::timeout(
        Duration::from_secs(20),
        ratatoskr_telegram_dispatcher::notifications::open_preprovisioned_consumer(&config),
    )
    .await
    .expect("the consumer lookup must not hang")
    .expect("the pre-provisioned consumer under the Telegram stanza");

    let mut batch = consumer
        .fetch()
        .max_messages(1)
        .expires(Duration::from_secs(5))
        .messages()
        .await
        .expect("fetch under the Telegram stanza");
    let message = futures_util::StreamExt::next(&mut batch)
        .await
        .expect("one fetched message")
        .expect("the delivery");
    assert_eq!(message.payload.as_ref(), b"one fact");
    message.double_ack().await.expect("acknowledged");

    let mut fixture = stream
        .get_consumer::<jetstream::consumer::pull::Config>(&config.durable)
        .await
        .expect("durable");
    let info = fixture.info().await.expect("consumer info");
    assert_eq!(
        info.ack_floor.stream_sequence, 1,
        "the message was acknowledged"
    );
}
