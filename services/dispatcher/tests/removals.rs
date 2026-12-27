//! What a deletion from the library does to the messages of the item, from the answer of a fake
//! Platform to the calls that reach a fake Bot API.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};
use bot_api::BotApiError;
use common::{FakeClock, database};
use platform_api::session::{SessionSource, SystemClock};
use ratatoskr_telegram_dispatcher::outbound::sender::{
    BotApiSink, OutboundSender, SendFuture, SenderLimits, SentMessage,
};
use ratatoskr_telegram_dispatcher::outbound::{Clock, DeliveryLimiter};
use ratatoskr_telegram_dispatcher::removals::RemovalWatcher;
use serde_json::{Value, json};
use telegram_persistence::item_actions::ItemMessage;
use telegram_persistence::notification_delivery::NewNotificationDelivery;
use telegram_persistence::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind};
use telegram_persistence::projection_accept::{AcceptOutcome, AcceptedEvent};
use telegram_persistence::test_support::TestDatabase;
use uuid::Uuid;

const BOT: i64 = 700_100_200;
const CHAT: i64 = 900_700_701;
const T0: i64 = 1_800_000_000;
const USER: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_abcd);
const CAPTURE: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0701);
const OTHER: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0702);
const DELETED: &str =
    "<b>Deleted from the library</b>\nSend the link or the file again to have it back.";

/// Platform: the ids that it lists, whatever the cursor says, and the cursors that it was asked with.
struct Platform {
    status: StatusCode,
    asked: Mutex<Vec<Option<String>>>,
}

/// A removal is listed twice, as after a restore of the database of this service.
async fn removals(State(platform): State<Arc<Platform>>, uri: Uri) -> (StatusCode, Json<Value>) {
    let cursor = uri.query().and_then(|query| query.split_once("cursor="));
    let cursor = cursor.map(|(_, cursor)| cursor.to_owned());
    platform.asked.lock().unwrap().push(cursor);
    let body = json!({
        "items": [{"operation_id": CAPTURE, "removed_at": "2027-01-15T08:00:00Z"}],
        "next_cursor": "after-the-first",
    });
    (platform.status, Json(body))
}

/// The Bot API: what it was told, and the errors that it answers with first.
#[derive(Default)]
struct Telegram {
    calls: Mutex<Vec<(Option<i64>, MessagePayload)>>,
    faults: Mutex<VecDeque<BotApiError>>,
}

impl Telegram {
    fn call(&self, message_id: Option<i64>, payload: &MessagePayload) -> SendFuture<'_> {
        self.calls
            .lock()
            .unwrap()
            .push((message_id, payload.clone()));
        let answer = match self.faults.lock().unwrap().pop_front() {
            Some(fault) => Err(fault),
            None => Ok(SentMessage {
                message_id: message_id.unwrap_or(99),
            }),
        };
        Box::pin(async move { answer })
    }

    fn take(&self) -> Vec<(Option<i64>, MessagePayload)> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

impl BotApiSink for Telegram {
    fn send_message(&self, _: i64, payload: &MessagePayload) -> SendFuture<'_> {
        self.call(None, payload)
    }

    fn edit_message_text(
        &self,
        _: i64,
        message_id: i64,
        payload: &MessagePayload,
    ) -> SendFuture<'_> {
        self.call(Some(message_id), payload)
    }
}

struct World {
    db: TestDatabase,
    platform: Arc<Platform>,
    sessions: Arc<SessionSource>,
    telegram: Arc<Telegram>,
    clock: Arc<FakeClock>,
}

impl World {
    /// A person with the message 42 of [`CAPTURE`] and the message 44 of [`OTHER`].
    async fn new(status: StatusCode) -> Self {
        let platform = Arc::new(Platform {
            status,
            asked: Mutex::default(),
        });
        let app = Router::new()
            .route(
                "/v1/sessions/telegram",
                post(|| async {
                    Json(json!({"credential": "synthetic-session", "user_id": USER,
                                "expires_at": "2100-01-01T00:00:00Z"}))
                }),
            )
            .route("/v1/library/removals", get(removals))
            .with_state(Arc::clone(&platform));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client =
            platform_api::Client::new(&base.parse().unwrap(), Duration::from_secs(5)).unwrap();
        let issuer = platform_api::assertion::AssertionIssuer::from_seed(&[7; 32], "edge").unwrap();

        let db = database().await;
        sqlx::query(
            "insert into telegram.identities (telegram_user_id, internal_user_id) values ($1, $2)",
        )
        .bind(CHAT)
        .bind(USER)
        .execute(db.pool())
        .await
        .unwrap();
        db.database.ensure_chat(CHAT).await.unwrap();
        db.database.bind_private_chat(CHAT, CHAT).await.unwrap();
        let world = Self {
            db,
            platform,
            sessions: Arc::new(SessionSource::new(client, issuer, Box::new(SystemClock))),
            telegram: Arc::default(),
            clock: FakeClock::at(T0),
        };
        for (operation_id, message_id) in [(CAPTURE, 42), (OTHER, 44)] {
            world.captured(operation_id, message_id).await;
        }
        world
    }

    /// A finished capture whose message shows a text.
    async fn captured(&self, operation_id: Uuid, message_id: i64) {
        let payload = MessagePayload::text("The secret of the ravens");
        let job = NewOutboundJob {
            bot_id: BOT,
            chat_id: CHAT,
            kind: OutboundJobKind::SendMessage,
            content_hash: payload.content_hash().unwrap(),
            payload,
            operation_id: Some(operation_id),
            revision: None,
            correlation_id: None,
            next_attempt_at: None,
        };
        let database = &self.db.database;
        database.enqueue_outbound_job(&job, T0).await.unwrap();
        self.deliver().await;
        database
            .record_send_acknowledged(BOT, operation_id, CHAT, message_id, T0)
            .await
            .unwrap();
        database
            .mark_terminal(operation_id, CHAT, T0)
            .await
            .unwrap();
        self.telegram.take();
    }

    /// The analysis of [`CAPTURE`] comes later, in a message of its own.
    async fn announce(&self) {
        let notification = NewNotificationDelivery {
            bot_id: BOT,
            event_id: Uuid::now_v7(),
            stream_sequence: None,
            notification_id: Uuid::now_v7(),
            recipient_user_id: USER,
            class: "analysis_ready".to_owned(),
            priority_high: false,
            quiet_hint_seconds: None,
            payload: MessagePayload::text("The secret of the ravens, analysed"),
            operation_id: Some(CAPTURE),
            correlation_id: None,
            suppressed: false,
            occurred_at: T0,
        };
        let database = &self.db.database;
        database
            .admit_notification(&notification, T0)
            .await
            .unwrap();
    }

    /// Send everything that is due, and what a try leaves for the next one.
    async fn deliver(&self) {
        let limits = SenderLimits {
            max_attempts: 3,
            backoff_base_secs: 1,
            backoff_cap_secs: 1,
            jitter_fraction_milli: 0,
            lease_ttl_secs: 30,
        };
        let sender = OutboundSender::new(
            Arc::new(self.db.database.clone()),
            Arc::clone(&self.telegram) as Arc<dyn BotApiSink>,
            Arc::new(DeliveryLimiter::new(100, 0)),
            Arc::clone(&self.clock) as Arc<dyn Clock>,
            limits,
        );
        for _ in 0..5 {
            while sender.run_once().await.unwrap() {}
            self.clock.advance_secs(2);
        }
    }

    /// Run a new watcher until it asked twice more.
    async fn watch(&self) {
        let asked = || self.platform.asked.lock().unwrap().len();
        let wanted = asked() + 2;
        let watcher = RemovalWatcher::new(
            self.db.database.clone(),
            Arc::clone(&self.sessions),
            Arc::clone(&self.clock) as Arc<dyn Clock>,
        )
        .with_turn(Duration::from_millis(20));
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(watcher.run_until_shutdown(stopped));
        for _ in 0..500 {
            if asked() > wanted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(asked() > wanted, "the watcher does not ask");
        stop.send_replace(true);
        task.await.unwrap();
    }

    async fn texts(&self) -> Vec<(Option<i64>, String)> {
        self.watch().await;
        self.deliver().await;
        let mut calls: Vec<_> = self
            .telegram
            .take()
            .into_iter()
            .map(|(message_id, payload)| {
                assert_eq!(payload.reply_markup, None);
                (message_id, payload.text)
            })
            .collect();
        calls.sort();
        calls
    }
}

#[tokio::test]
async fn every_message_of_a_deleted_item_loses_its_text_once() {
    let world = World::new(StatusCode::OK).await;
    world.announce().await;
    world.deliver().await;
    world.telegram.take();

    let deleted = |message_id| (Some(message_id), DELETED.to_owned());
    assert_eq!(world.texts().await, [deleted(42), deleted(99)]);
    let left: Vec<Option<Uuid>> = sqlx::query_scalar(
        "select operation_id from telegram.outbound_jobs where payload::text like '%ravens%'",
    )
    .fetch_all(world.db.pool())
    .await
    .unwrap();
    assert_eq!(left, [Some(OTHER)], "the queue keeps no text of the item");

    // A restart goes on where it was, and a removal that comes again changes nothing.
    assert_eq!(world.texts().await, []);
    let asked = world.platform.asked.lock().unwrap().clone();
    assert_eq!(asked[0], None);
    assert!(
        asked[1..]
            .iter()
            .all(|cursor| cursor.as_deref() == Some("after-the-first"))
    );
}

/// A message about a new analysis is one of the item, and the buttons lose their records at once.
#[tokio::test]
async fn a_deletion_reaches_the_message_of_a_repeat_and_takes_the_buttons() {
    let world = World::new(StatusCode::OK).await;
    let repeat = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0951);
    let analysis_id = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0952);
    world.captured(repeat, 45).await;
    sqlx::query("update telegram.message_bindings set capture_id = $1 where operation_id = $2")
        .bind(CAPTURE)
        .bind(repeat)
        .execute(world.db.pool())
        .await
        .unwrap();
    let message = ItemMessage {
        bot_id: BOT,
        telegram_user_id: CHAT,
        chat_id: Some(CHAT),
        operation_id: repeat,
    };
    let database = &world.db.database;
    let buttons = database.item_buttons(message, analysis_id, T0).await;
    let buttons = buttons.unwrap().unwrap();
    let same = database.item_buttons(message, analysis_id, T0 + 9).await;
    assert_eq!(same.unwrap().as_ref(), Some(&buttons));

    let deleted = |message_id| (Some(message_id), DELETED.to_owned());
    assert_eq!(world.texts().await, [deleted(42), deleted(45)]);
    let left: i64 = sqlx::query_scalar(
        "select count(*) from telegram.interaction_tokens where analysis_id = $1",
    )
    .bind(analysis_id)
    .fetch_one(world.db.pool())
    .await
    .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn a_message_that_cannot_be_edited_gets_one_message_about_it() {
    let world = World::new(StatusCode::OK).await;
    world
        .telegram
        .faults
        .lock()
        .unwrap()
        .extend([BotApiError::Api {
            description: "Bad Request: message can't be edited".to_owned(),
        }]);
    let calls = world.texts().await;
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0].0, None);
    assert!(calls[0].1.contains("delete it yourself"), "{calls:?}");
    assert_eq!(world.texts().await, []);
}

#[tokio::test]
async fn a_message_that_the_user_deleted_stays_away() {
    let world = World::new(StatusCode::OK).await;
    world
        .telegram
        .faults
        .lock()
        .unwrap()
        .extend([BotApiError::Api {
            description: "Bad Request: message to edit not found".to_owned(),
        }]);
    assert_eq!(world.texts().await.len(), 1);
}

#[tokio::test]
async fn an_announcement_that_waits_is_not_sent_any_more() {
    let world = World::new(StatusCode::OK).await;
    world.announce().await;
    assert_eq!(
        world.texts().await,
        [(Some(42), DELETED.to_owned())],
        "the announcement was not sent, so nothing has to be said about it"
    );
}

#[tokio::test]
async fn a_late_result_does_not_bring_the_text_back() {
    let world = World::new(StatusCode::OK).await;
    world.watch().await;
    let event = AcceptedEvent {
        operation_id: CAPTURE,
        event_id: Uuid::now_v7(),
        occurred_at_secs: T0 + 60,
        terminal: true,
        late_result: true,
        payload_json: "{\"text\": \"The secret of the ravens\"}",
        content_hash: "hash",
        correlation_id: "operation:x",
    };
    let accepted = world
        .db
        .database
        .accept_operation_event(event, T0 + 60, 4)
        .await
        .unwrap();
    assert_eq!(accepted, AcceptOutcome::PostTerminal);
}

/// The queue gives up after a few tries, and the text must go all the same.
#[tokio::test]
async fn an_outage_of_telegram_only_delays_the_edit() {
    let world = World::new(StatusCode::OK).await;
    let fault = || BotApiError::Api {
        description: "Bad Gateway".to_owned(),
    };
    let faults = [fault(), fault(), fault()];
    world.telegram.faults.lock().unwrap().extend(faults);
    assert_eq!(world.texts().await.len(), 3);
    assert_eq!(world.texts().await, [(Some(42), DELETED.to_owned())]);
    assert_eq!(world.texts().await, []);
}

/// An older Platform has no such route.
#[tokio::test]
async fn without_an_answer_of_platform_nothing_changes() {
    let world = World::new(StatusCode::NOT_FOUND).await;
    assert_eq!(world.texts().await, []);
}
