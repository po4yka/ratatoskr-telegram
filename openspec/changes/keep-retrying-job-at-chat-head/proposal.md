## Why

`sender_delivers_one_chat_fifo_under_concurrency` failed intermittently in CI (run 46848057622,
attempt 1: chat A arrived as `A3, A1, A2`). The test is correct. The claim query has two defects,
and each one lets a later job of a chat reach Telegram before an earlier one:

1. The query picks each chat's head from the jobs that are due now. A job that was claimed and then
   put back in `retry_wait` (a transient Bot API failure, a `429`, or a local limiter deferral) is
   not due, so the chat's next job becomes the head and goes to the wire first.
2. Two claims that run at the same time can both take a job of the same chat. The query decides
   "this chat is idle" from its statement snapshot. When another claim of that chat commits after
   the snapshot, the `FOR UPDATE` recheck drops only the row the other claim took, and the chat's
   next row is claimed as well. That breaks one job in flight per chat.

On `8ada81b` the test failed 4 of 200 runs alone and 3 of 200 runs under eight-way parallel load.

## What Changes

- A job is not claimable while an earlier job of the same chat and the same delivery class waits in
  `retry_wait`. The retrying job keeps its place until it is sent, fails permanently, or is
  superseded.
- Jobs that wait in `ready` with a future `next_attempt_at` (a throttled progress edit, a
  quiet-hours notification) do not block later jobs. They have not yet entered delivery.
- The delivery-class priority does not change.
- Claims are serialized by a transaction-scoped advisory lock taken before the claim statement, so
  every claim sees all earlier claims as committed. Settlements and enqueues do not take the lock.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `outbound-delivery`: per-chat FIFO holds across retries and limiter deferrals, and one job in
  flight per chat holds under concurrent claims.

## Impact

- `crates/persistence/src/outbound_jobs.rs`: one added condition in the claim query, and the claim
  transaction takes an advisory lock first, in the two-`int4` key space so it cannot collide with
  any other service's lock in the shared database. `crates/persistence/src/lib.rs`: a comment that
  said no other advisory lock exists.
- New tests in `crates/persistence/tests/outbound_claim_order.rs` and
  `services/dispatcher/tests/delivery_retry_order.rs`.
- No schema, contract, configuration, or Bot API change. No cross-repository change.
- A chat whose head is in backoff now waits for that head. Concurrent sender loops now wait for each
  other for the length of one claim transaction.
