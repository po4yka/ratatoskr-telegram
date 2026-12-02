## 1. A retrying job keeps its place

- [x] 1.1 RED: add `claim_holds_a_chat_behind_its_retrying_head` to `crates/persistence/tests/outbound_claim_order.rs`; predict that the claim after A1's retry settlement returns A2; run only this test and confirm that assertion fails
- [x] 1.2 RED: add `transient_failure_does_not_let_a_later_message_overtake` to `services/dispatcher/tests/delivery_retry_order.rs`; predict the wire order `A1, A2, A1`; run only this test and confirm that assertion fails
- [x] 1.3 GREEN: in `claim_due_outbound_job`, exclude a candidate while an earlier job of the same chat and delivery class is in `retry_wait`; rerun 1.1 and 1.2 until green
- [x] 1.4 REGRESSION: add `retrying_notification_does_not_hold_back_a_direct_response` to `crates/persistence/tests/outbound_claim_order.rs`; it guards the class scope of 1.3, so no RED is claimed; run it before and after 1.3 and observe green both times
- [x] 1.5 REGRESSION: add `future_ready_job_does_not_block_a_later_due_job`, `superseded_head_frees_its_chat`, and `dead_lettered_head_frees_its_chat` to `crates/persistence/tests/outbound_claim_order.rs`; they guard the scope of 1.3 (review finding), so no RED is claimed; run them and observe green

## 2. Concurrent claims keep one job in flight per chat

- [x] 2.1 RED: add `concurrent_claims_never_take_two_jobs_of_one_chat` to `crates/persistence/tests/outbound_claim_order.rs`; it repeats a two-claim race on a fresh chat, because the defect is a timing window; predict that some rounds claim two jobs of one chat; run it five times and confirm the round assertion fails each time
- [x] 2.2 GREEN: take a transaction-scoped advisory lock in its own statement before the claim statement; rerun 2.1 five times and observe green each time
- [x] 2.3 REVIEW FIX: move the lock key to the two-`int4` key space, because the first key `0x7261_7461_736b_7203` is `ratatoskr-github`'s schema lock in the shared database; rerun 2.1 three times and observe green

## 3. Gate

- [x] 3.1 Run `sender_delivers_one_chat_fifo_under_concurrency` 200 times alone and 200 times with eight in parallel, and record the failure counts before and after the fix (before: 4 and 3 failures; after: 0 and 0)
- [x] 3.2 Run the complete `DEVELOPMENT.md` gate and `openspec validate keep-retrying-job-at-chat-head --strict`
- [x] 3.3 Inspect the diff, stage only this change's paths, and create signed commits
