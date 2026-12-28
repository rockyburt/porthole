# Porthole

A Home Assistant companion for Linux, in Rust. It registers a computer with HA as a `mobile_app` device (as the
Android and iOS apps do) and reports sensors, shows notifications and runs commands HA sends.

## Rules

- **Anyone can read this repository.** No real addresses, machine names, tokens or details of anyone's home, in
  code, tests, docs, commits or pull requests: `https://ha.example.com`, `office-desktop`, `/home/sam`.
- **No GUI required.** Everything HA-facing lives in the `porthole` agent and its CLI, which link no GTK or
  WebKit and work on a headless box. The optional window, `porthole-gtk`, is its own crate, outside the
  default build (`default-members`), and only talks to the agent over D-Bus.
- **No location.** Only phones count for presence: Porthole never sends `update_location`, and its
  `device_tracker` stays out of every `person`.
- **No shell command runner.** Commands from HA are a fixed list (`command_lock`, `command_suspend`, ...).
- Sign-in is HA's OAuth with a loopback redirect (works over `ssh -L`). Tokens go in the Secret Service
  keyring or, headless, `systemd-creds`; never in plain files, logs or commits.
- Times people read are AM/PM ("7:00 AM").

## Layout

- `crates/porthole-core`: `paths` (XDG directories), `config` (`config.toml`, unknown keys refused, URLs
  checked, `[server]` with no default address, `secret_store`, `[quick]`; `set_quick_entities` and `set_server`
  rewrite the favourites and the addresses with toml_edit, keeping the rest), `quick` (which entities can be
  favourites and what pressing one calls: toggle, run, press; never locks or covers; `Item` from HA's states),
  `device` (this machine as HA sees it: hostname, DMI manufacturer and model with Lenovo's `product_version`
  rule and firmware placeholders dropped, os-release, kernel, and a device id hashed from `/etc/machine-id` with
  the app id, never the raw id), and `ha`, HA's API, read against HA's own `auth` and `mobile_app` source:
  - `ha::auth`: the loopback client (`http://127.0.0.1:<port>/`, redirect `/callback`, which HA accepts
    without fetching anything), PKCE S256, the authorize URL, `parse_callback` (state checked),
    `exchange_code`, `refresh` (no new refresh token), `revoke` (`/auth/revoke`).
  - `ha::mobile_app`: `Registration::for_device` (HA requires manufacturer and model, so `Unknown` /
    `Linux computer` stand in), `register` (201 or an error), `Webhook::send`, with only `data` encrypted and
    `type` outside, answers decrypted, 410 as `HaError::Gone`; HA answers 200 `{}` to what it couldn't read,
    so `get_config` and `update_registration` check their answers. `Webhook`'s `Debug` hides its fields.
  - `ha::crypto`: NaCl secretbox as PyNaCl: base64 of nonce + box, key the hex-decoded secret; decrypting
    falls back to the legacy key (the secret's first 32 bytes) that HA uses until a hex payload arrives.
    Tested against vectors made with PyNaCl.
  - `ha::server`: `internal_url` when it answers within 3 s, else `external_url` (one is enough). The probe
    asks for `/manifest.json` (public), never `/api/`: HA counts a tokenless 401 there as a failed login, towards
    `ip_ban_enabled`'s threshold.
  - `ha::websocket`: `Socket` (tokio-tungstenite, rustls with the system's roots): `auth_required` →
    `auth` → `auth_ok` (`auth_invalid` is `HaError::Auth`), growing ids, `subscribe_push` (the push
    channel with `support_confirm`), `confirm`, `ping`; `parse` reads events, results and pongs.
  - `ha::tokens`: access tokens from the refresh token, refreshed a minute before they expire.
  - `ha::rest`: `call_service`, `state` (404 is `None`), `states`; `tests/fake_rest.rs`.
    `Webhook::fire_event` for notification events.
  - `tests/fake_ha.rs`: an axum fake HA with HA's rules (PKCE, encryption required, 410), end to end;
    `tests/fake_ws.rs`: the WebSocket client against a fake channel.
- `crates/porthole-sensors`: `Spec` (built with `const fn`s: `sensor`/`binary`, `class`, `unit`,
  `measurement`, `diagnostic`, `every`; `icon` always set, as `mobile_app` defaults to a phone), `Value`,
  `Reading` (`register()` and `update()` are the webhook payloads) and the `Provider` trait (`read()` returns
  what the source has now; nothing when it isn't on this machine, so only what's there gets registered).
  Providers: `system` (`/proc`, `statvfs`, os-release), `hwmon` (CPU temperature by chip and label, fastest
  fan), `devices` (camera: `/dev/video*` open in `/proc/*/fd`; microphone: ALSA capture `RUNNING`), and over
  D-Bus through `bus` (property at a time, uncached, 3 s timeout, missing = `None`): `battery` (UPower),
  `session` (logind `user/self` Display session's hints, Mutter's idle time, GNOME's screen saver; also
  `sleep_watch` and `inhibit_sleep` for the agent), `network` (NetworkManager), `media` (MPRIS),
  `power_profile`. `time::iso8601` for timestamp sensors. Files are read under a root and buses are passed
  in, so `tests/fake_bus.rs` runs them against fake services on a private `dbus-daemon`.
- `crates/porthole`: the `porthole` binary (clap; errors print as one line, exit 1).
  - `addresses`: HA's addresses. `load` is how every command reads `config.toml`: with no address there, the
    registration's. `ask` prompts, `save` writes them to `config.toml`.
  - `login`: refuses if registered (`--force` re-registers and revokes the old token), picks the address
    (`--server`, `config.toml`'s, or asks) and checks the credential store before the sign-in (a store failing
    after registering would leave a device in HA nothing can use), serves the callback on `127.0.0.1:8768`
    (`--port`), registers, saves (the address to `config.toml`), checks `get_config`, and reloads the agent.
  - `logout`: revokes the refresh token, deletes the credentials and `registration.toml`. The device stays
    in HA until deleted there.
  - `store`: the credentials (refresh token, webhook id, secret) in the keyring (oo7) or `systemd-creds
    --user` (`credentials.cred`, systemd 256+). `Credentials`' `Debug` hides them.
  - `registration`: `registration.toml`, the non-secret half (server, client id, device name and id, store,
    HA's and Porthole's versions); `notify_service` slugifies the name as HA does.
  - `agent` (`run`): connecting (`update_registration`, `get_config`; backoff 30 s to 15 min), then the
    sensors every 10 s; three failed rounds and it connects again (picking the address again); 410 waits for
    a new sign-in, any other answer from HA is tried again (while it starts it answers webhooks with an
    empty 200). Holds a logind delay lock: on sleep or shutdown it sends `power_state` and `active` off,
    then lets go; on waking it reconnects. SIGHUP reloads, SIGTERM/Ctrl+C stops.
  - `sensors`: the providers on whichever buses exist; registers each sensor once per connection, sends what
    changed past its `every`, everything every 15 min; follows HA's answers (disabled: stop; not registered:
    register again) and `get_config`'s disabled entities; `[sensors] disabled` in config keeps one out.
    `porthole sensors` prints them, read locally.
  - `notification`: what a pushed event means (`read`: show, `clear_notification`, `command_*`, `TTS`), as
    the phone apps read `data` (tag, actions, `URI` buttons, clickAction/url, image, importance, timeout,
    sticky); `link` opens only http(s) or HA paths; `event_data` for the action and cleared events.
  - `desktop`: `org.freedesktop.Notifications` over zbus (`Notify` with escaped body, `porthole:<n>` button
    keys, `urgency` and `image-path` hints; tags replace and clear); `on_action`/`on_closed` turn signals
    into `Happened` (a closing after a press isn't a dismissal).
  - `push`: the push task, spawned by the agent while connected and aborted with the connection: token,
    socket, subscribe, confirm each event, ping every 30 s, reconnect 5 s to 5 min; images fetched to
    `$XDG_RUNTIME_DIR/porthole/images` (with the token when they're HA's, 10 MB at most); `xdg-open` through
    tokio so children are reaped. Its `end_to_end` test runs a fake HA and a fake notification server.
  - `commands`: `command_*` notifications, Android's names and `data` (`parse`, pure): lock and suspend
    (logind), screen off/on (Mutter `DisplayConfig.PowerSaveMode` 3/0), volume (`wpctl`, else `pactl`, the
    argument checked), media (MPRIS; `choose` matches Android package names), open URL (`link` rules;
    `open` hands HA's own links to `porthole-gtk` when it's installed beside the binary, else `xdg-open`),
    update sensors (a channel to the agent's tick). `[commands] disabled` refuses one. `Runner` holds the
    buses; its `on_a_bus` test runs fake logind, DisplayConfig and MPRIS services and stand-in tools.
  - `cli`: `notify-test` (`notify.mobile_app_<name>`), `call` (`domain.service` checked, JSON object data)
    and `state` (attributes, "changed 4 min ago": no clock time, so no time zone or AM/PM question),
    signed in as this machine.
  - `status`: renders through `status::render`, tested on its exact text. Without `--offline` it runs the
    agent's `connect` (so it sends `update_registration` too).
  - `service`: the agent's D-Bus service on the session bus, `com.burtsresidence.Porthole.Agent` at
    `/com/burtsresidence/Porthole`, interface `com.burtsresidence.Porthole1`: `Status` and `Sensors` (JSON
    text) and `AccessToken` (token, server, seconds left), from `Shared`, which the agent fills as it
    connects, drops, and syncs sensors. Only the user's own session bus reaches it. Also `Favourites`,
    `Choices` (JSON `quick::Item`s), `Activate(entity_id)` and `SetFavourites(as)`, through `quick`.
  - `quick`: the favourites' side of the agent: `session` (address and token), `favourites`, `choices`,
    `activate` (5 s timeout), `set_favourites` (config.toml written beside and renamed over; tells the tray
    through `Shared::changed`).
  - `tray`: the agent's StatusNotifierItem and `com.canonical.dbusmenu` menu on its own connection
    (zbus 6; `ksni` wants zbus 5). `entries`/`click`/`props`/`layout` are pure; it registers with
    `org.kde.StatusNotifierWatcher` whenever one appears, refreshes on `AboutToShow`, after a press, on
    `Shared::changed` and every 5 min. Its `on_a_bus` test runs a fake watcher and a fake HA. The menu ends
    with About Porthole (`porthole-gtk --about`) or, without the window, a line with the version.
    `tray::icon`: a one-colour (symbolic) icon built into the binary
    (`data/icons/hicolor/symbolic/apps/`), written to `$XDG_RUNTIME_DIR/porthole/icons` at start and named as
    `IconThemePath`, plus the same shapes drawn as `IconPixmap`s; `user-home-symbolic` if it can't be written.
- `crates/porthole-gtk` (GTK 4.14, libadwaita 1.5, WebKitGTK 6.0; app id `com.burtsresidence.Porthole`):
  - `bridge`: HA's frontend's external-app bridge, pure and tested: `getExternalAuth` /
    `revokeExternalAuth` (callback names checked, replies built with serde_json), `externalBus` (`config/get`
    always answered, `config_screen/show` opens settings, phone-only questions refused), `same_origin`,
    `start_url`.
  - `agent`: calls to the agent's service (a tokio runtime of its own; `NOT_RUNNING` when nothing owns the
    name).
  - `window`: one window; the agent's status decides between HA's page and a status page (not running, not
    signed in, not connected), and whether the header has a button for the page `[window]` names; script message
    handlers for the bridge; HA's origin stays, other links and new windows go to `gtk::UriLauncher`; a crashed
    web process reloads.
  - `settings` (`adw::PreferencesDialog`: the connection, Open at login, the quick panel's favourites
    (`matching`, `moved`, saved through the agent) and shortcut, the sensors) and `autostart`
    (`~/.config/autostart`).
  - `window::about` (`--about`, `app.about`, from the tray): the window with its About dialog (version).
  - `quick`: the quick panel (`--quick`, `app.quick`; a second `--quick` goes to the running instance):
    favourites as switch and button rows from the agent, read again every 5 s; closes on Escape or losing
    focus.
  - `shortcut`: the GNOME custom shortcut (`media-keys` `custom-keybindings`, our path `.../porthole/`,
    Super+Shift+H, `porthole-gtk --quick`); off where those schemas aren't installed.
- `data/porthole.service`: the agent's systemd user unit. `data/com.burtsresidence.Porthole.desktop` and
  `data/icons/`: the window's desktop entry and icon.
- `deploy/`: `package.sh` (the agent's tarball, and the window's when it's built), `porthole-update` (the
  updater, Python standard library; the window only where `with-gui` is set, a
  token only if `github-token` has one, reports to Loki only where `report-to` says) with its timer and
  service, its offline test `test_porthole_update.py`, `install.sh` for the one-time setup
  (`--with-gui` for the window; also in the agent's tarball, so it runs from there or a checkout),
  `INSTALL.md` (that setup on Ubuntu 26.04 from a release, attached to every release) and `README.md`.
- `LICENSE` (MIT). `about.toml` lists the licences a dependency may have and `about.hbs` lays out
  `THIRD-PARTY.txt`, which `deploy/package.sh` makes with cargo-about for each tarball; a crate under any
  other licence fails CI's `package` job.

## Conventions

- Rust 1.99.0 (`rust-toolchain.toml`; bump CI's with it), edition 2024, `unsafe_code` forbidden,
  `unwrap_used` denied outside tests.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass, and the same
  with `-p porthole-gtk` (CI's `package` job, which has the GTK libraries).
- Pure logic goes where it can be tested on text or a fixture directory (`Device::detect_from`,
  `Config::parse`, `Paths::from_vars`), with the I/O wrapper kept thin.
- Every PR raises `[workspace.package] version` in `Cargo.toml` (minor for a feature, patch for a fix or
  chore) and ends its title with `(x.y.z)`; `scripts/check-version.sh` enforces it in CI.

## Deploy

Merging to `main` releases `build-<commit>` and every machine's `porthole-update` timer installs it within
5 minutes and restarts the agent; `deploy/README.md` has the details and the one-time setup. Nothing is
installed by hand.

## Checking it

```sh
cargo build && target/debug/porthole status --offline
target/debug/porthole run          # Ctrl+C to stop; kill -HUP reloads config.toml
cargo run -p porthole-gtk          # the window, against the running agent
cargo build --release -p porthole -p porthole-gtk && deploy/package.sh dist \
  && python3 -I deploy/test_porthole_update.py dist/porthole-x86_64-linux.tar.gz
```
