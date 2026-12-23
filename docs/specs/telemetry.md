# Telemetry

The logs, traces and metrics of both binaries. The operator reads them, and no user content enters them.

## Logs and traces

- Each log record is one line on stdout, as JSON by default or as readable text (`pretty`) for local runs.
- Every record inside a traced operation carries its `trace_id` and correlation fields.
- Trace ids are valid, non-zero W3C ids even without an OTLP endpoint. Without
  `RATATOSKR__TELEMETRY__OTLP` configuration nothing is exported. With an endpoint, `https` included,
  completed spans are exported to it. The exporter connects on first use.
- A wrong `RATATOSKR__TELEMETRY__LOG_FILTER` is a configuration error. The process refuses to start and
  does not fail later in the subscriber setup.

## Secrets

- Secrets are types that redact themselves in debug output and in errors.
- A credential in an OTLP header reaches the exporter, and it appears in no log line, debug output or
  error message.

## Metrics

- Metrics are read from `/metrics` on the admin listener. They are not exported over OTLP.
- Every label value comes from a closed list. No label holds request content or an identifier.

| Metric | Counts |
|---|---|
| `telegram_webhook_requests_total` | Requests by outcome |
| `telegram_updates_received_total` | Parsed updates by kind; an unknown kind is `unsupported` |
| `telegram_webhook_duration_seconds` | Admission time, on the shared duration buckets |
| `telegram_identity_binding_total` | One per binding attempt after an exchange: `bound`, `unchanged` or `failed` |
| `telegram_notification_events_total` | Notification outcomes: `received`, `duplicate`, `enabled`, `suppressed`, `deferred`, `enqueued`, `delivered`, `retry`, `terminal` |
| `telegram_notification_backlog`, `telegram_notification_lag` | Waiting messages, and waiting plus unacknowledged messages, of the notification consumer |

- `crates/telemetry/src/metrics.rs` lists every other instrument with its labels.
- A notification class that this build does not know has the label `other`. Its token is not copied to
  labels or logs.
- Notification telemetry never holds a username, a Telegram or internal user or chat id, a title, a
  message, a URL, a correlation reference, a credential or a raw error.

Tests: `crates/telemetry/tests/subscriber.rs`, `services/webhook/tests/intake.rs`,
`services/dispatcher/tests/notifications.rs`, `services/dispatcher/tests/identity_binding.rs`.
