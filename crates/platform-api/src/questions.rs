//! Questions to the library of the user: ask one, and read what became of it.
//!
//! No error of this module quotes an answer of Platform, because the text of a JSON error can hold a
//! part of a question or of an answer.

use jiff::Timestamp;
use reqwest::StatusCode;
use serde::Deserialize;
use uuid::Uuid;

use crate::session::SessionSource;
use crate::{Client, ErrorCodeWire, PlatformError, bounded_json};

/// The `429` that is no rate limit: too many questions of the user wait for an answer.
const OPEN_QUESTION_LIMIT: &str = "platform.library.open_question_limit_reached";

/// One question and what became of it. Every text is untrusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryQuestion {
    /// The identity to read it with.
    pub question_id: Uuid,
    /// What became of it.
    pub state: QuestionState,
    /// Whether the state is final. Only this says so, because a later state can appear.
    pub finished: bool,
}

/// The states of a question. A state without its content is [`QuestionState::Other`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionState {
    /// `queued` or `running`.
    Waiting,
    /// There is an answer.
    Answered(Answer),
    /// The library says nothing about it, which is no failure.
    NothingFound,
    /// There is no answer.
    Failed(QuestionFailure),
    /// A source that the model got was deleted, and the answer with it.
    Withdrawn,
    /// A state that this build does not know.
    Other,
}

/// The statements of an answer and the passages that they cite.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Answer {
    /// The statements in order.
    pub statements: Vec<Statement>,
    /// The cited passages.
    pub passages: Vec<Passage>,
}

/// One statement of an answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Statement {
    /// What the library says.
    pub text: String,
    /// The [`Passage::number`] of each passage behind it.
    pub passages: Vec<u32>,
}

/// One cited passage, without its text: the web client shows that.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Passage {
    /// The number that a statement names it by.
    pub number: u32,
    /// The analysis that it belongs to.
    pub analysis_id: Uuid,
    /// The title of the source.
    pub title: String,
    /// The day in UTC when the text came into the library.
    pub added_on: jiff::civil::Date,
}

/// Why a question has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionFailure {
    /// The machine-readable reason; one that this build does not know can appear.
    pub reason: String,
    /// When a used up limit has room again.
    pub retry_at: Option<Timestamp>,
}

#[derive(Deserialize)]
struct QuestionWire {
    question_id: Uuid,
    state: String,
    #[serde(default)]
    finished_at: Option<String>,
    #[serde(default)]
    answer: Option<Answer>,
    #[serde(default)]
    failure: Option<FailureWire>,
}

#[derive(Deserialize)]
struct FailureWire {
    reason: String,
    #[serde(default)]
    retry_at: Option<String>,
}

impl From<QuestionWire> for LibraryQuestion {
    fn from(wire: QuestionWire) -> Self {
        let state = match (wire.state.as_str(), wire.answer, wire.failure) {
            ("queued" | "running", ..) => QuestionState::Waiting,
            ("answered", Some(answer), _) => QuestionState::Answered(answer),
            ("nothing_found", ..) => QuestionState::NothingFound,
            ("failed", _, failure) => QuestionState::Failed(QuestionFailure {
                retry_at: failure
                    .as_ref()
                    .and_then(|failure| failure.retry_at.as_deref()?.parse().ok()),
                reason: failure.map_or_default(|failure| failure.reason),
            }),
            ("withdrawn", ..) => QuestionState::Withdrawn,
            _ => QuestionState::Other,
        };
        Self {
            question_id: wire.question_id,
            state,
            finished: wire.finished_at.is_some(),
        }
    }
}

impl Client {
    async fn ask_question(
        &self,
        session: &str,
        question: &str,
        idempotency_key: &str,
    ) -> Result<LibraryQuestion, PlatformError> {
        let response = self
            .http
            .post(self.url("/v1/library/questions"))
            .bearer_auth(session)
            .header("idempotency-key", idempotency_key)
            .json(&serde_json::json!({ "question": question }))
            .send()
            .await
            .map_err(PlatformError::from_transport)?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            let refusal = bounded_json::<ErrorCodeWire>(response).await;
            return Err(match refusal {
                Ok(refusal) if refusal.code == OPEN_QUESTION_LIMIT => {
                    PlatformError::OpenQuestionLimit
                }
                _ => PlatformError::RateLimited,
            });
        }
        question_of(crate::classify(response)?).await
    }

    async fn read_question(
        &self,
        session: &str,
        question_id: Uuid,
    ) -> Result<LibraryQuestion, PlatformError> {
        let response = self
            .send(
                self.http
                    .get(self.url(&format!("/v1/library/questions/{question_id}")))
                    .bearer_auth(session),
            )
            .await?;
        question_of(response).await
    }
}

async fn question_of(response: reqwest::Response) -> Result<LibraryQuestion, PlatformError> {
    match bounded_json::<QuestionWire>(response).await {
        Ok(wire) => Ok(wire.into()),
        Err(PlatformError::Json(_)) => Err(PlatformError::MalformedFrame),
        Err(error) => Err(error),
    }
}

impl SessionSource {
    /// Ask the library of `subject`. The same key asks the same question again and gets its present
    /// state.
    ///
    /// # Errors
    ///
    /// [`PlatformError::OpenQuestionLimit`] while too many questions wait, and the rest of the
    /// taxonomy. A refused credential is dropped, so the next attempt exchanges a new one.
    pub async fn ask_question(
        &self,
        subject: &str,
        question: &str,
        idempotency_key: &str,
    ) -> Result<LibraryQuestion, PlatformError> {
        let session = self.credential(subject).await?;
        let asked = self
            .client()
            .ask_question(&session, question, idempotency_key)
            .await;
        if matches!(asked, Err(PlatformError::Unauthenticated)) {
            self.invalidate_credential(subject, &session).await;
        }
        asked
    }

    /// Read one question of `subject`.
    ///
    /// # Errors
    ///
    /// [`PlatformError::NotFound`] when the user has no such question any more, and the rest of the
    /// taxonomy. A refused credential is dropped, so the next attempt exchanges a new one.
    pub async fn question(
        &self,
        subject: &str,
        question_id: Uuid,
    ) -> Result<LibraryQuestion, PlatformError> {
        let session = self.credential(subject).await?;
        let read = self.client().read_question(&session, question_id).await;
        if matches!(read, Err(PlatformError::Unauthenticated)) {
            self.invalidate_credential(subject, &session).await;
        }
        read
    }
}
