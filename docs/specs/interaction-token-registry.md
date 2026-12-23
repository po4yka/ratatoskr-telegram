# Interaction token registry

The one place that gives meaning to the opaque tokens in callback buttons, `/start` deep links and
`/read` commands. The sender sees only the token; the action stays on the server.

## Tokens

- A token is 64 characters of `[A-Za-z0-9_-]` with at least 256 bits of randomness from the operating
  system. It fits the Telegram limits for callback data and deep links.
- Callback data and deep links carry only the token. They never carry a business payload, a resource
  address, a provider identity, a credential or a policy.
- The record in `telegram.interaction_tokens` holds the surface, the typed action, a bounded payload,
  the bot, Telegram user and chat, an optional expected message and dialogue version, the creation
  time, the expiry and the consumption.

| Surface | Actions |
|---|---|
| `callback` | `select_metadata`, `select_track`, `select_star`, `confirm`, `cancel` |
| `deep_link` | `operation_status` |
| `command` | `library_read` |

## Consumption

- A token works only when the surface, bot, Telegram user, chat, expected message and expected dialogue
  version match, and the expiry is strictly later than the time of use. At the expiry instant the token
  is expired.
- An invalid, expired, malformed, stale or foreign use gets a typed refusal and changes no dialogue,
  token, operation or outbound job.
- A token is single use. The transaction that checks its scope also consumes it and advances its
  dialogue. Of two concurrent uses, one gets the action and the other gets a refusal.
- A callback is always answered promptly, so that Telegram stops the progress indicator. The answer has
  no text. When the token is expired, consumed or stale, the chat also gets the message
  `This action has expired. Please start again.`, and no action runs.

## Library read tokens

- A `library_read` token names one accepted analysis on the server and carries no target or content.
- It is bound to the bot, the Telegram user, the internal user and the chat. It expires 15 minutes after
  issue and is single use. It needs no dialogue and no message binding.
- A use by another user, bot or chat releases no analysis id and gets the same refusal.

## Cleanup

- The pass from [Dialogue state](dialogue-state.md) deletes at most 100 tokens that are expired,
  consumed, or tied to a dialogue that ended or moved on. It can run repeatedly without harm.
- A deep-link token stays while its operation has a binding that is not terminal, because the
  dispatcher reads the owner of the operation from it.
- A deleted token gets the same answer as an expired one.
- Cleanup never deletes operations, message bindings, outbound jobs or other service state.

Tests: `crates/persistence/tests/interaction_tokens.rs`,
`crates/persistence/tests/interaction_cleanup.rs`, `services/webhook/tests/deep_links.rs`,
`services/webhook/tests/github_flow.rs`, `services/webhook/tests/library_commands.rs`.
