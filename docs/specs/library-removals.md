# Messages of a deleted item

What the bot does with its messages when the user deletes an item from the library, in whatever client.
Platform has the list of the deletions: `docs/specs/library-deletion.md` in `ratatoskr-platform`.

## Which messages belong to an item

- The message of each capture that led to the item. `telegram.message_bindings` names it.
- A message that announces the analysis later, and any other notification about the capture.
- The answer to a [resend](article-capture.md#resend) that shows the analysis again.
- The question whether the item is to be deleted.
- The last three are rows of the kind `notice`, whose `capture_id` is the capture. A `notice` gets no
  progress.
- The message of a [new analysis](library-actions.md#analyse-again). It is a row of the kind `operation`
  with a `capture_id`.

These messages stay as they are: a result of `/search` or `/unread`, a digest, the daily summary of the
feeds, an answer to a question that was sent before, and every copy that the user forwarded.

## How the bot learns of a deletion

- The dispatcher reads `GET /v1/library/removals` once a minute for each enabled private chat that has a
  message about a capture, with the session of its user. A page has at most 100 captures.
- `private_chat_bindings.removals_cursor` is the place up to which the chat is done. It is stored in one
  transaction with the edits, so a restart loses nothing and repeats nothing.
- A capture that is listed again changes nothing. A Platform without the list changes nothing either.

## What happens to a message

- It gets one last edit, "Deleted from the library", with the advice to send the link or the file again.
  The edit has no button. Nothing changes the message after it, also not a late result.
- An older edit that still waits becomes `superseded`, and a message that was not sent yet becomes
  `cancelled`. An analysis that Platform announces after the deletion is `suppressed`.
- The finished jobs of the message lose their content at once, and the link token of the capture goes
  with the address that it holds. The tokens of the [buttons](library-actions.md) go too.

| Answer of Telegram to the last edit | Effect |
|---|---|
| The message cannot be edited | One reply to it asks the user to delete it. A restart does not repeat the reply |
| The message is gone | Nothing |
| A transient failure | The edit gets new attempts every minute, for 24 hours after the deletion |
| The bot is blocked | Nothing more; the message keeps its text |

- A send whose outcome is unknown has no message id, so its message keeps its text when it did arrive.

Tests: `services/dispatcher/tests/removals.rs`, `services/dispatcher/tests/analysis_ready.rs`,
`services/webhook/tests/capture_resend/mod.rs`.
