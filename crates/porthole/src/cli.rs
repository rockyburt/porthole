//! The commands that use HA from a terminal, signed in as this machine: `notify-test`, `call` and `state`.
//! Each picks HA's address and takes an access token from the stored refresh token.

use crate::registration::{self, Saved};
use crate::store::Store;
use anyhow::{Context, Result, bail};
use porthole_core::config::Config;
use porthole_core::ha::tokens::Tokens;
use porthole_core::ha::{http_client, rest, server};
use porthole_core::paths::Paths;
use porthole_sensors::time;
use serde_json::{Value, json};

struct SignedIn {
    http: reqwest::Client,
    base: String,
    token: String,
    saved: Saved,
}

async fn signed_in(paths: &Paths, config: &Config) -> Result<SignedIn> {
    let saved = Saved::load(&paths.config_dir)?.context("not signed in; run `porthole login`")?;
    let credentials = Store::open(saved.store, &paths.config_dir)
        .load()
        .await?
        .context("no credentials; run `porthole login --force`")?;
    let http = http_client()?;
    let Some(base) = server::pick(&http, &config.server).await else {
        bail!("Home Assistant doesn't answer at {}", config.server);
    };
    let token = Tokens::new(saved.client_id.clone(), credentials.refresh_token)
        .access(&http, &base)
        .await?;
    Ok(SignedIn {
        http,
        base,
        token,
        saved,
    })
}

/// `porthole notify-test`: a notification to this machine through its own `notify.mobile_app_<name>`, so
/// the whole path (HA, the push channel, the agent, the desktop) is tried at once.
pub async fn notify_test(paths: &Paths, config: &Config) -> Result<()> {
    let s = signed_in(paths, config).await?;
    let service = registration::notify_service(&s.saved.device_name);
    let data = json!({
        "title": "Porthole",
        "message": format!("A test from `porthole notify-test` on {}.", s.saved.device_name),
        "data": {"tag": "porthole-test"},
    });
    rest::call_service(
        &s.http,
        &s.base,
        &s.token,
        "notify",
        service.trim_start_matches("notify."),
        &data,
    )
    .await
    .with_context(|| {
        format!("{service} failed (is the agent running? `systemctl --user status porthole`)")
    })?;
    println!("Sent through {service}; it should show in a moment.");
    Ok(())
}

/// `domain.service` split, both parts checked (HA's names are lowercase letters, digits and `_`).
pub fn service_name(text: &str) -> Result<(&str, &str)> {
    let ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    match text.split_once('.') {
        Some((d, s)) if ok(d) && ok(s) => Ok((d, s)),
        _ => bail!("{text:?} isn't a service: domain.service, e.g. light.toggle"),
    }
}

/// `porthole call light.toggle '{"entity_id": "light.kitchen"}'`.
pub async fn call(paths: &Paths, config: &Config, service: &str, data: Option<&str>) -> Result<()> {
    let (domain, name) = service_name(service)?;
    let data: Value = match data {
        Some(text) => serde_json::from_str(text).context("the data isn't JSON")?,
        None => json!({}),
    };
    if !data.is_object() {
        bail!("the data must be a JSON object, e.g. '{{\"entity_id\": \"light.kitchen\"}}'");
    }
    let s = signed_in(paths, config).await?;
    let changed = rest::call_service(&s.http, &s.base, &s.token, domain, name, &data).await?;
    print!("{}", render_call(service, &changed));
    Ok(())
}

pub fn render_call(service: &str, changed: &Value) -> String {
    let states: Vec<&Value> = changed
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let mut out = format!("{service}: done");
    if states.is_empty() {
        out.push('\n');
        return out;
    }
    out.push_str(&format!(", {} changed\n", states.len()));
    for st in states {
        out.push_str(&format!(
            "  {}  {}\n",
            st["entity_id"].as_str().unwrap_or("?"),
            st["state"].as_str().unwrap_or("?")
        ));
    }
    out
}

/// `porthole state sensor.living_room_temperature`.
pub async fn state(paths: &Paths, config: &Config, entity_id: &str) -> Result<()> {
    if !entity_id.contains('.') || entity_id.contains('/') {
        bail!("{entity_id:?} isn't an entity id, e.g. light.kitchen");
    }
    let s = signed_in(paths, config).await?;
    let st = rest::state(&s.http, &s.base, &s.token, entity_id)
        .await?
        .with_context(|| format!("Home Assistant has no {entity_id}"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();
    print!("{}", render_state(&st, now));
    Ok(())
}

/// The state, its unit, its attributes and how long ago it changed (no clock time, so no time zone or 12/24
/// hour question).
pub fn render_state(st: &Value, now: i64) -> String {
    let attrs = st["attributes"].as_object().cloned().unwrap_or_default();
    let unit = attrs
        .get("unit_of_measurement")
        .and_then(Value::as_str)
        .map(|u| format!(" {u}"))
        .unwrap_or_default();
    let mut out = format!(
        "{}  {}{unit}\n",
        st["entity_id"].as_str().unwrap_or("?"),
        st["state"].as_str().unwrap_or("?")
    );
    for (k, v) in &attrs {
        if k == "unit_of_measurement" {
            continue;
        }
        out.push_str(&format!(
            "  {k}: {}\n",
            v.as_str().map_or_else(|| v.to_string(), str::to_owned)
        ));
    }
    if let Some(changed) = st["last_changed"].as_str().and_then(time::parse_iso8601) {
        out.push_str(&format!("changed {}\n", time::ago(now - changed)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services() {
        assert_eq!(service_name("light.toggle").unwrap(), ("light", "toggle"));
        assert_eq!(
            service_name("notify.mobile_app_p1").unwrap(),
            ("notify", "mobile_app_p1")
        );
        assert!(service_name("light").is_err());
        assert!(service_name("light.toggle/../../x").is_err());
        assert!(service_name("Light.Toggle").is_err());
    }

    #[test]
    fn renders_a_call() {
        assert_eq!(
            render_call("script.goodnight", &json!([])),
            "script.goodnight: done\n"
        );
        assert_eq!(
            render_call(
                "light.toggle",
                &json!([{"entity_id": "light.kitchen", "state": "off"}])
            ),
            "light.toggle: done, 1 changed\n  light.kitchen  off\n"
        );
    }

    #[test]
    fn renders_a_state() {
        let st = json!({
            "entity_id": "sensor.office_temperature",
            "state": "21.5",
            "attributes": {"unit_of_measurement": "°C", "friendly_name": "Office temperature", "device_class": "temperature"},
            "last_changed": "2026-11-09T14:50:00.000000+00:00",
        });
        assert_eq!(
            render_state(&st, 1_794_235_800 + 240),
            "sensor.office_temperature  21.5 °C\n  device_class: temperature\n  friendly_name: Office temperature\nchanged 4 min ago\n"
        );
    }
}
