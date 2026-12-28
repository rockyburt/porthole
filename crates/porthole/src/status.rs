//! `porthole status`: what Porthole knows, gathered first and rendered as plain text so the layout is tested.

use crate::agent::{self, Outcome};
use crate::registration::{self, Saved};
use porthole_core::config::{Config, Server};
use porthole_core::device::Device;
use porthole_core::ha::server::candidates;
use porthole_core::paths::Paths;
use std::fmt::Write as _;
use std::time::Duration;

/// How long `status` waits for HA.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

pub enum SignIn {
    No,
    Yes {
        device_name: String,
        store: &'static str,
        /// HA's version as last seen.
        last_version: Option<String>,
        check: Check,
    },
    /// registration.toml can't be read.
    Broken(String),
}

pub enum Check {
    Skipped,
    Answered { base: String, version: String },
    Failed(String),
}

pub struct Status {
    pub version: &'static str,
    pub config_file: String,
    pub config_found: bool,
    pub server: Server,
    /// The release `porthole-update` installed, when it did.
    pub installed: Option<String>,
    pub device: Device,
    pub sign_in: SignIn,
}

impl Status {
    /// With `check`, also asks HA (as the agent does on start, `update_registration` included).
    pub async fn gather(paths: &Paths, config: &Config, check: bool) -> Self {
        let device = Device::detect(config.device_name.as_deref());
        let sign_in = match Saved::load(&paths.config_dir) {
            Ok(None) => SignIn::No,
            Err(e) => SignIn::Broken(format!("{e:#}")),
            Ok(Some(saved)) => {
                let check = if check {
                    match porthole_core::ha::http_client() {
                        Ok(http) => match tokio::time::timeout(CHECK_TIMEOUT, agent::connect(&http, paths, config)).await {
                            Ok(Outcome::Connected(live)) => Check::Answered {
                                base: live.base,
                                version: live.ha.version,
                            },
                            Ok(Outcome::NotSignedIn) => Check::Failed("not signed in".into()),
                            Ok(Outcome::Gone) => Check::Failed("the registration is gone from Home Assistant; `porthole login --force`".into()),
                            Ok(Outcome::Retry(why) | Outcome::Failed(why)) => Check::Failed(why),
                            Err(_) => Check::Failed("no answer within 15 s".into()),
                        },
                        Err(e) => Check::Failed(e.to_string()),
                    }
                } else {
                    Check::Skipped
                };
                SignIn::Yes {
                    device_name: saved.device_name,
                    store: saved.store.name(),
                    last_version: saved.ha_version,
                    check,
                }
            }
        };
        Self::assemble(paths, config, &device, sign_in)
    }

    pub fn assemble(paths: &Paths, config: &Config, device: &Device, sign_in: SignIn) -> Self {
        let config_file = paths.config_file();
        Self {
            version: porthole_core::VERSION,
            config_found: config_file.is_file(),
            config_file: config_file.display().to_string(),
            server: config.server.clone(),
            installed: std::fs::read_to_string(paths.installed_file())
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            device: device.clone(),
            sign_in,
        }
    }
}

pub fn render(s: &Status) -> String {
    let mut out = String::new();
    let mut line = |label: &str, value: &str| {
        let _ = writeln!(out, "{label:<12}{value}");
    };
    line("Porthole", s.version);
    line(
        "Installed",
        &s.installed.as_deref().map_or_else(
            || "not by porthole-update".to_owned(),
            |r| format!("{r} (porthole-update)"),
        ),
    );
    line(
        "Config",
        &if s.config_found {
            s.config_file.clone()
        } else {
            format!("{} (none; defaults)", s.config_file)
        },
    );
    match candidates(&s.server)[..] {
        [] => line("Server", "none yet (porthole login asks for it)"),
        [one] => line("Server", one),
        [first, second, ..] => {
            line("Server", &format!("{first} (tried first)"));
            line("", &format!("{second} (when that doesn't answer)"));
        }
    }
    match &s.sign_in {
        SignIn::No => line("Signed in", "no (porthole login)"),
        SignIn::Broken(why) => line("Signed in", &format!("unknown: {why}")),
        SignIn::Yes {
            device_name,
            store,
            last_version,
            check,
        } => {
            line(
                "Signed in",
                &format!("yes, as {device_name:?} (credentials in the {store})"),
            );
            line("Notify", &registration::notify_service(device_name));
            let ha = match check {
                Check::Answered { base, version } => format!("{version} at {base}"),
                Check::Skipped => match last_version {
                    Some(v) => format!("{v} when last seen (not checked)"),
                    None => "not checked".to_owned(),
                },
                Check::Failed(why) => format!("not answering: {why}"),
            };
            line("HA", &ha);
        }
    }
    let d = &s.device;
    line("Device", &d.name);
    if d.name != d.hostname {
        line("Hostname", &d.hostname);
    }
    let model = match (&d.manufacturer, &d.model) {
        (Some(m), Some(model)) if model.starts_with(m.as_str()) => model.clone(),
        (Some(m), Some(model)) => format!("{m} {model}"),
        (Some(m), None) => m.clone(),
        (None, Some(model)) => model.clone(),
        (None, None) => "unknown".to_owned(),
    };
    line("Model", &model);
    let os = d.os_version.as_deref().unwrap_or(&d.os_name);
    line(
        "OS",
        &d.kernel
            .as_deref()
            .map_or_else(|| os.to_owned(), |k| format!("{os}, kernel {k}")),
    );
    line(
        "Device id",
        d.device_id
            .as_deref()
            .unwrap_or("unknown (no /etc/machine-id)"),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> Status {
        Status {
            version: "0.1.0",
            config_file: "/home/sam/.config/porthole/config.toml".into(),
            config_found: false,
            server: Server {
                internal_url: Some("http://homeassistant.lan:8123".into()),
                external_url: Some("https://ha.example.com".into()),
            },
            installed: Some("build-abc1234".into()),
            device: Device {
                device_id: Some("0f".repeat(16)),
                name: "work-laptop".into(),
                hostname: "work-laptop".into(),
                manufacturer: Some("Lenovo".into()),
                model: Some("ThinkPad P1 Gen 7".into()),
                os_name: "Linux".into(),
                os_version: Some("Ubuntu 26.04 LTS".into()),
                kernel: Some("6.17.0-6-generic".into()),
            },
            sign_in: SignIn::No,
        }
    }

    #[test]
    fn renders() {
        let expected = format!(
            "\
Porthole    0.1.0
Installed   build-abc1234 (porthole-update)
Config      /home/sam/.config/porthole/config.toml (none; defaults)
Server      http://homeassistant.lan:8123 (tried first)
            https://ha.example.com (when that doesn't answer)
Signed in   no (porthole login)
Device      work-laptop
Model       Lenovo ThinkPad P1 Gen 7
OS          Ubuntu 26.04 LTS, kernel 6.17.0-6-generic
Device id   {}
",
            "0f".repeat(16)
        );
        assert_eq!(render(&status()), expected);
    }

    #[test]
    fn one_address_or_none() {
        let mut s = status();
        s.server.internal_url = None;
        assert!(
            render(&s).contains("\nServer      https://ha.example.com\nSigned in"),
            "{}",
            render(&s)
        );
        s.server.external_url = None;
        assert!(render(&s).contains("\nServer      none yet (porthole login asks for it)\n"));
    }

    #[test]
    fn renamed_device_shows_its_hostname() {
        let mut s = status();
        s.device.name = "laptop".into();
        s.installed = None;
        let out = render(&s);
        assert!(
            out.contains("Device      laptop\nHostname    work-laptop\n"),
            "{out}"
        );
        assert!(
            out.contains("Installed   not by porthole-update\n"),
            "{out}"
        );
    }

    fn signed_in(check: Check) -> String {
        let mut s = status();
        s.sign_in = SignIn::Yes {
            device_name: "work-laptop".into(),
            store: "keyring",
            last_version: Some("2026.10.4".into()),
            check,
        };
        render(&s)
    }

    #[test]
    fn signed_in_lines() {
        let answered = signed_in(Check::Answered {
            base: "https://homeassistant.example.lan".into(),
            version: "2026.11.0".into(),
        });
        assert!(
            answered.contains(
                "Signed in   yes, as \"work-laptop\" (credentials in the keyring)\n\
                 Notify      notify.mobile_app_work_laptop\n\
                 HA          2026.11.0 at https://homeassistant.example.lan\n"
            ),
            "{answered}"
        );
        assert!(
            signed_in(Check::Skipped)
                .contains("HA          2026.10.4 when last seen (not checked)\n")
        );
        assert!(
            signed_in(Check::Failed("offline".into()))
                .contains("HA          not answering: offline\n")
        );
    }

    #[test]
    fn model_not_doubled() {
        let mut s = status();
        s.device.model = Some("Lenovo Legion".into());
        assert!(render(&s).contains("Model       Lenovo Legion\n"));
        s.device.manufacturer = None;
        s.device.model = None;
        assert!(render(&s).contains("Model       unknown\n"));
    }
}
