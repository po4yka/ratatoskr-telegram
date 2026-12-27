//! The messages of an item that the user deleted from the library.
//!
//! A message belongs to an item through the capture that led to it: the message of the capture itself, and
//! every notice about it. Each gets one last edit, and the queue forgets what it said before.

use sqlx::types::Uuid;

use crate::message_bindings::{BindingRow, binding_columns, binding_from_row};
use crate::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind};
use crate::{Database, PersistenceError};

/// How long an edit that ran out of attempts is tried again.
const RETRY_SECS: i64 = 24 * 60 * 60;

/// A private chat with messages that a deletion can concern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalReader {
    /// Whose library it is.
    pub telegram_user_id: i64,
    /// The chat of the messages.
    pub chat_id: i64,
    /// Up to where the deletions are done.
    pub cursor: Option<String>,
}

impl Database {
    /// Every enabled private chat with the message of a capture.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if the query fails.
    pub async fn removal_readers(&self) -> Result<Vec<RemovalReader>, PersistenceError> {
        let rows: Vec<(i64, i64, Option<String>)> = sqlx::query_as(
            "select owner.telegram_user_id, owner.chat_id, owner.removals_cursor
             from telegram.private_chat_bindings owner
             join telegram.identities identity using (telegram_user_id)
             join telegram.chats chat on chat.chat_id = owner.chat_id
             where identity.access_state = 'enabled' and chat.access_state = 'enabled'
               and exists (select from telegram.message_bindings message
                           where message.chat_id = owner.chat_id and message.kind <> 'question')
             order by owner.chat_id",
        )
        .fetch_all(self.pool())
        .await
        .map_err(PersistenceError::Query)?;
        Ok(rows
            .into_iter()
            .map(|(telegram_user_id, chat_id, cursor)| RemovalReader {
                telegram_user_id,
                chat_id,
                cursor,
            })
            .collect())
    }

    /// Record that the items of `captures` were deleted, queue `last` in place of each of their messages
    /// in the chat, and keep `cursor`: all of it or nothing. Returns how many messages get the edit.
    ///
    /// A message that was not sent yet is cancelled. The finished jobs lose their content, and the
    /// address of the capture goes with its link token, and so do the tokens of the buttons. A capture
    /// that is recorded already changes nothing.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] if storage fails; then no effect remains.
    pub async fn record_removals(
        &self,
        chat_id: i64,
        captures: &[Uuid],
        cursor: Option<&str>,
        last: &MessagePayload,
        now: i64,
    ) -> Result<usize, PersistenceError> {
        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        let rows: Vec<BindingRow> = sqlx::query_as(concat!(
            "update telegram.message_bindings
             set removed_at = to_timestamp($3), terminal = true, updated_at = to_timestamp($3)
             where chat_id = $1 and removed_at is null
               and (capture_id = any($2) or (kind = 'operation' and operation_id = any($2)))
             returning ",
            binding_columns!()
        ))
        .bind(chat_id)
        .bind(captures)
        .bind(now)
        .fetch_all(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        let bindings: Vec<_> = rows.into_iter().map(binding_from_row).collect();
        let ids: Vec<Uuid> = bindings
            .iter()
            .map(|binding| binding.operation_id)
            .collect();
        forget(&mut transaction, chat_id, &ids, captures, now).await?;

        let mut edits = 0;
        for binding in &bindings {
            // A send in flight can still reach the chat. The edit waits for it, because one chat has one
            // job in flight.
            let shown = binding.message_id.is_some()
                || sqlx::query_scalar(
                    "select exists (select from telegram.outbound_jobs
                      where operation_id = $1 and chat_id = $2 and kind = 'send_message'
                        and state = 'sending')",
                )
                .bind(binding.operation_id)
                .bind(chat_id)
                .fetch_one(&mut *transaction)
                .await
                .map_err(PersistenceError::Query)?;
            if !shown {
                continue;
            }
            let revision =
                crate::projection_accept::next_revision(&mut transaction, binding).await?;
            let edit = NewOutboundJob {
                bot_id: binding.bot_id,
                chat_id,
                kind: OutboundJobKind::EditMessageText,
                content_hash: last.content_hash()?,
                payload: last.clone(),
                operation_id: Some(binding.operation_id),
                revision: Some(revision),
                correlation_id: None,
                next_attempt_at: None,
            };
            crate::outbound_jobs::insert_outbound_job(&mut transaction, &edit, now).await?;
            edits += 1;
        }
        sqlx::query(
            "update telegram.private_chat_bindings
             set removals_cursor = coalesce($2, removals_cursor) where chat_id = $1",
        )
        .bind(chat_id)
        .bind(cursor)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        transaction
            .commit()
            .await
            .map_err(PersistenceError::Query)?;
        Ok(edits)
    }

    /// Give every last edit that ran out of attempts new ones, for a day after the deletion. Telegram can
    /// be away for longer than the attempts of one job last.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if the statement fails.
    pub async fn retry_removal_edits(&self, now: i64) -> Result<u64, PersistenceError> {
        // The last edit is the only one with content, because the deletion emptied the others.
        sqlx::query(
            "update telegram.outbound_jobs job
             set state = 'ready', attempts = 0, next_attempt_at = to_timestamp($1),
                 updated_at = to_timestamp($1)
             from telegram.message_bindings message
             where message.removed_at > to_timestamp($1 - $2) and message.message_id is not null
               and job.operation_id = message.operation_id and job.chat_id = message.chat_id
               and job.kind = 'edit_message_text' and job.state = 'failed_permanent'
               and job.last_error_class = 'transient' and job.payload <> '{}'::jsonb
               and job.revision > message.last_rendered_revision",
        )
        .bind(now)
        .bind(RETRY_SECS)
        .execute(self.pool())
        .await
        .map(|done| done.rows_affected())
        .map_err(PersistenceError::Query)
    }

    /// Telegram does not let the message of a deleted item change: forget it, and queue `answer` as a
    /// reply to it. Without such a message nothing happens, so a second call sends nothing.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] if storage fails; then no effect remains.
    pub async fn answer_uneditable(
        &self,
        operation_id: Uuid,
        chat_id: i64,
        answer: &MessagePayload,
        now: i64,
    ) -> Result<(), PersistenceError> {
        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        let message: Option<(i64, i64)> = sqlx::query_as(
            "with message as (
                 select id, message_id from telegram.message_bindings
                 where operation_id = $1 and chat_id = $2 and removed_at is not null
                   and message_id is not null
                 for update
             )
             update telegram.message_bindings binding
             set message_id = null, updated_at = to_timestamp($3)
             from message where binding.id = message.id
             returning binding.bot_id, message.message_id",
        )
        .bind(operation_id)
        .bind(chat_id)
        .bind(now)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        let Some((bot_id, message_id)) = message else {
            return Ok(());
        };
        let payload = MessagePayload {
            reply_to_message_id: Some(message_id),
            ..answer.clone()
        };
        let job = NewOutboundJob {
            bot_id,
            chat_id,
            kind: OutboundJobKind::SendMessage,
            content_hash: payload.content_hash()?,
            payload,
            operation_id: None,
            revision: None,
            correlation_id: None,
            next_attempt_at: None,
        };
        crate::outbound_jobs::insert_outbound_job(&mut transaction, &job, now).await?;
        transaction.commit().await.map_err(PersistenceError::Query)
    }
}

/// Withdraw what waits under `ids`, and empty what is finished.
async fn forget(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    chat_id: i64,
    ids: &[Uuid],
    captures: &[Uuid],
    now: i64,
) -> Result<(), PersistenceError> {
    // A capture without a message of its own still has the tokens of its announcement. A capture that is
    // listed again must not lose the edit that waits, so only the tokens follow the captures.
    let captures = [ids, captures].concat();
    for (statement, ids) in [
        (
            "with withdrawn as (
             update telegram.outbound_jobs
             set state = case kind when 'send_message' then 'cancelled' else 'superseded' end,
                 payload = '{}'::jsonb, updated_at = to_timestamp($3)
             where chat_id = $1 and operation_id = any($2)
               and state in ('planned', 'ready', 'retry_wait')
             returning id
         )
         update telegram.notification_decisions
         set outcome = 'suppressed', updated_at = to_timestamp($3)
         where outbound_job_id in (select id from withdrawn)",
            ids,
        ),
        // `updated_at` changes too, so that every statement takes the same values.
        (
            "update telegram.outbound_jobs set payload = '{}'::jsonb, updated_at = to_timestamp($3)
         where chat_id = $1 and operation_id = any($2) and payload <> '{}'::jsonb
           and state in ('sent', 'superseded', 'failed_permanent', 'outcome_unknown', 'cancelled')",
            ids,
        ),
        (
            "delete from telegram.interaction_tokens
         where chat_id = $1 and operation_id = any($2) and created_at <= to_timestamp($3)",
            &captures,
        ),
    ] {
        sqlx::query(statement)
            .bind(chat_id)
            .bind(ids)
            .bind(now)
            .execute(&mut **transaction)
            .await
            .map_err(PersistenceError::Query)?;
    }
    Ok(())
}
