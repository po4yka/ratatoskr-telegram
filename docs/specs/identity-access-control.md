# Identity and access control

Which Telegram users may use the bot, how the first user is created, and what a refused sender sees
(nothing). The sender and the operator see this behaviour.

## The gate

The worker checks every `message`, `edited_message` and `callback_query` update before any domain
action. It reads the sender's row in `telegram.identities` and the chat row in `telegram.chats`. A
refused update never reaches domain processing and settles as `denied`.

| Denial class | Cause |
|---|---|
| `unknown_sender` | No identity row, or no usable sender |
| `disabled_identity` | The identity row is disabled |
| `non_private_chat` | The chat is not private, or the update has no resolvable chat |
| `disabled_chat` | The private chat is known and disabled |

- An enabled identity in an enabled private chat passes. The gate then creates the chat row when it is
  absent and binds the chat to the sender in `telegram.private_chat_bindings`.
- A refused group or supergroup gets no chat row.
- The gate never creates an identity row. A user is not enrolled by a first message.

## The owner

- At startup the webhook makes sure that an identity row exists for the configured owner
  (`RATATOSKR__ACCESS__OWNER_TELEGRAM_USER_ID`). It inserts one enabled row only when none exists.
- An existing row stays as it is. An owner that was disabled stays disabled after a restart.

## A denial reveals nothing

- A denied update produces no reply and no Bot API request.
- The sender cannot tell the denial classes apart.
- Logs and metrics record the denial class only. They never hold a Telegram user id, a chat title, a
  name or message content.

Tests: `services/webhook/tests/intake.rs`, `services/webhook/tests/boot.rs`,
`crates/persistence/tests/bindings.rs`.
