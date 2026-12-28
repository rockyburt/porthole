//! Commands from HA: a notification whose message is `command_<name>`, the Android app's convention, so an
//! automation drives a phone and a computer the same way. A fixed list, each one D-Bus call or one program
//! with a checked argument; nothing here runs what HA sends as a shell command.
//!
//! | `message` | `data` | Does |
//! |---|---|---|
//! | `command_lock` | | locks the screen (logind `Session.Lock` on this user's display session) |
//! | `command_suspend` | | suspends (logind `Suspend`) |
//! | `command_screen_off` / `command_screen_on` | | turns the monitors off/on (GNOME's `DisplayConfig.PowerSaveMode`) |
//! | `command_volume` | `command`: 0–100, `mute`, `unmute` or `toggle` | the default output (`wpctl`, else `pactl`) |
//! | `command_media` | `media_command`: `play`, `pause`, `play_pause`, `next`, `previous`, `stop`; `media_package_name` picks the player | MPRIS |
//! | `command_open_url` | `url`: http(s), or a path on HA | the default browser |
//! | `command_update_sensors` | | sends the sensors now |
//!
//! `[commands] disabled` in `config.toml` turns any of them off.

use crate::notification::link;
use anyhow::{Context, Result, anyhow, bail};
use porthole_sensors::{media, session};
use serde_json::{Map, Value};
use zbus::Connection;

#[derive(Debug, Clone, PartialEq)]
pub enum Volume {
    /// 0.0 to 1.0.
    Level(f64),
    Mute,
    Unmute,
    ToggleMute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Media {
    Play,
    Pause,
    PlayPause,
    Next,
    Previous,
    Stop,
}

impl Media {
    /// The MPRIS method.
    pub fn method(self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::Pause => "Pause",
            Self::PlayPause => "PlayPause",
            Self::Next => "Next",
            Self::Previous => "Previous",
            Self::Stop => "Stop",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Lock,
    Suspend,
    ScreenOff,
    ScreenOn,
    Volume(Volume),
    Media {
        action: Media,
        player: Option<String>,
    },
    OpenUrl(String),
    UpdateSensors,
}

fn text(data: &Map<String, Value>, key: &str) -> Option<String> {
    match data.get(key)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `command_<name>` and its data as a command, or why not.
pub fn parse(name: &str, data: &Map<String, Value>) -> Result<Command, String> {
    Ok(match name {
        "command_lock" => Command::Lock,
        "command_suspend" => Command::Suspend,
        "command_screen_off" => Command::ScreenOff,
        "command_screen_on" => Command::ScreenOn,
        "command_update_sensors" => Command::UpdateSensors,
        "command_volume" => {
            let arg = text(data, "command")
                .ok_or("command_volume needs data.command (0–100, mute, unmute or toggle)")?;
            Command::Volume(match arg.to_lowercase().as_str() {
                "mute" => Volume::Mute,
                "unmute" => Volume::Unmute,
                "toggle" | "mute_toggle" => Volume::ToggleMute,
                n => {
                    let level: f64 = n
                        .parse()
                        .map_err(|_| format!("command_volume: {arg:?} isn't 0–100"))?;
                    if !(0.0..=100.0).contains(&level) {
                        return Err(format!("command_volume: {level} isn't 0–100"));
                    }
                    Volume::Level(level / 100.0)
                }
            })
        }
        "command_media" => {
            let arg =
                text(data, "media_command").ok_or("command_media needs data.media_command")?;
            let action = match arg.to_lowercase().as_str() {
                "play" => Media::Play,
                "pause" => Media::Pause,
                "play_pause" => Media::PlayPause,
                "next" => Media::Next,
                "previous" => Media::Previous,
                "stop" => Media::Stop,
                other => {
                    return Err(format!(
                        "command_media: {other:?} isn't play, pause, play_pause, next, previous or stop"
                    ));
                }
            };
            Command::Media {
                action,
                player: text(data, "media_package_name"),
            }
        }
        "command_open_url" => {
            Command::OpenUrl(text(data, "url").ok_or("command_open_url needs data.url")?)
        }
        other => return Err(format!("{other} isn't a command Porthole has")),
    })
}

/// The `wpctl` arguments for a volume change (PipeWire), else `pactl`'s (PulseAudio).
pub fn volume_args(volume: &Volume) -> (Vec<String>, Vec<String>) {
    match volume {
        Volume::Level(l) => (
            vec![
                "set-volume".into(),
                "@DEFAULT_AUDIO_SINK@".into(),
                format!("{l:.2}"),
            ],
            vec![
                "set-sink-volume".into(),
                "@DEFAULT_SINK@".into(),
                format!("{}%", (l * 100.0).round()),
            ],
        ),
        Volume::Mute | Volume::Unmute | Volume::ToggleMute => {
            let (w, p) = match volume {
                Volume::Mute => ("1", "1"),
                Volume::Unmute => ("0", "0"),
                _ => ("toggle", "toggle"),
            };
            (
                vec!["set-mute".into(), "@DEFAULT_AUDIO_SINK@".into(), w.into()],
                vec!["set-sink-mute".into(), "@DEFAULT_SINK@".into(), p.into()],
            )
        }
    }
}

/// The player a media command is for: the one named (any case: its bus name or identity contains the name,
/// or the name contains its bus name's first part, so Android's `com.spotify.music` finds `spotify`), else the
/// one the media sensor shows (playing, else paused), else the first.
pub fn choose<'a>(players: &'a [media::Player], wanted: Option<&str>) -> Option<&'a media::Player> {
    if let Some(w) = wanted {
        let w = w.to_lowercase();
        return players.iter().find(|p| {
            let bus = p.bus_name.to_lowercase();
            let short = bus
                .trim_start_matches("org.mpris.mediaplayer2.")
                .split('.')
                .next()
                .unwrap_or_default()
                .to_owned();
            bus.contains(&w)
                || p.identity.to_lowercase().contains(&w)
                || (!short.is_empty() && w.contains(&short))
        });
    }
    media::pick(players).or_else(|| players.first())
}

/// What runs commands: the buses, HA's base (for links) and the sensors' "send now".
pub struct Runner {
    pub system: Option<Connection>,
    pub session: Option<Connection>,
    pub base: String,
    pub disabled: Vec<String>,
    pub update_sensors: tokio::sync::mpsc::UnboundedSender<()>,
    /// The volume tools, `wpctl` and `pactl` (tests point them elsewhere).
    pub tools: (String, String),
}

impl Runner {
    pub async fn run(&self, name: &str, data: &Map<String, Value>) -> Result<()> {
        if self.disabled.iter().any(|d| d == name) {
            bail!("{name} is turned off in config.toml");
        }
        let command = parse(name, data).map_err(|e| anyhow!(e))?;
        match command {
            Command::Lock => {
                let system = self.system.as_ref().context("no system bus")?;
                let session = session::display_session(system)
                    .await
                    .context("no graphical session to lock")?;
                let proxy = zbus::Proxy::new(
                    system,
                    "org.freedesktop.login1",
                    session,
                    "org.freedesktop.login1.Session",
                )
                .await?;
                let _: () = proxy
                    .call("Lock", &())
                    .await
                    .context("logind refused to lock")?;
            }
            Command::Suspend => {
                let system = self.system.as_ref().context("no system bus")?;
                let proxy = zbus::Proxy::new(
                    system,
                    "org.freedesktop.login1",
                    "/org/freedesktop/login1",
                    "org.freedesktop.login1.Manager",
                )
                .await?;
                // Not interactive: there's nobody to answer a password prompt.
                let _: () = proxy
                    .call("Suspend", &(false,))
                    .await
                    .context("logind refused to suspend")?;
            }
            Command::ScreenOff | Command::ScreenOn => {
                let session = self.session.as_ref().context("no session bus")?;
                let proxy = zbus::Proxy::new(
                    session,
                    "org.gnome.Mutter.DisplayConfig",
                    "/org/gnome/Mutter/DisplayConfig",
                    "org.gnome.Mutter.DisplayConfig",
                )
                .await?;
                // 0 on, 3 off (DPMS).
                let mode: i32 = if command == Command::ScreenOff { 3 } else { 0 };
                proxy
                    .set_property("PowerSaveMode", mode)
                    .await
                    .map_err(|e| anyhow!("GNOME's display settings refused: {e}"))?;
            }
            Command::Volume(volume) => {
                let (wpctl, pactl) = volume_args(&volume);
                let first = tokio::process::Command::new(&self.tools.0)
                    .args(&wpctl)
                    .output()
                    .await;
                match first {
                    Ok(out) if out.status.success() => {}
                    _ => {
                        let out = tokio::process::Command::new(&self.tools.1)
                            .args(&pactl)
                            .output()
                            .await
                            .context("neither wpctl nor pactl is here")?;
                        if !out.status.success() {
                            bail!("pactl: {}", String::from_utf8_lossy(&out.stderr).trim());
                        }
                    }
                }
            }
            Command::Media { action, player } => {
                let session = self.session.as_ref().context("no session bus")?;
                let players = media::players(session).await;
                let target = choose(&players, player.as_deref()).context("no media player")?;
                let proxy = zbus::Proxy::new(
                    session,
                    target.bus_name.as_str(),
                    "/org/mpris/MediaPlayer2",
                    "org.mpris.MediaPlayer2.Player",
                )
                .await?;
                let _: () = proxy
                    .call(action.method(), &())
                    .await
                    .context("the player refused")?;
            }
            Command::OpenUrl(target) => {
                let url = link(&self.base, &target)
                    .context("only http(s) links or paths on Home Assistant are opened")?;
                open(&self.base, &url)?;
            }
            Command::UpdateSensors => {
                let _ = self.update_sensors.send(());
            }
        }
        Ok(())
    }
}

/// The window, `porthole-gtk`, installed beside this binary (the updater puts both in `~/.local/bin`).
pub fn window_binary() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let gtk = exe.parent()?.join("porthole-gtk");
    gtk.is_file().then_some(gtk)
}

/// What opens a link: the window for HA's own pages when it's installed, else the default browser.
pub fn opener(base: &str, url: &str, window: &Option<std::path::PathBuf>) -> std::ffi::OsString {
    match window {
        Some(gtk) if crate::notification::is_home_assistant(base, url) => {
            gtk.clone().into_os_string()
        }
        _ => "xdg-open".into(),
    }
}

/// Opens a link: HA's pages in the window when it's installed, anything else in the default browser. tokio
/// reaps the child, so a long-running agent leaves no zombies.
pub fn open(base: &str, url: &str) -> Result<()> {
    let program = opener(base, url, &window_binary());
    tokio::process::Command::new(&program)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("couldn't open {url}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn data(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn parses() {
        let none = Map::new();
        assert_eq!(parse("command_lock", &none), Ok(Command::Lock));
        assert_eq!(parse("command_suspend", &none), Ok(Command::Suspend));
        assert_eq!(parse("command_screen_off", &none), Ok(Command::ScreenOff));
        assert_eq!(
            parse("command_update_sensors", &none),
            Ok(Command::UpdateSensors)
        );
        assert_eq!(
            parse("command_volume", &data(json!({"command": 35}))),
            Ok(Command::Volume(Volume::Level(0.35)))
        );
        assert_eq!(
            parse("command_volume", &data(json!({"command": "MUTE"}))),
            Ok(Command::Volume(Volume::Mute))
        );
        assert!(parse("command_volume", &data(json!({"command": 140}))).is_err());
        assert!(parse("command_volume", &data(json!({"command": "loud"}))).is_err());
        assert!(parse("command_volume", &none).is_err());
        assert_eq!(
            parse(
                "command_media",
                &data(json!({"media_command": "play_pause", "media_package_name": "spotify"}))
            ),
            Ok(Command::Media {
                action: Media::PlayPause,
                player: Some("spotify".into())
            })
        );
        assert!(parse("command_media", &data(json!({"media_command": "eject"}))).is_err());
        assert_eq!(
            parse("command_open_url", &data(json!({"url": "/lovelace/0"}))),
            Ok(Command::OpenUrl("/lovelace/0".into()))
        );
        // The Android app has these; Porthole doesn't, and says so.
        assert!(parse("command_activity", &none).is_err());
        assert!(parse("command_dnd", &none).is_err());
    }

    #[test]
    fn openers() {
        let base = "https://homeassistant.example.lan";
        let gtk = Some(std::path::PathBuf::from(
            "/home/sam/.local/bin/porthole-gtk",
        ));
        assert_eq!(
            opener(base, "https://homeassistant.example.lan/lovelace/0", &gtk),
            "/home/sam/.local/bin/porthole-gtk"
        );
        assert_eq!(opener(base, "https://example.com/", &gtk), "xdg-open");
        assert_eq!(
            opener(base, "https://homeassistant.example.lan/lovelace/0", &None),
            "xdg-open"
        );
    }

    #[test]
    fn volume() {
        let (w, p) = volume_args(&Volume::Level(0.35));
        assert_eq!(w, ["set-volume", "@DEFAULT_AUDIO_SINK@", "0.35"]);
        assert_eq!(p, ["set-sink-volume", "@DEFAULT_SINK@", "35%"]);
        assert_eq!(
            volume_args(&Volume::ToggleMute).0,
            ["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]
        );
    }

    #[test]
    fn players() {
        let p = |bus: &str, id: &str, status: &str| media::Player {
            bus_name: format!("org.mpris.MediaPlayer2.{bus}"),
            identity: id.into(),
            status: status.into(),
            title: None,
            artist: None,
        };
        let ps = [
            p("firefox.instance_1_2", "Firefox", "Paused"),
            p("spotify", "Spotify", "Playing"),
        ];
        assert_eq!(choose(&ps, None).unwrap().identity, "Spotify");
        assert_eq!(choose(&ps, Some("FIREFOX")).unwrap().identity, "Firefox");
        assert_eq!(
            choose(&ps, Some("com.spotify.music")).unwrap().identity,
            "Spotify"
        );
        assert!(choose(&ps, Some("vlc")).is_none());
        assert_eq!(choose(&ps, Some("spotify")).unwrap().identity, "Spotify");
        assert!(choose(&[], None).is_none());
    }
}

/// The runner against fake logind, GNOME DisplayConfig and MPRIS services on a private `dbus-daemon`, and
/// stand-in volume tools that record their arguments.
#[cfg(test)]
mod on_a_bus {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    use std::sync::{Arc, Mutex};
    use zbus::{ObjectPath, OwnedObjectPath, connection, interface};

    type Log = Arc<Mutex<Vec<String>>>;

    struct User;
    #[interface(name = "org.freedesktop.login1.User")]
    impl User {
        #[zbus(property)]
        fn display(&self) -> (String, OwnedObjectPath) {
            (
                "2".into(),
                ObjectPath::try_from("/org/freedesktop/login1/session/_32")
                    .unwrap()
                    .into(),
            )
        }
    }
    struct Session(Log);
    #[interface(name = "org.freedesktop.login1.Session")]
    impl Session {
        fn lock(&self) {
            self.0.lock().unwrap().push("lock".into());
        }
    }
    struct Manager(Log);
    #[interface(name = "org.freedesktop.login1.Manager")]
    impl Manager {
        fn suspend(&self, interactive: bool) {
            self.0
                .lock()
                .unwrap()
                .push(format!("suspend interactive={interactive}"));
        }
    }
    struct Display(Log, i32);
    #[interface(name = "org.gnome.Mutter.DisplayConfig")]
    impl Display {
        #[zbus(property)]
        fn power_save_mode(&self) -> i32 {
            self.1
        }
        #[zbus(property)]
        fn set_power_save_mode(&mut self, mode: i32) {
            self.1 = mode;
            self.0
                .lock()
                .unwrap()
                .push(format!("power_save_mode={mode}"));
        }
    }
    struct Player(Log, &'static str);
    #[interface(name = "org.mpris.MediaPlayer2.Player")]
    impl Player {
        #[zbus(property)]
        fn playback_status(&self) -> String {
            self.1.into()
        }
        fn play_pause(&self) {
            self.0
                .lock()
                .unwrap()
                .push(format!("{} play_pause", self.1));
        }
        fn next(&self) {
            self.0.lock().unwrap().push(format!("{} next", self.1));
        }
    }

    fn tool(dir: &std::path::Path, name: &str, log: &std::path::Path, ok: bool) -> String {
        let path = dir.join(name);
        let exit = if ok { 0 } else { 1 };
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho \"{name} $*\" >> '{}'\nexit {exit}\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        path.display().to_string()
    }

    #[tokio::test]
    async fn commands_reach_their_services() {
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim().to_owned();
        let log: Log = Arc::default();
        let _services = connection::Builder::address(address.as_str())
            .name("org.freedesktop.login1")
            .name("org.gnome.Mutter.DisplayConfig")
            .serve_at("/org/freedesktop/login1/user/self", User)
            .serve_at("/org/freedesktop/login1/session/_32", Session(log.clone()))
            .serve_at("/org/freedesktop/login1", Manager(log.clone()))
            .serve_at("/org/gnome/Mutter/DisplayConfig", Display(log.clone(), 0))
            .build()
            .await
            .unwrap();
        let _firefox = connection::Builder::address(address.as_str())
            .name("org.mpris.MediaPlayer2.firefox.instance_1_2")
            .serve_at("/org/mpris/MediaPlayer2", Player(log.clone(), "Paused"))
            .build()
            .await
            .unwrap();
        let _spotify = connection::Builder::address(address.as_str())
            .name("org.mpris.MediaPlayer2.spotify")
            .serve_at("/org/mpris/MediaPlayer2", Player(log.clone(), "Playing"))
            .build()
            .await
            .unwrap();
        let bus = connection::Builder::address(address.as_str())
            .build()
            .await
            .unwrap();

        let dir = std::env::temp_dir().join(format!("porthole-commands-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tools_log = dir.join("tools.log");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut runner = Runner {
            system: Some(bus.clone()),
            session: Some(bus.clone()),
            base: "https://homeassistant.example.lan".into(),
            disabled: vec![],
            update_sensors: tx,
            tools: (
                tool(&dir, "wpctl", &tools_log, true),
                tool(&dir, "pactl", &tools_log, true),
            ),
        };
        let none = Map::new();
        let data = |v: Value| v.as_object().cloned().unwrap();

        runner.run("command_lock", &none).await.unwrap();
        runner.run("command_suspend", &none).await.unwrap();
        runner.run("command_screen_off", &none).await.unwrap();
        runner.run("command_screen_on", &none).await.unwrap();
        runner
            .run(
                "command_media",
                &data(json!({"media_command": "play_pause"})),
            )
            .await
            .unwrap();
        runner
            .run(
                "command_media",
                &data(
                    json!({"media_command": "next", "media_package_name": "org.mozilla.firefox"}),
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            [
                "lock",
                "suspend interactive=false",
                "power_save_mode=3",
                "power_save_mode=0",
                "Playing play_pause",
                "Paused next",
            ]
        );

        runner
            .run("command_volume", &data(json!({"command": 40})))
            .await
            .unwrap();
        // wpctl failing (PulseAudio, no PipeWire): pactl instead.
        runner.tools.0 = tool(&dir, "wpctl-broken", &tools_log, false);
        runner
            .run("command_volume", &data(json!({"command": "mute"})))
            .await
            .unwrap();
        let tools = std::fs::read_to_string(&tools_log).unwrap();
        assert_eq!(
            tools.lines().collect::<Vec<_>>(),
            [
                "wpctl set-volume @DEFAULT_AUDIO_SINK@ 0.40",
                "wpctl-broken set-mute @DEFAULT_AUDIO_SINK@ 1",
                "pactl set-sink-mute @DEFAULT_SINK@ 1",
            ]
        );

        runner.run("command_update_sensors", &none).await.unwrap();
        assert_eq!(rx.try_recv(), Ok(()));

        runner.disabled = vec!["command_lock".into()];
        let err = runner.run("command_lock", &none).await.unwrap_err();
        assert!(err.to_string().contains("turned off"), "{err}");
        assert!(
            runner
                .run(
                    "command_media",
                    &data(json!({"media_command": "next", "media_package_name": "vlc"}))
                )
                .await
                .is_err()
        );
        assert!(
            runner
                .run(
                    "command_open_url",
                    &data(json!({"url": "file:///etc/passwd"}))
                )
                .await
                .is_err()
        );
        assert_eq!(log.lock().unwrap().len(), 6, "nothing more ran");

        let _ = daemon.kill();
        let _ = daemon.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
