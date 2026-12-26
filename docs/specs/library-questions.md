# Library questions

How `/ask` answers a question about what the person saved. Knowledge answers in the background, and
Platform has the routes: `docs/specs/library-questions.md` in `ratatoskr-platform`.

## The command

- `/ask <question>` has 1 to 1000 characters (Unicode scalar values) after its outer white space is cut.
  Without a text, or with a longer one, it gets one usage reply and causes no Platform call.
- The access gate runs first, as for the other [library commands](library-commands.md).
- A question costs money. So a forwarded message is no question, and neither is an edited one, because
  Telegram also reports edits that nobody made. An edited `/ask` gets no reply.
- The worker reads the current capabilities. Without `library.ask` it asks nothing and says that questions
  are off in this installation.
- `Idempotency-Key` is `telegram-question:<bot id>:<update id>`. The same update is always the same
  question, whether it is delivered again, taken up by another worker or asked a second time.
- The worker makes at most two attempts, the second one only after a failure that may pass.
- When Platform took the question, one transaction settles the update, stores the wait and queues the reply
  "Looking in your library…" to the message of the person. If it fails, the update stays processable.

| Situation | Reply |
|---|---|
| `429` with `platform.library.open_question_limit_reached` | Too many questions wait; ask when one has its answer |
| Any other `429` | Wait a minute |
| `503`, no connection, no session or no capabilities | Temporarily unavailable |
| Any other `4xx` | The question was not accepted |
| Both attempts failed, and one of them may have arrived | It is not known whether the question was taken; asked again, it is a new one |

## Waiting

- The wait is a row of `telegram.message_bindings` with the kind `question`, whose `operation_id` is the
  id of the question. The question watcher of the dispatcher reads every such row that is not terminal. A
  restart loses none, and the worker that takes updates does not wait.
- A turn comes every 2 seconds and reads at most one question of each chat, the one whose last read is
  oldest. So five waiting questions cost no more than one of the 120 requests a minute that Platform allows
  a user by default.
- From an age of 2 minutes, and after a read that failed, a question rests for 10 seconds.
- Each read is made as the person of the chat. While the person or the chat is disabled, nothing is read
  and nothing is shown.
- `finished_at` alone says that a question is final. Then one transaction ends the wait and queues the edit
  that puts the answer in place of the message.
- A question that Platform no longer has ends with a sentence that says so. A question that is unfinished or
  unreadable 30 minutes after it was asked ends with "The answer could not be read." Knowledge ends every
  question after some 15 minutes.
- When the person deleted the waiting message, the edit fails and the answer is not sent anew. The web
  client still has it.

## The answer

- The message has each statement with the numbers of its passages, then the sources by number, with title and
  the day in UTC when the text came into the library.
- With `RATATOSKR__PLATFORM__WEB_BASE_URL`, the number of a source leads to `/documents/<analysis_id>`, and
  the button "Open" to `/ask/<question_id>`, where the person reads the passages and deletes the question.
  Without it the message has no link and no button.
- The visible text never exceeds 4096 UTF-16 units. A statement or source that does not fit is left out
  whole and counted, as in "+2 more sources".
- Statements and titles are untrusted. They are escaped, and white space in them becomes one space.
- Telegram makes a link of a bare site name, a mention, a hashtag, a cashtag and a command by itself, and
  the Bot API cannot turn that off. The dispatcher puts an invisible U+2060 after each `.`, `@`, `#`, `$`,
  `/` and `:` that another character follows, which breaks each of these patterns. A copied text contains
  that character too. Telegram's own detection of phone and card numbers is not covered.
- The message has no link preview.

| End | Message |
|---|---|
| `nothing_found` | The library says nothing about this. It is no failure |
| `limit_reached` | The spending limit is used up, with the time of `retry_at` in UTC, rounded up to the minute; without it, only a higher limit helps |
| `provider_unavailable` | The model could not be asked |
| `invalid_answer` | No answer passed the checks |
| `search_timeout` | The search took too long; ask a shorter question |
| `expired` | The question waited too long; ask it again |
| `withdrawn` | A source was deleted, and the answer with it |
| An unknown reason or an unknown final state | The question has no answer; ask it again later |

## What stays

- The question is in the payload of its row in `telegram.updates` until the update settles, and nowhere else
  in this schema.
- The rendered answer is in `telegram.outbound_jobs`, as every message is, and 7 days after it was sent only
  its hash stays ([Outbound delivery](outbound-delivery.md)). The id of the question stays there and in
  `telegram.message_bindings` as long as the database does.
- When the question or a source is deleted earlier, the answer still stays for those 7 days. The message in
  the chat never changes; the person deletes it in Telegram.

## Telemetry

- `telegram_library_commands_total` with the command `ask` counts the outcomes `accepted`, `usage`,
  `feature_unavailable`, `unavailable`, `open_limit`, `rate_limited`, `not_accepted`, `unknown` and
  `storage_error`.
- `telegram_library_questions_total` counts how questions ended: `answered`, `nothing_found`, `failed`,
  `withdrawn`, `other`, `gone` and `unread`.
- No question, answer, title or id of a person, a question or an analysis is in a log line, a label or an
  error. An answer of Platform that cannot be read is reported by class, without its text.

Tests: `services/webhook/tests/ask.rs`, `services/dispatcher/tests/library_question.rs`,
`crates/platform-api/tests/questions.rs`, `crates/persistence/tests/questions.rs`.
