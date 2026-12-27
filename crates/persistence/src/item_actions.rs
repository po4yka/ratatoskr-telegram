//! The buttons under an analysis: a new analysis of the item, and its deletion after a question.
//!
//! The two buttons of an analysis work until they expire, because one only asks the question and Platform
//! joins a repeat to the one that is open. The two buttons of the question work once.

use sqlx::types::Uuid;

use crate::capture_projection::CaptureProjection;
use crate::interaction_tokens::mint_token;
use crate::message_bindings::{BindingRow, bind_notice, binding_columns, binding_from_row};
use crate::outbound_jobs::{MessagePayload, NewOutboundJob, OutboundJobKind, insert_outbound_job};
use crate::{Database, PersistenceError, UpdateState};

/// How long the buttons of an analysis work after the last message that got them.
const BUTTONS_TTL_SECS: i64 = 90 * 24 * 60 * 60;
/// How long the question about a deletion can be answered.
pub const QUESTION_TTL_SECS: i64 = 5 * 60;

/// Whose message shows an analysis.
#[derive(Debug, Clone, Copy)]
pub struct ItemMessage {
    /// The bot that sends the message.
    pub bot_id: i64,
    /// The person whose item it is.
    pub telegram_user_id: i64,
    /// The private chat, or `None` for the only one that the person has.
    pub chat_id: Option<i64>,
    /// The operation that the message is about.
    pub operation_id: Uuid,
}

/// What the buttons of an analysis carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemButtons {
    /// Asks for a new analysis.
    pub repeat: String,
    /// Asks the question about the deletion.
    pub delete: String,
}

/// What a button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemAction {
    /// Analyse the item again.
    Repeat,
    /// Ask whether the item is to be deleted.
    AskDeletion,
    /// Delete the item.
    Delete,
    /// Keep the item.
    Keep,
}

/// Whether a button still works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressState {
    /// It does.
    Live,
    /// Its time is over.
    Expired,
    /// It was pressed before, and it works once.
    Consumed,
}

/// A pressed button of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemPress {
    /// What it does.
    pub action: ItemAction,
    /// Whether it still works.
    pub state: PressState,
    /// The bot, the person and the chat of the message.
    pub scope: (i64, i64, i64),
    /// The capture that led to the item.
    pub capture: Uuid,
    /// The analysis that the message showed.
    pub analysis_id: Uuid,
}

/// The two new tokens of a question about a deletion.
#[derive(Debug, Clone)]
pub struct DeletionQuestion {
    /// Deletes the item.
    pub confirm: String,
    /// Keeps it.
    pub keep: String,
}

impl Default for DeletionQuestion {
    fn default() -> Self {
        Self {
            confirm: mint_token(),
            keep: mint_token(),
        }
    }
}

/// The message of the bot about an operation, as far as its buttons need it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FollowedMessage {
    /// Whose message it is.
    pub message: ItemMessageKey,
    /// Whether the operation is a new analysis of an item.
    pub is_repeat: bool,
}

/// The bot, the person and the chat of a message.
pub type ItemMessageKey = (i64, i64, i64);

impl Database {
    /// The message that shows how `operation_id` goes on, when it is in a private chat.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if the lookup fails.
    pub async fn followed_message(
        &self,
        operation_id: Uuid,
    ) -> Result<Option<FollowedMessage>, PersistenceError> {
        let row: Option<(i64, i64, i64, bool)> = sqlx::query_as(
            "select message.bot_id, owner.telegram_user_id, message.chat_id,
                    message.capture_id is not null
             from telegram.message_bindings message
             join telegram.private_chat_bindings owner using (chat_id)
             where message.operation_id = $1 and message.kind = 'operation'
             order by message.chat_id limit 1",
        )
        .bind(operation_id)
        .fetch_optional(self.pool())
        .await
        .map_err(PersistenceError::Query)?;
        Ok(
            row.map(|(bot_id, person, chat_id, is_repeat)| FollowedMessage {
                message: (bot_id, person, chat_id),
                is_repeat,
            }),
        )
    }

    /// The buttons for a message that shows `analysis_id`. Every message of a capture gets the same ones
    /// for the same analysis. `None` when the person has no such private chat.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if storage fails.
    pub async fn item_buttons(
        &self,
        message: ItemMessage,
        analysis_id: Uuid,
        now: i64,
    ) -> Result<Option<ItemButtons>, PersistenceError> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "insert into telegram.interaction_tokens
                 (token, surface, action, bot_id, telegram_user_id, chat_id, operation_id,
                  analysis_id, created_at, expires_at)
             select button.token, 'callback', button.action, $1, owner.telegram_user_id,
                    owner.chat_id, coalesce(shown.capture_id, $4), $5, to_timestamp($6),
                    to_timestamp($7)
             from telegram.private_chat_bindings owner
             cross join (values ($8, 'item_repeat'), ($9, 'item_delete')) as button (token, action)
             left join telegram.message_bindings shown
               on shown.operation_id = $4 and shown.chat_id = owner.chat_id
             where owner.telegram_user_id = $2
               and (owner.chat_id = $3
                    or $3 is null and 1 = (select count(*) from telegram.private_chat_bindings
                                           where telegram_user_id = $2))
             on conflict (bot_id, chat_id, telegram_user_id, analysis_id, operation_id, action)
                 where action in ('item_repeat', 'item_delete')
             do update set expires_at = greatest(interaction_tokens.expires_at, excluded.expires_at)
             returning action, token",
        )
        .bind(message.bot_id)
        .bind(message.telegram_user_id)
        .bind(message.chat_id)
        .bind(message.operation_id)
        .bind(analysis_id)
        .bind(now)
        .bind(now + BUTTONS_TTL_SECS)
        .bind(mint_token())
        .bind(mint_token())
        .fetch_all(self.pool())
        .await
        .map_err(PersistenceError::Query)?;
        let token = |wanted: &str| {
            rows.iter()
                .find(|(action, _)| action == wanted)
                .map(|(_, token)| token.clone())
        };
        Ok(token("item_repeat")
            .zip(token("item_delete"))
            .map(|(repeat, delete)| ItemButtons { repeat, delete }))
    }

    /// What the button with `token` does for exactly this bot, person and chat, under the message
    /// `message_id` of its item. `None` when it is no button of an item, or not one of theirs.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if the lookup fails.
    pub async fn item_press(
        &self,
        token: &str,
        scope: (i64, i64, i64),
        message_id: i64,
        now: i64,
    ) -> Result<Option<ItemPress>, PersistenceError> {
        let row: Option<(String, Uuid, Uuid, bool, bool)> = sqlx::query_as(
            "select action, operation_id, analysis_id, consumed_at is not null,
                    expires_at <= to_timestamp($5)
             from telegram.interaction_tokens button
             where token = $1 and bot_id = $2 and telegram_user_id = $3 and chat_id = $4
               and surface = 'callback' and operation_id is not null and analysis_id is not null
               and exists (select from telegram.message_bindings message
                           where message.bot_id = $2 and message.chat_id = $4
                             and message.message_id = $6 and message.removed_at is null
                             and coalesce(message.capture_id, message.operation_id)
                                 = button.operation_id)",
        )
        .bind(token)
        .bind(scope.0)
        .bind(scope.1)
        .bind(scope.2)
        .bind(now)
        .bind(message_id)
        .fetch_optional(self.pool())
        .await
        .map_err(PersistenceError::Query)?;
        Ok(
            row.and_then(|(action, capture, analysis_id, consumed, expired)| {
                Some(ItemPress {
                    action: match action.as_str() {
                        "item_repeat" => ItemAction::Repeat,
                        "item_delete" => ItemAction::AskDeletion,
                        "item_delete_confirm" => ItemAction::Delete,
                        "item_keep" => ItemAction::Keep,
                        _ => return None,
                    },
                    state: if consumed {
                        PressState::Consumed
                    } else if expired {
                        PressState::Expired
                    } else {
                        PressState::Live
                    },
                    scope,
                    capture,
                    analysis_id,
                })
            }),
        )
    }

    /// Whether the item of the message `message_id` was deleted. `None` when the message is not one about a
    /// capture in the private chat of this person.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if the lookup fails.
    pub async fn is_item_removed(
        &self,
        scope: (i64, i64, i64),
        message_id: i64,
    ) -> Result<Option<bool>, PersistenceError> {
        sqlx::query_scalar(
            "select message.removed_at is not null
             from telegram.message_bindings message
             join telegram.private_chat_bindings owner using (chat_id)
             where message.bot_id = $1 and owner.telegram_user_id = $2 and message.chat_id = $3
               and message.message_id = $4 and message.kind in ('operation', 'notice')
             limit 1",
        )
        .bind(scope.0)
        .bind(scope.1)
        .bind(scope.2)
        .bind(message_id)
        .fetch_optional(self.pool())
        .await
        .map_err(PersistenceError::Query)
    }

    /// The last repeat of the item of `press` that ended, as far as the chat knows. Every capture that led
    /// to the analysis counts.
    ///
    /// # Errors
    ///
    /// [`PersistenceError::Query`] if the lookup fails.
    pub async fn last_ended_repeat(
        &self,
        press: &ItemPress,
    ) -> Result<Option<Uuid>, PersistenceError> {
        sqlx::query_scalar(
            "select operation_id from telegram.message_bindings
             where bot_id = $1 and chat_id = $2 and kind = 'operation' and terminal
               and capture_id in (select operation_id from telegram.interaction_tokens
                                  where bot_id = $1 and chat_id = $2 and telegram_user_id = $3
                                    and analysis_id = $4 and action in ('item_repeat', 'item_delete'))
             order by id desc limit 1",
        )
        .bind(press.scope.0)
        .bind(press.scope.2)
        .bind(press.scope.1)
        .bind(press.analysis_id)
        .fetch_optional(self.pool())
        .await
        .map_err(PersistenceError::Query)
    }

    /// Settle the update and queue the question about the deletion, with the authority of its two
    /// buttons. While a question about the item waits for an answer, nothing is queued.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] if storage fails; then no effect remains.
    pub async fn record_deletion_question(
        &self,
        update_id: i64,
        press: &ItemPress,
        question: &DeletionQuestion,
        message: &NewOutboundJob,
        now: i64,
    ) -> Result<(), PersistenceError> {
        let (bot_id, person, chat_id) = press.scope;
        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        if !settle(&mut transaction, bot_id, update_id).await? {
            return Ok(());
        }
        let is_asked: bool = sqlx::query_scalar(
            "select exists (select from telegram.interaction_tokens
              where bot_id = $1 and telegram_user_id = $2 and chat_id = $3 and analysis_id = $4
                and action = 'item_delete_confirm' and consumed_at is null
                and expires_at > to_timestamp($5))",
        )
        .bind(bot_id)
        .bind(person)
        .bind(chat_id)
        .bind(press.analysis_id)
        .bind(now)
        .fetch_one(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        if !is_asked {
            sqlx::query(
                "insert into telegram.interaction_tokens
                     (token, surface, action, bot_id, telegram_user_id, chat_id, operation_id,
                      analysis_id, created_at, expires_at)
                 select button.token, 'callback', button.action, $1, $2, $3, $4, $5,
                        to_timestamp($6), to_timestamp($7)
                 from (values ($8, 'item_delete_confirm'), ($9, 'item_keep'))
                      as button (token, action)",
            )
            .bind(bot_id)
            .bind(person)
            .bind(chat_id)
            .bind(press.capture)
            .bind(press.analysis_id)
            .bind(now)
            .bind(now + QUESTION_TTL_SECS)
            .bind(&question.confirm)
            .bind(&question.keep)
            .execute(&mut *transaction)
            .await
            .map_err(PersistenceError::Query)?;
            let notice = bind_notice(&mut transaction, (bot_id, chat_id), press.capture).await?;
            let message = NewOutboundJob {
                operation_id: Some(notice),
                ..message.clone()
            };
            insert_outbound_job(&mut transaction, &message, now).await?;
        }
        transaction.commit().await.map_err(PersistenceError::Query)
    }

    /// Settle the update, take the authority of the question that `press` answered, and put `last` in
    /// place of the question. When the message of the question is not known, `last` is a new message; when
    /// the item was deleted meanwhile, the message says that already.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] if storage fails; then no effect remains.
    pub async fn close_deletion_question(
        &self,
        update_id: i64,
        press: &ItemPress,
        message_id: i64,
        last: &MessagePayload,
        now: i64,
    ) -> Result<(), PersistenceError> {
        let (bot_id, person, chat_id) = press.scope;
        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        if !settle(&mut transaction, bot_id, update_id).await? {
            return Ok(());
        }
        sqlx::query(
            "update telegram.interaction_tokens
             set consumed_at = to_timestamp($5), consumed_by_user = $2
             where bot_id = $1 and telegram_user_id = $2 and chat_id = $3 and analysis_id = $4
               and action in ('item_delete_confirm', 'item_keep') and consumed_at is null",
        )
        .bind(bot_id)
        .bind(person)
        .bind(chat_id)
        .bind(press.analysis_id)
        .bind(now)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        let row: Option<BindingRow> = sqlx::query_as(concat!(
            "select ",
            binding_columns!(),
            " from telegram.message_bindings
             where bot_id = $1 and chat_id = $2 and message_id = $3 and kind = 'notice'
             for update"
        ))
        .bind(bot_id)
        .bind(chat_id)
        .bind(message_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        let binding = row.map(binding_from_row);
        if !binding.as_ref().is_some_and(|binding| binding.removed) {
            let revision = match &binding {
                Some(binding) => {
                    Some(crate::projection_accept::next_revision(&mut transaction, binding).await?)
                }
                None => None,
            };
            let job = NewOutboundJob {
                bot_id,
                chat_id,
                kind: if binding.is_some() {
                    OutboundJobKind::EditMessageText
                } else {
                    OutboundJobKind::SendMessage
                },
                content_hash: last.content_hash()?,
                payload: last.clone(),
                operation_id: binding.map(|binding| binding.operation_id),
                revision,
                correlation_id: None,
                next_attempt_at: None,
            };
            insert_outbound_job(&mut transaction, &job, now).await?;
        }
        transaction.commit().await.map_err(PersistenceError::Query)
    }

    /// Settle the update and bind `message` to the new analysis `operation_id` of the item, so that it
    /// shows how the analysis goes on.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] if storage fails; then no effect remains.
    pub async fn record_item_repeat(
        &self,
        update_id: i64,
        press: &ItemPress,
        operation_id: Uuid,
        message: &NewOutboundJob,
        now: i64,
    ) -> Result<CaptureProjection, PersistenceError> {
        let (bot_id, _, chat_id) = press.scope;
        let mut transaction = self.pool().begin().await.map_err(PersistenceError::Query)?;
        if !settle(&mut transaction, bot_id, update_id).await? {
            return Ok(CaptureProjection::UpdateSettled);
        }
        let bound = sqlx::query(
            "insert into telegram.message_bindings (id, bot_id, operation_id, chat_id, capture_id)
             values ($1, $2, $3, $4, $5)
             on conflict (operation_id, chat_id) do nothing",
        )
        .bind(Uuid::now_v7())
        .bind(bot_id)
        .bind(operation_id)
        .bind(chat_id)
        .bind(press.capture)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;
        if bound.rows_affected() == 0 {
            return Ok(CaptureProjection::AlreadyBound);
        }
        insert_outbound_job(&mut transaction, message, now).await?;
        transaction
            .commit()
            .await
            .map_err(PersistenceError::Query)?;
        Ok(CaptureProjection::Recorded)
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
