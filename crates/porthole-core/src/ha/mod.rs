//! Talking to Home Assistant: sign-in ([`auth`]), `mobile_app` registration and its webhook ([`mobile_app`]),
//! the webhook's encryption ([`crypto`]) and which of HA's addresses to use ([`server`]).
//!
//! All of it is HA's documented API, read against HA's own source (`components/auth`,
//! `components/mobile_app`) as of 2026.11.

pub mod auth;
pub mod crypto;
pub mod mobile_app;
pub mod rest;
pub mod server;
pub mod tokens;
pub mod websocket;

use std::time::Duration;

/// How long any one request to HA may take.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// An HTTP client for HA: Porthole's user agent, rustls with the system's certificates, a timeout.
pub fn http_client() -> Result<reqwest::Client, HaError> {
    reqwest::Client::builder()
        .user_agent(format!("Porthole/{} (Linux)", crate::VERSION))
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(HaError::Http)
}

/// `{base}/{path}`, for a base URL with or without its trailing slash.
pub fn endpoint(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

#[derive(Debug, thiserror::Error)]
pub enum HaError {
    #[error("{0}")]
    Http(#[source] reqwest::Error),
    /// HA refused a sign-in step: its `error` and `error_description`.
    #[error("Home Assistant refused: {error}{}", description.as_deref().map(|d| format!(" ({d})")).unwrap_or_default())]
    Auth {
        error: String,
        description: Option<String>,
    },
    #[error("Home Assistant answered {status} to {what}: {body}")]
    Status {
        what: &'static str,
        status: u16,
        body: String,
    },
    /// The registration was deleted in HA (410 from the webhook): sign in again.
    #[error(
        "this device's registration is gone from Home Assistant; run `porthole login --force` to register again"
    )]
    Gone,
    #[error("Home Assistant's answer to {what} wasn't what Porthole expects: {detail}")]
    Unexpected { what: &'static str, detail: String },
    #[error(transparent)]
    Crypto(#[from] crypto::CryptoError),
    /// The WebSocket failed or closed.
    #[error("WebSocket: {0}")]
    WebSocket(String),
}

impl HaError {
    /// Whether trying again later could help (the network, HA restarting), as opposed to HA saying no.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Http(e) => e.is_timeout() || e.is_connect() || e.is_request(),
            Self::Status { status, .. } => *status >= 500 || *status == 429,
            Self::WebSocket(_) => true,
            _ => false,
        }
    }
}

/// A response's body for an error message: the first 300 characters, on one line.
async fn body_snippet(response: reqwest::Response) -> String {
    let text = response.text().await.unwrap_or_default();
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cut: String = line.chars().take(300).collect();
    if line.chars().count() > 300 {
        cut.push('…');
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints() {
        assert_eq!(
            endpoint("https://ha.example", "auth/token"),
            "https://ha.example/auth/token"
        );
        assert_eq!(
            endpoint("https://ha.example/", "/auth/token"),
            "https://ha.example/auth/token"
        );
        assert_eq!(
            endpoint("http://h:8123/ha", "api/"),
            "http://h:8123/ha/api/"
        );
    }
}
