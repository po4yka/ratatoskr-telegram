//! Atomic local effects of one capture update: the projection of an accepted capture, or the answer to
//! an input that was already sent.

use sqlx::types::Uuid;

use crate::interaction_tokens::NewOperationIntent;
use crate::outbound_jobs::{NewOutboundJob, OutboundJobKind};
use crate::{Database, PersistenceError, UpdateState};

/// What [`Database::record_accepted_capture_projection`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureProjection {
    /// The capture has its binding, intent and acknowledgement, and the update is settled.
    Recorded,
    /// The operation already has a binding in this chat. Nothing was written.
    AlreadyBound,
    /// Another worker settled the update. Nothing was written.
    UpdateSettled,
}

impl Database {
    /// Persist the binding, opaque intent, and acknowledgement of one capture, and settle its update.
    ///
    /// The settlement is part of the transaction, so an update that is processed again has had no
    /// effect in the chat yet. The insert of the binding decides between two updates that reach the
    /// same operation. Platform HTTP must happen before this method; this transaction is local.
    /// `retry_of` names the ended operation that this one replaces.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::InvalidCaptureProjection`] if the supplied records disagree, or
    /// [`PersistenceError::Query`] if storage fails. A failed transaction leaves no partial
    /// projection.
    pub async fn record_accepted_capture_projection(
        &self,
        update_id: i64,
        intent: &NewOperationIntent,
        acknowledgement: &NewOutboundJob,
        retry_of: Option<Uuid>,
        now: i64,
    ) -> Result<CaptureProjection, PersistenceError> {
        validate_projection(intent, acknowledgement)?;

        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        if !settle(&mut transaction, intent.scope.bot_id, update_id).await? {
            return Ok(CaptureProjection::UpdateSettled);
        }
        let bound = sqlx::query(
            "insert into telegram.message_bindings (id, bot_id, operation_id, chat_id, retry_of)
             values ($1, $2, $3, $4, $5)
             on conflict (operation_id, chat_id) do nothing",
        )
        .bind(Uuid::now_v7())
        .bind(intent.scope.bot_id)
        .bind(intent.operation_id)
        .bind(intent.scope.chat_id)
        .bind(retry_of)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        if bound.rows_affected() == 0 {
            return Ok(CaptureProjection::AlreadyBound);
        }

        let payload = serde_json::to_value(&intent.payload).map_err(|error| {
            PersistenceError::Query(sqlx::Error::Encode(error.to_string().into()))
        })?;
        sqlx::query(
            "insert into telegram.interaction_tokens
             (token, surface, action, bot_id, telegram_user_id, chat_id, operation_id, payload,
              created_at, expires_at)
             values ($1, 'deep_link', 'operation_status', $2, $3, $4, $5, $6,
                     to_timestamp($7), to_timestamp($8))",
        )
        .bind(crate::interaction_tokens::mint_token())
        .bind(intent.scope.bot_id)
        .bind(intent.scope.telegram_user_id)
        .bind(intent.scope.chat_id)
        .bind(intent.operation_id)
        .bind(payload)
        .bind(now)
        .bind(intent.expires_at)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        crate::outbound_jobs::insert_outbound_job(&mut transaction, acknowledgement, now).await?;

        transaction
            .commit()
            .await
            .map_err(PersistenceError::Query)?;
        Ok(CaptureProjection::Recorded)
    }

    /// Settle one claimed update as processed and, in the same transaction, queue its `answer`.
    /// When another worker settled the update, nothing is queued. `capture` is the capture whose item
    /// the answer shows, so that a deletion of the item reaches the answer too.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] if storage fails; then neither effect remains.
    pub async fn settle_update_with_answer(
        &self,
        bot_id: i64,
        update_id: i64,
        answer: Option<&NewOutboundJob>,
        capture: Option<Uuid>,
        now: i64,
    ) -> Result<(), PersistenceError> {
        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        if !settle(&mut transaction, bot_id, update_id).await? {
            return Ok(());
        }
        if let Some(answer) = answer {
            let mut answer = answer.clone();
            if let Some(capture) = capture {
                let chat = (answer.bot_id, answer.chat_id);
                let notice =
                    crate::message_bindings::bind_notice(&mut transaction, chat, capture).await?;
                answer.operation_id = Some(notice);
            }
            crate::outbound_jobs::insert_outbound_job(&mut transaction, &answer, now).await?;
        }
        transaction.commit().await.map_err(PersistenceError::Query)
    }

    /// The newest attempt at the input of `operation_id` in this chat: the end of the chain of
    /// operations that replaced it, or the operation itself.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if the lookup fails.
    pub async fn latest_capture_attempt(
        &self,
        operation_id: Uuid,
        chat_id: i64,
    ) -> Result<Uuid, PersistenceError> {
        sqlx::query_scalar(
            "with recursive attempts (operation_id, position) as (
                 select $1::uuid, 0
                 union all
                 select next.operation_id, attempts.position + 1
                 from attempts
                 join telegram.message_bindings next on next.retry_of = attempts.operation_id
                 where next.chat_id = $2
             )
             select operation_id from attempts order by position desc limit 1",
        )
        .bind(operation_id)
        .bind(chat_id)
        .fetch_one(self.pool())
        .await
        .map_err(PersistenceError::Query)
    }
}

async fn settle(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    bot_id: i64,
    update_id: i64,
) -> Result<bool, PersistenceError> {
    crate::updates::settle_claimed(
        &mut **transaction,
        bot_id,
        update_id,
        UpdateState::Processed,
    )
    .await
}

fn validate_projection(
    intent: &NewOperationIntent,
    acknowledgement: &NewOutboundJob,
) -> Result<(), PersistenceError> {
    let consistent = intent.scope.message_id.is_none()
        && acknowledgement.bot_id == intent.scope.bot_id
        && acknowledgement.chat_id == intent.scope.chat_id
        && acknowledgement.kind == OutboundJobKind::SendMessage
        && acknowledgement.operation_id == Some(intent.operation_id)
        && acknowledgement.revision.is_none();
    if consistent {
        Ok(())
    } else {
        Err(PersistenceError::InvalidCaptureProjection)
    }
}
