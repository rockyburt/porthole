//! Porthole's sensors: what this machine reports to Home Assistant.
//!
//! Each [`Provider`] reads one source (UPower, logind, NetworkManager, `/proc`, ...) and returns the
//! [`Reading`]s it has right now, each carrying its sensor's [`Spec`]. A provider whose source isn't on this
//! machine returns nothing, so what gets registered is what the machine has. The agent registers a sensor
//! the first time it's read ([`Reading::register`], `register_sensor`), then sends readings that changed
//! ([`Reading::update`], `update_sensor_states`), no more often than [`Spec::every`].
//!
//! Providers read files through a root directory and D-Bus through connections they're given, so tests run
//! them against fixture directories and fake services on a private bus.

pub mod battery;
pub mod bus;
pub mod devices;
pub mod hwmon;
pub mod media;
pub mod network;
pub mod power_profile;
pub mod session;
pub mod system;
pub mod time;

use serde::Serialize;
use serde_json::{Map, Value as Json, json};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// The two entity kinds `mobile_app` can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Sensor,
    BinarySensor,
}

/// HA's `entity_category`, for sensors that describe the machine rather than what it's doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Diagnostic,
}

/// One sensor, as registered.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Spec {
    #[serde(rename = "type")]
    pub kind: Kind,
    /// Stable for the life of the sensor: HA keys the entity on it. Short snake_case, e.g. `battery_level`.
    pub unique_id: &'static str,
    pub name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_class: Option<&'static str>,
    #[serde(
        rename = "unit_of_measurement",
        skip_serializing_if = "Option::is_none"
    )]
    pub unit: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_class: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_category: Option<Category>,
    /// An `mdi:` icon. Always set: `mobile_app` defaults to a phone.
    pub icon: &'static str,
    /// The least time between two updates sent for it (a value that changes constantly, like CPU use,
    /// would otherwise fill HA's history).
    #[serde(skip)]
    pub every: Duration,
}

/// How often a busy sensor is sent at most.
pub const BUSY: Duration = Duration::from_secs(60);

impl Spec {
    /// A sensor sent as soon as it changes.
    pub const fn sensor(unique_id: &'static str, name: &'static str, icon: &'static str) -> Self {
        Self {
            kind: Kind::Sensor,
            unique_id,
            name,
            device_class: None,
            unit: None,
            state_class: None,
            entity_category: None,
            icon,
            every: Duration::ZERO,
        }
    }

    pub const fn binary(unique_id: &'static str, name: &'static str, icon: &'static str) -> Self {
        Self {
            kind: Kind::BinarySensor,
            ..Self::sensor(unique_id, name, icon)
        }
    }

    pub const fn class(mut self, device_class: &'static str) -> Self {
        self.device_class = Some(device_class);
        self
    }

    pub const fn unit(mut self, unit: &'static str) -> Self {
        self.unit = Some(unit);
        self
    }

    /// A measurement (HA keeps long-term statistics for it). Only for `sensor`s, as HA requires.
    pub const fn measurement(mut self) -> Self {
        self.state_class = Some("measurement");
        self
    }

    pub const fn diagnostic(mut self) -> Self {
        self.entity_category = Some(Category::Diagnostic);
        self
    }

    pub const fn every(mut self, every: Duration) -> Self {
        self.every = every;
        self
    }
}

/// A sensor's state.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    /// Known to exist but not readable right now: HA shows `unknown`.
    None,
}

impl Value {
    /// A float rounded to `places` decimals, so tiny wobbles don't count as changes.
    pub fn rounded(value: f64, places: i32) -> Self {
        let scale = 10f64.powi(places);
        Self::Float((value * scale).round() / scale)
    }

    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bool(true) => f.write_str("on"),
            Self::Bool(false) => f.write_str("off"),
            Self::Int(n) => write!(f, "{n}"),
            Self::Float(x) => write!(f, "{x}"),
            Self::Text(s) => f.write_str(s),
            Self::None => f.write_str("unknown"),
        }
    }
}

/// A sensor's current state, with its spec.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub spec: Spec,
    pub state: Value,
    pub attributes: Map<String, Json>,
}

impl Reading {
    pub fn new(spec: Spec, state: Value) -> Self {
        Self {
            spec,
            state,
            attributes: Map::new(),
        }
    }

    pub fn with(mut self, key: &str, value: impl Into<Json>) -> Self {
        self.attributes.insert(key.to_owned(), value.into());
        self
    }

    /// The `register_sensor` payload: the spec, the state and the attributes.
    pub fn register(&self) -> Json {
        let mut body = serde_json::to_value(self.spec).unwrap_or_else(|_| json!({}));
        body["state"] = serde_json::to_value(&self.state).unwrap_or(Json::Null);
        body["attributes"] = Json::Object(self.attributes.clone());
        body
    }

    /// One entry of `update_sensor_states`.
    pub fn update(&self) -> Json {
        json!({
            "type": self.spec.kind,
            "unique_id": self.spec.unique_id,
            "state": self.state,
            "attributes": self.attributes,
            "icon": self.spec.icon,
        })
    }
}

pub type Reads<'a> = Pin<Box<dyn Future<Output = Vec<Reading>> + Send + 'a>>;

/// A source of sensors.
pub trait Provider: Send {
    /// A short name for logs, e.g. `upower`.
    fn name(&self) -> &'static str;
    /// The readings it has now; nothing when its source isn't on this machine.
    fn read(&mut self) -> Reads<'_>;
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVEL: Spec = Spec::sensor("battery_level", "Battery level", "mdi:battery")
        .class("battery")
        .unit("%")
        .measurement();

    #[test]
    fn register_payload() {
        let reading = Reading::new(LEVEL, Value::Int(80)).with("time_to_empty", 3600);
        assert_eq!(
            reading.register(),
            json!({
                "type": "sensor",
                "unique_id": "battery_level",
                "name": "Battery level",
                "device_class": "battery",
                "unit_of_measurement": "%",
                "state_class": "measurement",
                "icon": "mdi:battery",
                "state": 80,
                "attributes": {"time_to_empty": 3600},
            })
        );
    }

    #[test]
    fn update_payload() {
        let locked = Spec::binary("screen_locked", "Screen locked", "mdi:lock");
        assert_eq!(
            Reading::new(locked, Value::Bool(true)).update(),
            json!({"type": "binary_sensor", "unique_id": "screen_locked", "state": true,
                   "attributes": {}, "icon": "mdi:lock"})
        );
        let kernel = Spec::sensor("kernel", "Kernel", "mdi:linux").diagnostic();
        let r = Reading::new(kernel, Value::text("6.17.0"));
        assert_eq!(r.update()["state"], "6.17.0");
        assert_eq!(r.register()["entity_category"], "diagnostic");
        assert_eq!(
            Reading::new(kernel, Value::None).update()["state"],
            Json::Null
        );
    }

    #[test]
    fn values() {
        assert_eq!(Value::rounded(12.3456, 1), Value::Float(12.3));
        assert_eq!(Value::Bool(true).to_string(), "on");
        assert_eq!(Value::None.to_string(), "unknown");
        assert_eq!(LEVEL.every, Duration::ZERO);
        assert_eq!(LEVEL.every(BUSY).every, BUSY);
    }
}
