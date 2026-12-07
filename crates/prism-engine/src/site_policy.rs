//! Pawchive compatibility and active-download admission.
//!
//! Pawchive has no client-side request pacing in this experiment. A shared five-download
//! semaphore limits the number of active Pawchive download items; additional items remain in
//! Prism's queue until a slot is released. Prism's normal per-file connection settings apply.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::Url;

struct SitePolicy {
    id: &'static str,
    domains: &'static [&'static str],
    max_active_downloads: usize,
}

const POLICIES: &[SitePolicy] = &[SitePolicy {
    id: "pawchive",
    // Match the verified base domains and first-party subdomains, but not lookalikes.
    domains: &["pawchive.st", "pawchive.pw"],
    max_active_downloads: 5,
}];

struct PolicyState {
    active: Arc<Semaphore>,
}

impl PolicyState {
    fn new(max_active_downloads: usize) -> Self {
        Self {
            active: Arc::new(Semaphore::new(max_active_downloads)),
        }
    }
}

/// A reserved slot in the site's active-download budget. Dropping it releases the slot.
#[derive(Debug)]
pub struct SiteDownloadPermit {
    _permit: OwnedSemaphorePermit,
}

/// Result of checking whether a URL can start under its site's active-download budget.
#[derive(Debug)]
pub enum SiteAdmission {
    /// The URL has no registered site-specific admission limit.
    NotLimited,
    /// A site-specific active-download slot has been reserved.
    Acquired(SiteDownloadPermit),
    /// Every active-download slot for this site is currently occupied.
    AtCapacity,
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
        .or_insert_with(|| Arc::new(PolicyState::new(policy.max_active_downloads)))
        .clone()
}

/// Tries to reserve one of the five Pawchive download slots without blocking Prism's queue.
pub(crate) fn try_reserve_download(url: &Url) -> SiteAdmission {
    let Some(policy) = policy_for(url) else {
        return SiteAdmission::NotLimited;
    };
    match state_for(policy).active.clone().try_acquire_owned() {
        Ok(permit) => SiteAdmission::Acquired(SiteDownloadPermit { _permit: permit }),
        Err(_) => SiteAdmission::AtCapacity,
    }
}

/// Reserves a site's active-download slot, waiting when all Pawchive slots are occupied.
/// Used by direct engine callers that do not go through Prism Core's queue admission.
pub(crate) async fn acquire_download(url: &Url) -> Option<SiteDownloadPermit> {
    let policy = policy_for(url)?;
    state_for(policy)
        .active
        .clone()
        .acquire_owned()
        .await
        .ok()
        .map(|permit| SiteDownloadPermit { _permit: permit })
}

/// Deliberately no request-start pacing: Pawchive's own server controls transfer speed.
pub(crate) async fn wait_for_request(_url: &Url) {}

/// Identifying User-Agent retained for Pawchive compatibility.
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

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn matching_covers_pawchive_domains_and_subdomains_but_rejects_lookalikes() {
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
    fn pawchive_keeps_identifying_user_agent_and_other_sites_are_unchanged() {
        let target = url("https://file.pawchive.pw/video.ts");
        let ua = user_agent(&target).unwrap();
        assert!(ua.starts_with("Prism/"));
        assert!(ua.contains("github.com/FortoGraphy/prism-download-manager"));
        assert!(user_agent(&url("https://example.com/file")).is_none());
        assert!(matches!(
            try_reserve_download(&url("https://example.com/file")),
            SiteAdmission::NotLimited
        ));
    }

    #[tokio::test]
    async fn request_pacing_remains_disabled() {
        wait_for_request(&url("https://file.pawchive.pw/video.ts")).await;
    }

    #[test]
    fn shared_five_download_cap_applies_across_both_domains_and_subdomains() {
        let mut permits = Vec::new();
        for n in 0..5 {
            let target = match n % 3 {
                0 => url("https://pawchive.st/video.m3u8"),
                1 => url("https://file.pawchive.pw/video.ts"),
                _ => url("https://cdn.file.pawchive.st/video.ts"),
            };
            match try_reserve_download(&target) {
                SiteAdmission::Acquired(permit) => permits.push(permit),
                _ => panic!("expected a Pawchive slot for download {n}"),
            }
        }
        assert!(matches!(
            try_reserve_download(&url("https://pawchive.pw/sixth.m3u8")),
            SiteAdmission::AtCapacity
        ));
        drop(permits.pop());
        assert!(matches!(
            try_reserve_download(&url("https://cdn.pawchive.pw/next.ts")),
            SiteAdmission::Acquired(_)
        ));
    }
}
