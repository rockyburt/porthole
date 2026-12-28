//! The battery and the charger, from UPower (system bus): its DisplayDevice (the combined battery) and
//! `OnBattery`. A desktop has no battery, so it gets neither sensor.

use crate::bus::prop;
use crate::{Provider, Reading, Reads, Spec, Value};
use zbus::Connection;

pub const LEVEL: Spec = Spec::sensor("battery_level", "Battery level", "mdi:battery")
    .class("battery")
    .unit("%")
    .measurement();
pub const STATE: Spec = Spec::sensor("battery_state", "Battery state", "mdi:battery-charging");
pub const CHARGER: Spec = Spec::binary("charger", "Charger", "mdi:power-plug").class("plug");

const DEST: &str = "org.freedesktop.UPower";
const DISPLAY: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const DEVICE: &str = "org.freedesktop.UPower.Device";

/// UPower's `State` as a word.
pub fn state_name(state: u32) -> &'static str {
    match state {
        1 => "charging",
        2 => "discharging",
        3 => "empty",
        4 => "full",
        5 => "not charging",
        6 => "discharging",
        _ => "unknown",
    }
}

pub struct Battery {
    conn: Option<Connection>,
}

impl Battery {
    /// On the system bus, when there is one.
    pub fn new(system: Option<Connection>) -> Self {
        Self { conn: system }
    }
}

impl Provider for Battery {
    fn name(&self) -> &'static str {
        "upower"
    }

    fn read(&mut self) -> Reads<'_> {
        Box::pin(async move {
            let Some(conn) = &self.conn else {
                return Vec::new();
            };
            let present: bool = prop(conn, DEST, DISPLAY, DEVICE, "IsPresent")
                .await
                .unwrap_or(false);
            // Type 2 is a battery (UPower's DisplayDevice is a battery or nothing).
            let kind: u32 = prop(conn, DEST, DISPLAY, DEVICE, "Type").await.unwrap_or(0);
            if !present || kind != 2 {
                return Vec::new();
            }
            let mut out = Vec::new();
            if let Some(pct) = prop::<f64>(conn, DEST, DISPLAY, DEVICE, "Percentage").await {
                let mut level = Reading::new(LEVEL, Value::Int(pct.round() as i64));
                for (attr, prop_name) in [
                    ("time_to_empty", "TimeToEmpty"),
                    ("time_to_full", "TimeToFull"),
                ] {
                    if let Some(secs) = prop::<i64>(conn, DEST, DISPLAY, DEVICE, prop_name).await
                        && secs > 0
                    {
                        level = level.with(attr, secs);
                    }
                }
                out.push(level);
            }
            if let Some(state) = prop::<u32>(conn, DEST, DISPLAY, DEVICE, "State").await {
                out.push(Reading::new(STATE, Value::text(state_name(state))));
            }
            if let Some(on_battery) =
                prop::<bool>(conn, DEST, "/org/freedesktop/UPower", DEST, "OnBattery").await
            {
                out.push(Reading::new(CHARGER, Value::Bool(!on_battery)));
            }
            out
        })
    }
}
