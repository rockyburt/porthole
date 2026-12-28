//! What a pushed notification asks for, read from HA's event (`message`, `title`, `data`), as the phone apps
//! read the same `notify.mobile_app_*` calls, so one automation can notify a phone and a computer alike.
//!
//! | In the service call | Here |
//! |---|---|
//! | `message`, `title` | body and summary |
//! | `message: clear_notification` with `data.tag` | closes the notification with that tag |
//! | `message: command_*` | a command (`commands`); `TTS` (later) |
//! | `data.tag` | a new one with the same tag replaces the old |
//! | `data.actions` (`action`, `title`, `uri`) | buttons; `action: URI` opens `uri`, others fire `mobile_app_notification_action` |
//! | `data.url` / `data.clickAction` | opened on a click on the notification |
//! | `data.image` | shown in it (fetched with the token when it's HA's) |
//! | `data.importance` / `data.priority` | `min`/`low` → low urgency, `max` → critical (stays until dismissed) |
//! | `data.timeout` | seconds before it closes itself |
//! | `data.sticky`, `data.persistent` | doesn't close itself |

use serde_json::{Map, Value, json};

/// A desktop notification to show.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Note {
    pub title: String,
    pub body: String,
    pub tag: Option<String>,
    pub buttons: Vec<Button>,
    /// Opened on a click on the notification itself.
    pub click: Option<String>,
    pub image: Option<String>,
    /// freedesktop's urgency: 0 low, 1 normal, 2 critical.
    pub urgency: u8,
    /// Milliseconds; -1 the server's default, 0 never.
    pub expire_ms: i32,
    /// The notification's own fields, sent back with its events.
    pub data: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Button {
    /// The `action` HA's event carries.
    pub key: String,
    pub label: String,
    /// For `action: URI`: opened instead of an event.
    pub uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Show(Note),
    Clear {
        tag: String,
    },
    /// `command_*`, run by `commands::Runner`.
    Command {
        name: String,
        data: Map<String, Value>,
    },
    /// `TTS`: spoken aloud, later.
    Tts(String),
}

fn text(data: &Map<String, Value>, key: &str) -> Option<String> {
    match data.get(key)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// HA's event as an instruction, or `None` for one with no message.
pub fn read(event: &Value) -> Option<Incoming> {
    let message = event
        .get("message")
        .and_then(Value::as_str)?
        .trim()
        .to_owned();
    let data = event
        .get("data")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if message == "clear_notification" {
        return text(&data, "tag").map(|tag| Incoming::Clear { tag });
    }
    if message.starts_with("command_") {
        return Some(Incoming::Command {
            name: message,
            data,
        });
    }
    if message == "TTS" {
        return Some(Incoming::Tts(text(&data, "tts_text").unwrap_or_default()));
    }
    let buttons = data
        .get("actions")
        .and_then(Value::as_array)
        .map(|actions| {
            actions
                .iter()
                .filter_map(Value::as_object)
                .filter_map(|a| {
                    let key = text(a, "action")?;
                    let label = text(a, "title").unwrap_or_else(|| key.clone());
                    let uri = (key == "URI").then(|| text(a, "uri")).flatten();
                    Some(Button { key, label, uri })
                })
                .collect()
        })
        .unwrap_or_default();
    let level = text(&data, "importance")
        .or_else(|| text(&data, "priority"))
        .unwrap_or_default()
        .to_lowercase();
    let urgency = match level.as_str() {
        "min" | "low" => 0,
        "max" | "critical" => 2,
        _ => 1,
    };
    let stays = ["sticky", "persistent"]
        .iter()
        .any(|k| data.get(*k).and_then(Value::as_bool) == Some(true));
    let expire_ms = if stays {
        0
    } else {
        data.get("timeout")
            .and_then(Value::as_f64)
            .filter(|s| *s > 0.0)
            .map_or(-1, |s| (s * 1000.0).min(f64::from(i32::MAX)) as i32)
    };
    Some(Incoming::Show(Note {
        title: event
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Home Assistant")
            .to_owned(),
        body: message,
        tag: text(&data, "tag"),
        buttons,
        click: text(&data, "clickAction").or_else(|| text(&data, "url")),
        image: text(&data, "image"),
        urgency,
        expire_ms,
        data,
    }))
}

/// Where a link from HA goes: an absolute http(s) URL as it is, a path (`/lovelace/0`) on HA's base. Anything
/// else (`javascript:`, `file:`, app links like `entityId:`) isn't opened.
pub fn link(base: &str, target: &str) -> Option<String> {
    let target = target.trim();
    if target.starts_with("https://") || target.starts_with("http://") {
        return url::Url::parse(target).ok().map(String::from);
    }
    if target.starts_with('/') && !target.starts_with("//") {
        return Some(format!("{}{}", base.trim_end_matches('/'), target));
    }
    None
}

/// Whether a link is HA's own (so fetching it needs the token).
pub fn is_home_assistant(base: &str, link: &str) -> bool {
    let (Ok(b), Ok(l)) = (url::Url::parse(base), url::Url::parse(link)) else {
        return false;
    };
    b.origin() == l.origin()
}

/// The data of `mobile_app_notification_action` (a button) and `mobile_app_notification_cleared`: the
/// notification's own fields, its message and title, and the button's `action`.
pub fn event_data(note: &Note, action: Option<&str>) -> Value {
    let mut data = note.data.clone();
    data.remove("actions");
    data.insert("message".into(), json!(note.body));
    data.insert("title".into(), json!(note.title));
    if let Some(a) = action {
        data.insert("action".into(), json!(a));
    }
    Value::Object(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(event: Value) -> Note {
        match read(&event) {
            Some(Incoming::Show(n)) => n,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn plain() {
        let n = show(json!({"message": "Washer done", "title": "Laundry"}));
        assert_eq!(
            (n.title.as_str(), n.body.as_str()),
            ("Laundry", "Washer done")
        );
        assert_eq!((n.urgency, n.expire_ms, n.tag.clone()), (1, -1, None));
        assert_eq!(show(json!({"message": "x"})).title, "Home Assistant");
        assert_eq!(read(&json!({"title": "no message"})), None);
    }

    #[test]
    fn everything() {
        let n = show(json!({
            "message": "Someone's at the door",
            "title": "Front door",
            "data": {
                "tag": "door",
                "image": "/api/camera_proxy/camera.front_door",
                "clickAction": "/lovelace/cameras",
                "importance": "high",
                "timeout": 30,
                "actions": [
                    {"action": "UNLOCK", "title": "Unlock"},
                    {"action": "URI", "title": "Camera", "uri": "https://ha.example.com/lovelace/cameras"},
                    {"title": "no key"}
                ]
            }
        }));
        assert_eq!(n.tag.as_deref(), Some("door"));
        assert_eq!(
            n.image.as_deref(),
            Some("/api/camera_proxy/camera.front_door")
        );
        assert_eq!(n.click.as_deref(), Some("/lovelace/cameras"));
        assert_eq!(n.expire_ms, 30_000);
        assert_eq!(
            n.urgency, 1,
            "high is a phone's heads-up, not critical here"
        );
        assert_eq!(
            n.buttons,
            vec![
                Button {
                    key: "UNLOCK".into(),
                    label: "Unlock".into(),
                    uri: None
                },
                Button {
                    key: "URI".into(),
                    label: "Camera".into(),
                    uri: Some("https://ha.example.com/lovelace/cameras".into())
                },
            ]
        );
    }

    #[test]
    fn urgency_and_staying() {
        assert_eq!(
            show(json!({"message": "m", "data": {"priority": "low"}})).urgency,
            0
        );
        assert_eq!(
            show(json!({"message": "m", "data": {"importance": "max"}})).urgency,
            2
        );
        assert_eq!(
            show(json!({"message": "m", "data": {"sticky": true, "timeout": 5}})).expire_ms,
            0
        );
        assert_eq!(
            show(json!({"message": "m", "data": {"url": "/x"}}))
                .click
                .as_deref(),
            Some("/x")
        );
    }

    #[test]
    fn special_messages() {
        assert_eq!(
            read(&json!({"message": "clear_notification", "data": {"tag": "door"}})),
            Some(Incoming::Clear { tag: "door".into() })
        );
        assert_eq!(
            read(&json!({"message": "clear_notification"})),
            None,
            "nothing to clear without a tag"
        );
        assert!(matches!(
            read(&json!({"message": "command_lock"})),
            Some(Incoming::Command { name, .. }) if name == "command_lock"
        ));
        assert_eq!(
            read(&json!({"message": "TTS", "data": {"tts_text": "Dinner"}})),
            Some(Incoming::Tts("Dinner".into()))
        );
    }

    #[test]
    fn links() {
        let base = "https://homeassistant.example.lan";
        assert_eq!(
            link(base, "/lovelace/0").as_deref(),
            Some("https://homeassistant.example.lan/lovelace/0")
        );
        assert_eq!(
            link(base, "https://example.com/a b").as_deref(),
            Some("https://example.com/a%20b")
        );
        assert_eq!(link(base, "javascript:alert(1)"), None);
        assert_eq!(link(base, "file:///etc/passwd"), None);
        assert_eq!(link(base, "//evil.example/x"), None);
        assert_eq!(link(base, "entityId:light.kitchen"), None);
        assert!(is_home_assistant(
            base,
            "https://homeassistant.example.lan/api/camera_proxy/camera.x"
        ));
        assert!(!is_home_assistant(base, "https://example.com/image.png"));
    }

    #[test]
    fn events() {
        let n = show(
            json!({"message": "m", "title": "t", "data": {"tag": "door", "actions": [{"action": "A"}], "x": 1}}),
        );
        assert_eq!(
            event_data(&n, Some("A")),
            json!({"tag": "door", "x": 1, "message": "m", "title": "t", "action": "A"})
        );
        assert_eq!(
            event_data(&n, None),
            json!({"tag": "door", "x": 1, "message": "m", "title": "t"})
        );
    }
}
