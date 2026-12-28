//! `config.toml`: Porthole's settings. Every key is optional; a missing file is the defaults.
//!
//! ```toml
//! device_name = "office-desktop"   # default: the hostname
//! secret_store = "auto"                # or "keyring", "systemd-creds"
//!
//! [sensors]
//! idle_after = 300                     # seconds without input before "Active" turns off
//! disabled = ["wifi_bssid"]            # unique ids never sent (or turn them off in HA instead)
//!
//! [commands]
//! disabled = ["command_suspend"]       # refused when HA sends them
//!
//! [quick]
//! entities = ["light.office", "scene.movie_night"]   # the quick panel's and the tray's favourites
//! tray = true                          # the tray icon, where GNOME's AppIndicator extension is on
//!
//! [server]
//! internal_url = "https://homeassistant.example.lan"   # tried first
//! external_url = "https://ha.example.com"              # used when that one doesn't answer
//! ```
//!
//! `porthole login` asks for the addresses when there are none, and saves them here; one is enough.
//!
//! Unknown keys are refused, so a typo doesn't quietly fall back to a default. [`set_quick_entities`] rewrites
//! the favourites (the window's settings do, through the agent) and [`set_server`] the addresses; both leave
//! the rest of the file as it was.

use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// The name HA gives the device, and the `notify.mobile_app_<name>` service. Defaults to the hostname.
    pub device_name: Option<String>,
    /// Where `porthole login` keeps the credentials.
    pub secret_store: SecretStore,
    pub sensors: Sensors,
    pub commands: Commands,
    pub quick: Quick,
    pub window: Window,
    pub server: Server,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Quick {
    /// Favourites, by entity id, in the order shown (`crate::quick` says which can be one).
    pub entities: Vec<String>,
    /// The tray icon, where there's a StatusNotifierItem host (GNOME's AppIndicator extension, KDE).
    pub tray: bool,
}

impl Default for Quick {
    fn default() -> Self {
        Self {
            entities: Vec::new(),
            tray: true,
        }
    }
}

/// The window's (`porthole-gtk`) header.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Window {
    /// A page of Home Assistant's, such as `/energy`, that gets a button beside Home.
    pub page: Option<String>,
    /// What the button's tooltip says; the path itself otherwise.
    pub page_name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Commands {
    /// Commands (`command_lock`, ...) refused when HA sends them.
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Sensors {
    /// Seconds without keyboard or mouse before the machine counts as not active.
    pub idle_after: u64,
    /// Sensors (by unique id) never registered or sent.
    pub disabled: Vec<String>,
}

impl Default for Sensors {
    fn default() -> Self {
        Self {
            idle_after: 300,
            disabled: Vec::new(),
        }
    }
}

/// Where the credentials go (the binary's `store`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecretStore {
    /// The keyring when it answers, else systemd-creds.
    #[default]
    Auto,
    /// The Secret Service: GNOME Keyring or KWallet.
    Keyring,
    /// `systemd-creds --user`, for a machine with no keyring.
    SystemdCreds,
}

/// Home Assistant's addresses. There's no default: `porthole login` asks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Server {
    /// Tried first: the home network's, or the only one.
    pub internal_url: Option<String>,
    /// Used when the first doesn't answer.
    pub external_url: Option<String>,
}

impl Server {
    /// Whether there's any address.
    pub fn is_set(&self) -> bool {
        self.internal_url.is_some() || self.external_url.is_some()
    }
}

/// For messages: `A or B`, or the one there is.
impl std::fmt::Display for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match crate::ha::server::candidates(self)[..] {
            [] => f.write_str("(no address set)"),
            [one] => f.write_str(one),
            [first, second, ..] => write!(f, "{first} or {second}"),
        }
    }
}

/// An address as it's kept: trimmed, without its last `/`; `None` unless it's an http(s) URL.
pub fn tidy_url(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    (!host.is_empty() && !url.contains(char::is_whitespace)).then(|| url.to_owned())
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("can't read {path}: {error}")]
    Read { path: String, error: std::io::Error },
    #[error("{path}: {error}")]
    Parse {
        path: String,
        error: Box<toml::de::Error>,
    },
    #[error(
        "{path}: quick.entities: {value:?} can't be a favourite (lights, switches, fans, input_booleans, scenes, scripts and buttons can)"
    )]
    Favourite { path: String, value: String },
    #[error(
        "{path}: window.page must be a path on Home Assistant, such as \"/energy\", not {value:?}"
    )]
    Page { path: String, value: String },
    #[error("{path}: {key} must be an http:// or https:// URL, not {value:?}")]
    Url {
        path: String,
        key: &'static str,
        value: String,
    },
}

impl Config {
    /// The file at `path`, or the defaults when there's no file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let shown = path.display().to_string();
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text, &shown),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(ConfigError::Read { path: shown, error }),
        }
    }

    /// The file's text; `path` is only for messages.
    pub fn parse(text: &str, path: &str) -> Result<Self, ConfigError> {
        let mut config: Self = toml::from_str(text).map_err(|error| ConfigError::Parse {
            path: path.to_owned(),
            error: Box::new(error),
        })?;
        if let Some(page) = &config.window.page
            && (!page.starts_with('/')
                || page.starts_with("//")
                || page.contains(char::is_whitespace))
        {
            return Err(ConfigError::Page {
                path: path.to_owned(),
                value: page.clone(),
            });
        }
        for (key, url) in [
            ("server.internal_url", &mut config.server.internal_url),
            ("server.external_url", &mut config.server.external_url),
        ] {
            if let Some(value) = url {
                *url = Some(tidy_url(value).ok_or_else(|| ConfigError::Url {
                    path: path.to_owned(),
                    key,
                    value: value.clone(),
                })?);
            }
        }
        if let Some(bad) = config
            .quick
            .entities
            .iter()
            .find(|e| crate::quick::kind(e).is_none())
        {
            return Err(ConfigError::Favourite {
                path: path.to_owned(),
                value: bad.clone(),
            });
        }
        config.device_name = config
            .device_name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty());
        Ok(config)
    }
}

/// `text` (config.toml as it is, maybe empty) with `[quick] entities` set to `entities`; comments and every
/// other key are kept.
pub fn set_quick_entities(text: &str, entities: &[String]) -> Result<String, toml_edit::TomlError> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let quick = doc
        .entry("quick")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
    if !quick.is_table() {
        *quick = toml_edit::Item::Table(toml_edit::Table::new());
    }
    let list: toml_edit::Array = entities.iter().map(String::as_str).collect();
    quick["entities"] = toml_edit::value(list);
    Ok(doc.to_string())
}

/// `text` with `[server]` set to exactly `server`'s addresses; comments and every other key are kept.
pub fn set_server(text: &str, server: &Server) -> Result<String, toml_edit::TomlError> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let table = doc
        .entry("server")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
    if !table.is_table_like() {
        *table = toml_edit::Item::Table(toml_edit::Table::new());
    }
    for (key, url) in [
        ("internal_url", &server.internal_url),
        ("external_url", &server.external_url),
    ] {
        match url {
            Some(url) => table[key] = toml_edit::value(url),
            None => {
                if let Some(table) = table.as_table_like_mut() {
                    table.remove(key);
                }
            }
        }
    }
    Ok(doc.to_string())
}

/// The file's text, empty when there's no file.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

/// Writes the file beside the old one and renames it over, so a crash can't leave half a file.
pub fn write_text(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(internal: Option<&str>, external: Option<&str>) -> Server {
        Server {
            internal_url: internal.map(str::to_owned),
            external_url: external.map(str::to_owned),
        }
    }

    #[test]
    fn empty_is_defaults() {
        assert_eq!(Config::parse("", "c").unwrap(), Config::default());
        assert!(
            !Config::default().server.is_set(),
            "no built-in Home Assistant"
        );
    }

    #[test]
    fn shows_the_addresses() {
        assert_eq!(server(None, None).to_string(), "(no address set)");
        assert_eq!(server(None, Some("https://b")).to_string(), "https://b");
        assert_eq!(
            server(Some("http://a"), Some("https://b")).to_string(),
            "http://a or https://b"
        );
    }

    #[test]
    fn tidies_urls() {
        assert_eq!(
            tidy_url(" https://ha.example.com/ ").as_deref(),
            Some("https://ha.example.com")
        );
        for bad in ["", "ha.example.com", "https://", "ftp://ha", "http://a b"] {
            assert_eq!(tidy_url(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn writes_addresses_keeping_the_rest() {
        let text = "# mine\ndevice_name = \"desk\"  # the name\n\n[quick]\ntray = false\n";
        let both = server(Some("http://a:8123"), Some("https://b"));
        let out = set_server(text, &both).unwrap();
        assert!(out.starts_with(text), "{out}");
        assert_eq!(Config::parse(&out, "c").unwrap().server, both);
        // Another Home Assistant: the address it doesn't have goes.
        let one = server(Some("https://c"), None);
        let out = set_server(&out, &one).unwrap();
        assert!(out.starts_with(text), "{out}");
        assert_eq!(Config::parse(&out, "c").unwrap().server, one);
        // From nothing, and over an inline table.
        for text in ["", "server = { external_url = \"https://old\" }\n"] {
            let out = set_server(text, &one).unwrap();
            assert_eq!(Config::parse(&out, "c").unwrap().server, one, "{out}");
        }
        assert!(set_server("not = [toml", &one).is_err());
    }

    #[test]
    fn missing_file_is_defaults() {
        let config = Config::load(Path::new("/nonexistent/porthole/config.toml")).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn reads_keys_and_tidies_urls() {
        let config = Config::parse(
            "device_name = \" office-desktop \"\n[server]\nexternal_url = \"https://ha.example.com/\"\n",
            "c",
        )
        .unwrap();
        assert_eq!(config.device_name.as_deref(), Some("office-desktop"));
        assert_eq!(config.server, server(None, Some("https://ha.example.com")));
    }

    #[test]
    fn sensors_section() {
        assert_eq!(Config::default().sensors.idle_after, 300);
        let c = Config::parse(
            "[sensors]\nidle_after = 120\ndisabled = [\"wifi_bssid\"]\n",
            "c",
        )
        .unwrap();
        assert_eq!(c.sensors.idle_after, 120);
        assert_eq!(c.sensors.disabled, vec!["wifi_bssid".to_owned()]);
        assert!(Config::parse("[sensors]\nidle = 1\n", "c").is_err());
    }

    #[test]
    fn commands_section() {
        assert!(Config::default().commands.disabled.is_empty());
        let c = Config::parse("[commands]\ndisabled = [\"command_suspend\"]\n", "c").unwrap();
        assert_eq!(c.commands.disabled, vec!["command_suspend".to_owned()]);
    }

    #[test]
    fn quick_section() {
        assert!(Config::default().quick.tray);
        assert!(Config::default().quick.entities.is_empty());
        let c = Config::parse(
            "[quick]\nentities = [\"light.office\", \"scene.movie\"]\ntray = false\n",
            "c",
        )
        .unwrap();
        assert_eq!(c.quick.entities, vec!["light.office", "scene.movie"]);
        assert!(!c.quick.tray);
        let err = Config::parse("[quick]\nentities = [\"lock.front_door\"]\n", "c").unwrap_err();
        assert!(err.to_string().contains("lock.front_door"), "{err}");
    }

    #[test]
    fn writes_favourites_keeping_the_rest() {
        let text = "# mine\ndevice_name = \"desk\"  # the name\n\n[server]\nexternal_url = \"https://x\"\n";
        let out = set_quick_entities(text, &["light.a".into(), "scene.b".into()]).unwrap();
        assert!(out.starts_with(text), "{out}");
        let c = Config::parse(&out, "c").unwrap();
        assert_eq!(c.quick.entities, vec!["light.a", "scene.b"]);
        assert_eq!(c.device_name.as_deref(), Some("desk"));
        // Again, replacing them, with the tray setting kept.
        let out =
            set_quick_entities(&format!("{out}tray = false\n"), &["switch.c".into()]).unwrap();
        let c = Config::parse(&out, "c").unwrap();
        assert_eq!(c.quick.entities, vec!["switch.c"]);
        assert!(!c.quick.tray);
        // From nothing.
        let c = Config::parse(&set_quick_entities("", &[]).unwrap(), "c").unwrap();
        assert!(c.quick.entities.is_empty());
        assert!(set_quick_entities("not = [toml", &[]).is_err());
    }

    #[test]
    fn secret_store() {
        assert_eq!(Config::default().secret_store, SecretStore::Auto);
        let c = Config::parse("secret_store = \"systemd-creds\"", "c").unwrap();
        assert_eq!(c.secret_store, SecretStore::SystemdCreds);
        assert!(Config::parse("secret_store = \"file\"", "c").is_err());
    }

    #[test]
    fn blank_device_name_is_none() {
        assert_eq!(
            Config::parse("device_name = \"  \"", "c")
                .unwrap()
                .device_name,
            None
        );
    }

    #[test]
    fn refuses_unknown_keys() {
        let err = Config::parse("devise_name = \"x\"", "c").unwrap_err();
        assert!(matches!(err, ConfigError::Parse { .. }), "{err}");
        let err = Config::parse("[server]\ninternal = \"https://x\"", "c").unwrap_err();
        assert!(matches!(err, ConfigError::Parse { .. }), "{err}");
    }

    #[test]
    fn window_page() {
        let window = |text: &str| Config::parse(text, "c").map(|c| c.window);
        assert_eq!(window("").unwrap(), Window::default());
        let text = "[window]\npage = \"/energy\"\npage_name = \"Energy\"\n";
        assert_eq!(window(text).unwrap().page.as_deref(), Some("/energy"));
        for bad in [
            "energy",
            "https://ha.example.com/energy",
            "//example.com",
            "",
        ] {
            let err = window(&format!("[window]\npage = \"{bad}\"\n")).unwrap_err();
            assert!(err.to_string().contains("window.page"), "{err}");
        }
    }

    #[test]
    fn refuses_bad_urls() {
        let err = Config::parse("[server]\ninternal_url = \"ha.lan\"", "c").unwrap_err();
        assert!(err.to_string().contains("server.internal_url"), "{err}");
    }
}
