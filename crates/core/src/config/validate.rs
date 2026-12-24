//! The startup validation rules and the operator-facing failure report.
//!
//! Order at startup is strictly: extract, validate, initialise telemetry, bind listeners. Telemetry
//! is initialised *after* validation so that an invalid `log_filter` fails as a configuration
//! problem on stderr rather than inside subscriber setup, where nothing could report it.
//!
//! figment's own extraction is fail-fast, so the "report every problem" guarantee comes from this
//! pass and not from serde.

use std::fmt::Write as _;

use figment::error::Kind;
use tracing_subscriber::EnvFilter;

use secrecy::ExposeSecret;

use crate::config::model::{self, NOTIFICATION_ACK_WAIT_SECONDS, TelegramConfig};
use crate::role::RuntimeRole;

/// One startup-rule violation.
///
/// Every member is `&'static str`. It is therefore STRUCTURALLY IMPOSSIBLE for a supplied value to
/// appear in a configuration failure report, so the report can never echo a secret. This is a type
/// property, not a rule someone has to remember.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The dotted configuration path, e.g. `database.url`.
    pub key: &'static str,
    /// The environment variable that sets it, e.g. `RATATOSKR__DATABASE__URL`.
    pub env_var: &'static str,
    /// What the rule requires.
    pub rule: &'static str,
}

/// The ceiling V3 puts on `drain_seconds + grace_seconds`: a total above it guarantees SIGKILL
/// mid-drain under systemd's default 90-second stop timeout.
pub const SHUTDOWN_CEILING_SECONDS: u64 = 120;

/// Applies V1–V14 and returns every violation found, in rule order.
pub(crate) fn validate(role: RuntimeRole, config: &TelegramConfig) -> Vec<Violation> {
    let mut found = Vec::new();

    // V1 — a bad filter otherwise silences every log line at the moment you need them.
    if EnvFilter::try_new(&config.telemetry.log_filter).is_err() {
        found.push(Violation {
            key: "telemetry.log_filter",
            env_var: "RATATOSKR__TELEMETRY__LOG_FILTER",
            rule: "must parse as a tracing-subscriber EnvFilter directive string, e.g. info",
        });
    }

    // V2 and V3 — the shutdown windows. A drain past 60 seconds outraces no supervisor, and a total
    // above the ceiling guarantees SIGKILL mid-request under a default stop timeout.
    let drain = config.shutdown.drain_seconds;
    let grace = config.shutdown.grace_seconds;
    if drain > 60 {
        found.push(Violation {
            key: "shutdown.drain_seconds",
            env_var: "RATATOSKR__SHUTDOWN__DRAIN_SECONDS",
            rule: "must be 0..=60, and drain_seconds + grace_seconds must not exceed 120",
        });
    }
    if !(1..=SHUTDOWN_CEILING_SECONDS).contains(&grace)
        || drain.saturating_add(grace) > SHUTDOWN_CEILING_SECONDS
    {
        found.push(Violation {
            key: "shutdown.grace_seconds",
            env_var: "RATATOSKR__SHUTDOWN__GRACE_SECONDS",
            rule: "must be 1..=120, and drain_seconds + grace_seconds must not exceed 120",
        });
    }

    found.extend(otlp_violations(config));
    found.extend(database_violations(config));
    found.extend(bot_api_violations(config));
    found.extend(ingestion_violations(config));
    found.extend(access_violations(config));
    found.extend(webhook_violations(role, config));
    found.extend(dispatcher_violations(role, config));
    found.extend(notification_bus_violations(role, config));
    found.extend(platform_value_violations(config));
    found.extend(platform_role_violations(role, config));

    found
}

fn notification_bus_violations(role: RuntimeRole, config: &TelegramConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    let bus = &config.notification_bus;
    let loopback = bus.endpoint.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    });
    if !matches!(bus.endpoint.scheme(), "nats" | "tls")
        || (bus.endpoint.scheme() == "nats" && !loopback)
    {
        found.push(Violation {
            key: "notification_bus.endpoint",
            env_var: "RATATOSKR__NOTIFICATION_BUS__ENDPOINT",
            rule: "must be a tls URL, or nats on loopback for a local composed profile",
        });
    }
    for (actual, expected, key, env_var) in [
        (
            bus.stream.as_str(),
            "ratatoskr_events",
            "notification_bus.stream",
            "RATATOSKR__NOTIFICATION_BUS__STREAM",
        ),
        (
            bus.durable.as_str(),
            "ratatoskr_telegram_notifications",
            "notification_bus.durable",
            "RATATOSKR__NOTIFICATION_BUS__DURABLE",
        ),
        (
            bus.subject.as_str(),
            "evt.platform.notification.raised.v1",
            "notification_bus.subject",
            "RATATOSKR__NOTIFICATION_BUS__SUBJECT",
        ),
    ] {
        if actual != expected {
            found.push(Violation { key, env_var, rule: "must equal the canonical fleet value; wildcards and alternate topology are refused" });
        }
    }
    if bus.fetch_batch == 0 || bus.fetch_batch > 256 {
        found.push(Violation {
            key: "notification_bus.fetch_batch",
            env_var: "RATATOSKR__NOTIFICATION_BUS__FETCH_BATCH",
            rule: "must be 1..=256",
        });
    }
    if bus.ack_wait_seconds != NOTIFICATION_ACK_WAIT_SECONDS {
        found.push(Violation {
            key: "notification_bus.ack_wait_seconds",
            env_var: "RATATOSKR__NOTIFICATION_BUS__ACK_WAIT_SECONDS",
            rule: "must equal 30: Edge fixes the ratatoskr_telegram_notifications durable at 30 seconds (XR-021 S04) and the dispatcher refuses any other value",
        });
    }
    if role == RuntimeRole::Dispatcher {
        match bus.credentials_file.as_ref() {
            Some(path)
                if path.is_absolute() && path.is_file() && std::fs::File::open(path).is_ok() => {}
            _ => found.push(Violation {
                key: "notification_bus.credentials_file",
                env_var: "RATATOSKR__NOTIFICATION_BUS__CREDENTIALS_FILE",
                rule: "is required and must name a readable absolute file for the dispatcher",
            }),
        }
    }
    found
}

/// Whether `endpoint` carries a host and an http(s) scheme, with plain http allowed only for a
/// loopback host. Shared by the OTLP exporter rule (V4) and the Bot API base URL (V9).
fn loopback_or_https(endpoint: &url::Url) -> bool {
    let loopback = endpoint.host().is_some_and(|host| {
        matches!(host, url::Host::Ipv4(ip) if ip.is_loopback())
            || matches!(host, url::Host::Domain(domain) if domain == "localhost")
    });
    let scheme = endpoint.scheme();
    endpoint.host().is_none()
        || !matches!(scheme, "http" | "https")
        || (scheme == "http" && !loopback)
}

/// V4 to V7 — the OTLP exporter rules. One subsystem, one function, so [`validate`] stays inside
/// the workspace's function-length lint.
fn otlp_violations(config: &TelegramConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    let Some(otlp) = config.telemetry.otlp.as_ref() else {
        return found;
    };

    // V4 — the scheme. `https` everywhere except a loopback collector, which is what a developer
    // runs without TLS on their own machine.
    if loopback_or_https(&otlp.endpoint) {
        found.push(Violation {
            key: "telemetry.otlp.endpoint",
            env_var: "RATATOSKR__TELEMETRY__OTLP__ENDPOINT",
            rule: "must be an https URL with a host; http is accepted only for a loopback \
                   collector",
        });
    }

    // V5
    if !(1..=60).contains(&otlp.timeout_seconds) {
        found.push(Violation {
            key: "telemetry.otlp.timeout_seconds",
            env_var: "RATATOSKR__TELEMETRY__OTLP__TIMEOUT_SECONDS",
            rule: "must be 1..=60",
        });
    }

    // V6 — a header name containing a control character is a request-splitting primitive.
    if !otlp.headers.keys().all(|name| is_header_name(name)) {
        found.push(Violation {
            key: "telemetry.otlp.headers",
            env_var: "RATATOSKR__TELEMETRY__OTLP__HEADERS__<NAME>",
            rule: "every header name must match ^[a-z0-9-]{1,64}$",
        });
    }

    // V7 — `Url` is the second credential carrier in this tree, and the only one that is not a
    // `SecretString`: its `Debug` prints user information as plain fields, and the whole
    // configuration is rendered with `Debug` into the effective-configuration log line and into
    // check-config's output. The header map is the one place a collector credential may live.
    if !otlp.endpoint.username().is_empty()
        || otlp.endpoint.password().is_some()
        || otlp.endpoint.query().is_some()
    {
        found.push(Violation {
            key: "telemetry.otlp.endpoint",
            env_var: "RATATOSKR__TELEMETRY__OTLP__ENDPOINT",
            rule: "must not embed a user name, a password or a query string; a collector \
                   credential belongs in telemetry.otlp.headers, which cannot be printed",
        });
    }

    found
}

/// V8 — the database rules. Extracted so [`validate`] stays inside the workspace's function-length
/// lint, along a boundary that means something.
fn database_violations(config: &TelegramConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    let Some(database) = config.database.as_ref() else {
        return found;
    };

    // Pool bounds. Zero reads as "off" to whoever typed it and behaves as "refuse everything" in
    // the code; there is no spelling of that misunderstanding this service wants to serve.
    if !(1..=100).contains(&database.max_connections) {
        found.push(Violation {
            key: "database.max_connections",
            env_var: "RATATOSKR__DATABASE__MAX_CONNECTIONS",
            rule: "must be 1..=100; zero refuses every connection rather than disabling the limit",
        });
    }

    if !(1..=30).contains(&database.acquire_timeout_seconds) {
        found.push(Violation {
            key: "database.acquire_timeout_seconds",
            env_var: "RATATOSKR__DATABASE__ACQUIRE_TIMEOUT_SECONDS",
            rule: "must be 1..=30",
        });
    }

    // The scheme. `postgres://` and `postgresql://` are the two sqlx accepts; anything else fails
    // at connect time, which is after the process has reported itself started. A configuration
    // error must be a startup error.
    let url = database.url.expose_secret();
    if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
        found.push(Violation {
            key: "database.url",
            env_var: "RATATOSKR__DATABASE__URL",
            rule: "must be a postgres:// or postgresql:// URL",
        });
    }

    found
}

/// `^[a-z0-9-]{1,64}$`, spelled without a regular-expression dependency.
fn is_header_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// V9 and V10 — the Bot API endpoint rules. The base URL follows the same scheme rule as the OTLP
/// collector (a plain-`http` endpoint is a developer's loopback harness, nothing else), and the
/// call timeout stays inside one minute.
fn bot_api_violations(config: &TelegramConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    let bot_api = &config.bot_api;

    if loopback_or_https(&bot_api.base_url) {
        found.push(Violation {
            key: "bot_api.base_url",
            env_var: "RATATOSKR__BOT_API__BASE_URL",
            rule: "must be an https URL with a host; http is accepted only for a loopback harness \
                   server",
        });
    }

    if !(1..=60).contains(&bot_api.timeout_seconds) {
        found.push(Violation {
            key: "bot_api.timeout_seconds",
            env_var: "RATATOSKR__BOT_API__TIMEOUT_SECONDS",
            rule: "must be 1..=60",
        });
    }

    found
}

/// V14 — value half: a Telegram user id is a positive i64. Zero and negatives are not ids any
/// Telegram principal carries; refusing them at startup beats discovering the policy admits
/// nobody, silently, on the first delivery.
fn access_violations(config: &TelegramConfig) -> Vec<Violation> {
    let mut found = Vec::new();
    if let Some(owner) = config.access.owner_telegram_user_id
        && owner <= 0
    {
        found.push(Violation {
            key: "access.owner_telegram_user_id",
            env_var: "RATATOSKR__ACCESS__OWNER_TELEGRAM_USER_ID",
            rule: "must be a positive Telegram user id",
        });
    }
    found
}

/// The webhook secret Telegram echoes back on every delivery: 16..=256 characters over
/// `[A-Za-z0-9_-]` — Telegram's own charset for the value, with the floor forcing entropy.
fn secret_token_ok(secret: &str) -> bool {
    (16..=256).contains(&secret.len())
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// V11 to V13 — the webhook table and the role requirements. An absent section means
/// unconfigured; the rules below decide per role what that costs.
fn webhook_violations(role: RuntimeRole, config: &TelegramConfig) -> Vec<Violation> {
    let mut found = Vec::new();

    // V13 first, so an unconfigured role reports its missing REQUIREMENTS rather than rules about
    // values it never supplied. The dispatcher carries no intake requirement yet.
    if role == RuntimeRole::Webhook {
        if config.bot_api.token.expose_secret().is_empty() {
            found.push(Violation {
                key: "bot_api.token",
                env_var: "RATATOSKR__BOT_API__TOKEN",
                rule: "is required: the webhook role cannot name or authenticate its bot without \
                       it",
            });
        }
        let unconfigured = config.webhook.is_none()
            || config
                .webhook
                .as_ref()
                .is_some_and(|webhook| webhook.secret_token.expose_secret().is_empty());
        if unconfigured {
            found.push(Violation {
                key: "webhook.secret_token",
                env_var: "RATATOSKR__WEBHOOK__SECRET_TOKEN",
                rule: "is required: every delivery must be admitted against the configured secret",
            });
        }
        if config.database.is_none() {
            found.push(Violation {
                key: "database.url",
                env_var: "RATATOSKR__DATABASE__URL",
                rule: "is required: the webhook writes update deduplication through the database",
            });
        }
        // V14 — requirement half. The gate resolves every delivery against this id and startup
        // seeds its identity row; without it the process cannot tell anyone from anyone.
        if config.access.owner_telegram_user_id.is_none() {
            found.push(Violation {
                key: "access.owner_telegram_user_id",
                env_var: "RATATOSKR__ACCESS__OWNER_TELEGRAM_USER_ID",
                rule: "is required: the webhook admits senders against the configured owner",
            });
        }
    }

    // V11 and V12 — value rules for the section, checked only when it exists.
    let Some(webhook) = config.webhook.as_ref() else {
        return found;
    };
    let supplied = !webhook.secret_token.expose_secret().is_empty();
    if supplied && !secret_token_ok(webhook.secret_token.expose_secret()) {
        found.push(Violation {
            key: "webhook.secret_token",
            env_var: "RATATOSKR__WEBHOOK__SECRET_TOKEN",
            rule: "must be 16..=256 characters over [A-Za-z0-9_-]",
        });
    }
    if !(1024..=1_048_576).contains(&webhook.max_body_bytes) {
        found.push(Violation {
            key: "webhook.max_body_bytes",
            env_var: "RATATOSKR__WEBHOOK__MAX_BODY_BYTES",
            rule: "must be 1024..=1048576; real updates are small and the cap bounds a forged read",
        });
    }
    // V13 — two listeners on one address would silently hide one of them behind the other.
    if webhook.bind == config.admin.bind {
        found.push(Violation {
            key: "webhook.bind",
            env_var: "RATATOSKR__WEBHOOK__BIND",
            rule: "must differ from admin.bind; both listeners answer different callers and must \
                   not share an address",
        });
    }

    found
}

/// V15 — the dispatcher delivery limits, plus the role's database requirement. Every duration and
/// rate must be positive (zero reads as "off" and behaves as "refuse everything"), the backoff cap
/// must honour the base, jitter above half a delay is noise without information, and the two
/// ceilings keep one quiet chat and one slow operation from turning into starvation. The section
/// is ignored by every other role.
fn dispatcher_violations(role: RuntimeRole, config: &TelegramConfig) -> Vec<Violation> {
    let mut found = Vec::new();

    // The per-role requirement, checked beside the value rules like the webhook's V13 block:
    // since item 4 the dispatcher writes every projection through the database.
    if role == RuntimeRole::Dispatcher && config.database.is_none() {
        found.push(Violation {
            key: "database.url",
            env_var: "RATATOSKR__DATABASE__URL",
            rule: "is required: the dispatcher enqueues and claims every Bot API write through \
                   the database",
        });
    }

    let limits = &config.dispatcher;
    let positive = |found: &mut Vec<Violation>,
                    key: &'static str,
                    env_var: &'static str,
                    value: u64,
                    ceiling: Option<u64>,
                    rule: &'static str| {
        let within_ceiling = ceiling.is_none_or(|ceiling| value <= ceiling);
        if value == 0 || !within_ceiling {
            found.push(Violation { key, env_var, rule });
        }
    };

    positive(
        &mut found,
        "dispatcher.global_messages_per_second",
        "RATATOSKR__DISPATCHER__GLOBAL_MESSAGES_PER_SECOND",
        u64::from(limits.global_messages_per_second),
        None,
        "must be greater than 0; zero refuses every send rather than disabling the budget",
    );
    positive(
        &mut found,
        "dispatcher.per_chat_min_interval_ms",
        "RATATOSKR__DISPATCHER__PER_CHAT_MIN_INTERVAL_MS",
        limits.per_chat_min_interval_ms,
        Some(60_000),
        "must be 1..=60000; a gap above a minute starves the chat it protects",
    );
    positive(
        &mut found,
        "dispatcher.render_interval_secs",
        "RATATOSKR__DISPATCHER__RENDER_INTERVAL_SECS",
        limits.render_interval_secs,
        Some(3_600),
        "must be 1..=3600; an edit spacing above an hour is not progress reporting",
    );
    positive(
        &mut found,
        "dispatcher.max_attempts",
        "RATATOSKR__DISPATCHER__MAX_ATTEMPTS",
        u64::from(limits.max_attempts),
        None,
        "must be greater than 0; zero would dead-letter every job at its first claim",
    );
    positive(
        &mut found,
        "dispatcher.backoff_base_secs",
        "RATATOSKR__DISPATCHER__BACKOFF_BASE_SECS",
        u64::from(limits.backoff_base_secs),
        None,
        "must be greater than 0; the exponential backoff grows from it",
    );
    if limits.backoff_cap_secs < limits.backoff_base_secs {
        found.push(Violation {
            key: "dispatcher.backoff_cap_secs",
            env_var: "RATATOSKR__DISPATCHER__BACKOFF_CAP_SECS",
            rule: "must be greater than or equal to backoff_base_secs; a cap below the base can \
                   never honour it",
        });
    }
    if limits.jitter_fraction_milli > 500 {
        found.push(Violation {
            key: "dispatcher.jitter_fraction_milli",
            env_var: "RATATOSKR__DISPATCHER__JITTER_FRACTION_MILLI",
            rule: "must be 0..=500; jitter above half the delay is noise without information",
        });
    }
    positive(
        &mut found,
        "dispatcher.lease_ttl_secs",
        "RATATOSKR__DISPATCHER__LEASE_TTL_SECS",
        u64::from(limits.lease_ttl_secs),
        None,
        "must be greater than 0; a zero lease expires before the claim that took it",
    );
    positive(
        &mut found,
        "dispatcher.poll_idle_ms",
        "RATATOSKR__DISPATCHER__POLL_IDLE_MS",
        limits.poll_idle_ms,
        None,
        "must be greater than 0; a zero idle poll spins the sender loop",
    );

    found
}

/// V18 — the attachment ingestion settings. Zero reads as "refuse every attachment", which no
/// operator could have meant, and anything past the Bot API's own download ceiling for bots
/// could never be honoured: Telegram refuses to serve such a file before this service is asked.
/// The blob root is absolute so attachment custody cannot depend on a process working directory.
fn ingestion_violations(config: &TelegramConfig) -> Vec<Violation> {
    let budget = config.ingestion.max_attachment_bytes;
    let mut found = Vec::new();
    if budget == 0 || budget > model::BOT_API_DOWNLOAD_CEILING_BYTES {
        found.push(Violation {
            key: "ingestion.max_attachment_bytes",
            env_var: "RATATOSKR__INGESTION__MAX_ATTACHMENT_BYTES",
            rule: "must be greater than 0 and at most the Bot API's 20 MiB file-download \
                   ceiling for bots; zero would refuse every attachment",
        });
    }
    if !config.ingestion.blob_root.is_absolute() {
        found.push(Violation {
            key: "ingestion.blob_root",
            env_var: "RATATOSKR__INGESTION__BLOB_ROOT",
            rule: "must be an absolute Telegram-owned durable storage path",
        });
    }
    found
}

/// The operator-facing report for a set of violations. One block per problem, stable order, no
/// supplied values.
pub(crate) fn report_invalid(role: RuntimeRole, violations: &[Violation]) -> String {
    let plural = if violations.len() == 1 { "" } else { "s" };
    let mut out = format!(
        "{}: refusing to start; {} configuration problem{plural}.\n\n",
        role.binary_name(),
        violations.len(),
    );
    for violation in violations {
        let _ = writeln!(
            out,
            "  {}\n      {}\n      {}\n",
            violation.key, violation.env_var, violation.rule
        );
    }
    push_footer(&mut out, role);
    out
}

/// The operator-facing report for an extraction failure.
///
/// figment's message is deliberately NOT interpolated: it can quote the supplied value, and a
/// configuration report that echoes a value can echo a secret. Only keys are named.
pub(crate) fn report_unreadable(role: RuntimeRole, error: &figment::Error) -> String {
    let mut out = format!(
        "{}: refusing to start; the configuration could not be read.\n\n",
        role.binary_name(),
    );
    for problem in error.clone() {
        let key = key_of(&problem);
        let _ = writeln!(
            out,
            "  {key}\n      {}\n      {}\n",
            env_var_of(&key),
            reason_of(&problem),
        );
    }
    push_footer(&mut out, role);
    out
}

/// The two closing lines every report ends with.
fn push_footer(out: &mut String, role: RuntimeRole) {
    let _ = write!(
        out,
        "Supplied values are never echoed.\nValidate without starting: {} check-config\n",
        role.binary_name(),
    );
}

/// The dotted key an extraction failure is about; keys are safe to print, values are not.
fn key_of(error: &figment::Error) -> String {
    let path = error.path.join(".");
    match &error.kind {
        // figment reports a missing member under its PARENT's path, so the path alone names a key
        // the operator supplied correctly and an environment variable that cannot set the missing
        // field. Appending the member's own name is what makes the block actionable.
        Kind::MissingField(name) if path.is_empty() => name.to_string(),
        Kind::MissingField(name) => format!("{path}.{name}"),
        _ if !path.is_empty() => path,
        Kind::UnknownField(name, _) => name.clone(),
        _ => "(the provider did not report a key)".to_owned(),
    }
}

/// The environment variable a dotted key is set by.
fn env_var_of(key: &str) -> String {
    format!("RATATOSKR__{}", key.replace('.', "__").to_uppercase())
}

/// What went wrong, in terms that never quote the supplied value.
const fn reason_of(error: &figment::Error) -> &'static str {
    match &error.kind {
        Kind::UnknownField(_, _) => "is not a configuration key of this process",
        Kind::MissingField(_) => "is required and was not supplied",
        _ => "could not be read as the type of this field",
    }
}

/// V16 — value rules for the Platform section: the base URL obeys the loopback-or-https rule,
/// the timeout is bounded, the audience is present and short, and the signing key decodes to
/// exactly 32 bytes of hex. No violation ever echoes a supplied value.
fn platform_value_violations(config: &TelegramConfig) -> Vec<Violation> {
    let platform = &config.platform;
    let mut found = Vec::new();

    if loopback_or_https(&platform.base_url) {
        found.push(Violation {
            key: "platform.base_url",
            env_var: "RATATOSKR__PLATFORM__BASE_URL",
            rule: "must be https, or http on a loopback host for the development harness",
        });
    }
    if !(1..=60).contains(&platform.timeout_seconds) {
        found.push(Violation {
            key: "platform.timeout_seconds",
            env_var: "RATATOSKR__PLATFORM__TIMEOUT_SECONDS",
            rule: "must be 1..=60 seconds; the whole call must outlive nothing it waits on",
        });
    }
    if platform.web_base_url.as_ref().is_some_and(|web| {
        web.scheme() != "https"
            || web.host().is_none()
            || !web.username().is_empty()
            || web.password().is_some()
            || web.query().is_some()
            || web.fragment().is_some()
    }) {
        found.push(Violation {
            key: "platform.web_base_url",
            env_var: "RATATOSKR__PLATFORM__WEB_BASE_URL",
            rule: "must be an https address without credentials, query or fragment; Telegram \
                   refuses a button to any other",
        });
    }
    if platform.audience.is_empty() || platform.audience.len() > 128 {
        found.push(Violation {
            key: "platform.audience",
            env_var: "RATATOSKR__PLATFORM__AUDIENCE",
            rule: "must be 1..=128 characters naming the redemption listener",
        });
    }
    let key_ok = hex_bytes_32(platform.assertion_signing_key.expose_secret());
    if !key_ok {
        found.push(Violation {
            key: "platform.assertion_signing_key",
            env_var: "RATATOSKR__PLATFORM__ASSERTION_SIGNING_KEY",
            rule: "must be 64 hex characters encoding a 32-byte Ed25519 seed",
        });
    }

    found
}

fn hex_bytes_32(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// V17 — role requirements. Both runtime roles perform Platform work from item 5 on, so both
/// demand the section's secrets beside every other requirement.
fn platform_role_violations(role: RuntimeRole, config: &TelegramConfig) -> Vec<Violation> {
    let _ = role;
    let platform = &config.platform;
    let mut found = Vec::new();
    if platform.audience.is_empty() {
        found.push(Violation {
            key: "platform.audience",
            env_var: "RATATOSKR__PLATFORM__AUDIENCE",
            rule: "the audience assertions are redeemed at is required by this role",
        });
    }
    if platform.assertion_signing_key.expose_secret().is_empty() {
        found.push(Violation {
            key: "platform.assertion_signing_key",
            env_var: "RATATOSKR__PLATFORM__ASSERTION_SIGNING_KEY",
            rule: "the Ed25519 seed this service signs identity assertions with is required",
        });
    }
    found
}

#[cfg(test)]
mod access_owner_tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "assertions in a test module"
    )]
    #![allow(
        clippy::result_large_err,
        reason = "as the integration suites: figment::Error is the specified payload"
    )]

    use figment::Jail;

    use crate::config::{ConfigError, figment, load_from};
    use crate::role::RuntimeRole;

    /// The environment a webhook-role load needs besides the value under test.
    fn admit_webhook_basics(jail: &mut Jail) {
        jail.set_env("RATATOSKR__BOT_API__TOKEN", "123456:TEST-owner-rules-token");
        jail.set_env(
            "RATATOSKR__WEBHOOK__SECRET_TOKEN",
            "webhook-secret-0123456789abcdef",
        );
        jail.set_env(
            "RATATOSKR__DATABASE__URL",
            "postgres://telegram@127.0.0.1:5432/telegram",
        );
    }

    /// Rule V14, requirement half: a webhook process without an owner id has no policy to admit
    /// against and must refuse to start rather than improvise one.
    #[test]
    fn the_webhook_role_requires_the_owner_telegram_user_id() {
        Jail::expect_with(|jail| {
            jail.clear_env();
            admit_webhook_basics(jail);
            let error = load_from(RuntimeRole::Webhook, figment(RuntimeRole::Webhook))
                .expect_err("a webhook without an owner id must be refused");
            let ConfigError::Invalid(violations) = &error else {
                panic!("expected semantic violations, got {error:?}");
            };
            let violation = violations
                .iter()
                .find(|violation| violation.key == "access.owner_telegram_user_id")
                .expect("the missing owner id to be named");
            assert_eq!(
                violation.env_var,
                "RATATOSKR__ACCESS__OWNER_TELEGRAM_USER_ID"
            );
            assert!(
                violation.rule.contains("required"),
                "the rule must say the value is required: {:?}",
                violation.rule
            );
            Ok(())
        });
    }

    /// The dispatcher owns no intake, so it validates with no access configuration at all: the
    /// requirement is per role, not global. Its database requirement is satisfied so this
    /// assertion stays about access alone.
    #[test]
    fn the_dispatcher_validates_without_any_access_configuration() {
        let credentials = std::env::temp_dir().join(format!(
            "ratatoskr-telegram-dispatcher-access-{}.nkey",
            std::process::id()
        ));
        std::fs::write(&credentials, "synthetic-nats-seed\n").expect("credential fixture");
        Jail::expect_with(|jail| {
            jail.clear_env();
            jail.set_env(
                "RATATOSKR__DATABASE__URL",
                "postgres://telegram@127.0.0.1:5432/telegram",
            );
            jail.set_env("RATATOSKR__PLATFORM__BASE_URL", "http://127.0.0.1:9463");
            jail.set_env("RATATOSKR__PLATFORM__AUDIENCE", "ratatoskr-edge-test");
            jail.set_env(
                "RATATOSKR__PLATFORM__ASSERTION_SIGNING_KEY",
                "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20",
            );
            jail.set_env(
                "RATATOSKR__NOTIFICATION_BUS__CREDENTIALS_FILE",
                credentials.to_string_lossy().as_ref(),
            );
            let config = load_from(RuntimeRole::Dispatcher, figment(RuntimeRole::Dispatcher))
                .expect("dispatcher defaults must validate");
            assert_eq!(config.access.owner_telegram_user_id, None);
            std::fs::remove_file(&credentials).expect("credential fixture cleanup");
            Ok(())
        });
    }
}
