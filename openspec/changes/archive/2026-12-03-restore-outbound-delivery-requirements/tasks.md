## 1. Restore the requirements

- [x] 1.1 Compare each of the seven 2026-08-25 requirements with the code at `b7504d8` and write the delta in `specs/outbound-delivery/spec.md`, worded to the current behaviour; verify by the test map in `design.md`. No failing test is possible: this is documentation of behaviour that the code already has
- [x] 1.2 Run every test the map in `design.md` names, through the complete `DEVELOPMENT.md` gate, and observe green
- [x] 1.3 Run `openspec validate restore-outbound-delivery-requirements --strict` and observe it pass

## Workflow follow-up

- Archive the change and check that `openspec/specs/outbound-delivery/spec.md` holds the seven requirements; run `openspec validate --all --strict`.
- Inspect the diff, stage only this change's paths, and create a signed commit.
