# Library commands

The private-chat commands that search the library and mark an item as read. Platform and Knowledge own
the data; the bot stores none of it.

## Commands

| Command | Rule |
|---|---|
| `/help` | Lists the commands |
| `/search <query>` | 1 to 256 characters (Unicode scalar values) after trimming |
| `/ask <question>` | 1 to 1000 characters after trimming; see [Library questions](library-questions.md) |
| `/unread` | No argument |
| `/read <token>` | Exactly one token of 64 characters of `[A-Za-z0-9_-]` |

- A wrong form gets one usage reply and causes no Platform call.
- The access gate runs first. A refused sender gets no reply and does not learn that the commands exist.

## Queries

- The worker calls Platform, never Knowledge, with a finite timeout, after the update is acknowledged.
- `/search` asks for offset 0 and limit 5 without a read-state filter. `/unread` asks for offset 0 and
  limit 5 with a blank query and the filter `unread`.
- The worker reads the current capabilities first. Without `library.search` it sends no search request
  and replies that the library is unavailable. Without `library.read_state` it marks nothing as read.

## Results

- A page is one message in escaped Telegram HTML with at most five results.
- A result shows at most 160 characters of the title, its read state, and at most 320 characters of the
  snippet that Platform supplied. The cut is deterministic. These limits keep the message below 4096
  characters.
- An empty page reads "No results." for a search and "No unread items." for `/unread`, and issues no
  token.
- With `library.read_state`, each unread result ends with `/read <token>`. The token is valid for 15
  minutes and holds no target or content; see the
  [interaction token registry](interaction-token-registry.md). A result that is already read gets no
  token.
- Without that capability the results have no `/read` line, and the message does not claim that marking
  as read works.

## Marking as read

- After the token is consumed, the worker replaces the read state in Platform with `read`. The call is
  idempotent and gets at most two attempts, only for retryable failures.
- "Item marked as read." is sent only after Platform answers `read`. A second use of the token causes no
  second change.

| Situation | Reply |
|---|---|
| The token is expired, used or foreign | The action has expired; use `/unread` to refresh |
| Platform does not find the item | The library item is no longer available |
| Platform is not available | Library read state is temporarily unavailable |
| Every attempt ended without an answer after the request may have arrived | The outcome is unknown; use `/unread` to check |

## Telemetry

- `telegram_library_commands_total` counts a command class and an outcome class, both from closed lists.
- Query text, titles, snippets, tokens, Telegram ids, internal user ids, tenant ids, document ids and
  analysis ids never appear in logs or labels. A failure is correlated through the existing request and
  update ids.

Tests: `services/webhook/tests/library_commands.rs`, `crates/persistence/tests/interaction_tokens.rs`,
`crates/platform-api/tests/client.rs`.
