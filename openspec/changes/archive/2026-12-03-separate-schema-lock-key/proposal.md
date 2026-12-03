## Why

`apply_schema` holds the advisory lock `SCHEMA_LOCK = 0x7261_7461_736b_7202` while it decides and
applies the schema. `ratatoskr-extractor` holds the same key for its own `apply_schema`. All
services share one PostgreSQL database (`ratatoskr-workspace/docs/DEPLOYMENT_TARGET.md`), and an
advisory lock is scoped to a database, so the two services can wait for each other at startup when
their schema applications overlap. The comment on the constant says the key "is distinct from every
other service's key by construction". That is false: the extractor used the key first (2026-08-21),
and this service copied the pattern one day later.

## What Changes

- `SCHEMA_LOCK` becomes `0x7261_7461_7465_6c01`, the ASCII of `ratatel` followed by `01`, in the
  same form as the keys of Vault, Sites and Notes. No fixed key in the fleet survey equals it.
- The comment states the real guarantee: the key differs from the keys the fleet held on
  2026-12-03, and a test checks that.
- The outbound claim lock `(0x7467_6f62, 1)` in the two-`int4` key space does not change.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `persistence-schema`: schema application does not wait on an advisory lock that another service
  holds in the shared database.

## Impact

- `crates/persistence/src/lib.rs`: the constant and its comment.
- New test `another_services_advisory_lock_does_not_block_the_schema` in
  `crates/persistence/tests/schema.rs`.
- No schema, contract, configuration, or Bot API change. No change in `ratatoskr-extractor`.
- During one rollout, an old process of this service and a new one hold different keys, so they do
  not exclude each other. This matters only on an empty database, where both could try to create
  the schema at the same time. Each application is one transaction, so the loser fails its startup
  and leaves nothing behind; its next start finds the schema present.
