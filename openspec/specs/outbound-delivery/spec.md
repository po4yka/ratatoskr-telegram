# outbound-delivery Specification

## Purpose
Delivers Telegram Bot API writes on behalf of the service through one durable, ordered, rate-limited queue: every send and edit is a persisted job with an explicit lifecycle, per-chat FIFO ordering, bounded retries, and idempotent edits, so projections and later command flows can enqueue work and trust it to be delivered truthfully exactly as far as it got - across restarts included.

## Requirements

### Requirement: Operation events are consumed deduplicated and order-tolerant

The consumer SHALL accept `platform.operation.progressed.v1` snapshots over a transport-independent seam whose contract is at-least-once delivery with no ordering guarantee, and SHALL drop an event whose envelope `event_id` was already consumed, recording the duplication. Subjects follow the contracts store's `evt.*` grammar; this service owns no producer side.

#### Scenario: Redelivered event changes nothing twice

- **WHEN** the same progressed snapshot arrives twice under one envelope event id
- **THEN** the second arrival produces no new outbound job and increments the duplicate counter

### Requirement: Guard precedence protects the bound message

For each event naming a bound operation the consumer SHALL apply guards in one transactional step, in this order: inbox deduplication; terminal-state check; staleness by envelope `occurred_at`; revision comparison. An event older than the newest already accepted for its binding SHALL be ignored without effect.

#### Scenario: Out-of-order progress cannot regress the render

- **WHEN** a running-stage snapshot arrives after a newer running snapshot for the same operation has been accepted
- **THEN** the older event is dropped by staleness and no edit job is created

### Requirement: Progress renders are throttled by durable rescheduling

The consumer SHALL enqueue every accepted non-terminal render as an edit job whose earliest attempt honors the binding's minimum render interval, computed from stored timestamps rather than in-process timers, so throttling survives restarts. Terminal transitions bypass the interval delay but not per-chat ordering.

#### Scenario: A progress burst does not storm Telegram

- **WHEN** ten progress ticks for one operation arrive within one second while the interval is four seconds
- **THEN** at most one intermediate edit becomes eligible per interval window and superseded intermediates never reach the Bot API

### Requirement: Terminal states render exactly once

The first event carrying a terminal status SHALL atomically set the binding's terminal flag and insert the terminal render job; any further terminal or post-terminal event for that binding SHALL be dropped with a class metric. A terminal projection SHALL never be overwritten by a later event.

#### Scenario: Duplicate completion events render once

- **WHEN** two `succeeded` snapshots for one operation arrive
- **THEN** exactly one terminal edit job exists across the queue's lifetime and the second event is counted as post-terminal

### Requirement: Renders escape untrusted text

Rendered progress text SHALL embed producer-supplied stage names, error and warning messages only through an HTML-escaping renderer, and SHALL branch displays on status, never on stage vocabulary.

#### Scenario: Hostile stage text renders inert

- **WHEN** a snapshot carries stage `<b>bold</b> & <script>alert(1)</script>`
- **THEN** the queued message body contains escaped entities and no executable markup

### Requirement: Unbound operations do not auto-create messages

The consumer SHALL edit only messages that an existing binding points at; an operation with no binding SHALL produce no outbound traffic. Send jobs that carry an operation reference MAY establish bindings upon acknowledged sends; bare progress events MUST NOT.

#### Scenario: Progress for an unknown operation stays silent

- **WHEN** a progressed snapshot arrives for an operation id with no binding row
- **THEN** no job is enqueued and the observation is counted, silently

### Requirement: Send and edit payloads carry structured message content end to end

An outbound job SHALL carry its full rendered payload - HTML text and optional inline keyboard - as structured data that the delivery path passes to the Bot API verbatim, so parse mode and buttons survive queueing, restarts, and retries unchanged. The payload hash that suppresses identical re-renders SHALL cover the whole payload including markup. Jobs without markup SHALL keep their existing wire shape.

#### Scenario: Markup survives the queue to the wire

- **WHEN** a job enqueued with HTML text and an inline keyboard is delivered against the Bot API harness
- **THEN** the recorded request carries the same text under the HTML parse mode and the identical button layout

#### Scenario: A markup-less job stays byte-compatible

- **WHEN** a job carrying only text is delivered
- **THEN** the request omits markup fields exactly as before this capability existed

### Requirement: Background notifications have explicit lower queue priority

Outbound jobs SHALL distinguish direct interaction responses from background notifications. Ready direct responses SHALL be selected before background notifications for the same chat without bypassing per-chat ordering, provider rate limits, or durability, and background work SHALL remain bounded so it cannot starve indefinitely.

#### Scenario: Direct response and notification are both ready

- **WHEN** one direct response and one background notification are ready for the same chat
- **THEN** the direct response is attempted first and the notification remains durably eligible

### Requirement: Deferred notifications become ready without duplication

A notification deferred by quiet hours SHALL not be claimable before its recorded release time. At or after that time it SHALL enter normal outbound ordering exactly once, and repeated scheduler/consumer wakeups SHALL NOT create another job.

#### Scenario: Quiet-hours boundary passes

- **WHEN** the stored release time arrives for a deferred notification
- **THEN** one existing job becomes claimable and no second outbound payload is inserted

### Requirement: Every outbound Bot API write is a durable job

The dispatcher SHALL represent every `sendMessage` and `editMessageText` call as a row in `telegram.outbound_jobs` before any network call is made. The row SHALL carry the bot id, the target chat, the method kind, the rendered payload, a content hash of that payload, the correlation id of the cause, and its attempt state. A job SHALL NOT be lost by process exit between acceptance and delivery.

#### Scenario: A job accepted before delivery is delivered by a later sender

- **WHEN** a job is durably recorded in `ready` state while no sender runs
- **THEN** a sender that starts later claims that job from PostgreSQL and delivers it without any external trigger

### Requirement: Per-chat strict FIFO ordering with one job in flight

The sender SHALL claim jobs so that, within one chat and one delivery class, due jobs reach the Bot API in enqueue order, and at most one job per chat is in flight while its lease holds. A job scheduled for a later time does not hold back a later job that is due. Between delivery classes of one chat the priority order of the delivery classes decides. The service SHALL make NO ordering promise across different chats beyond preventing starvation.

#### Scenario: Concurrent sends to one chat arrive in order

- **WHEN** three send jobs for chat A are enqueued concurrently while jobs for chats B and C are also pending
- **THEN** the fake Bot API receives A's messages in enqueue order, and no two jobs of chat A are ever in flight simultaneously

### Requirement: Global and per-chat rate limits are enforced locally

The sender SHALL gate every Bot API call behind both a configurable global calls-per-second budget and a configurable minimum interval per chat. When Telegram answers `429` with `retry_after`, the sender SHALL reschedule the affected job at `now + retry_after + jitter`, treat that delay as authoritative for the chat, and count the wait in telemetry. A limiter deferral and a `429` each use one slot of the job's bounded attempt count.

#### Scenario: Rate limiter spaces calls under burst

- **WHEN** more calls than the configured budget allows are requested in one instant
- **THEN** the limiter admits calls that respect both the global budget and the per-chat minimum interval, and defers the rest to a later attempt

#### Scenario: Retry-After is honored authoritatively

- **WHEN** the fake Bot API answers a send with 429 and `retry_after`
- **THEN** the job is rescheduled no earlier than `retry_after` seconds later, and the chat is cooled until then

### Requirement: Failure classification decides retry versus dead-letter

The sender SHALL classify each Bot API outcome as success, success no-op (`message is not modified`), transient, outcome unknown, rate-limited (`retry_after`), or permanent. Transient failures SHALL retry with capped exponential backoff plus jitter up to a bounded attempt count, then dead-letter as `failed_permanent`. Permanent failures, which a retry cannot change, SHALL dead-letter immediately.

#### Scenario: Transient refusal retries then dead-letters

- **WHEN** the fake Bot API answers every attempt against one job with a transient refusal
- **THEN** the job is attempted exactly the configured bound of times and ends `failed_permanent`

#### Scenario: Blocked chat dead-letters immediately

- **WHEN** the Bot API answers `Forbidden: bot was blocked by the user`
- **THEN** the job settles `failed_permanent` after exactly one attempt and no retry is scheduled

#### Scenario: Message-not-modified is a successful no-op

- **WHEN** an edit job's Bot API answer is `Bad Request: message is not modified`
- **THEN** the job settles `sent`, the binding's last rendered revision advances, and nothing is retried

### Requirement: An unknown outcome is retried only for an edit

A failure is transient only when Telegram answered and the answer proves that the write was not applied. A transport, local I/O, or unparseable-response failure carries no such proof, so its outcome is unknown. An unknown outcome of a `sendMessage` SHALL settle `outcome_unknown` and SHALL NOT be retried automatically. An unknown outcome of an `editMessageText` SHALL follow the transient retry policy, because an edit is idempotent.

#### Scenario: Unknown send outcome is not retried

- **WHEN** a `sendMessage` call times out after the request was sent
- **THEN** the job settles `outcome_unknown` after one attempt and no retry is scheduled

### Requirement: An edit is applied at most once per logical revision

After it claims an edit job and before any Bot API call, the sender SHALL compare the job's projection revision against the binding's last rendered revision and settle `superseded` any job whose revision is not strictly newer. Because one chat has at most one job in flight, a newer job enqueued while an older one is in flight is compared only after the older one settles.

#### Scenario: Stale edit never reaches the wire

- **WHEN** revision 4 and revision 5 edits exist for one binding and revision 5 is delivered first
- **THEN** the stale revision 4 job is marked `superseded` and the Bot API never receives it

### Requirement: Delivery outcome updates the binding only after acknowledgment

A send job that carries an operation reference SHALL create or update its message binding with the returned Telegram message id only after the Bot API acknowledges success. Provider message ids SHALL never be recorded from unacknowledged attempts.

#### Scenario: Binding appears only after the ack

- **WHEN** a send job succeeds against the fake Bot API returning message id 42
- **THEN** the binding maps the operation to chat/message 42; while the same job is still in flight no binding row exists

### Requirement: Restart recovers in-flight work deterministically

A job left `sending` by a crashed process SHALL be resolved after a bounded lease period: an `editMessageText` job SHALL become claimable again, and a `sendMessage` job SHALL settle `outcome_unknown` without another wire call. Shutdown SHALL stop new claims and let the in-flight job settle within the shutdown grace window.

#### Scenario: Interrupted edit lease is reclaimed

- **WHEN** an edit job sits in `sending` with an expired lease
- **THEN** the next claim returns that same job with its attempt count advanced

#### Scenario: Interrupted send lease is quarantined

- **WHEN** a send job sits in `sending` with an expired lease
- **THEN** the next claim settles it `outcome_unknown` and returns no job to send

#### Scenario: Shutdown waits for the in-flight delivery

- **WHEN** shutdown is requested while a delivery is in flight
- **THEN** no new job is claimed, and the sender stops after the in-flight delivery settles
