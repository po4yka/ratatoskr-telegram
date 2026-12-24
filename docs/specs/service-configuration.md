# Service configuration

How both binaries read their configuration, and why a wrong one stops the process before it binds
anything. `.env.example` documents each variable.

## Reading and refusing

- All configuration comes from `RATATOSKR__` environment variables, with `__` between nesting levels, on
  top of built-in defaults per role. Only the configuration module reads the environment.
- An unknown key is an error that names the key.
- A process with a wrong value or a missing requirement does not start. It writes one report with every
  violation to stderr and exits 78 (`EX_CONFIG`). A report names the key and the rule, never the supplied value.
- `<binary> check-config` prints the effective configuration to stderr, with secrets redacted, and exits
  0 or 78. An unknown argument never starts the service.
- The role (`webhook` or `dispatcher`) is compiled into the binary. It is not configurable.

## Required values

| Value | Webhook | Dispatcher |
|---|---|---|
| Database URL | yes | yes |
| Platform audience and signing key | yes | yes |
| Bot token | yes | not at validation, but it calls Telegram at startup |
| Webhook secret, owner id | yes | no |
| Notification credentials file | no | yes, readable |

Neither binary starts in an empty environment.

## Settings

The names below follow `RATATOSKR__`.

| Variable | Default | Rule |
|---|---|---|
| `ADMIN__BIND` | `127.0.0.1:9467` webhook, `127.0.0.1:9468` dispatcher | Differs from the webhook bind |
| `BOT_API__BASE_URL` | `https://api.telegram.org` | https, or http on a loopback host |
| `BOT_API__TIMEOUT_SECONDS` | 10 | 1 to 60 |
| `BOT_API__TOKEN` | none | Secret |
| `WEBHOOK__BIND` | `127.0.0.1:8182` | |
| `WEBHOOK__SECRET_TOKEN` | none | Secret, 16 to 256 characters of `[A-Za-z0-9_-]` |
| `WEBHOOK__MAX_BODY_BYTES` | 262144 | 1024 to 1048576 |
| `DATABASE__URL` | none | Secret, `postgres://` or `postgresql://` |
| `DATABASE__MAX_CONNECTIONS` | 10 | 1 to 100 |
| `DATABASE__ACQUIRE_TIMEOUT_SECONDS` | 5 | 1 to 30 |
| `ACCESS__OWNER_TELEGRAM_USER_ID` | none | Positive signed 64-bit integer |
| `PLATFORM__BASE_URL` | `http://127.0.0.1:8080` | https, or http on a loopback host |
| `PLATFORM__TIMEOUT_SECONDS` | 10 | 1 to 60 |
| `PLATFORM__AUDIENCE` | `edge` | 1 to 128 characters; empty is refused |
| `PLATFORM__WEB_BASE_URL` | none | https, without credentials, query or fragment; absent means that no message links to the web client |
| `PLATFORM__ASSERTION_SIGNING_KEY` | none | Secret, 64 hexadecimal characters (32 bytes) |
| `INGESTION__MAX_ATTACHMENT_BYTES` | 18874368 (18 MiB) | 1 to 20971520, the download ceiling of the Bot API |
| `INGESTION__BLOB_ROOT` | `/var/lib/ratatoskr-telegram/blobs` | Absolute path |
| `SHUTDOWN__DRAIN_SECONDS` | 5 | 0 to 60 |
| `SHUTDOWN__GRACE_SECONDS` | 25 | 1 to 120; drain plus grace is at most 120 |
| `TELEMETRY__LOG_FORMAT` | `json` | `json` or `pretty` |
| `TELEMETRY__LOG_FILTER` | `info,tower_http=info,hyper=warn,h2=warn` | Valid filter directive |
| `TELEMETRY__OTLP__ENDPOINT` | none | https, or http on a loopback host |
| `TELEMETRY__OTLP__TIMEOUT_SECONDS` | 5 | 1 to 60 |

- The attachment limit applies twice: to the declared size before the download, and to the streamed bytes.

## Dispatcher delivery settings

| Variable (after `RATATOSKR__DISPATCHER__`) | Default | Rule |
|---|---|---|
| `GLOBAL_MESSAGES_PER_SECOND` | 25 | Above 0 |
| `PER_CHAT_MIN_INTERVAL_MS` | 1200 | 1 to 60000 |
| `RENDER_INTERVAL_SECS` | 4 | 1 to 3600 |
| `MAX_ATTEMPTS` | 5 | Above 0 |
| `BACKOFF_BASE_SECS`, `BACKOFF_CAP_SECS` | 2, 300 | The cap is not below the base |
| `JITTER_FRACTION_MILLI` | 200 | 0 to 500 |
| `LEASE_TTL_SECS` | 60 | Above 0 |
| `POLL_IDLE_MS` | 1000 | Above 0 |

## Notification bus

- The variables follow `RATATOSKR__NOTIFICATION_BUS__`. The endpoint is `nats://127.0.0.1:4222` by default,
  and a remote endpoint needs TLS.
- The stream is `ratatoskr_events`, the durable `ratatoskr_telegram_notifications`, and the subject
  exactly `evt.platform.notification.raised.v1`. A wildcard such as `evt.>` is refused.
- `FETCH_BATCH` is 32 by default, from 1 to 256.
- `ACK_WAIT_SECONDS` must be 30 (`NOTIFICATION_ACK_WAIT_SECONDS`), the value that Edge gives the durable.
  Any other value, such as 29 or 31, is refused with a message that names Edge's fixed durable.

## Secret files

- `BOT_API__TOKEN_FILE`, `WEBHOOK__SECRET_TOKEN_FILE` and `PLATFORM__ASSERTION_SIGNING_KEY_FILE` name a
  file in place of the inline value. The NATS seed comes only from `NOTIFICATION_BUS__CREDENTIALS_FILE`.
- Each secret has one source. An inline value together with a file is refused, and the report names both
  settings.
- The effective configuration and the reports show where a secret comes from and the failure class, never
  the content.

Tests: `crates/core/tests/config_sources.rs`, `crates/core/tests/config_validation.rs`,
`crates/core/tests/dispatcher_config.rs`, `crates/core/tests/ingestion_config.rs`,
`crates/core/tests/notification_config.rs`, `crates/core/tests/platform_config.rs`,
`crates/core/tests/webhook_config.rs`, `crates/core/tests/roles.rs`,
`services/webhook/tests/deployment_profile.rs`.
