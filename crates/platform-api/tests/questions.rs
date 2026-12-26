//! Questions to the library against a local Platform: the request, the states and the refusals.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use axum::{Json, Router};
use platform_api::{PlatformError, QuestionState, SessionSource};
use serde_json::{Value, json};
use uuid::Uuid;

const QUESTION: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0501);
const ANALYSIS: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0401);

#[derive(Clone)]
struct Platform {
    answer: (StatusCode, Value),
    /// Method, path, idempotency key and body of each question request.
    seen: Arc<Mutex<Vec<[String; 4]>>>,
}

async fn library(State(platform): State<Platform>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 65_536).await.unwrap();
    platform.seen.lock().unwrap().push([
        parts.method.to_string(),
        parts.uri.path().to_owned(),
        parts
            .headers
            .get("idempotency-key")
            .map_or_default(|key| key.to_str().unwrap().to_owned()),
        String::from_utf8(body.to_vec()).unwrap(),
    ]);
    let (status, body) = platform.answer;
    (status, Json(body)).into_response()
}

async fn platform(status: StatusCode, body: Value) -> (SessionSource, Platform) {
    let platform = Platform {
        answer: (status, body),
        seen: Arc::default(),
    };
    let app = Router::new()
        .route(
            "/v1/sessions/telegram",
            post(|| async {
                Json(json!({
                    "credential": "synthetic-session",
                    "expires_at": "2100-01-01T00:00:00Z",
                    "user_id": "018f0000-0000-7000-8000-00000000abcd",
                }))
            }),
        )
        .fallback(library)
        .with_state(platform.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let client = platform_api::Client::new(&base.parse().unwrap(), Duration::from_secs(5)).unwrap();
    let issuer = platform_api::assertion::AssertionIssuer::from_seed(&[7; 32], "edge").unwrap();
    let sessions = SessionSource::new(client, issuer, Box::new(platform_api::session::SystemClock));
    (sessions, platform)
}

fn question(state: &str, more: &Value) -> Value {
    let mut body = json!({
        "question_id": QUESTION, "question": "What do cats eat?", "families": [],
        "state": state, "asked_at": "2026-08-29T00:00:00Z", "a_later_member": 1,
    });
    body.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    body
}

async fn read(state: &str, more: &Value) -> platform_api::LibraryQuestion {
    let (sessions, _) = platform(StatusCode::OK, question(state, more)).await;
    sessions.question("1", QUESTION).await.unwrap()
}

#[tokio::test]
async fn a_question_is_asked_with_its_key_and_read_by_its_id() {
    let (sessions, platform) = platform(StatusCode::ACCEPTED, question("queued", &json!({}))).await;

    let asked = sessions
        .ask_question("1", "What do cats eat?", "telegram-question:7:8")
        .await
        .unwrap();
    let read = sessions.question("1", asked.question_id).await.unwrap();

    assert_eq!(asked.question_id, QUESTION);
    assert_eq!(
        (&read.state, read.finished),
        (&QuestionState::Waiting, false)
    );
    let seen = platform.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        [
            [
                "POST".to_owned(),
                "/v1/library/questions".to_owned(),
                "telegram-question:7:8".to_owned(),
                r#"{"question":"What do cats eat?"}"#.to_owned(),
            ],
            [
                "GET".to_owned(),
                format!("/v1/library/questions/{QUESTION}"),
                String::new(),
                String::new(),
            ],
        ]
    );
}

#[tokio::test]
async fn an_answer_keeps_its_statements_and_the_numbers_of_its_passages() {
    let answered = read(
        "answered",
        &json!({
            "finished_at": "2026-08-29T00:01:00Z",
            "answer": {
                "statements": [{"text": "Cats eat fish.", "passages": [2]}],
                "passages": [{"number": 2, "analysis_id": ANALYSIS, "family": "article",
                              "title": "Cats", "added_on": "2026-08-01", "text": "Fish."}],
            },
        }),
    )
    .await;

    assert!(answered.finished);
    let QuestionState::Answered(answer) = answered.state else {
        panic!("{:?}", answered.state)
    };
    assert_eq!(answer.statements[0].text, "Cats eat fish.");
    assert_eq!(answer.statements[0].passages, [2]);
    assert_eq!(answer.passages[0].number, 2);
    assert_eq!(answer.passages[0].analysis_id, ANALYSIS);
    assert_eq!(answer.passages[0].added_on.to_string(), "2026-08-01");
}

#[tokio::test]
async fn a_failure_keeps_its_reason_and_the_time_of_the_next_room() {
    let end = json!({"finished_at": "2026-08-29T00:01:00Z",
                     "failure": {"reason": "limit_reached", "retry_at": "2026-08-30T00:00:00Z"}});
    let QuestionState::Failed(failure) = read("failed", &end).await.state else {
        panic!("not a failure")
    };

    assert_eq!(failure.reason, "limit_reached");
    assert_eq!(
        failure.retry_at.unwrap().to_string(),
        "2026-08-30T00:00:00Z"
    );
}

/// Only `finished_at` says that a state is final, also for a state of a later Platform.
#[tokio::test]
async fn an_unknown_state_is_final_only_with_its_end() {
    let open = read("reviewing", &json!({})).await;
    let done = read("archived", &json!({"finished_at": "2026-08-29T00:01:00Z"})).await;

    assert_eq!((open.state, open.finished), (QuestionState::Other, false));
    assert_eq!((done.state, done.finished), (QuestionState::Other, true));
}

#[tokio::test]
async fn too_many_open_questions_are_not_the_rate_limit() {
    let refusal = |code: &str| json!({"code": code, "message": "refused"});
    let (open, _) = platform(
        StatusCode::TOO_MANY_REQUESTS,
        refusal("platform.library.open_question_limit_reached"),
    )
    .await;
    let (rate, _) = platform(
        StatusCode::TOO_MANY_REQUESTS,
        refusal("platform.limit.rate_exceeded"),
    )
    .await;

    assert!(matches!(
        open.ask_question("1", "q", "k").await,
        Err(PlatformError::OpenQuestionLimit)
    ));
    assert!(matches!(
        rate.ask_question("1", "q", "k").await,
        Err(PlatformError::RateLimited)
    ));
}

/// An answer that cannot be read must not reach a log through the text of the error.
#[tokio::test]
async fn an_unreadable_answer_is_not_quoted() {
    let (sessions, _) = platform(StatusCode::OK, json!({"question_id": "a private text"})).await;

    let error = sessions.question("1", QUESTION).await.unwrap_err();

    assert!(matches!(error, PlatformError::MalformedFrame));
    assert!(!format!("{error:?}").contains("private"));
}
