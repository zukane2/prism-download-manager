//! Pawchive compatibility handling for HTTP downloads.
//!
//! The experiment intentionally applies no Pawchive-specific request pacing or active-download
//! limits. Prism's normal engine and queue settings remain in control. Domain matching is kept
//! only to identify Pawchive requests and supply the User-Agent needed for compatibility.

use url::Url;

/// Kept for API compatibility with the engine/core integration. No site permit is issued.
#[derive(Debug)]
pub struct SiteDownloadPermit;

/// Result of checking whether a URL has a site-specific admission restriction.
#[derive(Debug)]
pub enum SiteAdmission {
    /// No additional site-specific restriction applies.
    NotLimited,
    /// Reserved for future policies; not issued by this experiment.
    Acquired(SiteDownloadPermit),
    /// Reserved for future policies; not issued by this experiment.
    AtCapacity,
}

const PAWCHIVE_DOMAINS: &[&str] = &["pawchive.st", "pawchive.pw"];

fn domain_matches(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case(domain)
        || host
            .get(host.len().saturating_sub(domain.len() + 1)..)
            .is_some_and(|suffix| {
                suffix.starts_with('.') && suffix[1..].eq_ignore_ascii_case(domain)
            })
}

fn is_pawchive(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    PAWCHIVE_DOMAINS.iter().any(|domain| domain_matches(host, domain))
}

/// No per-site admission cap: Prism's ordinary global queue limit remains authoritative.
pub(crate) fn try_reserve_download(_url: &Url) -> SiteAdmission {
    SiteAdmission::NotLimited
}

/// No per-site semaphore: direct engine callers use Prism's normal engine behavior.
pub(crate) async fn acquire_download(_url: &Url) -> Option<SiteDownloadPermit> {
    None
}

/// No per-site request pacing: all requests follow the normal Prism request scheduler.
pub(crate) async fn wait_for_request(_url: &Url) {}

/// Identifying User-Agent retained for Pawchive compatibility.
pub(crate) fn user_agent(url: &Url) -> Option<String> {
    is_pawchive(url).then(|| {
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
    fn identifies_only_pawchive_and_first_party_subdomains() {
        for value in [
            "https://pawchive.st/video.m3u8",
            "https://file.pawchive.st/video.ts",
            "https://pawchive.pw/video.m3u8",
            "https://cdn.file.pawchive.pw/video.ts",
            "https://PAWCHIVE.PW./video.ts",
        ] {
            assert!(is_pawchive(&url(value)), "{value}");
        }
        for value in [
            "https://notpawchive.pw/video.ts",
            "https://pawchive.pw.attacker.example/video.ts",
            "ftp://file.pawchive.pw/video.ts",
            "https://example.com/file",
        ] {
            assert!(!is_pawchive(&url(value)), "{value}");
        }
    }

    #[test]
    fn pawchive_keeps_identifying_user_agent_without_site_limits() {
        let target = url("https://file.pawchive.pw/video.ts");
        let ua = user_agent(&target).unwrap();
        assert!(ua.starts_with("Prism/"));
        assert!(ua.contains("github.com/FortoGraphy/prism-download-manager"));
        assert!(user_agent(&url("https://example.com/file")).is_none());
        assert!(matches!(try_reserve_download(&target), SiteAdmission::NotLimited));
    }

    #[tokio::test]
    async fn request_pacing_is_a_no_op_for_pawchive() {
        wait_for_request(&url("https://file.pawchive.pw/video.ts")).await;
    }

    #[tokio::test]
    async fn active_download_admission_does_not_reserve_a_site_slot() {
        let target = url("https://pawchive.st/video.m3u8");
        assert!(matches!(try_reserve_download(&target), SiteAdmission::NotLimited));
        assert!(acquire_download(&target).await.is_none());
    }
}
