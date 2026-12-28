//! Favourites for the quick panel and the tray: which entities can be one, what pressing one does, and how
//! one reads from HA's state.
//!
//! - **Toggle**: `light`, `switch`, `fan`, `input_boolean` (`<domain>.toggle`).
//! - **Run**: `scene`, `script` (`<domain>.turn_on`).
//! - **Press**: `button`, `input_button` (`<domain>.press`).
//!
//! Locks and covers are left out on purpose: a stray click in a menu shouldn't open a door or the garage.

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Toggle,
    Run,
    Press,
}

/// What an entity can do as a favourite, from its domain; `None` when it can't be one.
pub fn kind(entity_id: &str) -> Option<Kind> {
    let (domain, _) = split(entity_id)?;
    match domain {
        "light" | "switch" | "fan" | "input_boolean" => Some(Kind::Toggle),
        "scene" | "script" => Some(Kind::Run),
        "button" | "input_button" => Some(Kind::Press),
        _ => None,
    }
}

/// `domain.object_id`, both parts lowercase letters, digits and underscores, as HA's entity ids are.
pub fn is_entity_id(s: &str) -> bool {
    split(s).is_some()
}

fn split(entity_id: &str) -> Option<(&str, &str)> {
    let (domain, object) = entity_id.split_once('.')?;
    let ok = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    (ok(domain) && ok(object)).then_some((domain, object))
}

/// The service a press calls: `(domain, service)`.
pub fn service(entity_id: &str) -> Option<(&str, &'static str)> {
    let (domain, _) = split(entity_id)?;
    let service = match kind(entity_id)? {
        Kind::Toggle => "toggle",
        Kind::Run => "turn_on",
        Kind::Press => "press",
    };
    Some((domain, service))
}

/// A favourite as the panel and the tray show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub entity_id: String,
    pub name: String,
    pub kind: Kind,
    /// For toggles: on or off. `None` for the others, or when HA doesn't say.
    pub on: Option<bool>,
    /// HA has it and it isn't `unavailable`.
    pub available: bool,
}

/// An item from one of HA's states (`/api/states`); `None` when it can't be a favourite.
pub fn item(state: &Value) -> Option<Item> {
    let entity_id = state.get("entity_id")?.as_str()?;
    let kind = kind(entity_id)?;
    let value = state.get("state").and_then(Value::as_str).unwrap_or("");
    let name = state
        .pointer("/attributes/friendly_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(entity_id);
    Some(Item {
        entity_id: entity_id.to_owned(),
        name: name.to_owned(),
        kind,
        on: match (kind, value) {
            (Kind::Toggle, "on") => Some(true),
            (Kind::Toggle, "off") => Some(false),
            _ => None,
        },
        available: value != "unavailable",
    })
}

/// The favourites `ids`, in that order, from HA's states. One HA doesn't have shows as unavailable under its
/// id, so it can still be seen and removed.
pub fn favourites(states: &[Value], ids: &[String]) -> Vec<Item> {
    ids.iter()
        .filter_map(|id| {
            let found = states
                .iter()
                .find(|s| s.get("entity_id").and_then(Value::as_str) == Some(id))
                .and_then(item);
            found.or_else(|| {
                Some(Item {
                    entity_id: id.clone(),
                    name: id.clone(),
                    kind: kind(id)?,
                    on: None,
                    available: false,
                })
            })
        })
        .collect()
}

/// Everything in HA that could be a favourite, by name.
pub fn choices(states: &[Value]) -> Vec<Item> {
    let mut all: Vec<Item> = states.iter().filter_map(item).collect();
    all.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.entity_id.cmp(&b.entity_id))
    });
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kinds_and_services() {
        assert_eq!(kind("light.office"), Some(Kind::Toggle));
        assert_eq!(kind("input_boolean.guest_mode"), Some(Kind::Toggle));
        assert_eq!(kind("scene.movie_night"), Some(Kind::Run));
        assert_eq!(kind("input_button.reset"), Some(Kind::Press));
        assert_eq!(kind("lock.front_door"), None);
        assert_eq!(kind("cover.garage_door"), None);
        assert_eq!(kind("sensor.temperature"), None);
        assert_eq!(service("light.office"), Some(("light", "toggle")));
        assert_eq!(service("script.good_night"), Some(("script", "turn_on")));
        assert_eq!(service("button.restart"), Some(("button", "press")));
        assert_eq!(service("lock.front_door"), None);
    }

    #[test]
    fn entity_ids() {
        assert!(is_entity_id("light.office_2"));
        for bad in [
            "light",
            "light.",
            ".office",
            "Light.office",
            "light.office lamp",
            "light.office.x",
            "",
        ] {
            assert!(!is_entity_id(bad), "{bad}");
        }
    }

    #[test]
    fn items_from_states() {
        let lamp = json!({"entity_id": "light.office", "state": "on", "attributes": {"friendly_name": "Office lamp"}});
        assert_eq!(
            item(&lamp),
            Some(Item {
                entity_id: "light.office".into(),
                name: "Office lamp".into(),
                kind: Kind::Toggle,
                on: Some(true),
                available: true,
            })
        );
        let scene = json!({"entity_id": "scene.movie", "state": "2026-11-09T21:00:00+00:00", "attributes": {}});
        let s = item(&scene).unwrap();
        assert_eq!(
            (s.name.as_str(), s.on, s.available),
            ("scene.movie", None, true)
        );
        let gone = json!({"entity_id": "switch.fan", "state": "unavailable", "attributes": {"friendly_name": " "}});
        let g = item(&gone).unwrap();
        assert_eq!(
            (g.name.as_str(), g.on, g.available),
            ("switch.fan", None, false)
        );
        assert_eq!(item(&json!({"entity_id": "sensor.x", "state": "1"})), None);
        assert_eq!(item(&json!({"state": "on"})), None);
    }

    #[test]
    fn favourites_keep_order_and_missing_ones() {
        let states = vec![
            json!({"entity_id": "light.office", "state": "off", "attributes": {"friendly_name": "Office lamp"}}),
            json!({"entity_id": "scene.movie", "state": "x", "attributes": {"friendly_name": "Movie"}}),
        ];
        let ids: Vec<String> = ["scene.movie", "switch.gone", "light.office", "sensor.no"]
            .map(String::from)
            .into();
        let got = favourites(&states, &ids);
        let names: Vec<_> = got.iter().map(|i| (i.name.as_str(), i.available)).collect();
        assert_eq!(
            names,
            vec![
                ("Movie", true),
                ("switch.gone", false),
                ("Office lamp", true)
            ]
        );
        assert_eq!(got[2].on, Some(false));
    }

    #[test]
    fn choices_by_name() {
        let states = vec![
            json!({"entity_id": "light.b", "state": "off", "attributes": {"friendly_name": "beta"}}),
            json!({"entity_id": "sensor.t", "state": "4", "attributes": {"friendly_name": "Aardvark"}}),
            json!({"entity_id": "scene.a", "state": "x", "attributes": {"friendly_name": "Alpha"}}),
        ];
        let got: Vec<_> = choices(&states).into_iter().map(|i| i.entity_id).collect();
        assert_eq!(got, vec!["scene.a", "light.b"]);
    }

    #[test]
    fn serializes_for_the_window() {
        let i = item(&json!({"entity_id": "button.go", "state": "unknown"})).unwrap();
        assert_eq!(
            serde_json::to_value(&i).unwrap(),
            json!({"entity_id": "button.go", "name": "button.go", "kind": "press", "on": null, "available": true})
        );
    }
}
