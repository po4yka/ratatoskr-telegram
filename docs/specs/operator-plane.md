# Operator plane

The admin listener of both binaries: liveness, readiness, metrics and version, and the orderly stop.
Only the operator reaches it.

## Endpoints

| Endpoint | Answer |
|---|---|
| `GET /health/live` | 200 with state `live` and the role, from the moment the listener binds until exit |
| `GET /health/ready` | 200 `ready`, or 503 `not_ready` with the failed check |
| `GET /metrics` | Prometheus text, with the build info series |
| `GET /version` | Service, role, crate version, git SHA (`unknown` when unset) and toolchain version |

- The endpoints exist on the admin listener only. Every admin answer has `Cache-Control: no-store`.
- The admin plane uses no client error envelope, because a failed readiness must name its check.

## Readiness

| Check | Fails when | Reason |
|---|---|---|
| `startup` | Not every listener is bound yet | `startup_incomplete` |
| `drain` | A shutdown signal arrived | `shutdown_requested` |
| `database` | The last background probe failed | `dependency_unavailable` |
| `notification_bus` (dispatcher) | The credentials, the NATS connection, the durable or its configuration, or the consumer loop is not usable | `dependency_unavailable` |

- The database probe runs in the background every 5 seconds. A readiness request never opens a
  connection.
- The dispatcher sends no notification while its durable cannot be opened.
- Answers name stable dependency classes only. They never hold an address, a subject beyond the public
  contract, a credential, notification content or a user id.

## Startup

- Both roles need the database. When it is absent, unreachable or has another schema, the process logs
  the failure class once and exits 1 before it serves anything.
- The dispatcher also calls `getMe` with the bot token at startup. It does not start when the call fails.

## Shutdown

1. On SIGTERM or SIGINT, readiness fails at once and the background workers stop taking new work.
2. The process keeps serving for the drain window.
3. Each listener closes, and work in flight finishes inside the grace window.
4. Telemetry is flushed, and the process exits 0.

A second signal ends the waiting. Liveness answers until the listener closes.

## Separation from the bot

- No Telegram command shows the state of a process, the database, NATS, credentials, ports or queues.
- `/status` has no handler today and settles as `unsupported` without a reply. The name is reserved for
  the status of a user's operation and never becomes a deployment health command.

Tests: `crates/http/tests/admin.rs`, `crates/http/tests/background.rs`,
`services/webhook/tests/boot.rs`, `services/dispatcher/tests/runtime.rs`.
