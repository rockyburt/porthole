//! Porthole's Home Assistant side: where Porthole keeps things ([`paths`]), its settings ([`config`]), this
//! computer as HA will see it ([`device`]), and HA's API ([`ha`]: sign-in, `mobile_app` registration and the
//! encrypted webhook). Storing credentials is the binary's, as it depends on the desktop.

pub mod config;
pub mod device;
pub mod ha;
pub mod paths;
pub mod quick;

/// Porthole's version, the workspace's, as HA's `app_version` and `porthole --version` show it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The `app_id` Porthole registers with, as the Android app registers `io.homeassistant.companion.android`.
pub const APP_ID: &str = "com.burtsresidence.Porthole";

/// The `app_name` HA shows for the registration.
pub const APP_NAME: &str = "Porthole";
