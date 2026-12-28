//! Which of HA's addresses to use: `internal_url` when it answers, else `external_url`.
//!
//! The phone app decides by the Wi-Fi network's name; Porthole asks instead, which also works on a desktop
//! with a cable. It asks for the frontend's `/manifest.json`, which HA serves without a login. Not `/api/`:
//! HA answers that 401 without a token and counts each one as a failed login, so with `ip_ban_enabled` a few
//! probes would ban the machine. Any HTTP answer counts: only reaching HA matters.

use super::endpoint;
use crate::config::Server;
use std::time::Duration;

/// How long an address gets to answer before Porthole tries the next.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The URLs to try, in order.
pub fn candidates(server: &Server) -> Vec<&str> {
    let mut urls: Vec<&str> = server.internal_url.as_deref().into_iter().collect();
    if server.external_url != server.internal_url {
        urls.extend(server.external_url.as_deref());
    }
    urls
}

/// What the probe asks for: public, so it never touches HA's login accounting.
pub const PROBE_PATH: &str = "manifest.json";

/// Whether HA answers at `base`. Sends no token.
pub async fn reachable(http: &reqwest::Client, base: &str) -> bool {
    http.get(endpoint(base, PROBE_PATH))
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .is_ok()
}

/// The first of [`candidates`] that answers, or `None` when none does (offline).
pub async fn pick(http: &reqwest::Client, server: &Server) -> Option<String> {
    for base in candidates(server) {
        if reachable(http, base).await {
            return Some(base.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn house_first() {
        let server = |internal: Option<&str>, external: Option<&str>| Server {
            internal_url: internal.map(str::to_owned),
            external_url: external.map(str::to_owned),
        };
        let (a, b) = (Some("http://a"), Some("https://b"));
        assert_eq!(candidates(&server(a, b)), vec!["http://a", "https://b"]);
        assert_eq!(candidates(&server(b, b)), vec!["https://b"]);
        assert_eq!(candidates(&server(None, b)), vec!["https://b"]);
        assert_eq!(candidates(&server(a, None)), vec!["http://a"]);
        assert!(candidates(&Server::default()).is_empty());
    }
}
