# Article capture

How a private message with a link becomes one Platform capture, is acknowledged in one message, and is
followed to a truthful final result. [Attachment ingestion](attachment-ingestion.md) adds the PDF path,
and [Operation projection](operation-projection.md) the rules for each edit.

## Which messages capture

| Message from an authorized sender in a private chat | Result |
|---|---|
| Text that is one http(s) URL | Capture |
| A canonical GitHub repository URL (`https://github.com/owner/repository`) | [GitHub repository flow](github-repository-flow.md), no capture |
| `/summarize <url>` with a usable URL, a GitHub repository URL included | Capture, because the command names the content |
| A forwarded message with an http(s) link in its text or caption | Capture of the first link in message order |
| A forwarded message without a link | The attachment rules; `unsupported` when it has no supported attachment either |
| Other text, `/summarize` without an argument, `/summarize ftp://...` | `unsupported`: no submission, no reply, class-only telemetry |

- A URL is at most 2048 characters long.
- For a forward, the intent record keeps the origin kind, the origin ids and the original date, and the
  submission carries them.

## Idempotency key

- The key is `hex(sha256("capture.v2|" || sender || "|" || route path || "|" || request body bytes))`.
  The same function produces the route path and the body for the key and for the request, so a key
  always describes the body that is sent.
- The same sender, route and body give the same key, and Platform answers with the original operation.
  A different sender, route or body member gives another key and another operation.
- A bare link and the same link forwarded are therefore two operations. Each one gets its own
  acknowledgement.
- Before the key is derived, a URL is trimmed and its scheme and host are lowercased. Any other
  difference makes another key.
- For an attachment the body holds the SHA-256 digest of the bytes. The same file converges on one
  operation, and a different file does not.
- Planned: a deliberate retry after a failed operation salts the key with the failed operation id, so
  that it creates a new operation. The key function accepts the salt, but nothing passes one yet. A
  resend of the same link after a failure replays the failed operation.

## Platform session

- The service signs a short-lived Ed25519 identity assertion and exchanges it on
  `POST /v1/sessions/telegram` for a bearer credential. The assertion has the issuer
  `ratatoskr-telegram`, the Telegram user id as subject, the configured Platform audience and a
  single-use nonce.
- Capture submissions and operation reads use that credential.
- A session is cached per sender until 5 minutes before it expires, then exchanged again. Concurrent
  callers share one exchange.
- The signing key exists only as a configuration secret.

## Submission and failures

- A transient failure (network, timeout, server error, rate limit, conflict) gets two attempts in
  total. After the second the update settles `failed`, and the sender gets the reply that the service is
  temporarily unavailable.
- A permanent refusal settles `failed` after the first attempt, with the reply that the item could not
  be saved.
- When Platform rejects the credential, the worker removes it from the cache only if it is still the
  current entry, exchanges a new session and submits once more. A second rejection is a permanent
  refusal. This holds for URL and blob captures.
- A capture that was never accepted gets no acknowledgement.
- The log and `telegram_capture_submissions_total` name only the class of a failure.

## Acknowledgement

- After Platform accepts, one transaction stores the message binding, the owner-bound intent and one
  acknowledgement job.
- If that transaction fails, nothing of it remains and the update stays recoverable. A retry after a
  restart uses the same key and converges on the accepted operation.
- A submission that resolves to an operation that already has a binding in the chat adds no second
  acknowledgement.
- A progress frame that arrives while the acknowledgement is still queued counts for the binding, and
  renders once the message exists.

## Following the operation

- The dispatcher follows every bound operation that is not terminal through Platform's SSE stream
  `GET /v1/operations/{id}/events`, with one follower per operation. A terminal binding opens no stream.
- The frame id is the event id for deduplication, and the frame timestamp is the occurrence time. A
  replayed frame causes no second edit.
- A reconnect sends the last seen event id. Every open or reconnect uses a session that is valid at that
  moment.
- At most 64 operations are followed at the same time. A scan that runs every 5 seconds starts the missing
  followers.
- No failure removes a binding from that scan, so a process restart is never needed. A failed owner lookup
  or session exchange ends the follower at once. A stream that does not open or closes early is retried
  after 2 seconds, and the third such result in a row without a frame ends the follower.
- A stream that is silent for 45 seconds, three keep-alive intervals of Platform, counts as closed.
- Following stops for good only when the stored binding is terminal.

## Final message

- Success: the status, the safe detail line of the producer, and an "Open" button with
  `https://t.me/<bot>?start=<token>`. A URL capture also has an escaped link to the captured address. An
  attachment capture names the media type and the size instead, never an invented link.
- Failure: the failed status, safe error detail when the producer gave it, and the advice to resend the
  input. There is no button, no retry control and no invented summary.
- When the operation has no live intent, or no bot username is configured, the message has no button and
  the render still succeeds.

## Deep links

- The button carries only an opaque token from the
  [interaction token registry](interaction-token-registry.md). It is valid for 30 days and works once.
- `/start <token>` is read only as an opaque token. A URL, JSON, a provider id or any value outside the
  token grammar is rejected without a lookup.
- The record binds the bot, the Telegram user, the chat, the action, the operation, the presentation
  payload, the expiry and the consumption. All of the scope must match.
- An invalid, expired, reused, malformed or foreign token resolves to no intent, and the answer does not
  show whether a record exists. A use by another user leaves the token available to its owner. No
  operation state changes.

Tests: `services/webhook/tests/capture.rs`, `services/webhook/tests/capture_submission/mod.rs`,
`services/webhook/tests/capture_failures/mod.rs`, `services/webhook/tests/capture_recovery/mod.rs`,
`services/webhook/tests/capture_identity/mod.rs`, `services/webhook/tests/deep_links.rs`,
`services/dispatcher/tests/follow/main.rs`, `services/dispatcher/tests/end_to_end.rs`,
`crates/persistence/tests/capture_projection.rs`, `crates/platform-api/tests/session.rs`,
`crates/platform-api/tests/stream_timeouts.rs`.
