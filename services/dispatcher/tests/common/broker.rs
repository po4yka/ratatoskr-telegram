//! A real `nats-server` that enforces the Telegram stanza of `deploy/nats/identity.conf`. The binary
//! must be on `PATH`; a missing one fails the test.

use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

/// The private port range XR-021 reserves for local servers.
const PORTS: std::ops::RangeInclusive<u16> = 57850..=57859;
const PLACEHOLDER: &str = "UREPLACE_ME_WITH_THE_PUBLIC_NKEY_OF_RATATOSKR_TELEGRAM_XXXX";

/// Kills the broker when the test ends, however it ends.
pub(crate) struct Broker {
    child: Child,
    pub(crate) url: String,
    store: tempfile::TempDir,
}

impl Broker {
    /// End the process without a goodbye, as a crash or a cut line does. The streams stay on disk.
    #[allow(dead_code)]
    pub(crate) fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Start the same broker again, on its port and with its streams.
    #[allow(dead_code)]
    pub(crate) fn start(&mut self) {
        self.child = spawn(&self.store.path().join("broker.conf"));
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Each call looks behind the port of the last one, so that tests of one process never share a port.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    PORTS
        .clone()
        .skip(usize::from(NEXT.fetch_add(1, Ordering::Relaxed)))
        .find(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("a free port in the private range")
}

fn identity_stanza(public_key: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join("deploy/nats/identity.conf");
    let stanza = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert!(
        stanza.contains(PLACEHOLDER),
        "the Telegram placeholder is absent"
    );
    stanza.replace(PLACEHOLDER, public_key)
}

/// Starts `nats-server` with the Telegram stanza as its only service user, plus an administrator
/// standing in for Edge, which provisions the stream and the durable.
pub(crate) fn start_broker(telegram_public: &str, admin_public: &str) -> Broker {
    let store = tempfile::tempdir().expect("JetStream store");
    let port = free_port();
    let config = format!(
        "listen: 127.0.0.1:{port}\n\
         jetstream {{ store_dir: \"{}\" }}\n\
         authorization {{\n  users = [\n{}\n    {{\n      nkey: {admin_public}\n      permissions: {{\n        \
         publish: {{ allow: [\"$JS.API.>\", \"$JS.ACK.>\", \"evt.>\"] }}\n        \
         subscribe: {{ allow: [\"_INBOX.>\"] }}\n      }}\n    }}\n  ]\n}}\n",
        store.path().display(),
        identity_stanza(telegram_public),
    );
    let config_path = store.path().join("broker.conf");
    std::fs::write(&config_path, config).expect("broker configuration");
    Broker {
        child: spawn(&config_path),
        url: format!("nats://127.0.0.1:{port}"),
        store,
    }
}

fn spawn(config: &Path) -> Child {
    Command::new("nats-server")
        .arg("-c")
        .arg(config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("nats-server must be on PATH")
}

pub(crate) async fn connect_admin(url: &str, seed: &str) -> async_nats::Client {
    for _ in 0..100 {
        if let Ok(client) = async_nats::ConnectOptions::with_nkey(seed.to_owned())
            .connect(url)
            .await
        {
            return client;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the broker never accepted the administrator");
}

pub(crate) fn write_seed(directory: &Path, name: &str, seed: &str) -> PathBuf {
    let path = directory.join(name);
    let mut file = std::fs::File::create(&path).expect("seed file");
    writeln!(file, "{seed}").expect("write seed");
    path
}
