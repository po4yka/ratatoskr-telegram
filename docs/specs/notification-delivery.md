# Notification delivery

How a notification that Platform raised becomes one message in the private chat of its recipient,
according to the preferences that the recipient set with `/settings`.

## Settings

| Form | Effect |
|---|---|
| `/settings` | Shows the current policy |
| `/settings notifications on\|off` | The global switch |
| `/settings notification <class> on\|off\|inherit` | The override for one known class |
| `/settings quiet-hours inherit\|disabled\|HH:MM-HH:MM` | The quiet hours, in UTC |
| `/settings high-priority-bypass on\|off` | Whether high priority passes quiet hours |

- The known classes are `operation_completed`, `operation_failed`, `analysis_ready`, `backup_outcome`,
  `watch_triggered`, `archive_imported`, `budget_reached` (a spending limit was reached, for AI work or for
  the paid API of a provider) and `site_published` (a new release of a site became current). The list is the registry of the
  [notification contract](https://github.com/po4yka/ratatoskr-contracts/blob/main/docs/specs/notification-contracts.md),
  and the metrics name a class only when it is in that list.
- The policy belongs to one user and one bound private chat. The access gate checks both on every update,
  so another user or chat cannot change it. A change of one class leaves the others as they are.
- A wrong form, such as equal or out-of-range times or an unknown class, gets one usage reply and stores
  nothing. There is no dialogue to continue.

## Admission

- The dispatcher consumes only `platform.notification.raised.v1` envelopes from the subject
  `evt.platform.notification.raised.v1`. It checks the envelope, that the tenant is the recipient, and
  the typed payload.
- Eligible chats come only from `telegram.private_chat_bindings` of an enabled identity whose
  `internal_user_id` is the recipient, with an enabled chat. A chat id that looks like a Telegram user id
  is never enough.
- Each notification has one decision per chat. The same notification under a new event id creates no
  second decision and no second job.
- A recipient without an eligible chat is recorded as undeliverable. Nothing is sent, and the message is
  acknowledged, not retried.
- A malformed envelope, another event type or an invalid payload creates no job. Only the failure class
  (`wrong_event_type`, `invalid_envelope`, `invalid_notification`), the stream sequence and the event id
  are stored, never the content.

## Policy

- The global switch and the class override apply before anything is queued. A disabled class gives the
  decision `suppressed`, without a job.
- An entry of a feed gets no message of its own, because the daily summary names it. So `analysis_ready`
  is `suppressed`, whatever the preferences say, when its `operation_ref` names an operation whose
  `origin` is `feed` in `GET /v1/operations/{operation_id}` of Platform. The dispatcher reads the
  operation with the session of the recipient, before it reads the analysis.
- It is `suppressed` too when that operation has `item_removed`, because the user deleted the item.
- An operation that Platform does not know, or with another origin, is no entry of a feed. When Platform
  cannot answer, the message is redelivered as for the analysis below, and the fifth delivery sends it
  rather than lose it.
- A custom window of the user wins over the hint of the producer. `inherit` uses a valid hint, and
  `disabled` ignores it.
- A notification inside the window waits until the end of the window, unless its priority is high and the
  user allowed the bypass. A window whose start is later than its end crosses midnight.
- A well-formed class that this build does not know is stored as it is and follows the global switch.

## Message

- The message holds the title and the optional detail, both escaped, so they cannot add tags, links or
  buttons. Except for a ready analysis, it holds no link or button of its own.
- `analysis_ready` announces an analysis that was deferred when its capture ended. When it names one in
  `analysis_ref`, the message shows that analysis as [Article capture](article-capture.md) describes it,
  without the "Source" link, read with the session of the recipient. It has the buttons of the
  [library actions](library-actions.md) when the event names the operation.
- `analysis_ready` without `analysis_ref` shows its title and its detail, without a read and without a
  button. So Channel Digests announces a scheduled digest: the detail holds the address of its page as
  text, which Telegram makes a link.
- `watch_triggered` announces the daily summary of the feeds in the same way: its detail holds the address
  of the page of the feeds as text.
- When Platform does not know the analysis, the message holds the title and the detail only. When
  Platform cannot answer, the bus message is redelivered after 30 seconds; the fifth delivery sends the
  title and the detail, with the button to the page of the analysis when the web address is configured.
  One read, of the operation or of the analysis, takes at most 20 seconds.
- A message that names an operation in `operation_ref` answers the message of that operation in the same
  chat. Without such a message, or after the person deleted it, it stands alone. A
  [deletion of the item](library-removals.md) changes the notification too.
- A raw domain payload, credential, provider error, username, URL with a secret or trace is never
  rendered or logged.

## Delivery

- The job uses the queue of [Outbound delivery](outbound-delivery.md), with its order, rate limits, retry
  bound and priority below direct responses.
- A decision is `delivered` only after Telegram acknowledges the message. A blocked bot or a forbidden
  chat ends in a permanent failure, without endless retry.
- The bus message is acknowledged after the decision commits. An invalid message is terminated. When the
  database fails, the message is redelivered after 2 seconds.
- One notification is open at a time: the dispatcher asks for the next one when it has answered the last,
  and reports progress every third of the ack wait. So a slow Platform or a queue causes no redelivery, and
  the delivery count of a notification is the count of its own tries.

## NATS connection

- The dispatcher opens the durable `ratatoskr_telegram_notifications` in the stream `ratatoskr_events`.
  It never creates or changes the durable, and it checks its configuration before use.
- The connection uses the inbox prefix `_INBOX_telegram`, defined once. The dispatcher needs no
  subscription wider than `_INBOX_telegram.>`. With the default prefix, the JetStream requests get no
  reply and time out.
- When the bus is lost while the dispatcher waits for a notification, the readiness check
  `notification_bus` fails within about 10 seconds. The dispatcher connects again every second and goes on
  after the return of the bus.
- The dispatcher does not use the fleet crate `ratatoskr-service-runtime`. This is the only consumer here
  and nothing is published to the bus, and the crate gives a consumer neither the stream sequence, which is
  stored for a refused message, nor the backlog, which is a metric.
- `deploy/nats/identity.conf` is a copy of the `TELEGRAM` stanza in Platform's `ratatoskr.conf`. The two
  match except for comments, whitespace and the nkey.

Tests: `services/webhook/tests/settings.rs`, `services/dispatcher/tests/notifications.rs`,
`services/dispatcher/tests/analysis_ready.rs`, `services/dispatcher/tests/notification_pull.rs`,
`services/dispatcher/tests/inbox_prefix.rs`, `services/dispatcher/tests/runtime.rs`,
`crates/persistence/tests/notification_admission.rs`,
`crates/persistence/tests/notification_preferences.rs`,
`crates/persistence/tests/notification_outbound.rs`.
