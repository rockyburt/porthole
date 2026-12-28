//! What's playing, from MPRIS players on the session bus (`org.mpris.MediaPlayer2.*`): `playing` if any
//! player is, else `paused` if any is, else `idle`; the title, artist and player as attributes.

use crate::bus::{names, prop};
use crate::{Provider, Reading, Reads, Spec, Value};
use std::collections::HashMap;
use zbus::Connection;
use zbus::OwnedVariant as OwnedValue;

pub const MEDIA: Spec = Spec::sensor("media", "Media", "mdi:music");

const PATH: &str = "/org/mpris/MediaPlayer2";

/// One player's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    /// Its name on the bus, `org.mpris.MediaPlayer2.<name>`.
    pub bus_name: String,
    pub identity: String,
    pub status: String,
    pub title: Option<String>,
    pub artist: Option<String>,
}

/// The player that speaks for the machine: the first playing, else the first paused.
pub fn pick(players: &[Player]) -> Option<&Player> {
    players
        .iter()
        .find(|p| p.status == "Playing")
        .or_else(|| players.iter().find(|p| p.status == "Paused"))
}

fn text(metadata: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let value = metadata.get(key)?.clone();
    if let Ok(s) = String::try_from(value.clone()) {
        return Some(s).filter(|s| !s.is_empty());
    }
    // xesam:artist is a list of names.
    let list: Vec<String> = value.try_into().ok()?;
    Some(list.join(", ")).filter(|s| !s.is_empty())
}

/// Every MPRIS player on the bus, by bus name.
pub async fn players(conn: &Connection) -> Vec<Player> {
    let mut out = Vec::new();
    let mut bus_names: Vec<String> = names(conn)
        .await
        .into_iter()
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
        .collect();
    bus_names.sort();
    for name in bus_names {
        let player = "org.mpris.MediaPlayer2.Player";
        let status: String = prop(conn, &name, PATH, player, "PlaybackStatus")
            .await
            .unwrap_or_default();
        let metadata: HashMap<String, OwnedValue> = prop(conn, &name, PATH, player, "Metadata")
            .await
            .unwrap_or_default();
        let identity: String = prop(conn, &name, PATH, "org.mpris.MediaPlayer2", "Identity")
            .await
            .unwrap_or_else(|| {
                name.trim_start_matches("org.mpris.MediaPlayer2.")
                    .to_owned()
            });
        out.push(Player {
            title: text(&metadata, "xesam:title"),
            artist: text(&metadata, "xesam:artist"),
            bus_name: name,
            identity,
            status,
        });
    }
    out
}

pub struct Media {
    conn: Option<Connection>,
}

impl Media {
    pub fn new(session: Option<Connection>) -> Self {
        Self { conn: session }
    }
}

impl Provider for Media {
    fn name(&self) -> &'static str {
        "mpris"
    }

    fn read(&mut self) -> Reads<'_> {
        Box::pin(async move {
            let Some(conn) = &self.conn else {
                return Vec::new();
            };
            let players = players(conn).await;
            let reading = match pick(&players) {
                Some(p) => {
                    let mut r = Reading::new(MEDIA, Value::text(p.status.to_lowercase()))
                        .with("player", p.identity.clone());
                    if let Some(t) = &p.title {
                        r = r.with("title", t.clone());
                    }
                    if let Some(a) = &p.artist {
                        r = r.with("artist", a.clone());
                    }
                    r
                }
                None => Reading::new(MEDIA, Value::text("idle")),
            };
            vec![reading]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(id: &str, status: &str) -> Player {
        Player {
            bus_name: format!("org.mpris.MediaPlayer2.{id}"),
            identity: id.into(),
            status: status.into(),
            title: None,
            artist: None,
        }
    }

    #[test]
    fn playing_wins() {
        let ps = [
            player("Firefox", "Paused"),
            player("Spotify", "Playing"),
            player("VLC", "Stopped"),
        ];
        assert_eq!(pick(&ps).map(|p| p.identity.as_str()), Some("Spotify"));
        assert_eq!(pick(&ps[..1]).map(|p| p.identity.as_str()), Some("Firefox"));
        assert_eq!(pick(&ps[2..]), None);
    }
}
