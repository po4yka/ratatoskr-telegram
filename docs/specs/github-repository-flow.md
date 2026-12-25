# GitHub repository flow

How a GitHub repository link becomes a preview, a choice of action and a second confirmation, and how
the result is reported. The owner sees two messages with buttons and one result message.

## Preview

- A private message opens this flow only when its text is exactly
  `https://github.com/<owner>/<repository>`, with an optional trailing slash. Credentials, a port, a
  query, a fragment, a `.git` suffix or a deeper path exclude it. `/summarize` with such a URL captures
  it as content instead.
- The preview comes from Platform (`POST /v1/gh/repositories/preview`) with the sender's session. It
  submits no action.
- The card shows the escaped repository name, the description, the star count and the primary language.
  A missing description or language is left out, never replaced with a placeholder.
- The card has one button for each action that GitHub reports as available:

| Mode | Button text |
|---|---|
| `metadata` | metadata only |
| `track` | track and request backup |
| `star` | star on GitHub, catalog, and request backup |

- The bot offers no undo. When a preview names another mode, such as `untrack` or `unstar`, the card leaves
  that mode out and keeps the other buttons.

## Confirmation

- Pressing a mode button writes nothing. It moves the [dialogue](dialogue-state.md) to `confirming` and
  sends a prompt that names the mode and its effects, with new confirm and cancel tokens.
- Only the confirm token submits the action, exactly once, with the idempotency key of the dialogue and
  the evidence reference `telegram-confirmation:<dialogue id>`.
- Cancel ends the dialogue with `Repository action cancelled. No write was sent.` and submits nothing.
- Every recognized callback is answered promptly, while the domain work continues.
- The dialogue binds the bot, user, chat, expected message, preview target, mode, step, expiry and
  idempotency key. It expires after 15 minutes.

## Tokens

- Buttons carry only opaque tokens from the
  [interaction token registry](interaction-token-registry.md). Callback data never holds a URL,
  repository JSON, an account identity, a credential or policy state.
- An expired, reused, malformed or stale token, or a press by another user, submits nothing. The chat
  gets `This action has expired. Please start again.`, which does not say why the token failed.
- When two workers use one confirm token, one submits the action and the other gets that message.

## Result

- The action goes to `POST /v1/gh/repositories/actions`. The result message lists the metadata, the
  GitHub star and the desired backup separately, with the meaning that GitHub returned.
- The outcomes succeeded, already applied, refused, failed and skipped stay distinguishable.
- A result with a watch, which only `untrack` has, also says whether the watch was removed or there was
  none. A backup that stays because the user keeps the repository in another way says so.
- An accepted backup reads as "desired policy accepted (not yet verified)", never as a completed or
  verified backup.
- A partial result names each component, successful or not. The service neither offers nor performs a
  provider change to compensate for it.

## Failures and recovery

- Preview and action calls make at most two attempts, and only for a network error, timeout, rate limit
  or server error.
- When no preview is available, the reply says so and has no buttons.
- A permanent refusal of a confirmed action reads "Repository action could not be accepted. No success is
  claimed. Start again."
- When a response to a confirmed action is lost or cannot be read, the update keeps its payload and is
  retried with the same idempotency key and evidence. The service never creates a second action identity
  and never claims success without GitHub's answer.
- Completion of the dialogue and its result message commit together. If that transaction fails, the
  original update stays recoverable and later commits one completion and one message.
- Another update or user cannot continue a dialogue in `submitting`. It gets the same expired message.

Tests: `services/webhook/tests/github_flow.rs`, `crates/platform-api/tests/github.rs`,
`crates/persistence/tests/repository_dialogues.rs`.
