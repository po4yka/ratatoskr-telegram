# Telegram integration interfaces

## Bot API inbound

Webhook updates for messages, commands, documents, forwarded messages, and callback queries. Validate secret/header, body limits/schema, bot identity, and deduplicate update ID.

Callback data is exactly one opaque registry token. Presentation verifies bot/user/chat/message,
expiry, one-time state, and expected dialogue version transactionally. An unusable recognized
callback is answered promptly with the same expired-state message and never releases another
action. The buttons under an analysis are described in
[`specs/library-actions.md`](specs/library-actions.md). Exact `/start <64-character-token>` messages resolve the owner-scoped `operation_status`
intent once; no URL, operation ID, or business payload is parsed from the command.
Exact `/search <query>` (1–256 Unicode scalar values), `/unread`, and `/read <64-character-token>`
forms are accepted only after the existing private-chat authorization gate. Invalid forms are
answered locally and make no Platform library request. Exact `/login` sends a one-time code for the web
client; see [`specs/web-sign-in.md`](specs/web-sign-in.md). `/ask <question>` (1–1000 Unicode scalar
values) asks the library; see [`specs/library-questions.md`](specs/library-questions.md).

## Bot API outbound

Send/edit/delete/answer-callback/file operations through a dispatcher with per-chat/global ordering, rate limits, retry-after, idempotency, and safe rendering/escaping.

## Platform/domain

Identity assertion exchange (each successful network exchange also binds the sender's Platform user id to `telegram.identities.internal_user_id`); operation creation/status; article capture (`POST /v1/captures` for URLs, `POST /v1/captures/blobs` for stored PDF documents referenced by `BlobRef`; photos and other attachment types are refused locally with a static reply and never reach Platform; a capture that Platform refuses or cannot take gets a static "could not save" or "temporarily unavailable" reply); sign-in codes for the
web client (`POST /v1/sessions/browser/codes`); typed library
`GET /v1/library/search`, the analysis of a finished capture (`GET /v1/library/items/{analysis_id}`) and idempotent `PUT /v1/library/items/{analysis_id}/read-state`; a new analysis of an item (`POST /v1/library/items/{analysis_id}/reanalysis`) and its deletion (`DELETE /v1/library/items/{analysis_id}`), both with an `Idempotency-Key`; questions to the library (`POST /v1/library/questions` with an `Idempotency-Key`, only while `library.ask` is advertised, and `GET /v1/library/questions/{question_id}`); and typed
GitHub repository preview/action calls through Platform's authenticated `/v1/gh/repositories`
gateway. Telegram checks `library.search` before querying and independently checks
`library.read_state` before issuing or consuming read actions. It renders only the five minimized
summaries returned by Platform, escapes bounded HTML fields, and treats Platform's returned read
resource as authority. Repository preview is read-only. Every `metadata`, `track`, or `star` action carries server-side confirmation evidence and one stable idempotency identity. GitHub returns its aggregate plus metadata/provider-star/desired-backup component facts; Telegram renders those facts without compensation or local success inference. Star-list selection remains outside this surface.

## Mini App

Planned in item 9: verify raw `initData` server-side, enforce auth-age/replay/bot audience/user
binding, issue a short-lived signed assertion for Platform, and bind Mini App launch state to opaque
server authority. `web_app_data` and client fields remain untrusted. Item 8's implemented Bot API
deep-link transport is `/start <token>`, not Mini App authentication.

Errors distinguish unauthorized, expired/replayed callback/intent, invalid update/file, unsupported capability, provider partial, Telegram rate/API, and transient dependency states.
