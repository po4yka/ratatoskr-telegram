# Outbound delivery

How every message and edit reaches Telegram: one durable queue, ordered in each chat, limited in rate,
with bounded retries and an honest state when the result is unknown.

## Jobs

- Every `sendMessage` and `editMessageText` is a row in `telegram.outbound_jobs` before any network call.
  A process exit loses no job; a sender that starts later finds it in PostgreSQL without a trigger.
  The one exception is the sign-in code of `/login`, which no table may hold; see
  [Web sign-in](web-sign-in.md).
- A row holds the bot id, chat, method, the whole rendered payload (HTML text, optional inline keyboard,
  the answered message, and whether the link preview is off), a content hash that covers the markup, the correlation id and the attempt state.
- The payload goes to the Bot API as stored. Parse mode and buttons survive the queue, restarts and
  retries. A job without markup sends no markup fields.

| State | Meaning |
|---|---|
| `ready` | Waits for its first attempt |
| `sending` | Claimed under a lease (60 seconds by default) |
| `retry_wait` | Waits for another attempt |
| `sent` | Acknowledged, or the edit changed nothing |
| `superseded` | A newer revision made the edit pointless |
| `failed_permanent` | Will not be delivered |
| `outcome_unknown` | Telegram may have applied a send |
| `cancelled` | A message about an item that was [deleted](library-removals.md) before the send |
| `planned` | Reserved; no code sets it today |

- 7 days after its last change, a job that is `sent`, `superseded`, `failed_permanent`,
  `outcome_unknown` or `cancelled` loses its content: the cleanup of the webhook, once a minute and at
  most 100 jobs at a time, sets the payload to `{}`. The row stays with its ids, state and content hash,
  because a notification decision and a recovery can reference it. No claim takes such a job. The jobs of a
  [deleted item](library-removals.md) lose their content at once.

## Order and priority

- At most one job per chat is in flight while its lease holds. Claims are serialized in the database, so
  two claims at the same moment, from one process or several, never take two jobs of one chat.
- In one chat and one delivery class, due jobs go out in the order in which they were enqueued.
- A job in `retry_wait` keeps its place, whatever put it there: a transient failure, a `429` or a local
  rate limit. No later job of the same chat and class passes it.
- A `ready` job with a future attempt time, such as a throttled edit or a deferred notification, blocks
  nothing.
- Between classes, a direct response goes before a background notification. A notification whose event is
  older than 300 seconds goes first, so that it cannot starve. A notification in `retry_wait` does not
  hold back a direct response.
- There is no order between chats.
- The schema also has the class `projection`, between the two. Today the edits of an operation are stored
  as `direct`.

## Rate limits

- Every call passes a minimum interval per chat (1200 ms by default) and a global budget (25 calls per
  second by default).
- On `429` the job is due again no earlier than `retry_after` plus jitter. The chat cools down for that
  time, and `telegram_rate_limit_waits_total` counts it.
- A deferral by the local limiter and a `429` each use one attempt of the job.

## Outcomes

| Result of a call | Effect |
|---|---|
| Success | `sent` |
| `message is not modified` | `sent`; the rendered revision advances |
| A refusal that proves the write was not applied | Transient: retry with exponential backoff and jitter |
| `429` | Retry after the given delay |
| Blocked bot, unknown chat, lost membership, message not editable or gone, invalid payload, migrated chat | `failed_permanent` at once |
| Network error, local I/O error, unreadable response | Unknown |

- A transient failure is retried up to the attempt bound (5 by default), with a backoff from 2 to 300
  seconds. After the last attempt the job is `failed_permanent`.
- An unknown outcome of a send becomes `outcome_unknown` after that attempt and is never sent again
  automatically. Only an operator can start a new attempt
  ([Operational recovery](operational-recovery.md)).
- An unknown outcome of an edit follows the transient rule, because an edit is idempotent.
- An unrecognized error text from Telegram counts as transient.

## Edits and bindings

- Before the call, the sender compares the revision of an edit with the last rendered revision of its
  binding. An edit that is not strictly newer becomes `superseded` and never reaches the Bot API.
- An acknowledged send with an operation reference stores the returned message id in its binding. An
  unacknowledged attempt never records a message id.
- When Telegram says that the message is gone or cannot be edited, the binding forgets it. The next
  revision sends a fresh message, except for a [deleted item](library-removals.md).

## Restart and shutdown

- After Telegram acknowledges a send, one transaction records the job state, the message id, the binding
  and the rendered revision. If that transaction fails, only the local recording is retried (three
  attempts), never the send.
- A job left in `sending` by a crashed process is resolved after its lease. An edit can be claimed again,
  with its attempt count raised. A send becomes `outcome_unknown` without another call.
- A late result from a sender whose claim was replaced is rejected.
- After a shutdown signal no job is claimed. A call that already started settles inside the grace window.

## Notifications in the queue

- A notification deferred by quiet hours cannot be claimed before its release time. After it, the one
  existing job joins the normal order. Repeated wake-ups create no second job.

Tests: `crates/persistence/tests/outbound.rs`, `crates/persistence/tests/outbound_claim_order.rs`,
`crates/persistence/tests/outbound_recovery.rs`, `crates/persistence/tests/outbound_cleanup.rs`,
`crates/persistence/tests/notification_outbound.rs`, `services/dispatcher/tests/delivery.rs`,
`services/dispatcher/tests/delivery_retry_order.rs`,
`services/dispatcher/tests/delivery_unknown.rs`, `services/dispatcher/tests/payload.rs`.
