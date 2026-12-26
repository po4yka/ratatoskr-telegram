# Bot API client

The one typed client through which the service calls the Telegram Bot API, and how it is tested without
a request to Telegram.

## Methods and errors

- The methods are `get_me`, `set_webhook`, `send_message`, `edit_message_text`, `delete_message`,
  `answer_callback_query`, `send_chat_action`, `get_file`, and a file download that streams the bytes
  of a resolved file. The client uses the pinned `teloxide` dependency.
- The client calls the configured base URL with the configured timeout.
- A failure has one of these classes: network, rate limited (with the retry delay), API (with
  Telegram's description), chat migrated (with the new chat id), JSON, and local file transfer.
- The download yields exactly the served bytes and does not load the file whole.
- The bot token appears in no error text, log line or stored value. The download URL carries the token,
  so it exists only inside the client.

## Rendered messages

- `send_message` and `edit_message_text` take an optional HTML parse mode and an optional inline
  keyboard. They go out unchanged as `parse_mode` and `reply_markup`, so bold leads, links and buttons
  keep their form.
- `send_message` can answer another message of the same chat. When that message is gone, the new one is
  sent all the same.
- Both can switch the link preview off (`link_preview_options`).
- A call without these options leaves their fields out of the request.

## Update parsing

- A body with valid JSON and an `update_id` parses. An unknown kind inside it is kept as an
  unrecognized kind and is not rejected.
- Anything else, such as a body without `update_id`, fails to parse.

## Tests

- Tests point the client at a local server with recorded synthetic fixtures. They never contact
  `api.telegram.org`.
- They check that the request path addresses the configured bot, that no secret appears outside that
  path, and that the body matches the typed input.

Tests: `crates/bot-api/tests/client.rs`, `crates/bot-api/tests/parse.rs`.
