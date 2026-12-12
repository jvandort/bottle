//! rustls's configs, with the crypto named: aws-lc-rs's, as the workspace's Cargo.toml has it.
//! rustls 0.23.49 deprecates the builders that take the process's default provider instead.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, ConfigBuilder, RootCertStore, ServerConfig, WantsVerifier};

/// aws-lc-rs's crypto, for every config made here. Its key exchange prefers X25519MLKEM768, which
/// is post-quantum.
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// A client that trusts `roots`, with rustls's default protocol versions.
pub fn client(roots: RootCertStore) -> ClientConfig {
    ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs has every default protocol version")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// A server with rustls's default protocol versions, to be given its certificate.
pub fn server() -> ConfigBuilder<ServerConfig, WantsVerifier> {
    ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs has every default protocol version")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_exchange_is_post_quantum_first() {
        let groups: Vec<_> = provider().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(groups[0], rustls::NamedGroup::X25519MLKEM768, "{groups:?}");
    }
}
