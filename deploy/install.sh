#!/usr/bin/env bash
# Sets up Porthole on this machine, once (deploy/INSTALL.md, also attached to every release): the updater and
# its systemd user timer, which install the latest release now and every new one after, then the agent,
# porthole.service, enabled and started. No sudo: everything goes in ~/.local and ~/.config.
#
# `--with-gui` also installs the window, porthole-gtk (it needs GTK 4.14, libadwaita 1.5 and WebKitGTK 6.0:
# Ubuntu 24.04 or newer has them with its desktop), from then on with every release.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# Run from a checkout (deploy/) or from the release tarball (porthole/share/porthole/, units in ../systemd/user).
units=$here
[[ -f $units/porthole-update.timer ]] || units=$(cd "$here/../systemd/user" && pwd)
config=${XDG_CONFIG_HOME:-$HOME/.config}
data=${XDG_DATA_HOME:-$HOME/.local/share}

mkdir -p "$config/porthole"
# Optional (deploy/README.md); only its owner should read it.
if [[ -e $config/porthole/github-token ]]; then
  chmod 600 "$config/porthole/github-token"
fi
if [[ ${1:-} == --with-gui ]]; then
  touch "$config/porthole/with-gui"
fi
install -Dm755 "$here/porthole-update" "$data/porthole/porthole-update"
install -Dm644 "$units/porthole-update.service" "$config/systemd/user/porthole-update.service"
install -Dm644 "$units/porthole-update.timer" "$config/systemd/user/porthole-update.timer"
systemctl --user daemon-reload
systemctl --user enable --now porthole-update.timer
# Installs the latest release, porthole.service with it.
systemctl --user start porthole-update.service
journalctl --user -u porthole-update.service -n 5 --no-pager
if [[ ! -x $HOME/.local/bin/porthole ]]; then
  echo "The updater didn't install Porthole; see the journal lines above." >&2
  exit 1
fi
# The agent runs whenever you're logged in. To keep it running without a login session too:
#   loginctl enable-linger "$USER"
systemctl --user enable --now porthole.service
"$HOME/.local/bin/porthole" status --offline
echo "Next: $HOME/.local/bin/porthole login"
