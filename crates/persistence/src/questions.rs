//! A question to the library that waits for its answer.
//!
//! It is a row of `telegram.message_bindings` of the kind `question`, whose `operation_id` holds the
//! id of the question: the outbound queue keeps the message that the answer replaces there.

use sha2::{Digest as _, Sha256};
use sqlx::types::Uuid;

use crate::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind};
use crate::{Database, PersistenceError, UpdateState};

/// The answer is the only edit of the message.
const ANSWER_REVISION: i64 = 1;

/// A question that Platform took.
#[derive(Debug, Clone, Copy)]
pub struct NewQuestion {
    /// The bot that was asked.
    pub bot_id: i64,
    /// The private chat of the question.
    pub chat_id: i64,
    /// The id that Platform gave it.
    pub question_id: Uuid,
}

/// A question without an answer, of a person and a chat that still have access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenQuestion {
    /// The id that Platform gave it.
    pub question_id: Uuid,
    /// The bot that was asked.
    pub bot_id: i64,
    /// The private chat of the question.
    pub chat_id: i64,
    /// Whose question it is.
    pub telegram_user_id: i64,
    /// When it was asked, whole seconds since the Unix epoch.
    pub asked_at: i64,
}

impl Database {
    /// Settle the update that asked `question`, start to wait for the answer, and queue
    /// `acknowledgement`: all of it or nothing. When another worker settled the update, nothing is
    /// written.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] if storage fails; then no effect remains.
    pub async fn record_question(
        &self,
        update_id: i64,
        question: NewQuestion,
        acknowledgement: MessagePayload,
        now: i64,
    ) -> Result<(), PersistenceError> {
        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        if !crate::updates::settle_claimed(
            &mut *transaction,
            question.bot_id,
            update_id,
            UpdateState::Processed,
        )
        .await?
        {
            return Ok(());
        }
        sqlx::query(
            "insert into telegram.message_bindings
                 (id, bot_id, operation_id, chat_id, kind, created_at, updated_at)
             values ($1, $2, $3, $4, 'question', to_timestamp($5), to_timestamp($5))",
        )
        .bind(Uuid::now_v7())
        .bind(question.bot_id)
        .bind(question.question_id)
        .bind(question.chat_id)
        .bind(now)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        let send = job(question, OutboundJobKind::SendMessage, acknowledgement)?;
        crate::outbound_jobs::insert_outbound_job(&mut transaction, &send, now).await?;
        transaction.commit().await.map_err(PersistenceError::Query)
    }

    /// Every question that waits for its answer, the oldest first.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if the query fails.
    pub async fn open_questions(&self) -> Result<Vec<OpenQuestion>, PersistenceError> {
        let rows: Vec<(Uuid, i64, i64, i64, i64)> = sqlx::query_as(
            "select question.operation_id, question.bot_id, question.chat_id,
                    owner.telegram_user_id, extract(epoch from question.created_at)::bigint
             from telegram.message_bindings question
             join telegram.private_chat_bindings owner on owner.chat_id = question.chat_id
             join telegram.identities identity on identity.telegram_user_id = owner.telegram_user_id
             join telegram.chats chat on chat.chat_id = question.chat_id
             where question.kind = 'question' and not question.terminal
               and identity.access_state = 'enabled' and chat.access_state = 'enabled'
             order by question.created_at, question.id",
        )
        .fetch_all(self.pool())
        .await
        .map_err(PersistenceError::Query)?;
        Ok(rows
            .into_iter()
            .map(
                |(question_id, bot_id, chat_id, telegram_user_id, asked_at)| OpenQuestion {
                    question_id,
                    bot_id,
                    chat_id,
                    telegram_user_id,
                    asked_at,
                },
            )
            .collect())
    }

    /// End the wait for `question` and queue `answer` in place of its message, together. `false` means
    /// that the question had its answer already.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] if storage fails; then the question still waits.
    pub async fn finish_question(
        &self,
        question: &OpenQuestion,
        answer: &MessagePayload,
        now: i64,
    ) -> Result<bool, PersistenceError> {
        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        let ended = sqlx::query(
            "update telegram.message_bindings
             set terminal = true, updated_at = to_timestamp($3)
             where operation_id = $1 and chat_id = $2 and kind = 'question' and not terminal",
        )
        .bind(question.question_id)
        .bind(question.chat_id)
        .bind(now)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        if ended.rows_affected() == 0 {
            return Ok(false);
        }
        let question = NewQuestion {
            bot_id: question.bot_id,
            chat_id: question.chat_id,
            question_id: question.question_id,
        };
        let mut edit = job(question, OutboundJobKind::EditMessageText, answer.clone())?;
        edit.revision = Some(ANSWER_REVISION);
        crate::outbound_jobs::insert_outbound_job(&mut transaction, &edit, now).await?;
        transaction
            .commit()
            .await
            .map_err(PersistenceError::Query)?;
        Ok(true)
    }
}

fn job(
    question: NewQuestion,
    kind: OutboundJobKind,
    payload: MessagePayload,
) -> Result<NewOutboundJob, PersistenceError> {
    Ok(NewOutboundJob {
        bot_id: question.bot_id,
        chat_id: question.chat_id,
        kind,
        content_hash: hex::encode(Sha256::digest(payload.canonical()?)),
        payload,
        operation_id: Some(question.question_id),
        revision: None,
        correlation_id: None,
        next_attempt_at: None,
    })
}
