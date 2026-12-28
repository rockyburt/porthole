//! The agent on the session bus, for `porthole-gtk`: `com.burtsresidence.Porthole.Agent` at
//! `/com/burtsresidence/Porthole`, interface `com.burtsresidence.Porthole1`.
//!
//! - `Status() -> s`: JSON: Porthole's version, signed in or not, the device, the notify service, the
//!   window's extra page (`[window]`), and while connected HA's address and version.
//! - `AccessToken() -> (s base, s token, u expires_in)`: an access token for HA's frontend, from the agent's
//!   refresh token, while connected. The window never holds the refresh token.
//! - `Sensors() -> s`: JSON: the last round's sensors (id, name, state, unit).
//! - `Favourites() -> s`, `Choices() -> s`: JSON lists of `porthole_core::quick::Item`: the quick panel's
//!   favourites with their states now, and everything in HA that could be one. Both need the connection.
//! - `Activate(s entity_id)`: toggles, runs or presses one (`quick::service`); anything else is refused.
//! - `SetFavourites(as)`: saves the favourites in config.toml (`[quick] entities`, the rest of the file
//!   kept) and tells the tray.
//!
//! Only this user's processes reach the session bus, and they can already read the unlocked keyring, so the
//! token gives nothing away that wasn't there.

use crate::registration;
use porthole_core::config::Window;
use porthole_core::ha::tokens::Tokens;
use porthole_sensors::Reading;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, Notify};
use zbus::{connection, interface};

pub const NAME: &str = "com.burtsresidence.Porthole.Agent";
pub const PATH: &str = "/com/burtsresidence/Porthole";

/// What the agent knows, kept current by its loop.
#[derive(Default)]
pub struct Shared {
    pub device_name: Option<String>,
    /// While connected: HA's address and version.
    pub connected: Option<(String, String)>,
    pub tokens: Option<Tokens>,
    pub sensors: Vec<Reading>,
    /// `[quick] entities`, as config.toml has them.
    pub favourites: Vec<String>,
    /// `[window]`, as config.toml has it.
    pub window: Window,
    /// Where `SetFavourites` writes.
    pub config_file: Option<PathBuf>,
    /// Told when the connection or the favourites change (the tray redraws).
    pub changed: Arc<Notify>,
}

pub type State = Arc<Mutex<Shared>>;

pub fn status_json(s: &Shared) -> Value {
    json!({
        "version": porthole_core::VERSION,
        "signed_in": s.device_name.is_some(),
        "device_name": s.device_name,
        "notify_service": s.device_name.as_deref().map(registration::notify_service),
        "connected": s.connected.is_some(),
        "server": s.connected.as_ref().map(|(base, _)| base),
        "ha_version": s.connected.as_ref().map(|(_, v)| v),
        "page": s.window.page,
        "page_name": s.window.page_name.as_ref().or(s.window.page.as_ref()),
    })
}

pub fn sensors_json(readings: &[Reading]) -> Value {
    Value::Array(
        readings
            .iter()
            .map(|r| {
                json!({
                    "id": r.spec.unique_id,
                    "name": r.spec.name,
                    "state": r.state.to_string(),
                    "unit": r.spec.unit,
                })
            })
            .collect(),
    )
}

fn failed(e: impl std::fmt::Display) -> zbus::fdo::Error {
    zbus::fdo::Error::Failed(e.to_string())
}

struct Agent {
    http: reqwest::Client,
    state: State,
}

#[interface(name = "com.burtsresidence.Porthole1")]
impl Agent {
    async fn status(&self) -> String {
        status_json(&*self.state.lock().await).to_string()
    }

    async fn access_token(&self) -> zbus::fdo::Result<(String, String, u32)> {
        let (base, token) = crate::quick::session(&self.http, &self.state)
            .await
            .map_err(failed)?;
        // HA gives 30 minutes; the window asks again when it wants (the frontend refreshes early).
        Ok((base, token, 1800))
    }

    async fn sensors(&self) -> String {
        sensors_json(&self.state.lock().await.sensors).to_string()
    }

    async fn favourites(&self) -> zbus::fdo::Result<String> {
        let items = crate::quick::favourites(&self.http, &self.state)
            .await
            .map_err(failed)?;
        Ok(json!(items).to_string())
    }

    async fn choices(&self) -> zbus::fdo::Result<String> {
        let items = crate::quick::choices(&self.http, &self.state)
            .await
            .map_err(failed)?;
        Ok(json!(items).to_string())
    }

    async fn activate(&self, entity_id: String) -> zbus::fdo::Result<()> {
        crate::quick::activate(&self.http, &self.state, &entity_id)
            .await
            .map_err(failed)
    }

    async fn set_favourites(&self, entities: Vec<String>) -> zbus::fdo::Result<()> {
        crate::quick::set_favourites(&self.state, entities)
            .await
            .map_err(failed)
    }
}

/// Serves the agent on the session bus; `None` when there's no session bus or another agent has the name.
pub async fn serve(http: reqwest::Client, state: State) -> Option<zbus::Connection> {
    connection::Builder::session()
        .name(NAME)
        .serve_at(PATH, Agent { http, state })
        .build()
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use porthole_sensors::{Value as SValue, system};

    #[test]
    fn status() {
        let mut s = Shared::default();
        assert_eq!(status_json(&s)["signed_in"], false);
        assert_eq!(status_json(&s)["server"], Value::Null);
        s.device_name = Some("office-desktop".into());
        s.connected = Some((
            "https://homeassistant.example.lan".into(),
            "2026.11.0".into(),
        ));
        let j = status_json(&s);
        assert_eq!(j["notify_service"], "notify.mobile_app_office_desktop");
        assert_eq!(j["connected"], true);
        assert_eq!(j["server"], "https://homeassistant.example.lan");
        assert_eq!(j["ha_version"], "2026.11.0");
        assert_eq!(j["version"], porthole_core::VERSION);
        assert_eq!(j["page"], Value::Null);
        s.window.page = Some("/energy".into());
        assert_eq!(status_json(&s)["page_name"], "/energy");
        s.window.page_name = Some("Energy".into());
        let j = status_json(&s);
        assert_eq!(
            (&j["page"], &j["page_name"]),
            (&json!("/energy"), &json!("Energy"))
        );
    }

    #[test]
    fn sensors() {
        let j = sensors_json(&[Reading::new(system::CPU, SValue::Float(4.2))]);
        assert_eq!(
            j,
            json!([{"id": "cpu_usage", "name": "CPU usage", "state": "4.2", "unit": "%"}])
        );
    }
}
