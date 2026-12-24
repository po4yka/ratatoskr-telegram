# Update intake

How the webhook admits a Bot API update: the checks before it is stored, deduplication, the fast
acknowledgement, and the durable work that survives a restart. Telegram sees the HTTP answers, and an
operator sees the outcome metrics and the rows in `telegram.updates`.

## Request checks

The route is `POST /webhook`. The checks run in this order, and a rejected request writes nothing to
the database and never reaches schema parsing.

| Order | Check | Answer when it fails |
|---|---|---|
| 1 | `X-Telegram-Bot-Api-Secret-Token` equals the configured webhook secret, compared in constant time | 401 |
| 2 | The method is POST | 405 |
| 3 | The content type is `application/json` (parameters are ignored) | 415 |
| 4 | A declared `Content-Length` is not above `RATATOSKR__WEBHOOK__MAX_BODY_BYTES` | 413 |
| 5 | The streamed body stays inside the same cap; a longer body is cut off at the cap | 413 |
| 6 | The body parses as an update | 200, see below |
| 7 | The queue has free capacity (1024 updates) | 503 |
| 8 | The database accepts the update row | 503 |

- The secret is checked before any body byte is read. A request without it gets 401 even when its
  method is wrong too.
- The 413 answer says that the body exceeds the configured limit. It does not give the number.
- A 503 leaves no partial effect, so a retry by Telegram can succeed later.

## Malformed and unsupported updates

- A body that is not valid JSON, or that has no usable `update_id`, gets 200, so that Telegram does not
  retry it for ever. It is logged with a failure class (`json_syntax`, `schema_mismatch`, `truncated`,
  `unreadable`) and without its content. No row is written.
- A well-formed envelope with a kind that this build does not know, or does not act on, is not
  malformed. It gets 200, exactly one row is stored, and the row settles as `unsupported`.
- The service acts on `message`, `edited_message` and `callback_query`.

## Deduplication

- Each admitted update is stored in `telegram.updates` under the key (bot id, `update_id`) before any
  handoff. The insert is the deduplication decision.
- A redelivery of a stored pair gets 200, is counted as `deduplicated`, creates no second row and is
  processed once.
- Identity decides, not order. An `update_id` below the highest seen id is processed when it is new,
  and dropped when it is already stored.

## Acknowledgement before work

- The route answers after admission and never waits for domain work. Requests complete promptly while
  the worker is blocked.
- The parsed update that the worker needs is durable before the 200. If it cannot be stored, the
  answer is the retryable 503.
- The database is the work authority. The in-process queue only wakes the worker, so an update whose
  wake-up is lost, or whose webhook process stops, is still found and processed by a later worker.

## Processing and recovery

- The worker claims due rows from `telegram.updates` with a 30 second lease and looks for work at least
  every second.
- A row moves from `accepted` to `processing`, then to one terminal state: `processed`, `unsupported`,
  `failed` or `denied`.
- The transition to a terminal state removes the payload in the same statement. The row then holds only
  the deduplication and audit fields.
- When an idempotent external command may have been accepted and its local result is not committed yet,
  the row keeps its payload and is retried after one second with the same external identity. This
  covers an accepted capture whose local projection failed, and a confirmed GitHub action whose
  response is uncertain or whose result could not be stored. The payload goes only after the local
  handoff commits, or after an explicit refusal is rendered.
- After eight claims without a terminal state the row becomes `recovery_required`. This includes claims
  whose processing was interrupted, so an update that ends its worker cannot restart the process forever.
  Automatic recovery stops, and the payload stays for inspection
  ([Operational recovery](operational-recovery.md)).
- A stored payload that no longer parses, and an access policy that cannot be read, settle as `failed`.

## Observability

- Every request increments `telegram_webhook_requests_total` with one outcome: `accepted`,
  `deduplicated`, `unauthorized`, `too_large`, `wrong_media_type`, `method_not_allowed`, `malformed` or
  `overloaded`. Admission time goes to a histogram.
- Rejections and malformed bodies are logged by class. An accepted update is counted, not logged.
- No label or log line holds a request body, a secret, a chat id or message text.

Tests: `services/webhook/tests/intake.rs`, `crates/persistence/tests/updates.rs`,
`services/webhook/tests/capture_recovery/mod.rs`.
