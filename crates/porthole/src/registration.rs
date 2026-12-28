//! `~/.config/porthole/registration.toml`: what signing in registered, minus the secrets (those are in the
//! [`store`](crate::store)). Its presence is what "signed in" means.

use crate::store::Backend;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The address HA was reached at to register (either works afterwards).
    pub server: String,
    /// The OAuth client id the refresh token belongs to.
    pub client_id: String,
    /// The name HA gave the device.
    pub device_name: String,
    pub device_id: Option<String>,
    /// Where the credentials are.
    pub store: Backend,
    /// HA's version when it last answered.
    pub ha_version: Option<String>,
    /// Porthole's version HA last heard (sent again by `update_registration` when it changes).
    pub app_version: String,
}

pub fn file(config_dir: &Path) -> PathBuf {
    config_dir.join("registration.toml")
}

impl Saved {
    pub fn load(config_dir: &Path) -> Result<Option<Self>> {
        let path = file(config_dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text)
                .map(Some)
                .with_context(|| format!("{} can't be read", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("can't read {}", path.display())),
        }
    }

    /// Written to a temporary file and renamed over the old one, so a crash never leaves half a file.
    pub fn save(&self, config_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(config_dir)
            .with_context(|| format!("can't make {}", config_dir.display()))?;
        let path = file(config_dir);
        let tmp = path.with_extension("toml.new");
        let text = format!(
            "# Written by `porthole login`. The credentials are in the {} store, not here.\n{}",
            self.store.name(),
            toml::to_string(self).context("can't encode the registration")?
        );
        std::fs::write(&tmp, text).with_context(|| format!("can't write {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("can't replace {}", path.display()))
    }

    pub fn remove(config_dir: &Path) -> Result<()> {
        match std::fs::remove_file(file(config_dir)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).context("can't remove registration.toml"),
        }
    }
}

/// The `notify` service HA makes for a device: `notify.mobile_app_` and the name slugified as HA does
/// (lowercase, each run of other characters one `_`, none at the ends).
pub fn notify_service(device_name: &str) -> String {
    let mut slug = String::new();
    for c in device_name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('_') && !slug.is_empty() {
            slug.push('_');
        }
    }
    format!("notify.mobile_app_{}", slug.trim_end_matches('_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved() -> Saved {
        Saved {
            server: "https://homeassistant.example.lan".into(),
            client_id: "http://127.0.0.1:8768/".into(),
            device_name: "office-desktop".into(),
            device_id: Some("ab".repeat(16)),
            store: Backend::Keyring,
            ha_version: Some("2026.11.0".into()),
            app_version: "0.2.0".into(),
        }
    }

    #[test]
    fn round_trip() {
        let dir =
            std::env::temp_dir().join(format!("porthole-registration-{}", std::process::id()));
        assert_eq!(Saved::load(&dir).unwrap(), None);
        saved().save(&dir).unwrap();
        let text = std::fs::read_to_string(file(&dir)).unwrap();
        assert!(text.starts_with(
            "# Written by `porthole login`. The credentials are in the keyring store"
        ));
        assert!(text.contains("store = \"keyring\""), "{text}");
        assert_eq!(Saved::load(&dir).unwrap(), Some(saved()));
        Saved::remove(&dir).unwrap();
        Saved::remove(&dir).unwrap();
        assert_eq!(Saved::load(&dir).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn notify_services() {
        assert_eq!(
            notify_service("office-desktop"),
            "notify.mobile_app_office_desktop"
        );
        assert_eq!(
            notify_service("ThinkPad P1 Gen 7"),
            "notify.mobile_app_thinkpad_p1_gen_7"
        );
        assert_eq!(
            notify_service("--odd  name--"),
            "notify.mobile_app_odd_name"
        );
    }
}
