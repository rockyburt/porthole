//! The D-Bus providers against fake services on a private `dbus-daemon`: UPower, logind, Mutter's idle
//! monitor, an MPRIS player, NetworkManager and power-profiles-daemon, with the object paths, interfaces
//! and property types the real ones use. One bus stands in for both the system and the session bus.
//!
//! Needs `dbus-daemon` (Ubuntu's `dbus-daemon` package; on CI runners and desktops already).

// Fake services and helpers aren't #[test] functions, so clippy.toml's allowance doesn't reach them.
#![allow(clippy::unwrap_used)]

use porthole_sensors::{
    Provider, Reading, Value, battery::Battery, media::Media, network::Network,
    power_profile::PowerProfile, session::Session,
};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use zbus::{Connection, connection, interface};
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant as OwnedValue, Variant as ZValue};

struct Bus {
    daemon: Child,
    address: String,
}

impl Bus {
    fn start() -> Self {
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon (install the dbus-daemon package)");
        let mut line = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        Self {
            daemon,
            address: line.trim().to_owned(),
        }
    }

    async fn client(&self) -> Connection {
        connection::Builder::address(self.address.as_str())
            .build()
            .await
            .unwrap()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
    }
}

fn path(p: &str) -> OwnedObjectPath {
    ObjectPath::try_from(p).unwrap().into()
}

// UPower.
struct UPower {
    on_battery: bool,
}
#[interface(name = "org.freedesktop.UPower")]
impl UPower {
    #[zbus(property)]
    fn on_battery(&self) -> bool {
        self.on_battery
    }
}
struct Display {
    present: bool,
}
#[interface(name = "org.freedesktop.UPower.Device")]
impl Display {
    #[zbus(property)]
    fn is_present(&self) -> bool {
        self.present
    }
    #[zbus(property, name = "Type")]
    fn kind(&self) -> u32 {
        2
    }
    #[zbus(property)]
    fn percentage(&self) -> f64 {
        81.6
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        2
    }
    #[zbus(property)]
    fn time_to_empty(&self) -> i64 {
        7200
    }
    #[zbus(property)]
    fn time_to_full(&self) -> i64 {
        0
    }
}

// logind and GNOME.
struct User;
#[interface(name = "org.freedesktop.login1.User")]
impl User {
    #[zbus(property)]
    fn display(&self) -> (String, OwnedObjectPath) {
        ("2".into(), path("/org/freedesktop/login1/session/_32"))
    }
}
struct LoginSession {
    locked: bool,
}
#[interface(name = "org.freedesktop.login1.Session")]
impl LoginSession {
    #[zbus(property)]
    fn locked_hint(&self) -> bool {
        self.locked
    }
    #[zbus(property)]
    fn idle_hint(&self) -> bool {
        false
    }
}
struct IdleMonitor {
    idle_ms: u64,
}
#[interface(name = "org.gnome.Mutter.IdleMonitor")]
impl IdleMonitor {
    fn get_idletime(&self) -> u64 {
        self.idle_ms
    }
}

// An MPRIS player.
struct Root;
#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property)]
    fn identity(&self) -> String {
        "Spotify".into()
    }
}
struct Player;
#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    fn playback_status(&self) -> String {
        "Playing".into()
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        HashMap::from([
            (
                "xesam:title".into(),
                OwnedValue::try_from(ZValue::from("Sloop John B")).unwrap(),
            ),
            (
                "xesam:artist".into(),
                OwnedValue::try_from(ZValue::from(vec!["The Beach Boys"])).unwrap(),
            ),
        ])
    }
}

// NetworkManager: Ethernet primary, Wi-Fi also up.
struct Nm;
#[interface(name = "org.freedesktop.NetworkManager")]
impl Nm {
    #[zbus(property)]
    fn active_connections(&self) -> Vec<OwnedObjectPath> {
        vec![path("/nm/active/1"), path("/nm/active/2")]
    }
    #[zbus(property)]
    fn primary_connection(&self) -> OwnedObjectPath {
        path("/nm/active/1")
    }
    #[zbus(property)]
    fn primary_connection_type(&self) -> String {
        "802-3-ethernet".into()
    }
    #[zbus(property)]
    fn devices(&self) -> Vec<OwnedObjectPath> {
        vec![path("/nm/dev/eth"), path("/nm/dev/wlan")]
    }
}
struct Active {
    kind: &'static str,
    device: &'static str,
}
#[interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
impl Active {
    #[zbus(property, name = "Type")]
    fn kind(&self) -> String {
        self.kind.into()
    }
    #[zbus(property)]
    fn devices(&self) -> Vec<OwnedObjectPath> {
        vec![path(self.device)]
    }
    #[zbus(property)]
    fn ip4_config(&self) -> OwnedObjectPath {
        path("/nm/ip4/1")
    }
}
struct Ip4;
#[interface(name = "org.freedesktop.NetworkManager.IP4Config")]
impl Ip4 {
    #[zbus(property)]
    fn address_data(&self) -> Vec<HashMap<String, OwnedValue>> {
        vec![HashMap::from([
            (
                "address".into(),
                OwnedValue::try_from(ZValue::from("192.168.1.42")).unwrap(),
            ),
            ("prefix".into(), OwnedValue::from(24u32)),
        ])]
    }
}
struct Wireless;
#[interface(name = "org.freedesktop.NetworkManager.Device.Wireless")]
impl Wireless {
    #[zbus(property)]
    fn active_access_point(&self) -> OwnedObjectPath {
        path("/nm/ap/1")
    }
}
struct AccessPoint;
#[interface(name = "org.freedesktop.NetworkManager.AccessPoint")]
impl AccessPoint {
    #[zbus(property)]
    fn ssid(&self) -> Vec<u8> {
        b"Home Wi-Fi".to_vec()
    }
    #[zbus(property)]
    fn strength(&self) -> u8 {
        71
    }
    #[zbus(property)]
    fn hw_address(&self) -> String {
        "AA:BB:CC:DD:EE:FF".into()
    }
}

struct Profiles;
#[interface(name = "org.freedesktop.UPower.PowerProfiles")]
impl Profiles {
    #[zbus(property)]
    fn active_profile(&self) -> String {
        "balanced".into()
    }
}

fn state(readings: &[Reading], id: &str) -> Option<Value> {
    readings
        .iter()
        .find(|r| r.spec.unique_id == id)
        .map(|r| r.state.clone())
}

fn ids(readings: &[Reading]) -> Vec<&'static str> {
    readings.iter().map(|r| r.spec.unique_id).collect()
}

#[tokio::test]
async fn providers_read_the_services() {
    let bus = Bus::start();
    let _services = connection::Builder::address(bus.address.as_str())
        .name("org.freedesktop.UPower")
        .name("org.freedesktop.UPower.PowerProfiles")
        .name("org.freedesktop.login1")
        .name("org.gnome.Mutter.IdleMonitor")
        .name("org.freedesktop.NetworkManager")
        .serve_at("/org/freedesktop/UPower", UPower { on_battery: true })
        .serve_at(
            "/org/freedesktop/UPower/devices/DisplayDevice",
            Display { present: true },
        )
        .serve_at("/org/freedesktop/UPower/PowerProfiles", Profiles)
        .serve_at("/org/freedesktop/login1/user/self", User)
        .serve_at(
            "/org/freedesktop/login1/session/_32",
            LoginSession { locked: false },
        )
        .serve_at(
            "/org/gnome/Mutter/IdleMonitor/Core",
            IdleMonitor { idle_ms: 12_000 },
        )
        .serve_at("/org/freedesktop/NetworkManager", Nm)
        .serve_at(
            "/nm/active/1",
            Active {
                kind: "802-3-ethernet",
                device: "/nm/dev/eth",
            },
        )
        .serve_at(
            "/nm/active/2",
            Active {
                kind: "802-11-wireless",
                device: "/nm/dev/wlan",
            },
        )
        .serve_at("/nm/ip4/1", Ip4)
        .serve_at("/nm/dev/wlan", Wireless)
        .serve_at("/nm/ap/1", AccessPoint)
        .build()
        .await
        .unwrap();
    let _player = connection::Builder::address(bus.address.as_str())
        .name("org.mpris.MediaPlayer2.spotify")
        .serve_at("/org/mpris/MediaPlayer2", Root)
        .serve_at("/org/mpris/MediaPlayer2", Player)
        .build()
        .await
        .unwrap();
    let conn = bus.client().await;

    let battery = Battery::new(Some(conn.clone())).read().await;
    assert_eq!(ids(&battery), ["battery_level", "battery_state", "charger"]);
    assert_eq!(state(&battery, "battery_level"), Some(Value::Int(82)));
    assert_eq!(
        battery[0].attributes.get("time_to_empty"),
        Some(&serde_json::json!(7200))
    );
    assert!(
        battery[0].attributes.get("time_to_full").is_none(),
        "0 means not charging"
    );
    assert_eq!(
        state(&battery, "battery_state"),
        Some(Value::text("discharging"))
    );
    assert_eq!(state(&battery, "charger"), Some(Value::Bool(false)));

    let session = Session::new(
        Some(conn.clone()),
        Some(conn.clone()),
        Duration::from_secs(300),
    )
    .read()
    .await;
    assert_eq!(state(&session, "screen_locked"), Some(Value::Bool(false)));
    assert_eq!(state(&session, "active"), Some(Value::Bool(true)));
    assert_eq!(
        session[1].attributes.get("idle_seconds"),
        Some(&serde_json::json!(12))
    );
    let strict = Session::new(
        Some(conn.clone()),
        Some(conn.clone()),
        Duration::from_secs(10),
    )
    .read()
    .await;
    assert_eq!(
        state(&strict, "active"),
        Some(Value::Bool(false)),
        "idle 12 s, more than 10 s"
    );

    let network = Network::new(Some(conn.clone())).read().await;
    assert_eq!(
        state(&network, "connection_type"),
        Some(Value::text("ethernet"))
    );
    assert_eq!(
        state(&network, "ip_address"),
        Some(Value::text("192.168.1.42"))
    );
    assert_eq!(
        state(&network, "wifi_ssid"),
        Some(Value::text("Home Wi-Fi"))
    );
    assert_eq!(state(&network, "wifi_signal"), Some(Value::Int(71)));
    assert_eq!(
        state(&network, "wifi_bssid"),
        Some(Value::text("AA:BB:CC:DD:EE:FF"))
    );

    let media = Media::new(Some(conn.clone())).read().await;
    assert_eq!(state(&media, "media"), Some(Value::text("playing")));
    assert_eq!(
        media[0].attributes.get("title"),
        Some(&serde_json::json!("Sloop John B"))
    );
    assert_eq!(
        media[0].attributes.get("artist"),
        Some(&serde_json::json!("The Beach Boys"))
    );
    assert_eq!(
        media[0].attributes.get("player"),
        Some(&serde_json::json!("Spotify"))
    );

    let profile = PowerProfile::new(Some(conn.clone())).read().await;
    assert_eq!(
        state(&profile, "power_profile"),
        Some(Value::text("balanced"))
    );
}

#[tokio::test]
async fn missing_services_mean_no_sensors() {
    let bus = Bus::start();
    let conn = bus.client().await;
    assert!(Battery::new(Some(conn.clone())).read().await.is_empty());
    assert!(Network::new(Some(conn.clone())).read().await.is_empty());
    assert!(
        PowerProfile::new(Some(conn.clone()))
            .read()
            .await
            .is_empty()
    );
    assert!(
        Session::new(
            Some(conn.clone()),
            Some(conn.clone()),
            Duration::from_secs(300)
        )
        .read()
        .await
        .is_empty()
    );
    assert_eq!(
        state(&Media::new(Some(conn.clone())).read().await, "media"),
        Some(Value::text("idle"))
    );
    // No bus at all (a server with no session bus).
    assert!(Battery::new(None).read().await.is_empty());
    assert!(Media::new(None).read().await.is_empty());
}

#[tokio::test]
async fn a_desktop_has_no_battery() {
    let bus = Bus::start();
    let _upower = connection::Builder::address(bus.address.as_str())
        .name("org.freedesktop.UPower")
        .serve_at("/org/freedesktop/UPower", UPower { on_battery: false })
        .serve_at(
            "/org/freedesktop/UPower/devices/DisplayDevice",
            Display { present: false },
        )
        .build()
        .await
        .unwrap();
    assert!(
        Battery::new(Some(bus.client().await))
            .read()
            .await
            .is_empty()
    );
}
