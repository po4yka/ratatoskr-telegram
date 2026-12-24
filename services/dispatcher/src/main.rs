//! The `ratatoskr-telegram-dispatcher` deployable.
//!
//! The process lifecycle only: typed configuration, telemetry, the operator plane, the owned
//! `telegram` schema applied to a configured database, and — since item 4 — the background
//! workers (durable-queue sender and projection consumer) that the lifecycle starts through the
//! role's factory once its checks have passed. Nothing here contacts Telegram directly; every
//! Bot API write goes through the durable queue.

use std::process::ExitCode;

use ratatoskr_telegram_dispatcher::build;
use telegram_core::RuntimeRole;

const ROLE: RuntimeRole = RuntimeRole::Dispatcher;

#[tokio::main]
async fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("check-config") => return telegram_http::check_config(ROLE),
        Some("check-schema") => return telegram_http::check_schema(ROLE).await,
        _ => {}
    }
    // No public listener: the dispatcher sends, it does not receive. Its workers start in the
    // factory after validation and database preparation succeed.
    telegram_http::run(ROLE, build::build).await
}
