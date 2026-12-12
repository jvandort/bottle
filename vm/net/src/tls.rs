//! rustls's configs, with the crypto named: ring's, as the workspace's Cargo.toml has it.
//!
//! rustls 0.23.48 deprecates ring's provider, since ring has no post-quantum key exchange, and
//! 0.23.49 deprecates the builders that take the process's default provider. aws-lc-rs, the one
//! rustls would have instead, is C built with cmake, which the static distributions would have to
//! cross-build. So ring stays, named here once.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, ConfigBuilder, RootCertStore, ServerConfig, WantsVerifier};

/// ring's crypto, for every config made here.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A client that trusts `roots`, with rustls's default protocol versions.
pub fn client(roots: RootCertStore) -> ClientConfig {
    ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("ring has every default protocol version")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// A server with rustls's default protocol versions, to be given its certificate.
pub fn server() -> ConfigBuilder<ServerConfig, WantsVerifier> {
    ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("ring has every default protocol version")
}
