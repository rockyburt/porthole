#!/usr/bin/env bash
# Packs a release build into porthole-x86_64-linux.tar.gz (+ .sha256), laid out as porthole-update installs
# it (plus install.sh, so a new machine needs no checkout), and INSTALL.md, and, when
# target/release/porthole-gtk was built too, the window into porthole-gtk-x86_64-linux.tar.gz. Each tarball has
# LICENSE and THIRD-PARTY.txt, the notices of the crates in its binary (cargo-about, with about.toml).
# Run by CI's package job after `cargo build --release --locked -p porthole -p porthole-gtk`.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-dist}
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

# licences <crate> <root>: LICENSE and THIRD-PARTY.txt in the tarball's share/doc.
licences() {
  install -Dm644 LICENSE "$2/share/doc/$1/LICENSE"
  if command -v cargo-about >/dev/null; then
    cargo-about generate --locked --fail -m "crates/$1/Cargo.toml" -c about.toml about.hbs -o "$2/share/doc/$1/THIRD-PARTY.txt"
  else
    # Fine for a try on one machine; CI checks that what it publishes has it.
    echo "no cargo-about, so no THIRD-PARTY.txt (cargo install --locked cargo-about --features cli)" >&2
  fi
}

root=$stage/porthole
install -Dm755 target/release/porthole "$root/bin/porthole"
install -Dm755 deploy/porthole-update "$root/share/porthole/porthole-update"
install -Dm755 deploy/install.sh "$root/share/porthole/install.sh"
install -Dm644 deploy/porthole-update.service "$root/share/systemd/user/porthole-update.service"
install -Dm644 deploy/porthole-update.timer "$root/share/systemd/user/porthole-update.timer"
install -Dm644 data/porthole.service "$root/share/systemd/user/porthole.service"
licences porthole "$root"
mkdir -p "$out"
# The install guide goes on the release beside the tarballs.
cp deploy/INSTALL.md "$out/INSTALL.md"
tar -C "$stage" -czf "$out/porthole-x86_64-linux.tar.gz" porthole
(cd "$out" && sha256sum porthole-x86_64-linux.tar.gz > porthole-x86_64-linux.tar.gz.sha256)

if [[ -x target/release/porthole-gtk ]]; then
  gui=$stage/porthole-gtk
  install -Dm755 target/release/porthole-gtk "$gui/bin/porthole-gtk"
  install -Dm644 data/com.burtsresidence.Porthole.desktop "$gui/share/applications/com.burtsresidence.Porthole.desktop"
  install -Dm644 data/icons/hicolor/scalable/apps/com.burtsresidence.Porthole.svg \
    "$gui/share/icons/hicolor/scalable/apps/com.burtsresidence.Porthole.svg"
  licences porthole-gtk "$gui"
  tar -C "$stage" -czf "$out/porthole-gtk-x86_64-linux.tar.gz" porthole-gtk
  (cd "$out" && sha256sum porthole-gtk-x86_64-linux.tar.gz > porthole-gtk-x86_64-linux.tar.gz.sha256)
fi
