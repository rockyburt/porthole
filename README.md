# Porthole

A Home Assistant companion for Linux. A *porthole* is the small window in a ship's side: you look through it at
the house, and the house looks back at the machine.

Porthole registers a computer with Home Assistant as a `mobile_app` device, as the Android and iOS apps do:
sensors (battery, idle, screen lock, Wi-Fi, camera and microphone in use, media, CPU, temperatures),
notifications with actions, and commands from HA (lock, suspend, volume, media). The agent and its CLI,
`porthole`, need no GUI; the optional window, `porthole-gtk`, shows HA's own frontend.

`porthole login` registers the machine with HA; the agent reports its sensors, shows HA's notifications and runs
the commands HA sends; `porthole-gtk` opens HA signed in as this machine, and the quick panel and the tray hold
your favourites.

Porthole sends no location, so a computer never counts for presence, and it runs no shell commands for HA, only
the fixed list below. It isn't made or endorsed by the Home Assistant project.

To install it on Ubuntu, follow [`deploy/INSTALL.md`](deploy/INSTALL.md): new releases then install themselves.

## Build

```sh
cargo build --release      # target/release/porthole (the agent and CLI)
cargo test
cargo build --release -p porthole-gtk   # target/release/porthole-gtk (the window)
```

No system libraries are needed for the agent. The window needs GTK 4.14, libadwaita 1.5 and WebKitGTK 6.0
(Ubuntu 24.04 or newer; to build, `libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev`); it's left out of a
plain `cargo build`.

## Use

```sh
porthole login             # sign in in a browser; registers this machine as a mobile_app device
porthole status            # version, config, this device, the registration, whether HA answers
porthole sensors           # this machine's sensors and their values now (read here, nothing sent)
porthole notify-test       # HA sends this machine a notification (the agent must be running)
porthole call light.toggle '{"entity_id": "light.kitchen"}'   # a service, as this machine
porthole state sensor.office_temperature                      # an entity's state and attributes
porthole logout            # end the sign-in; the device stays in HA until deleted there
porthole run               # the agent (normally porthole.service, a systemd user unit)
```

`login` asks for Home Assistant's address the first time and saves it in `config.toml`; `--server
https://ha.example.com` gives it instead, or moves to another Home Assistant. It listens on `127.0.0.1:8768`
for the browser to come back. Signing in on another computer, forward it first:
`ssh -L 8768:127.0.0.1:8768 <this machine>`. The refresh token and the webhook's id and secret go in the
keyring (GNOME Keyring, KWallet) or, with no keyring, `systemd-creds --user` (systemd 256+); never a plain
file.

Config is `~/.config/porthole/config.toml` (all optional; `porthole login` fills in `[server]`):

```toml
device_name = "office-desktop"   # default: the hostname
secret_store = "auto"                # or "keyring", "systemd-creds"

[sensors]
idle_after = 300                     # seconds without input before "Active" turns off
disabled = ["wifi_bssid"]            # never sent (or turn a sensor off in HA instead)

[commands]
disabled = []                        # e.g. ["command_suspend"]

[quick]
entities = ["light.office", "scene.movie_night"]   # favourites (or choose them in the window's settings)
tray = true                          # the tray icon, where GNOME's AppIndicator extension is on

[window]
page = "/energy"                     # a page of Home Assistant's with a button of its own in the window
page_name = "Energy"

[server]
internal_url = "http://homeassistant.local:8123"   # tried first; one address is enough
external_url = "https://ha.example.com"            # used when that one doesn't answer
```

## Sensors

Each is registered only where the machine has its source, and sent when it changes (CPU, memory, disk,
load, temperature, fan and Wi-Fi signal at most once a minute), and every 15 minutes regardless. Turning one
off in HA stops Porthole sending it.

| Sensor | Source |
|---|---|
| `battery_level`, `battery_state`, `charger` | UPower |
| `screen_locked`, `active` (unlocked and used within `idle_after`) | logind; GNOME's idle monitor and screen saver |
| `power_state` (`on`, `suspended`, `off`) | logind's sleep and shutdown signals, sent under a delay lock |
| `connection_type`, `wifi_ssid`, `wifi_signal`, `wifi_bssid`, `ip_address` | NetworkManager |
| `camera_in_use`, `microphone_in_use` | open `/dev/video*`; running ALSA capture streams |
| `media` (`playing`, `paused`, `idle`; title, artist, player) | MPRIS |
| `power_profile` | power-profiles-daemon |
| `cpu_usage`, `load_1m`, `memory_used`, `disk_free`, `last_boot`, `kernel`, `distribution` | `/proc`, `statvfs`, os-release |
| `cpu_temperature`, `fan_speed` | hwmon (coretemp, k10temp, thinkpad) |

No location: only phones count for presence. HA still adds each new `mobile_app` device's tracker to the
person who signed it in: remove it there (Settings › People), as `deploy/INSTALL.md` says.

## Notifications

`notify.mobile_app_<name>` reaches the machine over HA's WebSocket push channel (each one confirmed, as HA
wants within 10 s) and shows on the desktop through `org.freedesktop.Notifications`, read as the phone apps
read the same call, so one automation can notify a phone and a computer:

| In the call | On the desktop |
|---|---|
| `message`, `title` | body (markup escaped) and summary |
| `data.tag` | replaces the notification with that tag; `message: clear_notification` closes it |
| `data.actions` (`action`, `title`) | buttons, firing `mobile_app_notification_action` (with `action`, `tag`, `message`, `title` and the call's `data`); `action: URI` with `uri` opens the link instead |
| `data.clickAction` / `data.url` | opened on a click (http(s), or a path on HA) |
| `data.image` | shown (HA's own fetched with the token) |
| `data.importance` / `data.priority` | `min`/`low` low urgency, `max` critical |
| `data.timeout`, `data.sticky` | seconds before it closes; stays until dismissed |

Dismissing one fires `mobile_app_notification_cleared`. With no notification server (a server, an SSH box)
notifications are written to the journal.

## Commands

A notification whose message is `command_<name>` is a command, as the Android app takes them, so one
automation can lock a phone and a computer alike. A fixed list, each one D-Bus call or one tool with a
checked argument; nothing HA sends is run as a shell command.

| `message` | `data` | Does |
|---|---|---|
| `command_lock` | | locks the screen (logind) |
| `command_suspend` | | suspends (logind) |
| `command_screen_off`, `command_screen_on` | | monitors off/on (GNOME) |
| `command_volume` | `command`: 0–100, `mute`, `unmute`, `toggle` | default output (`wpctl`, else `pactl`) |
| `command_media` | `media_command`: `play`, `pause`, `play_pause`, `next`, `previous`, `stop`; `media_package_name` picks the player (Android's `com.spotify.music` finds Spotify) | MPRIS |
| `command_open_url` | `url`: http(s), or a path on HA | default browser |
| `command_update_sensors` | | sends the sensors now |

```yaml
action: notify.mobile_app_office_desktop
data:
  message: command_lock
```

`[commands] disabled = ["command_suspend"]` in `config.toml` refuses any of them.

## The window

`porthole-gtk` (Porthole in the app grid) is Home Assistant's own frontend in a WebKitGTK window, signed in
as this machine: it asks the agent for an access token over D-Bus, as the frontend asks the iOS app, so
there's no second login and nothing is stored. It needs the agent running and signed in, and says so
otherwise.

- Back and Home in the header, and a button for the page `[window]` in `config.toml` names, if any; Reload
  (Ctrl+R), Settings (Ctrl+,), About and Quit (Ctrl+Q) in the menu.
- Links on HA's address stay in the window; anything else opens in the browser. Notification links and
  `command_open_url` paths on HA open in the window when it's installed.
- Settings (also "App configuration" in HA's own menu): this computer as HA knows it, the sensors being
  sent with their values, and Open at login.
- HA's Log out doesn't sign the machine out: that's `porthole logout`.

The agent's D-Bus service, `com.burtsresidence.Porthole.Agent` on the session bus
(`/com/burtsresidence/Porthole`, `com.burtsresidence.Porthole1`: `Status`, `Sensors`, `AccessToken`,
`Favourites`, `Choices`, `Activate`, `SetFavourites`), is what the window uses; only the user's own session
can reach it.

## The quick panel and the tray

Favourites, one click each: lights, switches, fans and `input_boolean`s toggle; scenes and scripts run;
buttons press. Locks and covers can't be favourites, so a stray click never opens a door. Choose them in
Settings › Quick panel (or `[quick] entities`); the agent keeps them and makes every call to HA.

- **The quick panel**, `porthole-gtk --quick`: a small window with the favourites as switches and buttons,
  Open Home Assistant and Edit. Escape or clicking elsewhere closes it. Settings › Quick panel turns on a
  GNOME custom shortcut for it, Super+Shift+H (change the keys in GNOME's Settings › Keyboard).
- **The tray**: the agent's own StatusNotifierItem, shown where GNOME's AppIndicator extension (or KDE) is
  on: HA's state, the favourites (toggles ticked when on), the quick panel and Open Home Assistant. It
  needs no window installed (Open Home Assistant then opens the browser). `[quick] tray = false` turns it
  off; the agent reads that when it starts.

Releases and updates: [`deploy/README.md`](deploy/README.md).

Licence: MIT ([`LICENSE`](LICENSE)). Each release's tarballs carry it with `THIRD-PARTY.txt`, the notices of the crates in
them.
