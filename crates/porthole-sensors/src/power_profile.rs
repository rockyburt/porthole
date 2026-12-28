//! The power profile (`power-saver`, `balanced`, `performance`) from power-profiles-daemon on the system
//! bus: its current name, `org.freedesktop.UPower.PowerProfiles`, else the older `net.hadess.PowerProfiles`.

use crate::bus::prop;
use crate::{Provider, Reading, Reads, Spec, Value};
use zbus::Connection;

pub const PROFILE: Spec = Spec::sensor("power_profile", "Power profile", "mdi:speedometer");

const SERVICES: [(&str, &str); 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
    ),
    ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles"),
];

pub struct PowerProfile {
    conn: Option<Connection>,
}

impl PowerProfile {
    pub fn new(system: Option<Connection>) -> Self {
        Self { conn: system }
    }
}

impl Provider for PowerProfile {
    fn name(&self) -> &'static str {
        "power-profiles"
    }

    fn read(&mut self) -> Reads<'_> {
        Box::pin(async move {
            let Some(conn) = &self.conn else {
                return Vec::new();
            };
            for (name, path) in SERVICES {
                if let Some(profile) = prop::<String>(conn, name, path, name, "ActiveProfile").await
                {
                    return vec![Reading::new(PROFILE, Value::Text(profile))];
                }
            }
            Vec::new()
        })
    }
}
