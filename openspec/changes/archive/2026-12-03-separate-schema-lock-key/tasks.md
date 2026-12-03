## 1. The schema lock is the service's own

- [x] 1.1 RED: add `another_services_advisory_lock_does_not_block_the_schema` to `crates/persistence/tests/schema.rs`; another session holds every surveyed key of the other services, and `apply_schema` must finish within 10 seconds; run only this test and confirm it fails with `Elapsed`, because the extractor's key `0x7261_7461_736b_7202` is in the list
- [x] 1.2 GREEN: set `SCHEMA_LOCK` in `crates/persistence/src/lib.rs` to `0x7261_7461_7465_6c01` and replace the false "by construction" comment; rerun 1.1 and the rest of `crates/persistence/tests/schema.rs` and observe green

## 2. Gate

- [x] 2.1 Run the complete `DEVELOPMENT.md` gate and `openspec validate separate-schema-lock-key --strict`, and observe green

## Workflow follow-up

- Archive the change and run `openspec validate --all --strict`.
- Inspect the diff, stage only this change's paths, and create a signed commit.
