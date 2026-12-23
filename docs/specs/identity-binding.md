# Identity binding

How a Telegram user is connected to the Platform user that owns the content. Notifications depend on
it: they address the Platform user, and the binding leads to the private chat.

- After every successful network exchange of a Telegram assertion for a Platform session, the process
  writes the returned Platform user id to `telegram.identities.internal_user_id` of that Telegram user.
- Both the webhook and the dispatcher install the same binding.
- Platform is authoritative. A changed mapping overwrites the stored one, and an unchanged mapping
  changes nothing.
- A Telegram user without an identity row updates nothing. That is not an error.
- A cache hit does not write. The binding runs only after a network exchange.
- The write cannot fail the exchange: the caller still gets its session. A failed write is logged by
  class and counted, and the next network exchange tries again.
- `telegram_identity_binding_total` counts the outcomes `bound`, `unchanged` and `failed`.
- A sender who is bound to a Platform user and to a private chat receives notifications in that chat.

Tests: `services/dispatcher/tests/identity_binding.rs`,
`services/dispatcher/tests/identity_binding_failure.rs`,
`services/webhook/tests/capture_identity/mod.rs`, `crates/platform-api/tests/session.rs`.
