# Deployment profile

The systemd units, example configuration and guide in `deploy/` that run the two roles on the single
host. `deploy/README.md` holds the procedure, and one test checks the facts below.

## Units and ports

| Role | Unit | Public listener | Admin listener |
|---|---|---|---|
| Webhook | `ratatoskr-telegram-webhook.service` | `127.0.0.1:8182` | port `9467` |
| Dispatcher | `ratatoskr-telegram-dispatcher.service` | none | port `9468` |

- Each unit starts exactly one release binary with its own configuration file.
- The examples bind the admin listeners to `0.0.0.0`, so that monitoring on the trusted host network
  reaches them. Neither admin port may be published through the ingress, and the host firewall denies
  public access.

## Safety settings

- Both units use `Type=exec`, `TimeoutStopSec=130s`, `Restart=always` with `RestartSec=10s`, and no start
  limit, so that a unit keeps trying while a dependency is down.
- `CPUQuota=100%` and `TasksMax=128` apply to both. The memory limits (`MemoryHigh`/`MemoryMax`) are
  384M/512M for the webhook and 256M/384M for the dispatcher.
- Each role has its own user, no new privileges, no capabilities and a read-only system apart from its
  listed paths.
- Logs are appended under `/mnt/nvme/ratatoskr/logs` and rotated.
- The units keep outbound HTTPS open, because the Bot API and other dependencies need it. A policy that
  denies public egress fails validation. The bind addresses, the trusted ingress path and the firewall
  limit who can reach the listeners.
- Secrets come from root-owned files. They appear in no unit, checked-in example, command output or log.

## Startup order

- Each unit runs `check-config` and `check-schema` before the service. The webhook applies the schema,
  and the dispatcher only verifies it.
- The dispatcher starts after the webhook and requires it.
- No role reports ready while a dependency that it needs is unavailable. A dispatcher that cannot read
  its bus credential refuses to start or stays not ready, and sends no notification.

## Platform

- Both examples set `RATATOSKR__PLATFORM__AUDIENCE=edge` and
  `RATATOSKR__PLATFORM__BASE_URL=http://127.0.0.1:8080`, the audience and port of Edge. Neither names
  `ratatoskr-platform`.
- `RATATOSKR__PLATFORM__TIMEOUT_SECONDS` limits Platform request and response calls and the connect of the
  stream, not the progress stream. A stream without a byte for 45 seconds ends. `README.md` and the
  dispatcher example both say so.
- The guide generates the [assertion key](assertion-key.md) once with `assertion-key generate`, installs
  it at `/etc/ratatoskr/secrets/telegram-platform-signing-key` (`root:ratatoskr-telegram-secrets`, 0640),
  prints the public half with `assertion-key public`, and sets it as `RATATOSKR__IDENTITY__ASSERTION_KEY`
  in `/etc/ratatoskr/edge.conf`. Both examples point to that section next to
  `RATATOSKR__PLATFORM__ASSERTION_SIGNING_KEY_FILE`.

## Attachment store

- The webhook example sets `RATATOSKR__INGESTION__BLOB_ROOT=/mnt/nvme/ratatoskr/blobs/ratatoskr-telegram`,
  on the durable device. The unit lists the path in `ReadWritePaths`, sets `UMask=0027`, and has
  `ratatoskr-telegram-blobs` in `SupplementaryGroups`.
- The guide creates the group and the directory with the owner `ratatoskr-telegram-webhook`, the group
  `ratatoskr-telegram-blobs` and the mode `2750`. The setgid bit gives new files the group.
- The extractor reads the store through that group, read-only and by `BlobRef`.

## NATS

- The dispatcher example sets `RATATOSKR__NOTIFICATION_BUS__CREDENTIALS_FILE=/etc/ratatoskr/telegram.nkey`.
  The guide installs that file with `install -m 0640 -o root -g ratatoskr-telegram-dispatcher`. The bot
  token and the signing key stay in `/etc/ratatoskr/secrets/`.
- The example sets `RATATOSKR__NOTIFICATION_BUS__ACK_WAIT_SECONDS=30` and says why: Edge fixes the durable
  at 30 seconds, and any other value stops the dispatcher at startup.

## PostgreSQL role

- `deploy/postgres/role.sql` creates the role `ratatoskr_telegram` without a password, superuser,
  createdb, createrole, replication or bypassrls. It grants connect and create on the database
  `ratatoskr`, and revokes the rights on the schema `public`. The password is set separately.
- Both examples name that role, that database and port 5432.
- The order is Edge first, then `role.sql`, then the Telegram services.

## Validation

- The check reads the deploy files and fails when a required setting is missing or weakened. It names a
  missing unit directive.
- It installs no unit, changes no firewall or tunnel, registers no webhook, rotates no secret and contacts
  no chat.
- A pass proves that the files are valid, not that the service is deployed.

Tests: `services/webhook/tests/deployment_profile.rs`.
