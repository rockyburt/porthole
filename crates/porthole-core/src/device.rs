//! This computer as Home Assistant will see it: the fields `mobile_app` registration sends.
//!
//! Everything comes from files any user can read: the hostname, DMI (`/sys/class/dmi/id`), `/etc/os-release`,
//! the kernel release and `/etc/machine-id`. The parsing is pure and tested; [`Device::detect`] does the
//! reading.

use sha2::{Digest, Sha256};
use std::path::Path;

/// What registration sends about the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Stable for this machine and this app, and not the machine id itself (see [`device_id`]).
    pub device_id: Option<String>,
    /// The name HA shows and builds entity ids from: config's `device_name`, else the hostname.
    pub name: String,
    pub hostname: String,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    /// `os_name` for HA.
    pub os_name: String,
    /// `os_version` for HA: the distribution and its release, e.g. "Ubuntu 26.04 LTS".
    pub os_version: Option<String>,
    pub kernel: Option<String>,
}

/// Where [`Device::detect`] reads from; a test points it at a directory of fixtures.
#[derive(Debug, Clone)]
pub struct Sources<'a> {
    pub root: &'a Path,
}

impl Device {
    /// Reads this machine. `name` is config's `device_name`, if set.
    pub fn detect(name: Option<&str>) -> Self {
        Self::detect_from(
            &Sources {
                root: Path::new("/"),
            },
            name,
        )
    }

    pub fn detect_from(sources: &Sources<'_>, name: Option<&str>) -> Self {
        let read = |path: &str| {
            std::fs::read_to_string(sources.root.join(path.trim_start_matches('/')))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        let hostname = read("/proc/sys/kernel/hostname")
            .or_else(|| read("/etc/hostname"))
            .unwrap_or_else(|| "linux".to_owned());
        let vendor = read("/sys/class/dmi/id/sys_vendor");
        let model = model(
            vendor.as_deref(),
            read("/sys/class/dmi/id/product_name").as_deref(),
            read("/sys/class/dmi/id/product_version").as_deref(),
        );
        let os_release = read("/etc/os-release")
            .or_else(|| read("/usr/lib/os-release"))
            .unwrap_or_default();
        Self {
            device_id: read("/etc/machine-id").and_then(|id| device_id(&id)),
            name: name.map(str::to_owned).unwrap_or_else(|| hostname.clone()),
            hostname,
            manufacturer: vendor.as_deref().and_then(manufacturer),
            model,
            os_name: "Linux".to_owned(),
            os_version: os_version(&os_release),
            kernel: read("/proc/sys/kernel/osrelease"),
        }
    }
}

/// A DMI string, unless it's one of the placeholders firmware ships when nobody filled it in.
fn dmi(value: &str) -> Option<&str> {
    const PLACEHOLDERS: [&str; 9] = [
        "to be filled by o.e.m.",
        "system product name",
        "system manufacturer",
        "system version",
        "default string",
        "not applicable",
        "none",
        "o.e.m.",
        "0123456789",
    ];
    let value = value.trim();
    (!value.is_empty() && !PLACEHOLDERS.contains(&value.to_ascii_lowercase().as_str()))
        .then_some(value)
}

/// The vendor as people write it: firmware often shouts ("LENOVO").
pub fn manufacturer(vendor: &str) -> Option<String> {
    let vendor = dmi(vendor)?;
    let known = [
        ("LENOVO", "Lenovo"),
        ("ASUSTEK COMPUTER INC.", "ASUS"),
        ("MICRO-STAR INTERNATIONAL CO., LTD.", "MSI"),
    ];
    Some(
        known
            .iter()
            .find(|(raw, _)| raw.eq_ignore_ascii_case(vendor))
            .map_or_else(|| vendor.to_owned(), |(_, name)| (*name).to_owned()),
    )
}

/// The model. Lenovo puts the machine-type code in `product_name` ("21FV002BUS") and the name people know
/// in `product_version` ("ThinkPad P1 Gen 7"), so for Lenovo the version wins.
pub fn model(
    vendor: Option<&str>,
    product_name: Option<&str>,
    product_version: Option<&str>,
) -> Option<String> {
    let name = product_name.and_then(dmi);
    let version = product_version.and_then(dmi);
    let lenovo = vendor.is_some_and(|v| v.trim().eq_ignore_ascii_case("lenovo"));
    if lenovo { version.or(name) } else { name }.map(str::to_owned)
}

/// `PRETTY_NAME` from os-release, else `NAME` and `VERSION_ID`.
pub fn os_version(os_release: &str) -> Option<String> {
    let field = |key: &str| {
        os_release.lines().find_map(|line| {
            let value = line.trim().strip_prefix(key)?.strip_prefix('=')?;
            let value = value.trim();
            let unquoted = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            Some(unquoted.replace("\\\"", "\"").replace("\\\\", "\\")).filter(|v| !v.is_empty())
        })
    };
    field("PRETTY_NAME").or_else(|| match (field("NAME"), field("VERSION_ID")) {
        (Some(name), Some(version)) => Some(format!("{name} {version}")),
        (name, _) => name,
    })
}

/// A device id for HA from `/etc/machine-id`: a SHA-256 of the app id and the machine id, so it's stable
/// across reinstalls of Porthole but doesn't hand HA the machine id itself (machine-id(5) asks apps not to
/// expose it). `None` for an id that isn't 32 hex digits.
pub fn device_id(machine_id: &str) -> Option<String> {
    let machine_id = machine_id.trim();
    if machine_id.len() != 32 || !machine_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(crate::APP_ID.as_bytes());
    hash.update(b":");
    hash.update(machine_id.to_ascii_lowercase().as_bytes());
    let digest = hash.finalize();
    Some(digest[..16].iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenovo_model_is_the_version() {
        assert_eq!(
            model(
                Some("LENOVO"),
                Some("21FV002BUS"),
                Some("ThinkPad P1 Gen 7")
            )
            .as_deref(),
            Some("ThinkPad P1 Gen 7")
        );
        assert_eq!(
            model(Some("LENOVO"), Some("21FV002BUS"), Some("")).as_deref(),
            Some("21FV002BUS")
        );
    }

    #[test]
    fn other_models_are_the_name() {
        assert_eq!(
            model(Some("Dell Inc."), Some("XPS 13 9340"), Some("1.0")).as_deref(),
            Some("XPS 13 9340")
        );
    }

    #[test]
    fn placeholders_are_dropped() {
        assert_eq!(
            model(
                Some("System manufacturer"),
                Some("System Product Name"),
                Some("System Version")
            ),
            None
        );
        assert_eq!(model(None, Some("To Be Filled By O.E.M."), None), None);
        assert_eq!(manufacturer("To be filled by O.E.M."), None);
        assert_eq!(manufacturer("  "), None);
    }

    #[test]
    fn manufacturer_names() {
        assert_eq!(manufacturer("LENOVO").as_deref(), Some("Lenovo"));
        assert_eq!(
            manufacturer("ASUSTeK COMPUTER INC.").as_deref(),
            Some("ASUS")
        );
        assert_eq!(manufacturer("Framework").as_deref(), Some("Framework"));
    }

    #[test]
    fn os_version_from_os_release() {
        let ubuntu =
            "NAME=\"Ubuntu\"\nVERSION_ID=\"26.04\"\nPRETTY_NAME=\"Ubuntu 26.04 LTS\"\nID=ubuntu\n";
        assert_eq!(os_version(ubuntu).as_deref(), Some("Ubuntu 26.04 LTS"));
        assert_eq!(
            os_version("NAME=Fedora Linux\nVERSION_ID=43\n").as_deref(),
            Some("Fedora Linux 43")
        );
        assert_eq!(
            os_version("NAME='Arch Linux'\n").as_deref(),
            Some("Arch Linux")
        );
        assert_eq!(
            os_version("PRETTY_NAME=\"\"\nNAME=Debian\n").as_deref(),
            Some("Debian")
        );
        assert_eq!(os_version(""), None);
    }

    #[test]
    fn device_id_hides_the_machine_id() {
        let machine = "0123456789abcdef0123456789abcdef";
        let id = device_id(machine).unwrap();
        assert_eq!(id.len(), 32);
        assert!(!id.contains(machine));
        assert_eq!(
            device_id(&machine.to_ascii_uppercase()),
            Some(id.clone()),
            "case doesn't matter"
        );
        assert_eq!(
            device_id(&format!("{machine}\n")),
            Some(id),
            "nor the newline"
        );
        assert_eq!(device_id("not-a-machine-id"), None);
        assert_eq!(device_id(""), None);
    }

    #[test]
    fn detect_from_files() {
        let dir = std::env::temp_dir().join(format!("porthole-device-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("proc/sys/kernel/hostname", "work-laptop\n");
        write("proc/sys/kernel/osrelease", "6.17.0-6-generic\n");
        write("sys/class/dmi/id/sys_vendor", "LENOVO\n");
        write("sys/class/dmi/id/product_name", "21FV002BUS\n");
        write("sys/class/dmi/id/product_version", "ThinkPad P1 Gen 7\n");
        write("etc/os-release", "PRETTY_NAME=\"Ubuntu 26.04 LTS\"\n");
        write("etc/machine-id", "0123456789abcdef0123456789abcdef\n");

        let device = Device::detect_from(&Sources { root: &dir }, None);
        assert_eq!(device.name, "work-laptop");
        assert_eq!(device.hostname, "work-laptop");
        assert_eq!(device.manufacturer.as_deref(), Some("Lenovo"));
        assert_eq!(device.model.as_deref(), Some("ThinkPad P1 Gen 7"));
        assert_eq!(device.os_name, "Linux");
        assert_eq!(device.os_version.as_deref(), Some("Ubuntu 26.04 LTS"));
        assert_eq!(device.kernel.as_deref(), Some("6.17.0-6-generic"));
        assert_eq!(
            device.device_id,
            device_id("0123456789abcdef0123456789abcdef")
        );

        let named = Device::detect_from(&Sources { root: &dir }, Some("laptop"));
        assert_eq!(named.name, "laptop");
        assert_eq!(named.hostname, "work-laptop");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn detect_with_nothing() {
        let device = Device::detect_from(
            &Sources {
                root: Path::new("/nonexistent/porthole"),
            },
            None,
        );
        assert_eq!(device.name, "linux");
        assert_eq!(device.device_id, None);
        assert_eq!(device.model, None);
    }
}
