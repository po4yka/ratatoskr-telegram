# Operational recovery

How an operator rotates the Telegram credentials and recovers stuck work with
`deploy/bin/telegram-ops`, without a change to Platform state and without a look at private content.
`docs/runbooks/` holds the procedures.

## Rules for every command

- A mutation needs `--execute` and an exact acknowledgement text in `--ack`. `--dry-run` prints the plan
  and changes no file, process, row or webhook registration.
- The database commands read `RATATOSKR_TELEGRAM_DATABASE_URL` and touch only rows of this service.
- The tool never registers a webhook, revokes a token at the provider or writes to a Platform session.
  Each of these is a separate external write with its own approval.
- When a step needs a live provider or the host, the validation stops before it and names the missing
  authority. It never reports a success that did not happen.

## Credential rotation

- `rotate-webhook-secret` and `rotate-bot-token` take a candidate file with exactly one line. The file must
  be readable by root only, which the operator ensures and the tool does not check.
- A webhook secret has 16 to 256 characters of `[A-Za-z0-9_-]`, and a bot token has the form
  `<digits>:<key>`. A missing, unreadable, empty or malformed candidate stops the rotation before it
  replaces a credential or restarts a role.
- The replacement is atomic, with mode 0600. The old file is kept as `<destination>.previous`.
- The webhook secret restarts the webhook only. The bot token restarts both roles.
- The command then checks readiness. If the check fails, it puts the previous credential back but does not
  restart the role again. The runbook has the operator do that.
- Known defect: the replacement belongs to the user who runs the command, usually root, and has no group
  access. `deploy/README.md` requires group read access for the service user, so the restarted role cannot
  read the new file.
- The plan shows no credential value.

## Sessions

- Platform owns the sessions. `inspect-session` only names the user reference and points to Platform's
  operator surface, where a session is inspected or revoked.
- Nothing writes to Platform tables. Telegram `initData`, an assertion or a bot credential is never
  treated as a reusable session, and raw authentication material is never printed.

## Stuck work

- `recover-stuck-update` moves one update from `processing` back to `accepted`. It checks the expected
  state in the same statement and changes at most one row. `refused_state_mismatch` means that the state
  changed, so stop.
  Known defect: the statement keeps `lease_expires_at`, and the schema allows a lease only in
  `processing`, so PostgreSQL refuses the write. No test runs it with `--execute`.
- A lease that expires needs no command: the worker claims the update again, and the sender handles the
  job as [Outbound delivery](outbound-delivery.md) describes.
- When a projection looks stuck while Platform reports the operation as running, only the Telegram side
  is resumed. Recovery never changes the domain status of a Platform operation.
- Planned: read-only inspection of leased and retrying updates, dialogues, followers, notification
  decisions and jobs, and a command for updates in `recovery_required`. Today the tool covers only the
  commands on this page.

## Dead records

- `inspect-dead --kind updates|outbound|notifications|all` lists up to 100 records (25 by default):
  failed updates, jobs in `failed_permanent` or `outcome_unknown`, and permanently failed notification
  decisions.
- A row shows the identifier, the time, the attempt count, the safe failure class and the correlation
  reference. It never shows an update payload, message body, title, username, chat id, credential or
  provider diagnostic.
- The command changes nothing.

## Unknown sends

- A send with an unknown result stays in quarantine as `outcome_unknown`. No automatic claim takes it.
- `recover-unknown-send` creates a new job that names the original in `recovery_of`. It checks the
  quarantine state again, and it warns that Telegram may already have delivered the first message. The
  original row stays as evidence.
- 7 days after the attempt the content of the message is gone
  ([Outbound delivery](outbound-delivery.md)), and the command refuses the job.

## Shutdown of the dispatcher

- A shutdown tells every background worker to take no new work. The process waits for them before it
  closes the database pool and telemetry, for at most the grace window.
- A request that already waits for Telegram may record its known result.
- After the deadline the remaining tasks are cancelled and awaited. Their durable work stays recoverable.

## Validation

- `deploy/tests/telegram_ops_test.sh` checks the shell syntax and runs the dry-run and read-only paths of
  every documented command with synthetic files. It needs no production credential, host change or
  network.

Tests: `deploy/tests/telegram_ops_test.sh`, `crates/http/tests/background.rs`,
`crates/persistence/tests/outbound_recovery.rs`, `services/dispatcher/tests/runtime.rs`.
