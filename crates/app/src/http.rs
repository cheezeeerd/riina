//! Application identity and defaults for bounded HTTP requests.

use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};
use ureq::{
    Agent,
    config::{Config, ConfigBuilder},
    tls::TlsConfig,
    typestate::AgentScope,
};

pub(crate) const USER_AGENT: &str = concat!("Riina/", env!("CARGO_PKG_VERSION"));

static CRYPTO: LazyLock<Arc<rustls::crypto::CryptoProvider>> = LazyLock::new(|| {
    #[expect(
        deprecated,
        reason = "aws-lc-rs adds post-quantum key exchange and a C build on every target"
    )]
    let provider = rustls::crypto::ring::default_provider();
    Arc::new(provider)
});

pub(crate) fn agent(timeout: Duration) -> Agent {
    agent_config(timeout, RequestPolicy::Default).new_agent()
}

pub(crate) enum RequestPolicy {
    Default,
    HttpsWithoutRedirects,
    ManualRedirects,
}

pub(crate) fn agent_config(timeout: Duration, policy: RequestPolicy) -> Config {
    with_policy(
        Agent::config_builder().timeout_global(Some(timeout)),
        policy,
    )
}

/// Let a large transfer take as long as it needs, but give up once the server
/// sends nothing for `stall`.
#[cfg(windows)]
pub(crate) fn transfer_config(stall: Duration, policy: RequestPolicy) -> Config {
    with_policy(
        Agent::config_builder()
            .timeout_resolve(Some(stall))
            .timeout_connect(Some(stall))
            .timeout_recv_response(Some(stall))
            .timeout_per_read(Some(stall)),
        policy,
    )
}

fn with_policy(builder: ConfigBuilder<AgentScope>, policy: RequestPolicy) -> Config {
    let tls = TlsConfig::builder()
        .unversioned_rustls_crypto_provider(CRYPTO.clone())
        .build();
    let builder = builder.user_agent(USER_AGENT).tls_config(tls);
    match policy {
        RequestPolicy::Default => builder,
        RequestPolicy::HttpsWithoutRedirects => builder.https_only(true).max_redirects(0),
        // Plugin JavaScript receives the HTTP status even for error responses.
        RequestPolicy::ManualRedirects => builder.max_redirects(0).http_status_as_error(false),
    }
    .build()
}

pub(crate) fn format_api_error(
    provider: &str,
    action: &str,
    error: ureq::Error,
    overrides: &[(u16, &str)],
) -> String {
    match error {
        ureq::Error::StatusCode(status) => overrides
            .iter()
            .find_map(|&(code, message)| (code == status).then_some(message))
            .map_or_else(
                || format!("{provider} {action} failed with HTTP {status}."),
                str::to_owned,
            ),
        error => format!("{provider} {action} failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_request_policy_carries_a_crypto_provider() {
        for policy in [
            RequestPolicy::Default,
            RequestPolicy::HttpsWithoutRedirects,
            RequestPolicy::ManualRedirects,
        ] {
            let config = agent_config(Duration::from_secs(1), policy);
            let provider = config.tls_config().unversioned_rustls_crypto_provider();
            assert!(provider.is_some());
        }
    }

    #[test]
    fn provider_messages_override_only_their_status_codes() {
        let overrides = [(429, "Try again later.")];
        assert_eq!(
            format_api_error(
                "Provider",
                "search",
                ureq::Error::StatusCode(429),
                &overrides
            ),
            "Try again later."
        );
        assert_eq!(
            format_api_error(
                "Provider",
                "search",
                ureq::Error::StatusCode(503),
                &overrides
            ),
            "Provider search failed with HTTP 503."
        );
        let error = ureq::Error::HostNotFound;
        let expected = format!("Provider search failed: {error}");
        assert_eq!(
            format_api_error("Provider", "search", error, &overrides),
            expected
        );
    }
}
