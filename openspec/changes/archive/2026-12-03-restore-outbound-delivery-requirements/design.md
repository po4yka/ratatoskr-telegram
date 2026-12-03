## Context

`openspec/changes/archive/2026-08-25-dispatcher-operation-projections/specs/outbound-delivery/spec.md`
holds two deltas, each with its own `## Purpose` and `## ADDED Requirements` heading (lines 1-83
and 85 onward). The sync applied only the second. The seven requirements of the first are in no
spec today. This change does not touch the archived file: an archive is history.

Each restored requirement was compared with the code at `b7504d8`. The scenarios map to these
existing tests:

| Requirement | Scenario | Test |
|---|---|---|
| Durable job | Delivered by a later sender | `crates/persistence/tests/outbound.rs` `enqueue_marks_ready_and_persists_payload_hash`; every test in `services/dispatcher/tests/delivery.rs` enqueues before it starts the sender |
| FIFO | Concurrent sends to one chat | `services/dispatcher/tests/delivery.rs` `sender_delivers_one_chat_fifo_under_concurrency`; `crates/persistence/tests/outbound.rs` `claim_returns_strict_per_chat_fifo_heads_only` |
| Rate limits | Burst | `services/dispatcher/src/outbound/limiter.rs` `global_bucket_refuses_calls_beyond_budget_per_window`, `per_chat_interval_enforces_minimum_gap` |
| Rate limits | Retry-After | `services/dispatcher/tests/delivery.rs` `rate_limited_answer_reschedules_job_and_cools_chat` |
| Classification | Transient refusal | `services/dispatcher/tests/delivery.rs` `transient_failure_backs_off_then_dead_letters_at_bound` |
| Unknown outcome | Unknown send outcome | `services/dispatcher/tests/delivery_unknown.rs` `transport_timeout_enters_outcome_unknown_without_retry` |
| Classification | Blocked chat | `services/dispatcher/tests/delivery.rs` `permanent_failure_settles_once_without_retry` |
| Classification | Not modified | `services/dispatcher/tests/delivery.rs` `not_modified_answer_settles_sent_and_advances_revision` |
| Edit revision | Stale edit | `services/dispatcher/tests/delivery.rs` `stale_edit_superseded_before_the_wire` |
| Binding | After the ack | `services/dispatcher/tests/delivery.rs` `send_ack_creates_binding_only_after_success` |
| Restart | Edit lease | `crates/persistence/tests/outbound_recovery.rs` `expired_edit_remains_reclaimable` |
| Restart | Send lease | `crates/persistence/tests/outbound_recovery.rs` `expired_send_with_unknown_outcome_is_quarantined_without_a_second_wire_call` |
| Restart | Shutdown | `services/dispatcher/tests/runtime.rs` `shutdown_stops_new_claims_and_waits_for_inflight_delivery` |

The table names the closest test, not a perfect one.
`transient_failure_backs_off_then_dead_letters_at_bound` uses an attempt bound of 2, so it does not
show that the backoff grows; `transient_backoff_secs` in `services/dispatcher/src/outbound/sender/process.rs`
computes the growth. The send-lease test has no fake Bot API and shows "no second request" as
"the claim returns no job". `enqueue_marks_ready_and_persists_payload_hash` starts no sender; the
`delivery.rs` tests show a later sender delivering a job enqueued before it ran.

## Goals / Non-Goals

**Goals:**
- The live spec states the delivery-queue behaviour that the code has.

**Non-Goals:**
- Any code change, including the identical-content skip below.
- Changes to the archived change or to the three open changes that add to `outbound-delivery`.

## Decisions

- **The wording follows the code, not the 2026-08-25 text.** The live spec holds behaviour that is
  true today. Several clauses changed since 2026-08-25; `proposal.md` lists them. Restoring the old
  text would put false statements into the live spec, for example that a timed-out send is retried.
- **ADDED, not MODIFIED.** The requirements are absent from the live spec, so there is nothing to
  modify. The names are the 2026-08-25 names, so the history stays searchable.
- **The identical-content skip is left out.** The 2026-08-25 text said identical rendered content
  "SHALL be skipped without an API call". The job stores `content_hash`, but no code reads it to
  skip a job: the only readers are the inserts in `outbound_jobs.rs`, `projection_accept.rs` and
  `notification_delivery.rs`. A requirement that the code does not meet does not belong in the
  live spec. `DEVELOPMENT.md` ("identical re-renders are no-ops via content hash"), the module
  comment of `services/dispatcher/src/projection/render.rs`, and the live requirement "Send and
  edit payloads carry structured message content end to end" ("The payload hash that suppresses
  identical re-renders") make the same claim. Whether to build the skip or correct those texts is
  a separate decision.

## Risks / Trade-offs

- [The three open changes add requirements that overlap these] → They add detail (retry head,
  concurrent claims, ambiguous sends, drain) under other names, so the archive of each one adds
  beside these requirements and replaces nothing.
- [Another archived change may hold two deltas in one file too] → Checked on 2026-12-03. Two other
  archived spec files have more than one delta section, `2026-08-22-webhook-intake`
  (`service-configuration`) and `2026-10-10-xr-021-telegram-pdf-capture-and-identity`
  (`attachment-ingestion`). Each holds one section per operation (MODIFIED, ADDED, REMOVED), and
  every requirement they add or modify is in the live spec. Only the 2026-08-25 file repeats
  `## ADDED Requirements`.
