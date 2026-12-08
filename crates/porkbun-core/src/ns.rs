//! The NS pre-filter.
//!
//! A name with NS records is delegated, and a delegated name is registered.
//! That is the only conclusion this stage is allowed to draw: it removes
//! names, and Porkbun remains the final authority. NXDOMAIN and "no NS" pass
//! the name through. SERVFAIL and timeouts are retried and then reported as
//! [`Delegation::Unknown`] — never as available.
//!
//! The default path asks the recursive resolver first, then confirms a "no
//! delegation" answer against the TLD's authoritative nameservers where they
//! can be reached. If the authoritative path itself fails, the recursive
//! answer stands.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use hickory_resolver::TokioResolver;
use hickory_resolver::config::{NameServerConfig, ResolverConfig, ResolverOpts};
use hickory_resolver::net::NetError;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::proto::op::ResponseCode;
use hickory_resolver::proto::rr::{RData, RecordType};

/// The pre-filter's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delegation {
    /// NS records exist, so the name is delegated and therefore taken.
    Delegated,
    /// NXDOMAIN or no NS records: the name is not delegated.
    NotDelegated,
    /// The resolver could not answer. Pass the name to Porkbun; do not call it
    /// available.
    Unknown {
        /// Why the answer was unknown, for the persisted row.
        reason: String,
    },
}

impl Delegation {
    /// True only for the verdict that removes a name.
    pub fn is_delegated(&self) -> bool {
        matches!(self, Self::Delegated)
    }
}

/// What went wrong during a DNS lookup.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NsError {
    /// The name does not exist.
    #[error("name does not exist")]
    NxDomain,
    /// The name exists but has no records of the requested type.
    #[error("no records")]
    NoRecords,
    /// The resolver returned SERVFAIL.
    #[error("DNS server failure")]
    ServFail,
    /// The query timed out.
    #[error("DNS lookup timed out")]
    Timeout,
    /// Anything else.
    #[error("DNS lookup failed: {0}")]
    Other(String),
}

impl NsError {
    /// True when "no delegation" is a sound conclusion from this error.
    pub fn is_no_delegation(&self) -> bool {
        matches!(self, Self::NxDomain | Self::NoRecords)
    }

    /// True when a retry could produce a different answer.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::ServFail | Self::Timeout | Self::Other(_))
    }
}

fn map_net_error(error: NetError) -> NsError {
    if error.is_nx_domain() {
        return NsError::NxDomain;
    }
    if error.is_no_records_found() {
        return NsError::NoRecords;
    }
    match &error {
        NetError::Timeout => NsError::Timeout,
        NetError::Dns(hickory_resolver::net::DnsError::ResponseCode(ResponseCode::ServFail)) => {
            NsError::ServFail
        }
        _ => NsError::Other(error.to_string()),
    }
}

/// The DNS operations the pre-filter needs, separated so tests can supply
/// a fake without a socket.
#[async_trait]
pub trait NsResolver: Send + Sync {
    /// NS records for a name. An empty vector means the name answered but has
    /// no NS records.
    async fn resolve_ns(&self, name: &str) -> Result<Vec<String>, NsError>;

    /// Addresses for a nameserver hostname.
    async fn resolve_ips(&self, name: &str) -> Result<Vec<IpAddr>, NsError>;

    /// NS records for a name, asked directly of the supplied nameservers with
    /// recursion disabled.
    async fn resolve_ns_at(&self, servers: &[IpAddr], name: &str) -> Result<Vec<String>, NsError>;
}

/// How the pre-filter resolves and retries.
#[derive(Debug, Clone)]
pub struct NsConfig {
    /// Recursive resolvers, in order. Defaults to Cloudflare and Google.
    pub resolver_ips: Vec<IpAddr>,
    /// Whether to confirm a "no delegation" answer against the TLD's
    /// authoritative nameservers.
    pub authoritative: bool,
    /// Per-query timeout.
    pub timeout: Duration,
    /// Retries after the first attempt when the answer is unknown.
    pub retries: u32,
    /// First retry backoff; doubles per attempt.
    pub initial_backoff: Duration,
    /// Longest retry sleep.
    pub max_backoff: Duration,
    /// How many of the TLD's nameservers to ask directly.
    pub max_authoritative_servers: usize,
}

impl Default for NsConfig {
    fn default() -> Self {
        Self {
            resolver_ips: vec![IpAddr::from([1, 1, 1, 1]), IpAddr::from([8, 8, 8, 8])],
            authoritative: true,
            timeout: Duration::from_secs(3),
            retries: 2,
            initial_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(2),
            max_authoritative_servers: 2,
        }
    }
}

/// Applies the pre-filter with retries.
#[derive(Debug, Clone)]
pub struct DelegationChecker<R> {
    resolver: R,
    config: NsConfig,
}

impl<R: NsResolver> DelegationChecker<R> {
    /// Wraps a resolver and its configuration.
    pub fn new(resolver: R, config: NsConfig) -> Self {
        Self { resolver, config }
    }

    /// Classifies one domain, retrying unknown answers with exponential
    /// backoff. The final answer after the retry budget is still `Unknown`,
    /// which the caller passes to Porkbun rather than calling available.
    pub async fn check(&self, domain: &str) -> Delegation {
        let mut backoff = self.config.initial_backoff;
        let mut last = Delegation::Unknown {
            reason: "no attempt was made".to_owned(),
        };

        for attempt in 0..=self.config.retries {
            last = self.check_once(domain).await;
            match &last {
                Delegation::Unknown { .. } if attempt < self.config.retries => {
                    tracing::debug!(
                        domain,
                        attempt,
                        backoff_ms = backoff.as_millis(),
                        "NS lookup unknown, retrying"
                    );
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(self.config.max_backoff);
                }
                _ => return last,
            }
        }
        last
    }

    async fn check_once(&self, domain: &str) -> Delegation {
        let name = domain.trim_end_matches('.').to_ascii_lowercase();
        match self.resolver.resolve_ns(&name).await {
            Ok(records) if !records.is_empty() => Delegation::Delegated,
            Ok(_) => self
                .confirm_authoritative(&name)
                .await
                .unwrap_or(Delegation::NotDelegated),
            Err(error) if error.is_no_delegation() => self
                .confirm_authoritative(&name)
                .await
                .unwrap_or(Delegation::NotDelegated),
            Err(error) => Delegation::Unknown {
                reason: error.to_string(),
            },
        }
    }

    /// Confirms the recursive "no delegation" answer at the TLD's
    /// authoritative servers. `None` means the confirmation itself failed, in
    /// which case the recursive answer stands.
    async fn confirm_authoritative(&self, domain: &str) -> Option<Delegation> {
        if !self.config.authoritative {
            return None;
        }
        let (_, tld) = domain.rsplit_once('.')?;
        let tld_ns = self.resolver.resolve_ns(&format!("{tld}.")).await.ok()?;
        if tld_ns.is_empty() {
            return None;
        }

        let mut servers = Vec::new();
        for name in tld_ns.iter().take(self.config.max_authoritative_servers) {
            if let Ok(mut ips) = self.resolver.resolve_ips(name).await {
                servers.append(&mut ips);
            }
        }
        if servers.is_empty() {
            return None;
        }

        match self.resolver.resolve_ns_at(&servers, domain).await {
            Ok(records) if records.is_empty() => Some(Delegation::NotDelegated),
            Ok(_) => Some(Delegation::Delegated),
            Err(error) if error.is_no_delegation() => Some(Delegation::NotDelegated),
            Err(error) => {
                tracing::debug!(
                    domain,
                    error = %error,
                    "authoritative NS confirmation failed; keeping the recursive answer"
                );
                None
            }
        }
    }
}

/// The production resolver, backed by hickory.
#[derive(Debug, Clone)]
pub struct HickoryResolver {
    recursive: TokioResolver,
    timeout: Duration,
}

impl HickoryResolver {
    /// Builds a resolver from the configured recursive nameservers.
    pub fn new(config: &NsConfig) -> Result<Self, NsError> {
        let servers = config
            .resolver_ips
            .iter()
            .copied()
            .map(NameServerConfig::udp_and_tcp)
            .collect::<Vec<_>>();
        if servers.is_empty() {
            return Err(NsError::Other(
                "no recursive resolver configured".to_owned(),
            ));
        }
        let resolver_config = ResolverConfig::from_name_servers(servers);
        let mut options = ResolverOpts::default();
        options.timeout = config.timeout;
        options.attempts = 1;
        options.num_concurrent_reqs = 1;
        let recursive =
            TokioResolver::builder_with_config(resolver_config, TokioRuntimeProvider::default())
                .with_options(options)
                .build()
                .map_err(map_net_error)?;
        Ok(Self {
            recursive,
            timeout: config.timeout,
        })
    }

    async fn lookup_ns(
        resolver: &TokioResolver,
        name: &str,
        timeout: Duration,
    ) -> Result<Vec<String>, NsError> {
        let lookup = tokio::time::timeout(timeout, resolver.lookup(fqdn(name), RecordType::NS))
            .await
            .map_err(|_| NsError::Timeout)?
            .map_err(map_net_error)?;
        Ok(records_to_names(&lookup))
    }
}

#[async_trait]
impl NsResolver for HickoryResolver {
    async fn resolve_ns(&self, name: &str) -> Result<Vec<String>, NsError> {
        Self::lookup_ns(&self.recursive, name, self.timeout).await
    }

    async fn resolve_ips(&self, name: &str) -> Result<Vec<IpAddr>, NsError> {
        let lookup = tokio::time::timeout(self.timeout, self.recursive.lookup_ip(fqdn(name)))
            .await
            .map_err(|_| NsError::Timeout)?
            .map_err(map_net_error)?;
        Ok(lookup.iter().collect())
    }

    async fn resolve_ns_at(&self, servers: &[IpAddr], name: &str) -> Result<Vec<String>, NsError> {
        if servers.is_empty() {
            return Err(NsError::Other("no authoritative servers".to_owned()));
        }
        let config = ResolverConfig::from_name_servers(
            servers
                .iter()
                .copied()
                .map(NameServerConfig::udp_and_tcp)
                .collect(),
        );
        let mut options = ResolverOpts::default();
        options.timeout = self.timeout;
        options.attempts = 1;
        options.recursion_desired = false;
        options.num_concurrent_reqs = 1;
        let resolver = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
            .with_options(options)
            .build()
            .map_err(map_net_error)?;
        Self::lookup_ns(&resolver, name, self.timeout).await
    }
}

fn fqdn(name: &str) -> String {
    if name.ends_with('.') {
        name.to_owned()
    } else {
        format!("{name}.")
    }
}

fn records_to_names(lookup: &hickory_resolver::lookup::Lookup) -> Vec<String> {
    lookup
        .answers()
        .iter()
        .filter_map(|record| match &record.data {
            RData::NS(ns) => Some(ns.0.to_utf8().trim_end_matches('.').to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct FakeResolver {
        ns: HashMap<String, Result<Vec<String>, NsError>>,
        ips: HashMap<String, Vec<IpAddr>>,
        authoritative: HashMap<String, Result<Vec<String>, NsError>>,
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl NsResolver for FakeResolver {
        async fn resolve_ns(&self, name: &str) -> Result<Vec<String>, NsError> {
            self.calls
                .lock()
                .expect("uncontended")
                .push(name.to_owned());
            self.ns
                .get(name.trim_end_matches('.'))
                .cloned()
                .unwrap_or(Ok(Vec::new()))
        }

        async fn resolve_ips(&self, name: &str) -> Result<Vec<IpAddr>, NsError> {
            Ok(self
                .ips
                .get(name.trim_end_matches('.'))
                .cloned()
                .unwrap_or_default())
        }

        async fn resolve_ns_at(
            &self,
            _servers: &[IpAddr],
            name: &str,
        ) -> Result<Vec<String>, NsError> {
            self.authoritative
                .get(name.trim_end_matches('.'))
                .cloned()
                .unwrap_or(Ok(Vec::new()))
        }
    }

    fn checker(resolver: FakeResolver) -> DelegationChecker<FakeResolver> {
        DelegationChecker::new(
            resolver,
            NsConfig {
                authoritative: true,
                retries: 0,
                ..NsConfig::default()
            },
        )
    }

    #[tokio::test]
    async fn ns_records_mean_delegated() {
        let mut resolver = FakeResolver::default();
        resolver.ns.insert(
            "coffee.dev".to_owned(),
            Ok(vec!["ns1.example.net".to_owned()]),
        );
        assert_eq!(
            checker(resolver).check("coffee.dev").await,
            Delegation::Delegated
        );
    }

    #[tokio::test]
    async fn nxdomain_and_no_records_mean_not_delegated() {
        for error in [NsError::NxDomain, NsError::NoRecords] {
            let mut resolver = FakeResolver::default();
            resolver.ns.insert("coffee.dev".to_owned(), Err(error));
            assert_eq!(
                checker(resolver).check("coffee.dev").await,
                Delegation::NotDelegated
            );
        }
    }

    #[tokio::test]
    async fn servfail_is_unknown_not_available() {
        let mut resolver = FakeResolver::default();
        resolver
            .ns
            .insert("coffee.dev".to_owned(), Err(NsError::ServFail));
        assert!(matches!(
            checker(resolver).check("coffee.dev").await,
            Delegation::Unknown { .. }
        ));
    }

    #[tokio::test]
    async fn the_authoritative_answer_can_reveal_delegation() {
        let mut resolver = FakeResolver::default();
        resolver.ns.insert("coffee.dev".to_owned(), Ok(Vec::new()));
        resolver
            .ns
            .insert("dev".to_owned(), Ok(vec!["a.nic.dev".to_owned()]));
        resolver
            .ips
            .insert("a.nic.dev".to_owned(), vec![IpAddr::from([192, 0, 2, 1])]);
        resolver.authoritative.insert(
            "coffee.dev".to_owned(),
            Ok(vec!["ns1.example.net".to_owned()]),
        );
        assert_eq!(
            checker(resolver).check("coffee.dev").await,
            Delegation::Delegated
        );
    }

    #[tokio::test]
    async fn a_failed_authoritative_confirmation_keeps_the_recursive_answer() {
        let mut resolver = FakeResolver::default();
        resolver
            .ns
            .insert("coffee.dev".to_owned(), Err(NsError::NoRecords));
        resolver.ns.insert("dev".to_owned(), Err(NsError::Timeout));
        assert_eq!(
            checker(resolver).check("coffee.dev").await,
            Delegation::NotDelegated
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_answers_are_retried_with_backoff() {
        // The default fake returns `Ok(empty)`, which is NotDelegated; force
        // Unknown by making every lookup fail with SERVFAIL instead.
        let mut resolver = FakeResolver::default();
        resolver
            .ns
            .insert("coffee.dev".to_owned(), Err(NsError::ServFail));
        let checker2 = DelegationChecker::new(
            resolver,
            NsConfig {
                authoritative: false,
                retries: 2,
                initial_backoff: Duration::from_secs(1),
                ..NsConfig::default()
            },
        );
        let start = tokio::time::Instant::now();
        assert!(matches!(
            checker2.check("coffee.dev").await,
            Delegation::Unknown { .. }
        ));
        assert_eq!(start.elapsed(), Duration::from_secs(3));
    }
}
