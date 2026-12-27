# Operation projection

How the progress of a Platform operation becomes edits of one Telegram message: no duplicate, no step
back, no storm of edits, and one final render. The follower that reads the stream is in
[Article capture](article-capture.md), and the queue that sends the edits in
[Outbound delivery](outbound-delivery.md).

## Accepting an event

- The consumer takes `platform.operation.progressed.v1` snapshots through a seam that does not depend on
  the transport. Delivery is at least once and has no order. This service produces no such event.
- One transaction applies the guards in this order:

| Order | Guard | Outcome when it stops the event |
|---|---|---|
| 1 | The event id was already consumed | `duplicate` |
| 2 | The operation has no binding | `unbound` |
| 3 | The binding is already terminal, or its item was deleted from the library | `post_terminal` |
| 4 | `occurred_at` is older than the newest accepted event | `stale` |
| 5 | The next revision is assigned | `recorded` |

- A stopped event creates no job. Only the `telegram_projection_events_total` counter records it.
- An event for an operation without a binding also stores no inbox row, so a redelivery after the
  binding exists still works.
- Progress never creates a message. Only an acknowledged send job with an operation reference can create
  a binding.

## Throttling

- An accepted non-terminal event becomes an edit job. Its earliest attempt is the last render time of the
  binding plus the render interval (4 seconds by default). The times are stored, so the throttle survives
  a restart.
- A newer revision supersedes the older edits that still wait. In a burst at most one intermediate edit
  per interval is eligible, and superseded edits never reach the Bot API.
- A terminal event does not wait for the interval, but it keeps the order of its chat.

## Terminal state

- The terminal statuses are `succeeded`, `partially_succeeded`, `failed` and `cancelled`. The other
  statuses are `accepted`, `queued` and `running`. An unknown status is an error, not a guess.
- The first terminal event sets the terminal flag of the binding and inserts the final render in one
  transaction. Later events for the binding are dropped and counted, so nothing overwrites the final
  render and it exists exactly once.
- One event may still change a terminal message: the late result of the same capture, which the follower
  brings when Platform could not give it at the end ([Article capture](article-capture.md)). It needs a
  terminal binding, takes the next revision, supersedes an edit that still waits, and moves no watermark.
- A [deletion of the item](library-removals.md) makes the last edit of all.

## Rendering

- A [new analysis](library-actions.md#analyse-again) of an item has its own words for every status.
- The status decides the lead of the message, with two exceptions: a running operation in the stage
  `analysis` shows "Text saved, analysing", and the result of a finished capture has its own text
  ([Article capture](article-capture.md)). Every other stage name is only shown.
- Stage names, messages, errors and warnings from a producer pass through an HTML escaper. Markup in
  them shows as text. Every render goes out with the HTML parse mode.
- The body is at most 3900 characters. It shows at most three error lines and three warning lines, then
  "+N more". The progress stream carries no error or warning lines today, so a followed operation shows
  the producer's message only.
- Only the final render can have a link to the source address and a button. The button is one deep link
  with an opaque token from the records of this service, or the page of the analysis in the web client.
  An analysis also has the buttons of the [library actions](library-actions.md). Non-terminal renders have
  none of them.
- A final render that only adds markup to the same text is still sent.

## Progress stream

- The stream client has a connect timeout equal to the call timeout, a read timeout of 45 seconds
  (`PLATFORM_STREAM_IDLE_TIMEOUT`, three keep-alive intervals of Platform) and no total timeout.
  `RATATOSKR__PLATFORM__TIMEOUT_SECONDS` never ends a stream that still receives bytes, keep-alive
  comments included.
- A stream without a byte for 45 seconds ends. The follower resumes it with `Last-Event-ID`.
- Request and response calls keep the total timeout, also while they read the body.
- An operation that stays queued for longer than the call timeout is followed over one connection,
  without reconnects and without a `follow_frame_failed` log line, until its terminal frame.

Tests: `services/dispatcher/tests/projection.rs`, `services/dispatcher/tests/capture_result.rs`, `crates/persistence/tests/projection_accept.rs`,
`crates/platform-api/tests/stream_timeouts.rs`, `services/dispatcher/tests/follow/slow_stream.rs`,
`crates/persistence/tests/message_bindings.rs`.
