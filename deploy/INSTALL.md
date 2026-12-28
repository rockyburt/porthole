# Installing Porthole on Ubuntu 26.04 LTS

Porthole connects this computer to Home Assistant as a `mobile_app` device: sensors, notifications, commands
from HA, a tray menu and a quick panel. This guide sets it up once; after that every new release installs
itself within 5 minutes. Everything goes in your home directory (`~/.local`, `~/.config`); only step 1 uses
`sudo`.

It works the same on Ubuntu 24.04. Each release carries this file, so it matches that release.

## 1. The window's libraries (skip on a headless machine)

The agent needs nothing beyond a standard Ubuntu. The optional window, `porthole-gtk`, needs GTK 4,
libadwaita and WebKitGTK 6.0; Ubuntu Desktop usually has them already, and this is a no-op if so:

```sh
sudo apt install libgtk-4-1 libadwaita-1-0 libwebkitgtk-6.0-4
```

## 2. Download and check the release

From the [latest release](https://github.com/rockyburt/porthole/releases/latest), download
`porthole-x86_64-linux.tar.gz` and `porthole-x86_64-linux.tar.gz.sha256` into one folder, then in that folder:

```sh
sha256sum -c porthole-x86_64-linux.tar.gz.sha256      # must say: OK
tar -xzf porthole-x86_64-linux.tar.gz
```

## 3. Install

```sh
porthole/share/porthole/install.sh --with-gui     # leave out --with-gui on a headless machine
```

It installs the updater and its timer, which installs the latest release, then starts the agent
(`porthole.service`) and prints `porthole status`. The downloaded files can be deleted afterwards. If
`~/.local/bin` wasn't on your `PATH` before, log out and in once (Ubuntu adds it when the folder exists).

## 4. Sign in to Home Assistant

```sh
~/.local/bin/porthole login
```

It asks for Home Assistant's address (and a second one for away from home, if you have it), then opens Home
Assistant's sign-in in your browser. Afterwards the computer shows up in Home Assistant under
Settings › Devices & services › Mobile App, with `notify.mobile_app_<computer name>`.

Then, in Home Assistant, Settings › People › you: remove `device_tracker.<computer name>`. Home Assistant
adds a new Mobile App device's tracker to the person who signed it in. Porthole sends no location, so it
stays `unknown`, but only phones should count for presence.

Over SSH, with no browser on the machine: forward the sign-in port first, `ssh -L 8768:127.0.0.1:8768
<machine>`, run `porthole login` there and open the address it prints on your own computer.

## 5. Check it

```sh
porthole status                                   # signed in, connected, sensors
systemctl --user status porthole porthole-update.timer
```

- **Tray:** a ring with a house in the top bar. Ubuntu's desktop shows tray icons out of the box; if none
  appears, `busctl --user list | grep StatusNotifierWatcher` prints nothing, which means no tray host is
  running (on plain GNOME, install the AppIndicator extension).
- **Quick panel:** Super+Shift+H, once added in the window's Settings › Quick panel.
- **Window:** Porthole in the app grid.

## Updates, problems, removal

- Updates are automatic; `journalctl --user -u porthole-update -n 20` shows what happened, and
  `systemctl --user start porthole-update` checks now.
- The agent's log: `journalctl --user -u porthole -f`.
- Remove it: `porthole logout` (signs out and revokes the token; then delete the device in Home Assistant),
  `systemctl --user disable --now porthole porthole-update.timer`, then delete `~/.local/bin/porthole*`,
  `~/.local/share/porthole`, `~/.config/porthole` and `~/.config/systemd/user/porthole*`.
