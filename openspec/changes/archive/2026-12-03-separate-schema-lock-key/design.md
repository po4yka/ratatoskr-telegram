## Context

Advisory-lock keys in the single-`bigint` space, as found in the fleet's pinned checkouts on
2026-12-03 (`grep -rn "pg_advisory\|_LOCK: i64" repos` in `ratatoskr-workspace`):

| Key | Holder |
|---|---|
| `0x7261_7461_736b_7201` | platform schema, chatgpt schema |
| `0x7261_7461_736b_7202` | extractor schema, telegram schema (this defect) |
| `0x7261_7461_736b_7203` | github schema |
| `0x7261_7461_736b_7204` | knowledge schema, threads relation lock |
| `0x7261_7461_736b_7205` | instagram schema |
| `0x7261_7461_736b_7206` | threads schema, claude schema |
| `0x7261_7461_7369_7401` | sites schema |
| `0x7261_7461_6e6f_7401` | notes schema |
| `0x7261_7461_7661_7501`, `…7504` | vault schema, vault mirror lifecycle |
| `0x596f_7574_7562_654d` | extractor media budget |
| `6_941_023_317_588_530_517` | x schema |

Many other locks use `hashtextextended(<text>, 0)` keys. Those are hashes of service-specific text,
so a collision with a fixed key is possible but improbable. Telegram's outbound claim lock uses the
two-`int4` space, which `PostgreSQL` keeps apart from the `bigint` space.

## Goals / Non-Goals

**Goals:**
- Telegram's schema lock no longer matches any other service's key.
- A test fails if the key matches one of the surveyed keys again.

**Non-Goals:**
- The other collisions in the table (`…7201`, `…7204`, `…7206`). They are between other
  repositories and belong to those repositories.
- A fleet-wide registry of advisory-lock keys.

## Decisions

- **Telegram changes, not the extractor.** The extractor held the key first (commit `62cdb4b`,
  2026-08-21); telegram copied it on 2026-08-22 (commit `beb8581`), and the false comment is here.
  The task also asks for the smallest change: one service.
- **The value `0x7261_7461_7465_6c01` (`ratatel` + `01`).** The `rataskr` + counter form is the
  one that collided, because two services took the same counter. A service-name form, which Vault,
  Sites and Notes already use, cannot repeat unless two services share a name prefix. The next
  counter value `…7207` was rejected for that reason.
- **The test holds the surveyed keys, not only the extractor's.** It costs nothing more and also
  catches a future edit that picks another taken key. It holds the keys in the test's own database,
  because an advisory lock is scoped to a database.

## Risks / Trade-offs

- [The surveyed list goes stale when another service adds a key] → The comment on the constant
  says that a new key must be checked against the list, and names the test that holds it.
- [Old and new processes do not exclude each other during one rollout] → Only an empty database is
  affected, and the losing transaction rolls back completely (see `proposal.md`).
