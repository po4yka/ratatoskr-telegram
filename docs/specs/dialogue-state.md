# Dialogue state

The durable state of an interaction with several steps. It survives a restart, expires, and lets only
one writer advance it. The one dialogue kind today is `github_repository`
([GitHub repository flow](github-repository-flow.md)).

## What a dialogue stores

- A row in `telegram.dialog_states` holds an id that the application creates, the kind, bot, Telegram
  user, chat, step, version, a bounded typed payload, an optional expected message id, the expiry, the
  lifecycle and timestamps.
- The steps are `preview`, `confirming`, `submitting` and `completed`. The lifecycle is `active`,
  `completed`, `cancelled` or `expired`.
- A dialogue never holds a provider credential, a Platform session credential, raw private message
  history or a body that another service owns.
- A new process reads the same scope, step, version, payload and expiry.

## Transitions

- An input advances a dialogue only when the bot, user, chat, expected step and expected version all
  match. The accepted transition raises the version in the same statement.
- Of two workers that submit the same transition, one wins. The other gets a stale-state refusal.
- A duplicate, foreign or stale input changes no state and releases no action.
- At or after the expiry, a transition attempt or a cleanup pass moves an active dialogue to `expired`,
  raises the version once and does not run the pending action.
- `completed`, `cancelled` and `expired` are final. No later input revives the dialogue.

## Released work

- A dialogue that releases external work records the admitted update that moved it to `submitting`
  (bot id and update id).
- Only the same update can resume a dialogue in `submitting`. It resumes with the original idempotency
  key. A foreign, stale or repeated input under another update id changes nothing and releases nothing.
- Completion and the outbound result message commit together, so the result is one completed dialogue
  and one message job.

## Cleanup

- A pass runs when the webhook starts and then every minute. It handles at most 100 rows of each kind.
- It expires active dialogues that are past their expiry. It deletes a final dialogue 7 days after it
  ended, once no token refers to it.
- Expiry, cancellation and deletion never cancel or delete an operation that was already submitted, or
  its message binding.

Tests: `crates/persistence/tests/dialogues.rs`, `crates/persistence/tests/repository_dialogues.rs`,
`crates/persistence/tests/interaction_cleanup.rs`, `services/webhook/tests/interaction_cleanup.rs`.
