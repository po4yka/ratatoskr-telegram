## Why

The change `2026-08-25-dispatcher-operation-projections` carried two deltas for
`outbound-delivery` in one file: first the delivery queue (seven requirements), then the operation
projections (six requirements). Each delta has its own `## Purpose` and `## ADDED Requirements`
heading. The archive sync kept only the second section, so the live
`openspec/specs/outbound-delivery/spec.md` has no requirement for the durable queue, per-chat
ordering, rate limits, failure classification, edit revisions, binding acknowledgement, or restart
recovery. The code still does these things, and later changes (`keep-retrying-job-at-chat-head`,
`prevent-ambiguous-send-replay`, `drain-dispatcher-workers-on-shutdown`) add to them without the
base they add to.

## What Changes

- The seven requirements come back into `outbound-delivery`, worded to describe the code as it is
  today. The unknown-outcome rule of "Failure classification decides retry versus dead-letter"
  becomes its own requirement, "An unknown outcome is retried only for an edit", so each
  requirement states one behaviour. Where the code changed since 2026-08-25, the requirement
  follows the code:
  - per-chat order holds within one delivery class, because notifications have a lower priority;
  - a `sendMessage` whose outcome is unknown is quarantined as `outcome_unknown`, not retried;
  - an expired `sendMessage` lease is quarantined; only an edit is reclaimed;
  - the revision check runs after the claim and before the wire call;
  - the rendered content is stored as the job's payload, not as a separate text column;
  - a limiter deferral and a `429` each use one attempt slot, so the attempt bound covers them;
  - FIFO holds among due jobs, and one job in flight per chat holds while its lease holds;
  - shutdown gives the in-flight job the grace window, not an unbounded wait;
  - the list of permanent classes moves out of the requirement text, which
    `openspec validate --strict` limits to 500 characters; the code's list is in
    `services/dispatcher/src/outbound/classify.rs`.
- One clause is not restored: "Identical rendered content (same hash) SHALL be skipped without an
  API call". No code reads `content_hash` to skip a job. `design.md` records the gap.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `outbound-delivery`: the delivery-queue requirements that the 2026-08-25 archive dropped.

## Impact

- `openspec/specs/outbound-delivery/spec.md` after archive. No code, schema, contract,
  configuration, or Bot API change.
