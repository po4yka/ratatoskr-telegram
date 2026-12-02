## Context

`claim_due_outbound_job` (`crates/persistence/src/outbound_jobs.rs`) runs in its own `READ
COMMITTED` transaction: one statement quarantines expired sends, and one statement claims. The claim
statement reads the chats that have a job in flight (`busy`), locks the due rows of the other chats
(`FOR UPDATE SKIP LOCKED`), takes the lowest `(delivery_rank, id)` per chat as that chat's head, and
claims one head. "Due" means `ready` or `retry_wait` with `next_attempt_at <= now`, or an expired
`sending` lease.

### Defect 1: a head in `retry_wait` loses its place

A settlement with `RetryWithBackoff` sets the job to `retry_wait` with
`next_attempt_at = now + delay`. Three paths do this: a transient Bot API failure, a `429`, and a
local limiter deferral (`deliver_and_settle` in `services/dispatcher/src/outbound/sender/process.rs`).
While that job waits it is not due, and the chat's next job becomes the head.

### Defect 2: concurrent claims miss each other

`busy` reads the claim statement's snapshot. Claim X takes A1 and commits. Claim Y started its
statement before that commit and scans the rows after it. Y's `busy` does not show chat A. The
`FOR UPDATE` recheck reads the newest version of A1, finds it `sending`, and drops it. A2 was only
locked by X, not changed, so it passes. Y claims A2 while A1 is in flight. With a wider window (a
backend descheduled under CPU load) Y can miss two claim-and-defer cycles and take A3.

### Evidence

- CI run 46848057622, attempt 1, on `8ada81b`: chat A reached the wire as `A3, A1, A2`.
- `sender_delivers_one_chat_fifo_under_concurrency` on unmodified `8ada81b`, against a private
  PostgreSQL 17.12, 200 runs each: 4 failed alone (`A3, A1, A2` three times, `A2, A1, A3` once) and
  3 failed with eight runs in parallel (`A1, A3, A2`, `A2, A1, A3`, `A3, A1, A2`).
- In that test the limiter has a one-token global burst, and two sender loops share one fake clock.
  When both loops claim in the same tick, the loser is deferred to `retry_wait` for one second
  (defect 1 makes this reorder chat A).
- With only defect 1 fixed, the test still failed 3 of 200 alone and 6 of 200 under load, now
  mostly as `A2, A1, A3`. A temporary probe (not committed) counted, in the claim transaction after
  the claim, the other `sending` jobs of the claimed chat. In 200 parallel runs it found a second
  chat A job in flight in 4 runs. The probe is a lower bound: a deferred job leaves `sending` within
  microseconds.
- `transient_failure_does_not_let_a_later_message_overtake` reproduces defect 1 without any
  concurrency: the wire order on `8ada81b` is `A1, A2, A1`.
- `concurrent_claims_never_take_two_jobs_of_one_chat` reproduces defect 2: about one round in ten
  claimed two jobs of one chat, in 5 of 5 runs.
- With both fixes the concurrency test passed 200 of 200 runs alone and 200 of 200 under eight-way
  load.

The test was correct. Both defects are in the product: in production a transient failure or a `429`
on one message lets the chat's next message arrive first, and two dispatcher workers can send two
messages of one chat at the same time.

## Goals / Non-Goals

**Goals:**

- Per-chat FIFO within a delivery class holds across retries and limiter deferrals.
- One job in flight per chat holds under concurrent claims, in one process or several.

**Non-Goals:**

- Changing the delivery-class priority or the notification aging rule.
- Changing how limiter deferrals count attempts.
- Ordering across chats.
- The update claim in `updates.rs`, which has the same shape. It is a separate change if it needs
  one.

## Decisions

### Block only behind `retry_wait`

A candidate is excluded when an earlier job (lower `id`) of the same `chat_id` and the same
`delivery_class` is in `retry_wait`. The condition is one `not exists` in the `candidates` CTE.
PostgreSQL plans it as a hash anti-join that reads the `retry_wait` rows through the partial index
`outbound_jobs_due_idx` (`state in ('ready', 'retry_wait')`), so settled history is never read. On a
table with 200,000 `sent` rows and 200 waiting rows, the whole claim ran in 1.2 to 1.8 ms
(`EXPLAIN ANALYZE`, PostgreSQL 17.12).

`retry_wait` marks a job that a sender already claimed as its chat's head. Only such a job can lose
its place. A `ready` row with a future `next_attempt_at` was scheduled late on purpose: a throttled
progress edit or a quiet-hours notification. It has not entered delivery, and it must not hold back
unrelated work of the same class.

Alternative rejected: make the head the lowest-id unsettled job (`ready`, `retry_wait`, or
`sending`) whether due or not. That is a literal "insertion order", but a throttled edit of one
operation would then delay the first message of another operation in the same chat by the render
interval, and a quiet-hours notification would hold back other notifications until release.

Alternative rejected: keep the order and make the test tolerant. The spec promises per-chat FIFO,
and the deterministic test shows defect 1 without any concurrency.

### Same delivery class only

The notification design keeps FIFO within each class and lets a direct response go before a
notification. The block keeps that rule: a retrying job blocks only later jobs of its own class.

### No deadlock

The lowest-id `retry_wait` job of a chat and class has no earlier `retry_wait` job, so it is never
blocked. It becomes due when its backoff ends, and it then settles or dead-letters at
`max_attempts`. Each step frees the next job.

### Serialize claims with a transaction-scoped advisory lock

The claim transaction first runs `select pg_advisory_xact_lock($1, $2)` with the key pair
`OUTBOUND_CLAIM_LOCK` as its own statement. Under `READ COMMITTED` the next statement takes a new
snapshot, so the claim statement sees every earlier claim as committed. The lock is released at
commit or rollback.

All services share one database, so the key must not collide with another service's lock. Every
existing lock in the fleet (the schema locks `0x7261_7461_xxxx_xxNN` and the `hashtextextended`
keys) uses the single-`bigint` key space, and `0x7261_7461_736b_7203` is already
`ratatoskr-github`'s schema lock. PostgreSQL keeps the two-`int4` key space apart from the `bigint`
one, so the claim lock uses the pair `(0x7467_6f62, 1)`: the ASCII of `tgob` and object 1.

Settlements, enqueues, and supersession do not take the lock. While a job's lease is unexpired, a
change from them that commits after the claim's snapshot can only make that claim more conservative:
a `sending` row that has since settled still marks its chat busy, and a `retry_wait` row that has
since been superseded still blocks. Only the claim writes `sending`, so no other writer can make a
chat busy unseen.

The exception is an edit whose lease expired while its worker still holds it. The claim treats that
row as a reclaimable candidate, and the late settlement can commit between the claim's snapshot and
its row scan, so the chat's next job can be claimed. This window existed before this change. One job
in flight per chat is only as strong as the lease, and `send_message` jobs are safe because the
quarantine statement runs before the claim statement.

Alternative rejected: `SERIALIZABLE` for the claim transaction. It detects the conflict but needs a
retry loop on serialization failure in every caller, and it can abort claims that do not conflict.

Alternative rejected: a per-chat lock row. It needs a schema change and still needs the same
ordering argument.

## Risks / Trade-offs

- A chat whose head is in backoff waits for the backoff. That is the cost of the FIFO promise. Other
  chats are not affected.
- Concurrent sender loops wait for each other for one claim transaction: the lock statement, the
  quarantine of expired sends, the claim, and the commit. The quarantine can wait briefly on the row
  lock of an acknowledgement in progress, and every claimer then waits with it. The wire call and
  the settlement stay outside the lock, so the time on the wire still overlaps.
- A limiter deferral still uses an attempt (documented in `sender/mod.rs`). The change does not make
  this worse: later jobs no longer use attempts while the head waits.
- `concurrent_claims_never_take_two_jobs_of_one_chat` detects a timing window, so on a regression it
  fails with high probability, not with certainty. Before the fix it failed 5 of 5 runs.
