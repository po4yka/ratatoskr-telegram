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
- A new attempt after a failed or cancelled operation adds the id of that operation to the key, so that
  Platform starts a new operation. Every repeat of the same attempt derives the same key. See
  [Resend](#resend).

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
  acknowledgement job, and settles the update as `processed`. So an update that is processed again has had
  no effect in the chat yet.
- If that transaction fails, nothing of it remains and the update stays recoverable. A retry after a
  restart uses the same key and converges on the accepted operation.
- An operation has one acknowledgement in a chat. A submission that resolves to an operation that already
  has a binding there is a [resend](#resend).
- A progress frame that arrives while the acknowledgement is still queued counts for the binding, and
  renders once the message exists. So an operation that ends before its acknowledgement was sent still
  shows the acknowledgement first and then gets one edit with the final text, also when Telegram delays the
  acknowledgement with a `429`.

## Resend

- A resend is a new update whose submission resolves to an operation that this chat already knows. It
  holds for a link and for a file, for as long as Platform keeps the key.
- The newest attempt at the input decides. `message_bindings.retry_of` names the ended operation that an
  attempt replaced, and the end of that chain in this chat is the newest attempt. The worker reads its
  state from Platform with the session of the sender.
- Every resend gets one new message:

| What Platform says | What the user gets |
|---|---|
| The operation has not ended | "Already being worked on", and that the earlier message shows the progress |
| It ended with an analysis | The analysis, with the text and the button of the [result](#result-of-a-capture) |
| It ended with an analysis that Platform cannot return now | "Already saved", that the analysis cannot be shown right now, and its button |
| It ended with a result, without an analysis that the user can read, or with one that comes later | "Already saved" |
| It failed or was cancelled, its analysis failed for good, or the user deleted its item | A new operation with its own acknowledgement, followed as usual |
| The state cannot be read | "Already sent to Ratatoskr", and the advice to send it again in a few minutes |

- The analysis fails for good when Platform reports a `knowledge.analysis.*` warning other than
  `knowledge.analysis.deferred` and no analysis. The new operation is a new paid call.
- The earlier message stays the one that the progress edits. An answer that shows the analysis remembers
  its capture, so a [deletion](library-removals.md) of the item reaches the answer too.
- The answer and the settlement of the update are one transaction. A redelivery, or a retry after a
  restart, sends nothing twice. An attempt that Platform accepted before a restart is reached again,
  because its key depends only on the input and the ended operation.
- An edited message whose link or file is already known gets no answer and starts no new attempt.
  Telegram also reports an edit when nobody edited the message.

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

## Result of a capture

The progress stream names no result. When it ends with `succeeded` or `partially_succeeded`, the
dispatcher reads the operation, and then the analysis that it names, with the session of the person who
sent the capture. The one message of the capture is edited; no second message is sent, and an edit gives
no push.

| What Platform says | What the message shows |
|---|---|
| A result `knowledge.analysis` with the target `analysis:<uuid>` | The analysis |
| `partially_succeeded` with the warning `knowledge.analysis.deferred` | The text is saved and the analysis follows; no button |
| `partially_succeeded` with a `content.document` and any other warning | The text is saved, without an analysis; no button |
| `succeeded` with a `social.post` and no `knowledge.analysis` | The post is saved, without an analysis; if its text is missing, the user can open the post in the browser and save it with the Ratatoskr extension; no button |
| Anything else, such as only a `content.document` | The final message below |

- A `social.post` does not say whether the text of the post is known, so the message does not claim that
  it is missing.
- The analysis shows its title, its summary and its key points, all escaped, and a "Source" link to the
  captured address. The visible text is at most 3900 characters, counted after the entities are parsed.
  The title is cut at 256 and the summary at 2000 characters. A key point is shown whole, and "+N more"
  counts those that do not fit. An analysis without a summary and key points shows its title and "The
  analysis is ready."
- The access is checked again first: the identity and the private chat that holds the message must still
  be enabled. Otherwise nothing is read and the final message below stays.
- The "Open" button leads to `<web address>/documents/<analysis id>`, where the web address is
  `RATATOSKR__PLATFORM__WEB_BASE_URL`. Without that key an analysis has no such button. The buttons of the
  [library actions](library-actions.md) follow below it.
- When Platform does not know the operation or the analysis (404), the final message below stays.
- When Platform cannot answer, the final message appears after that first attempt, and its button leads to the page of the
  analysis when both the page and the web address are known. The dispatcher reads again after 5, 15, 30,
  60 and 120 seconds and edits the message when it gets the result. After that the message stays as it is.
  The further reads live in memory, so a restart of the dispatcher ends them.
- A capture that began on the web or in the browser extension has no message here and gets none.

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
`services/webhook/tests/capture_resend/mod.rs`,
`services/webhook/tests/capture_identity/mod.rs`, `services/webhook/tests/deep_links.rs`,
`services/dispatcher/tests/follow/main.rs`, `services/dispatcher/tests/end_to_end.rs`,
`crates/persistence/tests/capture_projection.rs`, `crates/platform-api/tests/session.rs`,
`crates/platform-api/tests/stream_timeouts.rs`.
