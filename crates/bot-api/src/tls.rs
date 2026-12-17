//! The TLS configuration of every outbound client this crate builds.

use std::sync::Arc;

/// Gives `builder` a complete rustls configuration: the `aws-lc-rs` provider, which every TLS
/// stack of the workspace uses (sqlx, async-nats, the OTLP exporter), and the Mozilla trust anchors
/// from `webpki-roots`. No process-wide crypto provider is installed.
///
/// `reqwest` has no public constructor for its error type. A configuration that cannot be built
/// becomes an unrecognized preconfigured backend, so `build` fails and the caller maps the failure
/// to its own error.
pub(crate) fn with_tls(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    match config() {
        Ok(tls) => builder.use_preconfigured_tls(tls),
        Err(_) => builder.use_preconfigured_tls(()),
    }
}

/// `reqwest` sets the ALPN offer only on a configuration that it builds itself, and the workspace
/// enables HTTP/1 only, so this configuration offers only `http/1.1`.
fn config() -> Result<rustls::ClientConfig, rustls::Error> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_configuration_offers_http1_through_the_aws_lc_rs_provider() {
        let config = super::config().expect("the aws-lc-rs provider supports the default versions");
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
        let suites = |provider: &rustls::crypto::CryptoProvider| {
            provider
                .cipher_suites
                .iter()
                .map(rustls::SupportedCipherSuite::suite)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            suites(config.crypto_provider()),
            suites(&rustls::crypto::aws_lc_rs::default_provider())
        );
    }

    #[test]
    fn a_client_builds_with_the_configuration() {
        super::with_tls(reqwest::ClientBuilder::new())
            .build()
            .expect("a client builds on the preconfigured TLS");
    }
}
