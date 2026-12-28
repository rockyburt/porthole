//! Access tokens from the refresh token, kept until a minute before they expire.

use super::{HaError, auth};
use std::time::{Duration, Instant};

/// Refresh this long before HA's expiry.
const MARGIN: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct Tokens {
    client_id: String,
    refresh_token: String,
    current: Option<(String, Instant)>,
}

// The refresh token is a credential: never in logs.
impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl Tokens {
    pub fn new(client_id: impl Into<String>, refresh_token: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            refresh_token: refresh_token.into(),
            current: None,
        }
    }

    /// A valid access token, refreshed when needed.
    pub async fn access(&mut self, http: &reqwest::Client, base: &str) -> Result<String, HaError> {
        if let Some((token, until)) = &self.current
            && Instant::now() < *until
        {
            return Ok(token.clone());
        }
        let fresh = auth::refresh(http, base, &self.client_id, &self.refresh_token).await?;
        let until = Instant::now() + Duration::from_secs(fresh.expires_in).saturating_sub(MARGIN);
        self.current = Some((fresh.access_token.clone(), until));
        Ok(fresh.access_token)
    }

    /// Forget the access token (HA refused it), so the next [`Tokens::access`] refreshes.
    pub fn forget(&mut self) {
        self.current = None;
    }
}
