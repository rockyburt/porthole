//! The agent's sensors: every provider read each [`TICK`], new sensors registered, changes sent.
//!
//! - A sensor is registered the first time it's read in a connection (`register_sensor` updates a sensor HA
//!   already has, so names and icons stay current). `disabled` in `config.toml` keeps one out entirely.
//! - A reading is sent when it changed and its [`Spec::every`](porthole_sensors::Spec) has passed since it
//!   was last sent, and every sensor is sent again every [`REFRESH`] whatever it does.
//! - HA's answers steer it: a sensor turned off in HA isn't sent again; one HA doesn't know is registered
//!   again on the next tick.
//! - `power_state` is the agent's own: `on`, then `suspended` or `off` just before sleep or shutdown.

use porthole_core::config::Config;
use porthole_core::ha::HaError;
use porthole_core::ha::mobile_app::{HaConfig, SensorAnswer, Webhook};
use porthole_sensors::{
    Provider, Reading, Value, battery::Battery, devices::Devices, hwmon::Hwmon, media::Media,
    network::Network, power_profile::PowerProfile, session, session::Session, system::System,
};
use serde_json::{Map, Value as Json};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// How often the providers are read.
pub const TICK: Duration = Duration::from_secs(10);
/// How often every sensor is sent again, changed or not.
pub const REFRESH: Duration = Duration::from_secs(15 * 60);

struct Sent {
    state: Value,
    attributes: Map<String, Json>,
    at: Instant,
}

pub struct Sensors {
    providers: Vec<Box<dyn Provider>>,
    pub system_bus: Option<zbus::Connection>,
    config_disabled: HashSet<String>,
    /// Turned off in HA.
    ha_disabled: HashSet<String>,
    registered: HashSet<&'static str>,
    sent: HashMap<&'static str, Sent>,
    pub power: &'static str,
    /// The last round's readings, for the agent's D-Bus `Sensors`.
    pub last: Vec<Reading>,
}

/// Whether a reading should go now.
pub fn due(
    reading: &Reading,
    last: Option<(&Value, &Map<String, Json>, Instant)>,
    now: Instant,
) -> bool {
    let Some((state, attributes, at)) = last else {
        return true;
    };
    let since = now.saturating_duration_since(at);
    if since >= REFRESH {
        return true;
    }
    let changed = *state != reading.state || *attributes != reading.attributes;
    changed && since >= reading.spec.every
}

impl Sensors {
    /// The providers, on whichever buses this machine has.
    pub async fn new(config: &Config) -> Self {
        let system_bus = zbus::Connection::system().await.ok();
        let session_bus = zbus::Connection::session().await.ok();
        let idle_after = Duration::from_secs(config.sensors.idle_after);
        let providers: Vec<Box<dyn Provider>> = vec![
            Box::new(System::new()),
            Box::new(Hwmon::new()),
            Box::new(Battery::new(system_bus.clone())),
            Box::new(Session::new(
                system_bus.clone(),
                session_bus.clone(),
                idle_after,
            )),
            Box::new(Network::new(system_bus.clone())),
            Box::new(Devices::new()),
            Box::new(Media::new(session_bus.clone())),
            Box::new(PowerProfile::new(system_bus.clone())),
        ];
        debug!(
            system_bus = system_bus.is_some(),
            session_bus = session_bus.is_some(),
            "sensor buses"
        );
        Self {
            providers,
            system_bus,
            config_disabled: config.sensors.disabled.iter().cloned().collect(),
            ha_disabled: HashSet::new(),
            registered: HashSet::new(),
            sent: HashMap::new(),
            power: "on",
            last: Vec::new(),
        }
    }

    /// Given providers, no buses (tests).
    #[cfg(test)]
    pub fn with(providers: Vec<Box<dyn Provider>>, disabled: &[String]) -> Self {
        Self {
            providers,
            system_bus: None,
            config_disabled: disabled.iter().cloned().collect(),
            ha_disabled: HashSet::new(),
            registered: HashSet::new(),
            sent: HashMap::new(),
            power: "on",
            last: Vec::new(),
        }
    }

    /// A new connection: register everything again, send everything again; HA's disabled list.
    pub fn reset(&mut self, ha: &HaConfig) {
        self.registered.clear();
        self.sent.clear();
        self.ha_disabled = ha
            .entities
            .iter()
            .filter(|(_, e)| e.disabled)
            .map(|(id, _)| id.clone())
            .collect();
    }

    /// Every provider's readings, plus `power_state`; disabled ones left out.
    pub async fn read(&mut self) -> Vec<Reading> {
        let mut out = vec![Reading::new(session::POWER, Value::text(self.power))];
        for provider in &mut self.providers {
            out.extend(provider.read().await);
        }
        if self.power != "on"
            && let Some(active) = out
                .iter_mut()
                .find(|r| r.spec.unique_id == session::ACTIVE.unique_id)
        {
            // Nobody's at a sleeping machine, whatever the idle time says.
            active.state = Value::Bool(false);
        }
        out.retain(|r| {
            !self.config_disabled.contains(r.spec.unique_id)
                && !self.ha_disabled.contains(r.spec.unique_id)
        });
        out
    }

    /// Reads, registers what's new and sends what's due. Returns how many states were sent.
    pub async fn sync(
        &mut self,
        http: &reqwest::Client,
        base: &str,
        webhook: &Webhook,
    ) -> Result<usize, HaError> {
        let readings = self.read().await;
        self.last = readings.clone();
        let new: Vec<&Reading> = readings
            .iter()
            .filter(|r| !self.registered.contains(r.spec.unique_id))
            .collect();
        for r in new {
            match webhook.register_sensor(http, base, &r.register()).await {
                Ok(()) => {
                    self.registered.insert(r.spec.unique_id);
                    // register_sensor carried the state.
                    self.sent.insert(
                        r.spec.unique_id,
                        Sent {
                            state: r.state.clone(),
                            attributes: r.attributes.clone(),
                            at: Instant::now(),
                        },
                    );
                    info!(sensor = r.spec.unique_id, "registered");
                }
                Err(e @ (HaError::Gone | HaError::Http(_))) => return Err(e),
                Err(e) => warn!(sensor = r.spec.unique_id, "{e}"),
            }
        }
        let now = Instant::now();
        let batch: Vec<&Reading> = readings
            .iter()
            .filter(|r| self.registered.contains(r.spec.unique_id))
            .filter(|r| {
                due(
                    r,
                    self.sent
                        .get(r.spec.unique_id)
                        .map(|s| (&s.state, &s.attributes, s.at)),
                    now,
                )
            })
            .collect();
        if batch.is_empty() {
            return Ok(0);
        }
        let states: Vec<Json> = batch.iter().map(|r| r.update()).collect();
        let answers = webhook.update_sensor_states(http, base, &states).await?;
        for r in &batch {
            match answers.get(r.spec.unique_id) {
                Some(SensorAnswer::Updated) | None => {
                    self.sent.insert(
                        r.spec.unique_id,
                        Sent {
                            state: r.state.clone(),
                            attributes: r.attributes.clone(),
                            at: now,
                        },
                    );
                }
                Some(SensorAnswer::Disabled) => {
                    info!(
                        sensor = r.spec.unique_id,
                        "turned off in Home Assistant; not sending it"
                    );
                    self.ha_disabled.insert(r.spec.unique_id.to_owned());
                }
                Some(SensorAnswer::NotRegistered) => {
                    self.registered.remove(r.spec.unique_id);
                }
                Some(SensorAnswer::Refused(why)) => {
                    warn!(sensor = r.spec.unique_id, "refused: {why}")
                }
            }
        }
        Ok(batch.len())
    }
}

/// `porthole sensors`: each sensor this machine has, read twice a second apart (CPU use needs two).
pub async fn list(config: &Config) -> String {
    let mut sensors = Sensors::new(config).await;
    let _ = sensors.read().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let readings = sensors.read().await;
    render(&readings, &config.sensors.disabled)
}

pub fn render(readings: &[Reading], disabled: &[String]) -> String {
    let mut out = String::new();
    let width = readings
        .iter()
        .map(|r| r.spec.unique_id.len())
        .max()
        .unwrap_or(0);
    for r in readings {
        let unit = r.spec.unit.map(|u| format!(" {u}")).unwrap_or_default();
        let attrs = if r.attributes.is_empty() {
            String::new()
        } else {
            let parts: Vec<String> = r
                .attributes
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{k}={}",
                        v.as_str().map_or_else(|| v.to_string(), str::to_owned)
                    )
                })
                .collect();
            format!("  ({})", parts.join(", "))
        };
        out.push_str(&format!(
            "{:<width$}  {}{unit}{attrs}\n",
            r.spec.unique_id,
            r.state,
            width = width
        ));
    }
    if !disabled.is_empty() {
        out.push_str(&format!(
            "Disabled in config.toml: {}\n",
            disabled.join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json as Body, Router};
    use porthole_sensors::{BUSY, Reads, system};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// Readings set by the test.
    struct Scripted(Arc<Mutex<Vec<Reading>>>);
    impl Provider for Scripted {
        fn name(&self) -> &'static str {
            "scripted"
        }
        fn read(&mut self) -> Reads<'_> {
            let out = self.0.lock().unwrap().clone();
            Box::pin(async move { out })
        }
    }

    /// A webhook that records what it's sent; "kernel" is disabled in HA, "forgotten" ids aren't known.
    #[derive(Default)]
    struct Hook {
        registered: Vec<String>,
        updates: Vec<Json>,
        forgotten: Vec<String>,
    }

    async fn webhook(State(hook): State<Arc<Mutex<Hook>>>, Body(body): Body<Json>) -> Body<Json> {
        let mut hook = hook.lock().unwrap();
        match body["type"].as_str() {
            Some("register_sensor") => {
                let id = body["data"]["unique_id"].as_str().unwrap().to_owned();
                hook.forgotten.retain(|f| *f != id);
                hook.registered.push(id);
                Body(json!({"success": true}))
            }
            Some("update_sensor_states") => {
                let mut out = serde_json::Map::new();
                for item in body["data"].as_array().unwrap() {
                    let id = item["unique_id"].as_str().unwrap().to_owned();
                    hook.updates.push(item.clone());
                    let verdict = if hook.forgotten.contains(&id) {
                        json!({"success": false, "error": {"code": "not_registered", "message": "no"}})
                    } else if id == "kernel" {
                        json!({"success": true, "is_disabled": true})
                    } else {
                        json!({"success": true})
                    };
                    out.insert(id, verdict);
                }
                Body(Json::Object(out))
            }
            _ => Body(json!({})),
        }
    }

    #[tokio::test]
    async fn sync_follows_home_assistant() {
        let hook = Arc::new(Mutex::new(Hook::default()));
        let app = Router::new()
            .route("/api/webhook/w", post(webhook))
            .with_state(hook.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = porthole_core::ha::http_client().unwrap();
        let webhook = Webhook {
            webhook_id: "w".into(),
            secret: None,
        };

        let readings = Arc::new(Mutex::new(vec![
            Reading::new(session::LOCKED, Value::Bool(false)),
            Reading::new(system::KERNEL, Value::text("6.17")),
            Reading::new(system::DISTRO, Value::text("Ubuntu")),
        ]));
        let mut sensors = Sensors::with(
            vec![Box::new(Scripted(readings.clone()))],
            &["distribution".into()],
        );

        // First round: everything registered (with its state), nothing else to send.
        assert_eq!(sensors.sync(&http, &base, &webhook).await.unwrap(), 0);
        assert_eq!(
            hook.lock().unwrap().registered,
            ["power_state", "screen_locked", "kernel"],
            "config's disabled left out"
        );

        // A change goes out; an unchanged sensor doesn't.
        readings.lock().unwrap()[0].state = Value::Bool(true);
        assert_eq!(sensors.sync(&http, &base, &webhook).await.unwrap(), 1);
        assert_eq!(hook.lock().unwrap().updates.last().unwrap()["state"], true);
        assert_eq!(sensors.sync(&http, &base, &webhook).await.unwrap(), 0);

        // Disabled in HA: told once, then never sent.
        readings.lock().unwrap()[1].state = Value::text("6.18");
        assert_eq!(sensors.sync(&http, &base, &webhook).await.unwrap(), 1);
        readings.lock().unwrap()[1].state = Value::text("6.19");
        assert_eq!(sensors.sync(&http, &base, &webhook).await.unwrap(), 0);

        // Forgotten by HA: registered again on the next round.
        hook.lock().unwrap().forgotten.push("screen_locked".into());
        readings.lock().unwrap()[0].state = Value::Bool(false);
        assert_eq!(sensors.sync(&http, &base, &webhook).await.unwrap(), 1);
        sensors.sync(&http, &base, &webhook).await.unwrap();
        assert_eq!(
            hook.lock().unwrap().registered.last().unwrap(),
            "screen_locked"
        );

        // Asleep: power_state and active.
        sensors.power = "suspended";
        readings
            .lock()
            .unwrap()
            .push(Reading::new(session::ACTIVE, Value::Bool(true)));
        let now = sensors.read().await;
        let get = |id: &str| {
            now.iter()
                .find(|r| r.spec.unique_id == id)
                .unwrap()
                .state
                .clone()
        };
        assert_eq!(get("power_state"), Value::text("suspended"));
        assert_eq!(get("active"), Value::Bool(false));
    }

    #[test]
    fn what_is_due() {
        let now = Instant::now();
        let none = Map::new();
        let locked = Reading::new(session::LOCKED, Value::Bool(true));
        assert!(due(&locked, None, now), "never sent");
        let just = now - Duration::from_secs(1);
        assert!(
            due(&locked, Some((&Value::Bool(false), &none, just)), now),
            "changed, no wait"
        );
        assert!(
            !due(&locked, Some((&Value::Bool(true), &none, just)), now),
            "unchanged"
        );
        let stale = now - REFRESH;
        assert!(
            due(&locked, Some((&Value::Bool(true), &none, stale)), now),
            "refreshed"
        );

        let cpu = Reading::new(system::CPU, Value::Float(40.0));
        assert!(
            !due(
                &cpu,
                Some((&Value::Float(5.0), &none, now - Duration::from_secs(20))),
                now
            ),
            "busy waits"
        );
        assert!(due(
            &cpu,
            Some((&Value::Float(5.0), &none, now - BUSY)),
            now
        ));

        let media =
            Reading::new(porthole_sensors::media::MEDIA, Value::text("playing")).with("title", "B");
        let mut old = Map::new();
        old.insert("title".into(), Json::from("A"));
        assert!(
            due(&media, Some((&Value::text("playing"), &old, just)), now),
            "attributes count"
        );
    }

    #[test]
    fn renders() {
        let rs = [
            Reading::new(system::CPU, Value::Float(4.2)),
            Reading::new(session::LOCKED, Value::Bool(false)),
            Reading::new(porthole_sensors::media::MEDIA, Value::text("playing"))
                .with("title", "Sloop John B"),
        ];
        assert_eq!(
            render(&rs, &["wifi_bssid".into()]),
            "cpu_usage      4.2 %\nscreen_locked  off\nmedia          playing  (title=Sloop John B)\nDisabled in config.toml: wifi_bssid\n"
        );
    }
}
