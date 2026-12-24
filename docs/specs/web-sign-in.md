# Web sign-in

How `/login` gives a person a one-time code for the web client. Platform makes the code and checks it; see
`docs/specs/browser-sessions.md` in `ratatoskr-platform`. Whoever holds the code signs in as the user.

## The command

- `/login` takes no argument. Other text is not the command, and a forwarded message is not one either.
- The access gate runs first: only an enabled identity in an admitted private chat gets a code. A group
  chat gets nothing, not even a reply, and causes no Platform call.
- The worker sends a freshly signed assertion of the sender to `POST /v1/sessions/browser/codes`. Each
  request has its own assertion.
- When Platform answers that the account is not linked, the worker drops its cached session, makes the
  ordinary exchange with `POST /v1/sessions/telegram`, which links the account, and asks once more. The
  exchange binds the user as [Identity binding](identity-binding.md) describes.

## The message

- The message shows the code, and says that it works once, expires in five minutes, and signs in as the
  user whoever gets it.
- The code is only in that message. No table, log, metric or error holds it. An answer of Platform that
  cannot be read is reported by class, without its text.
- The message is therefore the one `sendMessage` outside the queue of
  [Outbound delivery](outbound-delivery.md). The webhook sends it itself, with one attempt.
- The update becomes `processed` before the send, and only the worker that ends the claim sends. A restart,
  a second worker or a slow answer from Telegram never sends the code twice. A worker that dies between the
  two sends nothing, and the person asks again.
- The worker deletes the message within a few seconds after the code expires, with one attempt. The list is
  in memory, so after a restart the message stays in the chat with a dead code.

## Replies

These replies hold no code and go through the queue.

| Situation | Reply | Update |
|---|---|---|
| Platform answers 404 with `platform.route.not_found` | Web sign-in is not set up | `processed` |
| Platform limits the codes of the user | Wait a minute | `processed` |
| Any other failure of Platform, and an account that stays unlinked | Temporarily unavailable | `failed` |
| Telegram refuses the message | The code could not be sent; ask again | `processed` |
| Telegram gives no readable answer | If no code arrived, ask again | `processed` |

`telegram_login_commands_total` counts the outcomes `sent`, `delivery_unknown`, `delivery_refused`,
`not_configured`, `rate_limited`, `unavailable` and `storage_error`.

Tests: `services/webhook/tests/login.rs`.
