# Telegram engineering rules

> Last reviewed: 2026-12-23

This file holds the detailed rules that `AGENTS.md` points to. Read the section for the subsystem you
change. `docs/ARCHITECTURE.md` describes the target model; this file says what must stay true.

## Intake and interaction

### Webhook

- The secret has high entropy. A source IP allowlist is never the only authentication.
- Restrict the method and the content type. Bound the body size and the depth of the payload.
- Terminate TLS on a deployment path that is explicitly trusted.
- Record the request, update and correlation identifiers and a safe failure class.
- A change of the webhook registration is an operational write. Make it explicit and auditable.
- The webhook and the dispatcher keep separate duties even if one binary runs both.

### Updates and processing

- PostgreSQL is the authority for pending work. The in-process queue is only a wake-up signal.
- Record the deduplication key in the same transaction as the acceptance, before any domain side effect.
- Keep the payload only while it is needed. Terminal settlement removes it and keeps the deduplication
  evidence.
- Keep unsupported, malformed and unauthorized updates apart: they have different outcomes.
- Bound the retries, and leave a permanent failure in a state that an operator can inspect.

### Access and identity

- Admission is an explicit policy for users and chats. A bot is not public because anyone can write to it.
- Map a Telegram user to an internal user only through the verified binding flow.
- Keep the chat type and the actor apart: a group chat identifier is not a user.
- Groups and channels stay unsupported until their privacy and addressing rules are designed.
- A refused sender learns nothing about the reason or the system.
- Audit a binding, a revocation and a privileged action.

### Commands

- Parse commands deterministically. Check the length, URL scheme, attachment count and input type.
- Do not infer an external write with real consequences from ambiguous free text.
- Give every flow a cancel or recovery path.

### Dialogues

- A dialogue row holds its version, user, chat, step, safe option references, expiry and last processed
  update. It never holds a provider token, an article body or a private message history.
- A transition names the version and step it expects, and only one writer wins for a version. A repeated
  update is harmless and a stale one is rejected.
- Work resumes in the same state after a restart.
- Expiry or cancellation cleans the dialogue and never deletes a domain operation.
- An action with real consequences needs a final confirmation state.

### Callbacks, deep links and intents

- The server record holds the owner, chat, action and version, resource reference, expected state, expiry,
  replay policy, and audit context. The button label is only presentation.
- Set a shorter expiry for a riskier action.
- Never put a provider token, raw URL, JSON, note, provider identifier or changeable policy in callback
  data, `start` or `startapp`.
- Answer the callback query at once, even when the domain work continues.
- A retry or a changed option gets a new intent.
- A forwarded link must not give another Telegram user access to the owner's data.

## Capture and GitHub flows

### Articles and documents

- Do not fetch or scrape an article here, and do not call Knowledge or a model.
- Keep the capture provenance and the original message or attachment reference, minimized.
- Do not show private article or note content in a group chat or a lock-screen notification.

### Telegram files

- Check the type and the declared size against the allowlist and limits before the download, and count the
  bytes again while they stream. Bound the time and the retries.
- Stream the bytes and hash them on the way. Do not hold a whole file in memory.
- Hand the file to Platform by `BlobRef` under an idempotency key. A Bot API file identifier is not a
  durable blob identity.
- Check the content evidence for the media type and clean the file name.
- Remove only temporary files that this service created.
- A Bot API download URL contains the bot token, so it never reaches a log or a row.
- A thumbnail is not the original asset.
- A stored or uploaded file is not an extracted or analyzed one. Do not report it as such.

### GitHub

- `metadata` catalogs, `track` adds a desired backup, and `star` writes to GitHub. The mode goes through
  Platform to `ratatoskr-github`.
- A star or list change needs a connected account, the scope, a confirmation, an idempotency key and an
  audit record.
- A backup choice is a desired policy for Vault, not a Git command. Do not run Git or call GitHub here.
- Report each step, for example: star succeeded, list filing failed, backup accepted.
- Unstar, unenroll and delete need a clearer confirmation than a star does.

## Mini App

Nothing in this section is implemented yet. [Architecture section 16](ARCHITECTURE.md#16-mini-app-authentication)
describes the flow.

- Validate the raw `initData` signature by the current Telegram protocol, inside this service.
- Parse the validated payload with strict limits, and check the `auth_date` freshness and the replay window.
- Bind the user, chat and start parameter to the expected server intent, and check that the Telegram
  identity is linked to the internal user.
- Issue a short-lived signed identity assertion for one audience that cannot be used twice. Platform issues
  the Ratatoskr session.
- Record a failure by safe class, without the raw material.
- The frontend calls the public Platform API with that session, not this service, for domain work.
- Capability discovery decides which features show. Theme, viewport and back button are presentation.
- Validate each deep link, intent and session on its own. No provider credential enters JavaScript.
- Share web business logic through `ratatoskr-web` packages instead of a second copy.

## Projection and delivery

### Projection

- Bind one live message to one operation, and store the message identifier only after the Bot API confirms.
- Edit the progress message. Send a new one only when an edit is impossible or the user needs it.
- Handle a deleted message and an expired edit window as normal outcomes.
- Do not show a stage that the backend events do not contain.
- Tell retryable failure, permanent refusal, needed re-authentication and partial success apart, with a
  stable message the user can act on.
- Add a link or button only after an authorized reference exists.
- Do not call a backup verified before Vault has verification or restore evidence.
- Do not render full private content when a title or a state is enough.

### Outbound queue

- Apply a global, a per-chat and a method limit. Obey `Retry-After`, and back off with jitter.
- Keep edits of one message in order and drop a superseded progress edit.
- Keep these outcomes distinct: blocked bot, forbidden chat, message not found, invalid markup, message not
  modified. The last one is a success.
- Bound the attempts, then dead-letter. An unknown send goes through
  [the recovery runbook](runbooks/unknown-send-recovery.md).
- One noisy chat must not starve the others. Do not call `sendMessage` or `editMessageText` without a bound
  on concurrency.

### Notifications

- Show the least private content that is useful, and link with an opaque deep link.
- Obey the user's and chat's preference and quiet hours, and make opting out easy to find.
- Deduplicate by the notification identifier.
- Do not build a general automation engine here.

## State and telemetry

### Schema and events

- Unique constraints protect the update, callback, message and idempotency identities.
- An edit to `schema.sql` keeps deduplication, bindings, audit and replay safety.
- Retention keeps as little raw message content as possible.
- Use the contract types, inbox deduplication, and correlation and causation identifiers. Handlers accept
  redelivery.
- An event or command carries stable references, not a credential or a full private message.
- This service has no outbox and publishes no domain event. Commands go to Platform over HTTP. The first
  published event needs a transactional outbox.

### Privacy

- Redact an error before a user sees it.
- Give the database and network roles the least privilege that works.
- Audit identity bindings, confirmed provider writes, notification changes and Mini App sessions.

### Telemetry

Telemetry should answer these questions without private content: how many updates were accepted, rejected
and deduplicated; how interactions, dialogues and callbacks ended; how deep the outbound queue is, and how
often it waits, retries and fails by class; how long a projection takes; how many file bytes were read and
refused; how far the inbox lags; and, once it exists, how Mini App validation fails. Put the correlation,
update, operation and binding identifiers in logs or traces in a non-sensitive form, not in metric labels.
