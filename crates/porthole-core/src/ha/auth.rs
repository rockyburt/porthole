//! Signing in to Home Assistant: OAuth 2 with IndieAuth client ids, as HA's `auth` component does it.
//!
//! - The client id is a URL. Porthole's is a loopback one, `http://127.0.0.1:<port>/`, and its redirect
//!   `http://127.0.0.1:<port>/callback`: HA accepts a redirect with the client id's scheme and host:port
//!   without fetching anything, and accepts local IPs as client ids.
//! - The person signs in at `/auth/authorize` in any browser; HA redirects to the callback with a `code`
//!   (and Porthole's `state`), which `/auth/token` trades for an access token (30 minutes) and a refresh token.
//! - PKCE (S256) guards the code, so a code that leaks on its way back is no use to anyone else.
//! - Refreshing gives a new access token, never a new refresh token. `/auth/revoke` ends the refresh token.

use super::{HaError, body_snippet, endpoint};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The port the sign-in callback listens on unless told otherwise. Fixed, so `ssh -L` can forward it.
pub const DEFAULT_CALLBACK_PORT: u16 = 8768;

/// Porthole's client id and redirect for a callback port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub client_id: String,
    pub redirect_uri: String,
}

impl Client {
    pub fn loopback(port: u16) -> Self {
        Self {
            client_id: format!("http://127.0.0.1:{port}/"),
            redirect_uri: format!("http://127.0.0.1:{port}/callback"),
        }
    }
}

/// Random URL-safe text from `bytes` random bytes.
pub fn random_token(bytes: usize) -> Result<String, getrandom::Error> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// PKCE's verifier and its S256 challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn new() -> Result<Self, getrandom::Error> {
        // 48 random bytes are 64 characters, inside RFC 7636's 43 to 128.
        Ok(Self::from_verifier(random_token(48)?))
    }

    pub fn from_verifier(verifier: String) -> Self {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self {
            verifier,
            challenge,
        }
    }
}

/// Where to send the person to sign in.
pub fn authorize_url(
    base: &str,
    client: &Client,
    state: &str,
    pkce: &Pkce,
) -> Result<url::Url, url::ParseError> {
    let mut url = url::Url::parse(&endpoint(base, "auth/authorize"))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client.client_id)
        .append_pair("redirect_uri", &client.redirect_uri)
        .append_pair("state", state)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(url)
}

/// What the callback was called with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Callback {
    Code(String),
    /// HA (or the person) said no: OAuth's `error`.
    Denied(String),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CallbackError {
    #[error("not the sign-in callback")]
    NotCallback,
    #[error("the callback's state doesn't match this sign-in; start again with `porthole login`")]
    State,
    #[error("the callback has no code")]
    NoCode,
}

/// The callback request's target (`/callback?code=…&state=…`), checked against the sign-in's `state`.
pub fn parse_callback(target: &str, state: &str) -> Result<Callback, CallbackError> {
    let url = url::Url::parse(&format!("http://127.0.0.1{target}"))
        .map_err(|_| CallbackError::NotCallback)?;
    if url.path() != "/callback" {
        return Err(CallbackError::NotCallback);
    }
    let get = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    if get("state").as_deref() != Some(state) {
        return Err(CallbackError::State);
    }
    if let Some(error) = get("error") {
        return Ok(Callback::Denied(error));
    }
    get("code")
        .filter(|c| !c.is_empty())
        .map(Callback::Code)
        .ok_or(CallbackError::NoCode)
}

/// `/auth/token`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    /// Seconds.
    pub expires_in: u64,
    /// Only when trading a code.
    #[serde(default)]
    pub refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct OAuthError {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

async fn token_request(
    http: &reqwest::Client,
    base: &str,
    form: &[(&str, &str)],
) -> Result<Tokens, HaError> {
    let response = http
        .post(endpoint(base, "auth/token"))
        .form(form)
        .send()
        .await
        .map_err(HaError::Http)?;
    let status = response.status();
    if status.is_success() {
        return response.json().await.map_err(|e| HaError::Unexpected {
            what: "the token request",
            detail: e.to_string(),
        });
    }
    let body = response.text().await.unwrap_or_default();
    match serde_json::from_str::<OAuthError>(&body) {
        Ok(e) if status.is_client_error() => Err(HaError::Auth {
            error: e.error,
            description: e.error_description,
        }),
        _ => Err(HaError::Status {
            what: "the token request",
            status: status.as_u16(),
            body: body.chars().take(300).collect(),
        }),
    }
}

/// Trades the callback's code for tokens.
pub async fn exchange_code(
    http: &reqwest::Client,
    base: &str,
    client: &Client,
    code: &str,
    pkce: &Pkce,
) -> Result<Tokens, HaError> {
    let tokens = token_request(
        http,
        base,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &client.client_id),
            ("code_verifier", &pkce.verifier),
        ],
    )
    .await?;
    if tokens.refresh_token.is_none() {
        return Err(HaError::Unexpected {
            what: "the token request",
            detail: "no refresh_token".into(),
        });
    }
    Ok(tokens)
}

/// A new access token from the refresh token.
pub async fn refresh(
    http: &reqwest::Client,
    base: &str,
    client_id: &str,
    refresh_token: &str,
) -> Result<Tokens, HaError> {
    token_request(
        http,
        base,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
        ],
    )
    .await
}

/// Ends the refresh token (and every access token made from it). HA answers 200 whether or not it existed.
pub async fn revoke(
    http: &reqwest::Client,
    base: &str,
    refresh_token: &str,
) -> Result<(), HaError> {
    let response = http
        .post(endpoint(base, "auth/revoke"))
        .form(&[("token", refresh_token)])
        .send()
        .await
        .map_err(HaError::Http)?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(HaError::Status {
            what: "revoking the token",
            status: response.status().as_u16(),
            body: body_snippet(response).await,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_client() {
        let c = Client::loopback(8768);
        assert_eq!(c.client_id, "http://127.0.0.1:8768/");
        assert_eq!(c.redirect_uri, "http://127.0.0.1:8768/callback");
    }

    #[test]
    fn pkce_s256() {
        // RFC 7636, appendix B.
        let p = Pkce::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
        assert_eq!(p.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let fresh = Pkce::new().unwrap();
        assert!(
            (43..=128).contains(&fresh.verifier.len()),
            "{}",
            fresh.verifier.len()
        );
        assert!(
            fresh
                .verifier
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(Pkce::new().unwrap().verifier, fresh.verifier);
    }

    #[test]
    fn authorize() {
        let p = Pkce::from_verifier("v".repeat(43));
        let url = authorize_url("https://ha.example/", &Client::loopback(8768), "st", &p).unwrap();
        assert_eq!(url.path(), "/auth/authorize");
        let q: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let get = |k: &str| q.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("response_type"), Some("code"));
        assert_eq!(get("client_id"), Some("http://127.0.0.1:8768/"));
        assert_eq!(get("redirect_uri"), Some("http://127.0.0.1:8768/callback"));
        assert_eq!(get("state"), Some("st"));
        assert_eq!(get("code_challenge"), Some(p.challenge.as_str()));
        assert_eq!(get("code_challenge_method"), Some("S256"));
    }

    #[test]
    fn callbacks() {
        assert_eq!(
            parse_callback("/callback?code=abc&state=st", "st"),
            Ok(Callback::Code("abc".into()))
        );
        assert_eq!(
            parse_callback("/callback?state=st&code=a%2Fb", "st"),
            Ok(Callback::Code("a/b".into()))
        );
        assert_eq!(
            parse_callback("/callback?error=access_denied&state=st", "st"),
            Ok(Callback::Denied("access_denied".into()))
        );
        assert_eq!(
            parse_callback("/callback?code=abc&state=other", "st"),
            Err(CallbackError::State)
        );
        assert_eq!(
            parse_callback("/callback?code=abc", "st"),
            Err(CallbackError::State)
        );
        assert_eq!(
            parse_callback("/callback?state=st", "st"),
            Err(CallbackError::NoCode)
        );
        assert_eq!(
            parse_callback("/favicon.ico", "st"),
            Err(CallbackError::NotCallback)
        );
    }
}
