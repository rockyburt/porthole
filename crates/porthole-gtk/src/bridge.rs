//! HA's frontend inside the window, as it runs inside the iOS app: the "external app" bridge, read from the
//! frontend's own `external_app/` source.
//!
//! - The frontend sees `window.webkit.messageHandlers.getExternalAuth` (WebKit's script message handlers, which
//!   WebKitGTK has too) and skips its own login. It posts `{callback: "externalAuthSetToken", force?}`; the
//!   window answers by calling `window.externalAuthSetToken(true, {access_token, expires_in})`.
//! - `revokeExternalAuth` (the frontend's Log out) posts `{callback: "externalAuthRevokeToken"}`. The window
//!   doesn't sign the machine out: that's `porthole logout`.
//! - `externalBus` carries messages as objects; replies go back through `window.externalBus({...})`. The
//!   frontend waits for `config/get` before it finishes loading, so that's always answered.
//!
//! Everything sent to the page is built with `serde_json`, and callback names are checked, so nothing from a
//! page can make the window run code of its choosing.

use serde_json::{Value, json};

/// The callback a token message names, if it's a plain JavaScript identifier (the frontend's are fixed).
pub fn callback(message: &Value) -> Option<&str> {
    let name = message.get("callback")?.as_str()?;
    let ok = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    ok.then_some(name)
}

/// The answer to `getExternalAuth`.
pub fn token_reply(callback: &str, result: Result<(&str, u32), &str>) -> String {
    match result {
        Ok((token, expires_in)) => format!(
            "window.{callback}(true, {});",
            json!({"access_token": token, "expires_in": expires_in})
        ),
        Err(why) => format!("window.{callback}(false, {});", json!(why)),
    }
}

/// The answer to `revokeExternalAuth`.
pub fn revoke_reply(callback: &str) -> String {
    format!("window.{callback}(true);")
}

/// What to do with an `externalBus` message.
#[derive(Debug, Clone, PartialEq)]
pub enum Bus {
    /// JavaScript to run in the page (a reply).
    Reply(String),
    /// "App configuration" in HA's menu: Porthole's settings.
    ShowSettings,
    Ignore,
}

fn result(id: &Value, result: Value) -> String {
    format!(
        "window.externalBus({});",
        json!({"id": id, "type": "result", "success": true, "result": result})
    )
}

fn error(id: &Value, code: &str, message: &str) -> String {
    format!(
        "window.externalBus({});",
        json!({"id": id, "type": "result", "success": false, "error": {"code": code, "message": message}})
    )
}

/// The window's answer to a bus message. `config/get` says what this app can do: a settings screen, and
/// nothing a phone has (tags, cameras, Matter, Assist).
pub fn bus(message: &Value, app_version: &str) -> Bus {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    match message.get("type").and_then(Value::as_str) {
        Some("config/get") => Bus::Reply(result(
            &id,
            json!({"hasSettingsScreen": true, "appVersion": app_version}),
        )),
        Some("config_screen/show") => Bus::ShowSettings,
        // Questions the frontend waits on that a computer can't answer.
        Some(t @ ("entity/add_to/get_actions" | "matter/share_device" | "webrtc/stream/start")) => {
            Bus::Reply(error(
                &id,
                "not_supported",
                &format!("{t} isn't available in Porthole"),
            ))
        }
        _ => Bus::Ignore,
    }
}

/// Whether `link` is on HA's own address (so it stays in the window); anything else opens in the browser.
pub fn same_origin(base: &str, link: &str) -> bool {
    match (url::Url::parse(base), url::Url::parse(link)) {
        (Ok(b), Ok(l)) => b.origin() == l.origin(),
        _ => false,
    }
}

/// The address the window opens: `path` on HA (or HA's default dashboard).
pub fn start_url(base: &str, path: Option<&str>) -> String {
    let base = base.trim_end_matches('/');
    match path
        .map(str::trim)
        .filter(|p| p.starts_with('/') && !p.starts_with("//"))
    {
        Some(p) => format!("{base}{p}"),
        None => format!("{base}/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks() {
        assert_eq!(
            callback(&json!({"callback": "externalAuthSetToken"})),
            Some("externalAuthSetToken")
        );
        assert_eq!(
            callback(&json!({"callback": "externalAuthSetToken", "force": true})),
            Some("externalAuthSetToken")
        );
        assert_eq!(callback(&json!({"callback": "alert(1);x"})), None);
        assert_eq!(callback(&json!({"callback": "1abc"})), None);
        assert_eq!(callback(&json!({"callback": ""})), None);
        assert_eq!(callback(&json!({})), None);
    }

    #[test]
    fn token_replies() {
        assert_eq!(
            token_reply("externalAuthSetToken", Ok(("abc\"def", 1800))),
            r#"window.externalAuthSetToken(true, {"access_token":"abc\"def","expires_in":1800});"#
        );
        assert_eq!(
            token_reply("externalAuthSetToken", Err("not connected</script>")),
            r#"window.externalAuthSetToken(false, "not connected</script>");"#
        );
        assert_eq!(
            revoke_reply("externalAuthRevokeToken"),
            "window.externalAuthRevokeToken(true);"
        );
    }

    #[test]
    fn bus_messages() {
        assert_eq!(
            bus(&json!({"id": 1, "type": "config/get"}), "0.6.0"),
            Bus::Reply(
                r#"window.externalBus({"id":1,"result":{"appVersion":"0.6.0","hasSettingsScreen":true},"success":true,"type":"result"});"#
                    .into()
            )
        );
        assert_eq!(
            bus(&json!({"type": "config_screen/show"}), "x"),
            Bus::ShowSettings
        );
        assert!(
            matches!(bus(&json!({"id": 4, "type": "matter/share_device"}), "x"), Bus::Reply(r) if r.contains("not_supported"))
        );
        assert_eq!(
            bus(
                &json!({"type": "connection-status", "payload": {"event": "connected"}}),
                "x"
            ),
            Bus::Ignore
        );
        assert_eq!(bus(&json!({"type": "haptic"}), "x"), Bus::Ignore);
        assert_eq!(bus(&json!("nonsense"), "x"), Bus::Ignore);
    }

    #[test]
    fn origins_and_starts() {
        let base = "https://homeassistant.example.lan";
        assert!(same_origin(
            base,
            "https://homeassistant.example.lan/lovelace/0"
        ));
        assert!(!same_origin(base, "https://ha.example.com/lovelace/0"));
        assert!(!same_origin(base, "https://www.home-assistant.io/docs"));
        assert!(!same_origin(base, "javascript:alert(1)"));
        assert_eq!(start_url(base, None), "https://homeassistant.example.lan/");
        assert_eq!(
            start_url("https://ha/", Some("/energy")),
            "https://ha/energy"
        );
        assert_eq!(start_url("https://ha", Some("//evil")), "https://ha/");
        assert_eq!(start_url("https://ha", Some("javascript:x")), "https://ha/");
    }
}
