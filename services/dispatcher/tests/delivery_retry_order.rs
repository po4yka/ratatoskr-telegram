//! Per-chat FIFO on the wire across a transient Bot API failure.

#![allow(clippy::expect_used, reason = "assertions in a test binary")]

use std::sync::{Arc, Mutex};

use bot_api::BotApiError;
use ratatoskr_telegram_dispatcher::outbound::DeliveryLimiter;
use ratatoskr_telegram_dispatcher::outbound::sender::{
    BotApiSink, OutboundSender, SendFuture, SenderLimits, SentMessage,
};
use telegram_persistence::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind};

mod common;
use common::{FakeClock, database};

/// A fixed synthetic instant: whole seconds since the Unix epoch, never read from a wall clock.
const T0: i64 = 1_800_000_000;
const BOT_ID: i64 = 700_100_200;
const CHAT_A: i64 = 100;
/// The first transient backoff. Zero jitter makes the retry instant exact.
const BACKOFF_SECS: u32 = 10;

/// Records the text of every call in wire order and refuses the first call transiently.
#[derive(Debug, Default)]
struct FailFirstBotApi {
    wire: Mutex<Vec<String>>,
}

impl BotApiSink for FailFirstBotApi {
    fn send_message(&self, _chat_id: i64, payload: &MessagePayload) -> SendFuture<'_> {
        let text = payload.text.clone();
        Box::pin(async move {
            let mut wire = self.wire.lock().expect("wire");
            wire.push(text);
            if wire.len() == 1 {
                return Err(BotApiError::Api {
                    description: "Internal Server Error: retry later".to_owned(),
                });
            }
            Ok(SentMessage {
                message_id: i64::try_from(wire.len()).expect("small count"),
            })
        })
    }

    fn edit_message_text(
        &self,
        chat_id: i64,
        _message_id: i64,
        payload: &MessagePayload,
    ) -> SendFuture<'_> {
        self.send_message(chat_id, payload)
    }
}

/// A1 is refused transiently and waits `BACKOFF_SECS`. During that wait A2 is due, and the
/// limiter has a token every second, so only the claim decides the order. Chat A must receive A1,
/// A1 again, and only then A2.
#[tokio::test]
async fn transient_failure_does_not_let_a_later_message_overtake() {
    let db = database().await;
    for body in ["A1", "A2"] {
        db.database
            .enqueue_outbound_job(
                &NewOutboundJob {
                    bot_id: BOT_ID,
                    chat_id: CHAT_A,
                    kind: OutboundJobKind::SendMessage,
                    payload: MessagePayload::text(body),
                    content_hash: format!("hash-{body}"),
                    operation_id: None,
                    revision: None,
                    correlation_id: None,
                    next_attempt_at: Some(T0),
                },
                T0,
            )
            .await
            .expect("enqueue");
    }

    let fake = Arc::new(FailFirstBotApi::default());
    let clock = FakeClock::at(T0);
    let sender = OutboundSender::new(
        Arc::new(db.database.clone()),
        Arc::clone(&fake) as _,
        Arc::new(DeliveryLimiter::new(30, 0)),
        Arc::clone(&clock) as _,
        SenderLimits {
            max_attempts: 5,
            backoff_base_secs: BACKOFF_SECS,
            backoff_cap_secs: 60,
            jitter_fraction_milli: 0,
            lease_ttl_secs: 30,
        },
    );

    // One pass per second from T0 to well past the backoff. Each step refills the limiter's
    // single-token burst, so no pass is deferred by the local rate gate.
    for _ in 0..=2 * BACKOFF_SECS {
        sender.run_once().await.expect("run_once");
        clock.advance_secs(1);
    }

    assert_eq!(
        *fake.wire.lock().expect("wire"),
        ["A1", "A1", "A2"],
        "A2 must not reach the wire before A1's retry"
    );
}
