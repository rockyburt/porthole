//! `mobile_app`: registering this machine as a device, and its webhook.
//!
//! - [`register`] posts to `/api/mobile_app/registrations` with an access token. HA answers 201 with the
//!   webhook id and, as Porthole asks for encryption, the secret. Both are credentials: anyone holding the
//!   webhook id can post to it, no token needed.
//! - [`Webhook::send`] posts a command to `/api/webhook/<id>`, encrypted when there's a secret. The `type`
//!   stays outside; only `data` is encrypted. HA answers encrypted too, `{"encrypted": true, ...}`.
//! - HA answers 410 when the registration was deleted ([`HaError::Gone`]), and 200 `{}` to a payload it
//!   couldn't read, so a command's answer is checked for what it should hold.

use super::{HaError, body_snippet, crypto, endpoint};
use crate::device::Device;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

/// What `mobile_app` makes the device from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Registration {
    pub app_id: String,
    pub app_name: String,
    pub app_version: String,
    pub device_name: String,
    pub manufacturer: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub os_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    pub supports_encryption: bool,
    pub app_data: AppData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppData {
    /// Notifications come over the WebSocket (`websocket`) rather than a push service.
    pub push_websocket_channel: bool,
}

/// HA needs a manufacturer and model; a machine whose firmware doesn't say gets these.
pub const UNKNOWN_MANUFACTURER: &str = "Unknown";
pub const UNKNOWN_MODEL: &str = "Linux computer";

impl Registration {
    pub fn for_device(device: &Device) -> Self {
        Self {
            app_id: crate::APP_ID.to_owned(),
            app_name: crate::APP_NAME.to_owned(),
            app_version: crate::VERSION.to_owned(),
            device_name: device.name.clone(),
            manufacturer: device
                .manufacturer
                .clone()
                .unwrap_or_else(|| UNKNOWN_MANUFACTURER.to_owned()),
            model: device
                .model
                .clone()
                .unwrap_or_else(|| UNKNOWN_MODEL.to_owned()),
            device_id: device.device_id.clone(),
            os_name: device.os_name.clone(),
            os_version: device.os_version.clone(),
            supports_encryption: true,
            app_data: AppData {
                push_websocket_channel: true,
            },
        }
    }

    /// The fields `update_registration` takes (everything but the ids, the OS name and encryption).
    pub fn update(&self) -> Value {
        let mut data = json!({
            "app_data": self.app_data,
            "app_version": self.app_version,
            "device_name": self.device_name,
            "manufacturer": self.manufacturer,
            "model": self.model,
        });
        if let Some(os) = &self.os_version {
            data["os_version"] = json!(os);
        }
        data
    }
}

/// HA's answer to a registration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Registered {
    pub webhook_id: String,
    /// `None` when HA wasn't asked for encryption; Porthole always asks.
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub cloudhook_url: Option<String>,
    #[serde(default)]
    pub remote_ui_url: Option<String>,
}

/// Registers this machine. A second registration makes a second device in HA, so callers check first.
pub async fn register(
    http: &reqwest::Client,
    base: &str,
    access_token: &str,
    registration: &Registration,
) -> Result<Registered, HaError> {
    let response = http
        .post(endpoint(base, "api/mobile_app/registrations"))
        .bearer_auth(access_token)
        .json(registration)
        .send()
        .await
        .map_err(HaError::Http)?;
    let status = response.status();
    if status.as_u16() != 201 {
        return Err(HaError::Status {
            what: "the registration",
            status: status.as_u16(),
            body: body_snippet(response).await,
        });
    }
    let registered: Registered = response.json().await.map_err(|e| HaError::Unexpected {
        what: "the registration",
        detail: e.to_string(),
    })?;
    if registered.webhook_id.is_empty() {
        return Err(HaError::Unexpected {
            what: "the registration",
            detail: "an empty webhook_id".into(),
        });
    }
    Ok(registered)
}

/// This device's webhook.
#[derive(Clone)]
pub struct Webhook {
    pub webhook_id: String,
    pub secret: Option<String>,
}

// Both fields are credentials: never in logs.
impl std::fmt::Debug for Webhook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Webhook")
            .field("encrypted", &self.secret.is_some())
            .finish_non_exhaustive()
    }
}

impl Webhook {
    /// The body to post for a command.
    pub fn body(&self, kind: &str, data: &Value) -> Result<Value, HaError> {
        Ok(match &self.secret {
            Some(secret) => {
                let plain = serde_json::to_vec(data).map_err(|e| HaError::Unexpected {
                    what: "a webhook command",
                    detail: e.to_string(),
                })?;
                json!({"type": kind, "encrypted": true, "encrypted_data": crypto::encrypt(secret, &plain)?})
            }
            None => json!({"type": kind, "data": data}),
        })
    }

    /// HA's answer, decrypted when it's encrypted.
    pub fn open(&self, answer: Value) -> Result<Value, HaError> {
        let encrypted = answer.get("encrypted").and_then(Value::as_bool) == Some(true);
        if !encrypted {
            return Ok(answer);
        }
        let (Some(secret), Some(data)) = (
            &self.secret,
            answer.get("encrypted_data").and_then(Value::as_str),
        ) else {
            return Err(HaError::Unexpected {
                what: "a webhook answer",
                detail: "encrypted, but there's no secret or no encrypted_data".into(),
            });
        };
        let plain = crypto::decrypt(secret, data)?;
        serde_json::from_slice(&plain).map_err(|e| HaError::Unexpected {
            what: "a webhook answer",
            detail: e.to_string(),
        })
    }

    /// Sends a command and returns HA's (decrypted) answer.
    pub async fn send(
        &self,
        http: &reqwest::Client,
        base: &str,
        kind: &'static str,
        data: &Value,
    ) -> Result<Value, HaError> {
        let response = http
            .post(endpoint(base, &format!("api/webhook/{}", self.webhook_id)))
            .json(&self.body(kind, data)?)
            .send()
            .await
            .map_err(HaError::Http)?;
        let status = response.status().as_u16();
        if status == 410 {
            return Err(HaError::Gone);
        }
        if !(200..300).contains(&status) {
            return Err(HaError::Status {
                what: kind,
                status,
                body: body_snippet(response).await,
            });
        }
        let answer: Value = response.json().await.map_err(|e| HaError::Unexpected {
            what: kind,
            detail: e.to_string(),
        })?;
        self.open(answer)
    }

    /// `get_config`: HA's version and name, and proof the webhook and its encryption work.
    pub async fn get_config(
        &self,
        http: &reqwest::Client,
        base: &str,
    ) -> Result<HaConfig, HaError> {
        let answer = self.send(http, base, "get_config", &json!({})).await?;
        serde_json::from_value::<HaConfig>(answer.clone()).map_err(|_| HaError::Unexpected {
            what: "get_config",
            // HA answers {} to a payload it couldn't decrypt or read.
            detail: if answer.as_object().is_some_and(|o| o.is_empty()) {
                "an empty answer: HA couldn't read the request (wrong secret?)".into()
            } else {
                "no version in it".into()
            },
        })
    }

    /// `register_sensor`: makes the sensor in HA, or updates its name, icon and classes if it's there.
    pub async fn register_sensor(
        &self,
        http: &reqwest::Client,
        base: &str,
        sensor: &Value,
    ) -> Result<(), HaError> {
        let answer = self.send(http, base, "register_sensor", sensor).await?;
        if answer.get("success").and_then(Value::as_bool) == Some(true) {
            Ok(())
        } else {
            Err(HaError::Unexpected {
                what: "register_sensor",
                detail: format!(
                    "{} wasn't registered: {answer}",
                    sensor
                        .get("unique_id")
                        .and_then(Value::as_str)
                        .unwrap_or("a sensor")
                ),
            })
        }
    }

    /// `update_sensor_states`: each sensor's new state, and what HA made of each.
    pub async fn update_sensor_states(
        &self,
        http: &reqwest::Client,
        base: &str,
        states: &[Value],
    ) -> Result<HashMap<String, SensorAnswer>, HaError> {
        let answer = self
            .send(
                http,
                base,
                "update_sensor_states",
                &Value::Array(states.to_vec()),
            )
            .await?;
        Ok(sensor_answers(&answer))
    }

    /// `fire_event`: an event on HA's bus (a notification's button, a dismissed notification).
    pub async fn fire_event(
        &self,
        http: &reqwest::Client,
        base: &str,
        event_type: &str,
        data: &Value,
    ) -> Result<(), HaError> {
        self.send(
            http,
            base,
            "fire_event",
            &json!({"event_type": event_type, "event_data": data}),
        )
        .await?;
        Ok(())
    }

    /// `update_registration`: the app version, name, model and OS as they are now.
    pub async fn update_registration(
        &self,
        http: &reqwest::Client,
        base: &str,
        registration: &Registration,
    ) -> Result<(), HaError> {
        let answer = self
            .send(http, base, "update_registration", &registration.update())
            .await?;
        // HA answers with the registration as it now stands.
        if answer.get("app_version").and_then(Value::as_str)
            == Some(registration.app_version.as_str())
        {
            Ok(())
        } else {
            Err(HaError::Unexpected {
                what: "update_registration",
                detail: "the answer doesn't carry the new app_version".into(),
            })
        }
    }
}

/// The parts of `get_config` Porthole uses.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HaConfig {
    pub version: String,
    #[serde(default)]
    pub location_name: Option<String>,
    /// This registration's sensors HA already has, by unique id.
    #[serde(default)]
    pub entities: HashMap<String, EntityState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EntityState {
    #[serde(default)]
    pub disabled: bool,
}

/// HA's answer for one sensor of `update_sensor_states`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SensorAnswer {
    Updated,
    /// Turned off in HA: stop sending it.
    Disabled,
    /// HA doesn't know it (deleted there, or never registered): register it again.
    NotRegistered,
    Refused(String),
}

/// Reads `update_sensor_states`' answer: `{unique_id: {"success": bool, "is_disabled"?, "error"?}}`.
pub fn sensor_answers(answer: &Value) -> HashMap<String, SensorAnswer> {
    let Some(map) = answer.as_object() else {
        return HashMap::new();
    };
    map.iter()
        .map(|(id, a)| {
            let verdict = if a.get("success").and_then(Value::as_bool) == Some(true) {
                if a.get("is_disabled").and_then(Value::as_bool) == Some(true) {
                    SensorAnswer::Disabled
                } else {
                    SensorAnswer::Updated
                }
            } else {
                match a.pointer("/error/code").and_then(Value::as_str) {
                    Some("not_registered") => SensorAnswer::NotRegistered,
                    Some(code) => SensorAnswer::Refused(format!(
                        "{code}: {}",
                        a.pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                    )),
                    None => SensorAnswer::Refused("no answer".into()),
                }
            };
            (id.clone(), verdict)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn device() -> Device {
        Device {
            device_id: Some("ab".repeat(16)),
            name: "office-desktop".into(),
            hostname: "office-desktop".into(),
            manufacturer: None,
            model: None,
            os_name: "Linux".into(),
            os_version: Some("Ubuntu 26.04 LTS".into()),
            kernel: None,
        }
    }

    #[test]
    fn registration_body() {
        let r = Registration::for_device(&device());
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({
                "app_id": "com.burtsresidence.Porthole",
                "app_name": "Porthole",
                "app_version": crate::VERSION,
                "device_name": "office-desktop",
                "manufacturer": "Unknown",
                "model": "Linux computer",
                "device_id": "ab".repeat(16),
                "os_name": "Linux",
                "os_version": "Ubuntu 26.04 LTS",
                "supports_encryption": true,
                "app_data": {"push_websocket_channel": true},
            })
        );
        let update = r.update();
        assert_eq!(update["app_version"], crate::VERSION);
        assert_eq!(update["os_version"], "Ubuntu 26.04 LTS");
        assert!(update.get("device_id").is_none() && update.get("supports_encryption").is_none());
    }

    #[test]
    fn plain_and_encrypted_bodies() {
        let plain = Webhook {
            webhook_id: "w".into(),
            secret: None,
        };
        assert_eq!(
            plain.body("get_config", &json!({})).unwrap(),
            json!({"type": "get_config", "data": {}})
        );

        let hook = Webhook {
            webhook_id: "w".into(),
            secret: Some(SECRET.into()),
        };
        let body = hook
            .body("update_sensor_states", &json!([{"a": 1}]))
            .unwrap();
        assert_eq!(body["type"], "update_sensor_states");
        assert_eq!(body["encrypted"], true);
        assert!(
            body.get("data").is_none(),
            "data only inside encrypted_data"
        );
        let inner = crypto::decrypt(SECRET, body["encrypted_data"].as_str().unwrap()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&inner).unwrap(),
            json!([{"a": 1}])
        );
    }

    #[test]
    fn opens_answers() {
        let hook = Webhook {
            webhook_id: "w".into(),
            secret: Some(SECRET.into()),
        };
        assert_eq!(
            hook.open(json!({"version": "x"})).unwrap(),
            json!({"version": "x"})
        );
        let sealed = crypto::encrypt(SECRET, br#"{"version":"2026.11.0"}"#).unwrap();
        let opened = hook
            .open(json!({"encrypted": true, "encrypted_data": sealed}))
            .unwrap();
        assert_eq!(opened, json!({"version": "2026.11.0"}));
        let none = Webhook {
            webhook_id: "w".into(),
            secret: None,
        };
        assert!(
            none.open(json!({"encrypted": true, "encrypted_data": "x"}))
                .is_err()
        );
    }

    #[test]
    fn sensor_answers_read() {
        let answer = json!({
            "battery_level": {"success": true},
            "kernel": {"success": true, "is_disabled": true},
            "gone": {"success": false, "error": {"code": "not_registered", "message": "Entity is not registered"}},
            "odd": {"success": false, "error": {"code": "invalid_format", "message": "bad state"}},
        });
        let a = sensor_answers(&answer);
        assert_eq!(a["battery_level"], SensorAnswer::Updated);
        assert_eq!(a["kernel"], SensorAnswer::Disabled);
        assert_eq!(a["gone"], SensorAnswer::NotRegistered);
        assert_eq!(
            a["odd"],
            SensorAnswer::Refused("invalid_format: bad state".into())
        );
        assert!(sensor_answers(&json!({})).is_empty());
    }

    #[test]
    fn config_entities() {
        let c: HaConfig = serde_json::from_value(json!({
            "version": "2026.11.0",
            "entities": {"cpu_usage": {"disabled": false}, "kernel": {"disabled": true}},
        }))
        .unwrap();
        assert!(c.entities["kernel"].disabled);
        assert!(!c.entities["cpu_usage"].disabled);
    }

    #[test]
    fn debug_hides_credentials() {
        let hook = Webhook {
            webhook_id: "very-secret-id".into(),
            secret: Some(SECRET.into()),
        };
        let shown = format!("{hook:?}");
        assert!(
            !shown.contains("very-secret-id") && !shown.contains(SECRET),
            "{shown}"
        );
    }
}
