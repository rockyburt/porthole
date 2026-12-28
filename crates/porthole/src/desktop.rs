//! Showing notifications on the desktop: `org.freedesktop.Notifications` on the session bus (GNOME Shell,
//! KDE, mako, dunst), straight over D-Bus, no GTK.
//!
//! - `Notify` with the summary, the body (markup escaped), the buttons and hints (`urgency`, `image-path`);
//!   a tag's notification is replaced (`replaces_id`), `clear_notification` closes it.
//! - `ActionInvoked` and `NotificationClosed` come back as [`Happened`]: a button, a click on the notification
//!   (its `default` action), or the person dismissing it. Expiring or being replaced isn't dismissing.
//! - Button keys sent to the server are `porthole:<n>`, so an action HA calls `default` can't be mistaken for
//!   a click.

use crate::notification::{Button, Note};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::Path;
use zbus::{Connection, Proxy};

const DEST: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// The key of a click on the notification itself.
const DEFAULT: &str = "default";

/// What the person did with a notification.
#[derive(Debug, Clone, PartialEq)]
pub enum Happened {
    Button { note: Note, button: Button },
    Clicked { note: Note },
    Dismissed { note: Note },
}

/// Escapes what the body markup some servers read would take as tags.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The `actions` list for `Notify`: key, label, key, label...
pub fn actions(note: &Note) -> Vec<String> {
    let mut out = Vec::new();
    if note.click.is_some() {
        out.extend([DEFAULT.to_owned(), "Open".to_owned()]);
    }
    for (i, b) in note.buttons.iter().enumerate() {
        out.extend([format!("porthole:{i}"), b.label.clone()]);
    }
    out
}

struct Shown {
    note: Note,
    /// A button or click happened, so its closing isn't a dismissal.
    acted: bool,
}

pub struct Desktop {
    pub conn: Connection,
    by_tag: HashMap<String, u32>,
    shown: HashMap<u32, Shown>,
}

impl Desktop {
    /// The notification server on this session bus, if there is one.
    pub async fn connect(session: Connection) -> Option<Self> {
        let proxy = Proxy::new(&session, DEST, PATH, DEST).await.ok()?;
        let _: (String, String, String, String) =
            proxy.call("GetServerInformation", &()).await.ok()?;
        Some(Self {
            conn: session,
            by_tag: HashMap::new(),
            shown: HashMap::new(),
        })
    }

    async fn proxy(&self) -> Result<Proxy<'static>> {
        Proxy::new(&self.conn, DEST, PATH, DEST)
            .await
            .context("no notification server")
    }

    /// Shows (or, for a tag already shown, replaces) a notification.
    pub async fn show(&mut self, note: &Note, image: Option<&Path>) -> Result<u32> {
        let replaces = note
            .tag
            .as_ref()
            .and_then(|t| self.by_tag.get(t).copied())
            .unwrap_or(0);
        let mut hints: HashMap<&str, zbus::Variant<'_>> = HashMap::new();
        hints.insert("urgency", zbus::Variant::U8(note.urgency));
        let image_path = image.map(|p| p.display().to_string());
        if let Some(path) = &image_path {
            hints.insert("image-path", zbus::Variant::from(path.as_str()));
        }
        let id: u32 = self
            .proxy()
            .await?
            .call(
                "Notify",
                &(
                    "Porthole",
                    replaces,
                    "",
                    note.title.as_str(),
                    escape(&note.body),
                    actions(note),
                    hints,
                    note.expire_ms,
                ),
            )
            .await
            .context("the notification server refused it")?;
        if replaces != 0 && replaces != id {
            self.shown.remove(&replaces);
        }
        if let Some(tag) = &note.tag {
            self.by_tag.insert(tag.clone(), id);
        }
        self.shown.insert(
            id,
            Shown {
                note: note.clone(),
                acted: false,
            },
        );
        Ok(id)
    }

    /// Closes the notification with `tag`, if it's showing.
    pub async fn clear(&mut self, tag: &str) -> Result<bool> {
        let Some(id) = self.by_tag.remove(tag) else {
            return Ok(false);
        };
        self.shown.remove(&id);
        let _: () = self
            .proxy()
            .await?
            .call("CloseNotification", &(id,))
            .await
            .context("couldn't close it")?;
        Ok(true)
    }

    /// `ActionInvoked(id, key)`.
    pub fn on_action(&mut self, id: u32, key: &str) -> Option<Happened> {
        let shown = self.shown.get_mut(&id)?;
        shown.acted = true;
        if key == DEFAULT {
            return Some(Happened::Clicked {
                note: shown.note.clone(),
            });
        }
        let index: usize = key.strip_prefix("porthole:")?.parse().ok()?;
        let button = shown.note.buttons.get(index)?.clone();
        Some(Happened::Button {
            note: shown.note.clone(),
            button,
        })
    }

    /// `NotificationClosed(id, reason)`: 1 expired, 2 dismissed, 3 closed by a call, 4 other.
    pub fn on_closed(&mut self, id: u32, reason: u32) -> Option<Happened> {
        let shown = self.shown.remove(&id)?;
        if let Some(tag) = &shown.note.tag
            && self.by_tag.get(tag) == Some(&id)
        {
            self.by_tag.remove(tag);
        }
        (reason == 2 && !shown.acted).then_some(Happened::Dismissed { note: shown.note })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(click: bool, buttons: &[&str]) -> Note {
        Note {
            title: "t".into(),
            body: "b".into(),
            click: click.then(|| "/x".into()),
            buttons: buttons
                .iter()
                .map(|k| Button {
                    key: (*k).into(),
                    label: format!("{k}!"),
                    uri: None,
                })
                .collect(),
            ..Note::default()
        }
    }

    #[test]
    fn action_list() {
        assert_eq!(actions(&note(false, &[])), Vec::<String>::new());
        assert_eq!(
            actions(&note(true, &["default"])),
            ["default", "Open", "porthole:0", "default!"]
        );
        assert_eq!(escape("a < b & c > d"), "a &lt; b &amp; c &gt; d");
    }
}
