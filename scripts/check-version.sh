#!/usr/bin/env bash
# Fails unless the workspace version in Cargo.toml at HEAD is strictly greater than at the base ref ($1):
# every pull request raises it (minor for a feature, patch for a fix or chore). CI runs it against the pull
# request's base, and on main against HEAD^.
set -euo pipefail
cd "$(dirname "$0")/.."
base=${1:?usage: scripts/check-version.sh <base-ref>}

# The version line of [workspace.package] in Cargo.toml at a ref.
version_at() {
  git show "$1:Cargo.toml" | awk '
    /^\[/ { section = $0 }
    section == "[workspace.package]" && /^version[[:space:]]*=/ {
      gsub(/^version[[:space:]]*=[[:space:]]*"|"[[:space:]]*$/, ""); print; exit
    }'
}

head=$(version_at HEAD)
# The repository's first commit has nothing before it. (cat-file names the parents even in a shallow clone.)
if [[ $base == HEAD^ ]] && ! git cat-file -p HEAD | sed '/^$/q' | grep -q '^parent '; then
  echo "The first commit, at $head."
  exit 0
fi
if ! git rev-parse --verify --quiet "$base^{commit}" >/dev/null; then
  echo "::error file=Cargo.toml::Can't find $base; fetch it first."
  exit 1
fi
if ! git cat-file -e "$base:Cargo.toml" 2>/dev/null; then
  echo "No Cargo.toml at $base; HEAD is $head."
  exit 0
fi
if ! old=$(version_at "$base" 2>/dev/null); then
  echo "::error file=Cargo.toml::Can't read Cargo.toml at $base; fetch it first."
  exit 1
fi
if [[ -z $head ]]; then
  echo "::error file=Cargo.toml::No version in [workspace.package] at HEAD."
  exit 1
fi
if [[ -z $old ]]; then
  echo "No workspace version at $base; HEAD is $head."
  exit 0
fi
if [[ $head == "$old" || $(printf '%s\n%s\n' "$old" "$head" | sort -V | tail -n1) != "$head" ]]; then
  echo "::error file=Cargo.toml::The workspace version must go up: it is $head here and $old at $base. Raise it in Cargo.toml's [workspace.package] (minor for a feature, patch for a fix or chore), and end the pull request's title with the new version, as (x.y.z)."
  exit 1
fi
echo "Version $old → $head."
