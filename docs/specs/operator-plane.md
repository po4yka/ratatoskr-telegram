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
| `background_worker` | A background worker of this process ended without a shutdown request | `worker_stopped` |
| `startup` | Not every listener is bound yet | `startup_incomplete` |
| `drain` | A shutdown signal arrived | `shutdown_requested` |
| `database` | The last background probe failed | `dependency_unavailable` |
| `notification_bus` (dispatcher) | The credentials, the NATS connection, the durable or its configuration, or the consumer loop is not usable | `dependency_unavailable` |

- The database probe runs in the background every 5 seconds. A readiness request never opens a
  connection.
- The dispatcher sends no notification while its durable cannot be opened.
- `background_worker` covers the database probe of both roles, the update worker of the webhook, and the
  sender, the projection consumer, the operation follower and the notification consumer of the
  dispatcher. It never recovers in the same process, see [A worker that ends](#a-worker-that-ends).
- Answers name stable dependency classes only. They never hold an address, a subject beyond the public
  contract, a credential, notification content or a user id.

## Startup

- Both roles need the database. When it is absent, unreachable or has another schema, the process logs
  the failure class once and exits 1 before it serves anything.
- A listener that cannot bind, public or admin, is logged by name and ends the startup with exit code 1.
- The dispatcher also calls `getMe` with the bot token at startup. It does not start when the call fails.

## Shutdown

1. On SIGTERM or SIGINT, readiness fails at once and the background workers stop taking new work.
2. The process keeps serving for the drain window.
3. Each listener closes, and work in flight finishes inside the grace window.
4. Telemetry is flushed, and the process exits 0.

A second signal ends the waiting. Liveness answers until the listener closes.

The webhook accepts and stores updates through the drain window. Its worker claims none of them, so they
wait in the database for the next process.

## A worker that ends

- A worker runs until shutdown. When one panics or returns before that, the `background_worker` check
  fails, the log names the worker with the class `background_worker_stopped`, and the process runs the
  shutdown above and exits 1. A signal that arrives during this shutdown ends the waiting.
- The process does not restart the worker itself. The systemd units have `Restart=always`, and a new
  process begins from the durable state in the database.
- The panic hook writes the message of a panic to stderr. The log record holds only the worker's name and
  whether it panicked.
- One operation follow that panics is not a worker. It is logged as `follow_panicked`, and a later scan
  follows the operation again.

## Separation from the bot

- No Telegram command shows the state of a process, the database, NATS, credentials, ports or queues.
- `/status` has no handler today and settles as `unsupported` without a reply. The name is reserved for
  the status of a user's operation and never becomes a deployment health command.

Tests: `crates/http/tests/admin.rs`, `crates/http/tests/background.rs`,
`services/webhook/tests/boot.rs`, `services/webhook/tests/worker_lifecycle.rs`,
`services/dispatcher/tests/runtime.rs`, `services/dispatcher/tests/follow/slow_stream.rs`.
