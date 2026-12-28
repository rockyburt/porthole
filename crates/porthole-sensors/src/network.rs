//! The network, from NetworkManager (system bus): the primary connection's type, the Wi-Fi network (any
//! active Wi-Fi connection, so it's there under a VPN too), its signal, and the IPv4 address. Not a
//! location: only phones count for presence.

use crate::bus::{object, prop};
use crate::{BUSY, Provider, Reading, Reads, Spec, Value};
use std::collections::HashMap;
use zbus::Connection;
use zbus::{OwnedObjectPath, OwnedVariant as OwnedValue};

pub const CONNECTION: Spec = Spec::sensor("connection_type", "Connection", "mdi:lan-connect");
pub const SSID: Spec = Spec::sensor("wifi_ssid", "Wi-Fi network", "mdi:wifi");
pub const SIGNAL: Spec = Spec::sensor("wifi_signal", "Wi-Fi signal", "mdi:wifi-strength-3")
    .unit("%")
    .measurement()
    .every(BUSY);
pub const BSSID: Spec =
    Spec::sensor("wifi_bssid", "Wi-Fi access point", "mdi:access-point").diagnostic();
pub const IP: Spec = Spec::sensor("ip_address", "IP address", "mdi:ip-network").diagnostic();

const NM: &str = "org.freedesktop.NetworkManager";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const NOT_CONNECTED: &str = "not connected";

/// NetworkManager's connection type as a word.
pub fn connection_word(kind: &str) -> &str {
    match kind {
        "802-11-wireless" => "wifi",
        "802-3-ethernet" => "ethernet",
        "vpn" | "wireguard" => "vpn",
        "gsm" | "cdma" => "mobile",
        "bluetooth" => "bluetooth",
        "" => "none",
        other => other,
    }
}

/// An SSID's bytes as text (they're usually UTF-8; anything else shows lossily).
pub fn ssid(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub struct Network {
    conn: Option<Connection>,
}

impl Network {
    pub fn new(system: Option<Connection>) -> Self {
        Self { conn: system }
    }
}

impl Provider for Network {
    fn name(&self) -> &'static str {
        "networkmanager"
    }

    fn read(&mut self) -> Reads<'_> {
        Box::pin(async move {
            let Some(conn) = &self.conn else {
                return Vec::new();
            };
            let root = "/org/freedesktop/NetworkManager";
            // No NetworkManager: no network sensors.
            let Some(actives) =
                prop::<Vec<OwnedObjectPath>>(conn, NM, root, NM, "ActiveConnections").await
            else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let primary_kind: String = prop(conn, NM, root, NM, "PrimaryConnectionType")
                .await
                .unwrap_or_default();
            out.push(Reading::new(
                CONNECTION,
                Value::text(connection_word(&primary_kind)),
            ));

            if let Some(primary) = object(conn, NM, root, NM, "PrimaryConnection").await
                && let Some(ip4) = object(conn, NM, &primary, ACTIVE, "Ip4Config").await
            {
                let data: Vec<HashMap<String, OwnedValue>> = prop(
                    conn,
                    NM,
                    &ip4,
                    "org.freedesktop.NetworkManager.IP4Config",
                    "AddressData",
                )
                .await
                .unwrap_or_default();
                let address = data
                    .first()
                    .and_then(|d| d.get("address"))
                    .and_then(|v| String::try_from(v.clone()).ok());
                out.push(Reading::new(IP, address.map_or(Value::None, Value::Text)));
            }

            let mut wifi = None;
            for active in &actives {
                let kind: String = prop(conn, NM, active.as_str(), ACTIVE, "Type")
                    .await
                    .unwrap_or_default();
                if kind != "802-11-wireless" {
                    continue;
                }
                let devices: Vec<OwnedObjectPath> =
                    prop(conn, NM, active.as_str(), ACTIVE, "Devices")
                        .await
                        .unwrap_or_default();
                for device in devices {
                    let Some(ap) = object(
                        conn,
                        NM,
                        device.as_str(),
                        "org.freedesktop.NetworkManager.Device.Wireless",
                        "ActiveAccessPoint",
                    )
                    .await
                    else {
                        continue;
                    };
                    let iface = "org.freedesktop.NetworkManager.AccessPoint";
                    let name: Vec<u8> =
                        prop(conn, NM, &ap, iface, "Ssid").await.unwrap_or_default();
                    let strength: Option<u8> = prop(conn, NM, &ap, iface, "Strength").await;
                    let bssid: Option<String> = prop(conn, NM, &ap, iface, "HwAddress").await;
                    wifi = Some((ssid(&name), strength, bssid));
                    break;
                }
                if wifi.is_some() {
                    break;
                }
            }
            match wifi {
                Some((name, strength, bssid)) => {
                    out.push(Reading::new(SSID, Value::Text(name)));
                    out.push(Reading::new(
                        SIGNAL,
                        strength.map_or(Value::None, |s| Value::Int(i64::from(s))),
                    ));
                    out.push(Reading::new(BSSID, bssid.map_or(Value::None, Value::Text)));
                }
                // Only a machine with Wi-Fi hardware gets the Wi-Fi sensors.
                None if has_wifi_device(conn).await => {
                    out.push(Reading::new(SSID, Value::text(NOT_CONNECTED)));
                    out.push(Reading::new(SIGNAL, Value::None));
                    out.push(Reading::new(BSSID, Value::None));
                }
                None => {}
            }
            out
        })
    }
}

async fn has_wifi_device(conn: &Connection) -> bool {
    let devices: Vec<OwnedObjectPath> =
        prop(conn, NM, "/org/freedesktop/NetworkManager", NM, "Devices")
            .await
            .unwrap_or_default();
    for d in devices {
        // NM_DEVICE_TYPE_WIFI is 2.
        if prop::<u32>(
            conn,
            NM,
            d.as_str(),
            "org.freedesktop.NetworkManager.Device",
            "DeviceType",
        )
        .await
            == Some(2)
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(connection_word("802-11-wireless"), "wifi");
        assert_eq!(connection_word("802-3-ethernet"), "ethernet");
        assert_eq!(connection_word("wireguard"), "vpn");
        assert_eq!(connection_word(""), "none");
        assert_eq!(connection_word("loopback"), "loopback");
        assert_eq!(ssid(b"Home Wi-Fi"), "Home Wi-Fi");
        assert_eq!(ssid(&[0x42, 0xff]), "B\u{fffd}");
    }
}
