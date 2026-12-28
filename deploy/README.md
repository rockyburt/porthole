# Deploy

Merging to `main` makes a release, and every machine set up with `INSTALL.md` installs it by itself.

1. **CI** (`.github/workflows/ci.yml`): `package` builds a release on the `ubuntu-24.04` runner (old enough a glibc for
   every machine), packs it with `deploy/package.sh` and tests the updater against that tarball
   (`deploy/test_porthole_update.py`). On `main`, once `rust`, `version` (the version went up,
   `scripts/check-version.sh`) and `package` pass, `release` publishes it as the GitHub release tagged
   `build-<commit>` and titled `<version>+<commit>` (e.g. `0.1.0+a5dd018`), with
   `porthole-x86_64-linux.tar.gz` and `porthole-gtk-x86_64-linux.tar.gz` (the window), each with its
   `.sha256`, and `INSTALL.md`, marked latest only if it's still `main`'s newest commit.
   The newest 20 releases are kept.
2. **Each machine**: the systemd user timer `porthole-update.timer` runs `porthole-update` a minute after login
   and every 5 minutes. When the latest release isn't the installed one it downloads it, checks the checksum
   and that the binary's libraries resolve, installs into `~/.local` and `~/.config/systemd/user` (the
   binary, the agent's unit `porthole.service`, and the updater and its units themselves), then restarts the
   agent if it's running. Where `~/.config/porthole/with-gui` exists (`install.sh --with-gui`) it installs
   the window too (`~/.local/bin/porthole-gtk`, its desktop file and icon), checked the same way; if either
   fails, neither is installed.

## One-time setup on a machine

Follow `INSTALL.md` (this folder; attached to every release too). It needs no checkout, as `install.sh` is in the
agent's tarball. From a checkout, `deploy/install.sh` does the same: it installs the updater and its units,
enables the timer and runs it once (which installs the latest release), then enables and starts
`porthole.service` and prints `porthole status`. `--with-gui` installs the window too, from then on with every
release (run it again with the flag on a machine already set up).

## Options

Each is a file in `~/.config/porthole/`:

- `with-gui`: install the window too (`install.sh --with-gui` makes it).
- `github-token`: a GitHub token (fine-grained, **Contents: read**), for a private fork. This repository needs
  none: the updater reads the latest release's tag from the website and asks the API, which allows 60 calls an
  hour without a token, only when there's something new.
- `report-to`: the address of a Loki server, such as `http://loki.example.lan:3100`, for one line about each run,
  labelled `{job="desktop-update", app="porthole", host}`. Without it, what happened is only in the journal.

  ```
  event=installed version=build-a5dd018 commit=a5dd018 previous=build-1234abc release=0.1.0+a5dd018
  event=failed version=build-a5dd018 commit=a5dd018 release=0.1.0+a5dd018 reason="checksum mismatch"
  event=checked version=build-a5dd018
  ```

  While the server can't be reached they wait in `~/.local/state/porthole/unsent.jsonl`.

## Day to day

- The agent: `systemctl --user status porthole`, `journalctl --user -u porthole -f`
- Reload its config after editing `~/.config/porthole/config.toml`: `systemctl --user reload porthole`
- What happened with updates: `journalctl --user -u porthole-update -n 20`
- What's installed: `porthole status`, or `cat ~/.local/state/porthole/installed`
- Check now: `systemctl --user start porthole-update`
- Roll back: mark an older release latest (`gh release edit build-<commit> --latest` or the release page);
  the machines install it within 5 minutes. Merging a fix moves latest forward again.
- Stop updates: `systemctl --user disable --now porthole-update.timer`
