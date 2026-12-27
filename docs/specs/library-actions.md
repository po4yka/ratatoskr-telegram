# Library actions

The two buttons under an analysis in a private chat: "Analyse again" and "Delete…". Platform carries out
both; see `docs/specs/library-deletion.md` in `ratatoskr-platform`.

## Where the buttons are

- Under every message that shows an analysis or the way to its page: the message of a finished capture,
  the announcement of a later analysis that names its operation, the answer to a
  [resend](article-capture.md#resend), and the result of "Analyse again".
- The buttons are the last row. The button "Open" to the web client stays above them.
- A message that shows no analysis has none of them. An item without an analysis can be deleted in the web
  client only.
- The tokens are described in the [interaction token registry](interaction-token-registry.md). They name
  the capture and the analysis on the server, and work only for the user and the chat of the message.

## Analyse again

- The bot reads the analysis first. When the library has a newer one, or no longer has the item, the bot
  says so and asks for nothing.
- It then sends `POST /v1/library/items/{analysis_id}/reanalysis`. The idempotency key comes from the user,
  the analysis and the last repeat of the item that ended in the chat, not from the press. Every capture that
  led to the analysis counts. So a repeated or redelivered press asks for the same operation and never
  starts a second paid call, whichever message it comes from.
- After a repeat ends, the key changes, so the user can try again after a failure. After a success the
  library has a newer analysis, and the press asks for nothing. The bot reads the ended repeat before the
  analysis, so a repeat that ends between the two reads still gets its own key.
- Known limit: a repeat that was started in the web client and ends between the read of the analysis and the
  request of the bot allows a second paid call. It costs one analysis at most.
- Platform keeps a key for 24 hours, and never starts a second repeat while one is open.
- A new message shows how the analysis goes on, and becomes the new analysis. The message with the old one
  does not change. It is a binding of the kind `operation` whose `capture_id` names the capture, and the
  dispatcher follows it for the person of the private chat.
- While a repeat of the item is open, a further press gets "A new analysis of this item is on its way
  already."
- A failed repeat says why, in the words of Platform, and that the analysis that was there did not change.
  The reason is read from the operation, at most three times.

## Delete

- "Delete…" sends a question with the title of the item. It says what goes, what stays with the source,
  that answers which used the item are withdrawn, that forwarded copies and sent digests stay, and that
  encrypted backups can keep the text for about 90 days.
- The buttons of the question are "Delete for good" and "Keep the item". They work for 5 minutes, and one
  of them works once. While a question waits, "Delete…" sends no second one.
- "Delete for good" sends `DELETE /v1/library/items/{analysis_id}`. The idempotency key comes from the token
  of the question, so one question is one deletion, however often its button is pressed.
- Once Platform accepts it, the question becomes "Deletion started" without the title and the buttons.
  Every message of the item then changes as [Messages of a deleted item](library-removals.md) says.
- There is no undo and no bin.

## When it does not work

| Situation | Answer |
|---|---|
| The library no longer has the item, or it was deleted in another client | The item is not in the library any more; the link or the file can be sent again |
| The question ran out | Nothing was deleted; "Delete…" under the analysis asks again |
| A button under an analysis expired or lost its record | Send the link or the file again to get new buttons, or open the item in the web client |
| Another user, another chat, or a message that is not about the item | "This action has expired. Please start again." |
| The user has no access now | None |
| A button of the question is pressed again after it worked | None; the message shows the result |
| Platform refuses, answers `503` or cannot be reached | Nothing was started, or nothing was deleted |
| No clear answer comes after the request may have arrived | The outcome is not known |

- Each request gets at most two attempts with the same key. The buttons of the question stay valid until
  Platform gave an answer.
- When the database cannot store the effect, the update is processed again with the same key.
- `telegram_library_commands_total` counts the commands `analyse_again` and `delete`. No title, token or id
  is logged.

Tests: `services/webhook/tests/library_item.rs`, `services/dispatcher/tests/capture_result.rs`,
`services/dispatcher/tests/removals.rs`, `crates/persistence/tests/interaction_state_schema.rs`.
