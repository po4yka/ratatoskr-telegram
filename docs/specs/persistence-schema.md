# Persistence schema

The `telegram` PostgreSQL schema that this service owns, how it is applied, and the rules that the
database itself enforces. `schema.sql` is the definition; this page says what must hold.

## One schema, one file

- The service owns the schema `telegram` and no other. No foreign key leaves it. Ids of Platform are
  stored without a constraint.
- The definition is the root file `schema.sql`, embedded in the binary. A change edits it in place.
  There is no migration ledger and no second version.
- Ids and tokens are created by the application. No id column has a default, so an insert without one
  fails.
- No credential is stored.

## Applying it

- The webhook applies the schema to an empty database in one transaction, together with the SHA-256
  fingerprint of the file in `telegram.schema_fingerprint`. A failure leaves the database unchanged.
- A second application of the same file changes nothing and succeeds. Concurrent starts are safe.
- The dispatcher only verifies the schema and never creates it.
- A schema without a fingerprint, or with the fingerprint of another definition, stops the start of both
  roles and is not altered. A development database is created again instead.
- A PostgreSQL advisory lock serializes the application. Its key differs from the key of every other
  Ratatoskr service in the shared database, so a lock of another service never delays it.
- The database check in `/health/ready` comes from a background probe; see
  [Operator plane](operator-plane.md).

## Identities and chats

- `telegram.identities` has one row per `telegram_user_id`, with the optional Platform user id, a display
  snapshot, the access state (`enabled` or `disabled`) and timestamps.
- `telegram.chats` has one row per `chat_id`, with the type (`private` only), the access state and
  timestamps.
- `telegram.private_chat_bindings` connects a user to a private chat. A chat belongs to one user.
  `removals_cursor` is how far the chat has followed the [deletions](library-removals.md) of the library.

## Updates

- `telegram.updates` has the primary key (`bot_id`, `update_id`). A second insert of a pair reports a
  duplicate and changes nothing.
- The states are `accepted`, `processing`, `recovery_required`, `processed`, `unsupported`, `failed` and
  `denied`. The first three hold the parsed payload, and the others never do. Only `processing` has a
  lease.
- A state change for an update that was never admitted fails and writes nothing.

## Messages and jobs

- `telegram.message_bindings` has one row per operation and chat. `retry_of` names the ended operation
  that this one replaced after a resend, and is empty otherwise. A row of the kind `question` waits for
  the answer to a [question to the library](library-questions.md), whose id is its `operation_id`. A row of
  the kind `notice` is a further message about the capture `capture_id`, and its own `operation_id` names
  nothing at Platform. A row of the kind `operation` with a `capture_id` is a
  [new analysis](library-actions.md) of the item of that capture. `removed_at` says that the item was deleted.
- `telegram.inbox` has one row per consumed event id.
- `telegram.outbound_jobs` stores the whole payload, so text, parse mode and buttons are the same after a
  restart. `outcome_unknown` is a state of its own, apart from retryable, sent and failed work.
- A known acknowledgement of Telegram records the job state and all its local effects (binding, message
  id, notification decision, render progress) in one transaction. If one effect fails, none is stored,
  and the transaction is repeated without another request to Telegram.

## Dialogues and tokens

- `telegram.dialog_states` and `telegram.interaction_tokens` store what
  [Dialogue state](dialogue-state.md) and the
  [interaction token registry](interaction-token-registry.md) describe. The surfaces, actions, steps and
  lifecycles are closed lists in the schema.
- Consuming a callback token locks the dialogue and advances its expected version. When confirm and cancel
  race, one wins and the other changes nothing.
- A token of an [item](library-actions.md) names its capture and its analysis, and no dialogue. A unique
  index keeps one pair of buttons for a capture and its analysis in a chat.
- A dialogue in `submitting` references the update that released it. The reference is written in the same
  transaction, and no other update can replace it. It holds no token and no credential.
- A deep-link token names its operation and has an object payload with a source address or the facts of a
  stored blob. A row with neither is refused. Forward provenance is optional.
- No GitHub token, Platform session, raw provider response, raw callback payload, private message body or
  free-form policy is stored.
- The cleanup never leaves the `telegram` schema and never removes operations, bindings, updates or jobs.
  It empties the content of finished jobs ([Outbound delivery](outbound-delivery.md)).

## Notifications

- `telegram.notification_preferences` has one policy per bound user and chat: the global switch, the
  quiet-hours mode and bounds, the high-priority bypass, a version for optimistic updates, and
  timestamps. Class overrides are in `telegram.notification_class_preferences`.
- The first visit to the settings of a bound chat creates the default policy: enabled, quiet hours
  `inherit`, no bypass.
- The database refuses custom quiet hours that are absent, equal or outside 0 to 1439 minutes, and a
  policy for a chat that is not bound to the user. The earlier policy stays.
- `telegram.notification_decisions` has at most one row per notification and chat, with the class, the
  source event, the outcome, the release time and the job. When two transactions admit one notification
  for one chat, one wins. Two eligible chats of one user each get their own decision.
- `telegram.notification_transport_failures` holds only the stream sequence, the event id, the failure
  class and the time.

Tests: `crates/persistence/tests/schema.rs`, `crates/persistence/tests/updates.rs`,
`crates/persistence/tests/bindings.rs`, `crates/persistence/tests/interaction_state_schema.rs`,
`crates/persistence/tests/interaction_tokens.rs`, `crates/persistence/tests/dialogues.rs`,
`crates/persistence/tests/notification_preferences.rs`,
`crates/persistence/tests/notification_admission.rs`.
