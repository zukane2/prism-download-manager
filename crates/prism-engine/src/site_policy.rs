//! Shared, per-site download policies.
//!
//! A policy groups every hostname belonging to one service and coordinates both its active
//! downloads and the start time of each HTTP request. The registry is deliberately data-driven:
//! adding another service should require a policy entry, not another set of special cases in the
//! download engines.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;
use url::Url;

#[derive(Clone, Copy)]
struct SitePolicy {
    id: &'static str,
    domains: &'static [&'static str],
    request_interval: Duration,
}

const POLICIES: &[SitePolicy] = &[SitePolicy {
    id: "pawchive",
    // Pawchive has used both pawchive.st and pawchive.pw. Matching each verified base
    // domain also covers its first-party file-server subdomains without matching lookalikes.
    domains: &["pawchive.st", "pawchive.pw"],
    request_interval: Duration::from_secs(1),
}];

struct PolicyState {
    next_request: AsyncMutex<Option<Instant>>,
}

impl PolicyState {
    fn new() -> Self {
        Self {
            next_request: AsyncMutex::new(None),
        }
    }

    async fn wait_for_request(&self, interval: Duration) {
        let mut next = self.next_request.lock().await;
        if let Some(deadline) = *next {
            tokio::time::sleep_until(deadline).await;
        }
        *next = Some(Instant::now() + interval);
    }
}

#[derive(Default)]
struct PolicyManager {
    states: Mutex<HashMap<&'static str, Arc<PolicyState>>>,
}

static MANAGER: OnceLock<PolicyManager> = OnceLock::new();

fn manager() -> &'static PolicyManager {
    MANAGER.get_or_init(PolicyManager::default)
}

fn domain_matches(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case(domain)
        || host
            .get(host.len().saturating_sub(domain.len() + 1)..)
            .is_some_and(|suffix| {
                suffix.starts_with('.') && suffix[1..].eq_ignore_ascii_case(domain)
            })
}

fn policy_for(url: &Url) -> Option<&'static SitePolicy> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    POLICIES
        .iter()
        .find(|policy| policy.domains.iter().any(|domain| domain_matches(host, domain)))
}

fn state_for(policy: &'static SitePolicy) -> Arc<PolicyState> {
    let mut states = manager().states.lock().expect("site policy lock");
    states
        .entry(policy.id)
        .or_insert_with(|| Arc::new(PolicyState::new()))
        .clone()
}

/// Waits until the next request start is allowed for the destination URL. All jobs and engine
/// instances share the same per-policy timeline.
pub(crate) async fn wait_for_request(url: &Url) {
    if let Some(policy) = policy_for(url) {
        state_for(policy)
            .wait_for_request(policy.request_interval)
            .await;
    }
}

/// Identifying User-Agent required by the matching site's download policy.
pub(crate) fn user_agent(url: &Url) -> Option<String> {
    policy_for(url).map(|_| {
        format!(
            "Prism/{} (+https://github.com/FortoGraphy/prism-download-manager/issues)",
            env!("CARGO_PKG_VERSION")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn matching_is_limited_to_the_real_domain_and_its_subdomains() {
        for value in [
            "https://pawchive.st/video.m3u8",
            "https://file.pawchive.st/video.ts",
            "https://pawchive.pw/video.m3u8",
            "https://file.pawchive.pw/video.ts",
            "https://cdn.file.pawchive.pw/video.ts",
            "https://PAWCHIVE.PW./video.ts",
        ] {
            assert!(policy_for(&url(value)).is_some(), "{value}");
        }
        for value in [
            "https://notpawchive.pw/video.ts",
            "https://notpawchive.st/video.ts",
            "https://pawchive.pw.attacker.example/video.ts",
            "https://pawchive-pw.example/video.ts",
            "ftp://file.pawchive.pw/video.ts",
        ] {
            assert!(policy_for(&url(value)).is_none(), "{value}");
        }
    }

    #[test]
    fn site_policy_identifies_prism_and_declares_the_published_limits() {
        let target = url("https://file.pawchive.pw/video.ts");
        let policy = policy_for(&target).unwrap();
        assert_eq!(policy.request_interval, Duration::from_secs(1));
        let ua = user_agent(&target).unwrap();
        assert!(ua.starts_with("Prism/"));
        assert!(ua.contains("github.com/FortoGraphy/prism-download-manager"));
        assert!(user_agent(&url("https://example.com/file")).is_none());
    }

    #[tokio::test]
    async fn request_pacing_is_shared_between_workers() {
        let state = Arc::new(PolicyState::new());
        let interval = Duration::from_millis(40);
        let mut tasks = Vec::new();
        for _ in 0..3 {
            let state = state.clone();
            tasks.push(tokio::spawn(async move {
                state.wait_for_request(interval).await;
                Instant::now()
            }));
        }
        let mut starts = Vec::new();
        for task in tasks {
            starts.push(task.await.unwrap());
        }
        starts.sort();
        assert!(starts[1] - starts[0] >= interval);
        assert!(starts[2] - starts[1] >= interval);
    }

}
