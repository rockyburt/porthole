//! The quick panel's keyboard shortcut: a GNOME custom shortcut (Settings › Keyboard › Custom Shortcuts,
//! where the keys can be changed) running `porthole-gtk --quick`. It works on every GNOME and needs nothing
//! running; GNOME 48's GlobalShortcuts portal would need the window resident.
//!
//! Stored in GSettings: our path in `org.gnome.settings-daemon.plugins.media-keys custom-keybindings`, and
//! the name, command and keys at that path. Where those schemas aren't installed (not GNOME), it's off.

use gtk::gio;
use gtk::prelude::*;
use std::path::Path;

const MEDIA_KEYS: &str = "org.gnome.settings-daemon.plugins.media-keys";
const CUSTOM: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const LIST: &str = "custom-keybindings";
pub const PATH: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/porthole/";
/// Super+Shift+H (Super+H is GNOME's hide window).
pub const KEYS: &str = "<Shift><Super>h";
pub const KEYS_SHOWN: &str = "Super+Shift+H";

/// GNOME's list of custom shortcuts with ours added or taken out; the others are kept, in order.
pub fn with(list: &[String], on: bool) -> Vec<String> {
    let mut out: Vec<String> = list.iter().filter(|p| *p != PATH).cloned().collect();
    if on {
        out.push(PATH.to_owned());
    }
    out
}

/// The command GNOME runs (it splits it as a shell would, so a path with spaces is quoted).
pub fn command(exe: &Path) -> String {
    let exe = exe.display().to_string();
    if exe.contains(|c: char| c.is_whitespace() || "'\"\\$`".contains(c)) {
        format!("'{}' --quick", exe.replace('\'', r"'\''"))
    } else {
        format!("{exe} --quick")
    }
}

fn installed() -> bool {
    gio::SettingsSchemaSource::default().is_some_and(|source| {
        source.lookup(MEDIA_KEYS, true).is_some() && source.lookup(CUSTOM, true).is_some()
    })
}

/// Whether ours is on; `None` where GNOME's schemas aren't installed.
pub fn enabled() -> Option<bool> {
    if !installed() {
        return None;
    }
    let list: Vec<String> = gio::Settings::new(MEDIA_KEYS)
        .strv(LIST)
        .iter()
        .map(|s| s.to_string())
        .collect();
    Some(list.iter().any(|p| p == PATH))
}

/// Turns ours on (pointing at `exe`) or off.
pub fn set(on: bool, exe: &Path) -> Result<(), String> {
    if !installed() {
        return Err("GNOME's keyboard settings aren't installed".into());
    }
    let media = gio::Settings::new(MEDIA_KEYS);
    let ours = gio::Settings::with_path(CUSTOM, PATH);
    let e = |e: gtk::glib::BoolError| e.to_string();
    if on {
        ours.set_string("name", "Porthole quick panel").map_err(e)?;
        ours.set_string("command", &command(exe)).map_err(e)?;
        ours.set_string("binding", KEYS).map_err(e)?;
    } else {
        for key in ["name", "command", "binding"] {
            ours.reset(key);
        }
    }
    let list: Vec<String> = media.strv(LIST).iter().map(|s| s.to_string()).collect();
    let new = with(&list, on);
    let refs: Vec<&str> = new.iter().map(String::as_str).collect();
    media.set_strv(LIST, refs.as_slice()).map_err(e)?;
    gio::Settings::sync();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list() {
        let others =
            "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom0/".to_owned();
        assert_eq!(
            with(std::slice::from_ref(&others), true),
            vec![others.clone(), PATH.to_owned()]
        );
        assert_eq!(
            with(&[PATH.to_owned(), others.clone()], true),
            vec![others.clone(), PATH.to_owned()]
        );
        assert_eq!(
            with(&[others.clone(), PATH.to_owned()], false),
            vec![others.clone()]
        );
        assert!(with(&[], false).is_empty());
    }

    #[test]
    fn commands() {
        assert_eq!(
            command(Path::new("/home/sam/.local/bin/porthole-gtk")),
            "/home/sam/.local/bin/porthole-gtk --quick"
        );
        assert_eq!(
            command(Path::new("/home/r b/it's/porthole-gtk")),
            r"'/home/r b/it'\''s/porthole-gtk' --quick"
        );
    }
}
