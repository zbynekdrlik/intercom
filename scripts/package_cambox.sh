#!/usr/bin/env bash
# Package intercom-cambox. CI runs this for every push, and the release publishes the very package
# its own run built, so a test package and a release differ only by their commit.
#   scripts/package_cambox.sh <binary> <output directory>
set -euo pipefail

binary="$1"
out="$2"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
name="intercom-cambox-linux-amd64.tar.gz"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
install -m 0755 "$binary" "$stage/intercom-cambox"
install -m 0644 \
  "$root/systemd/intercom-cambox.service" \
  "$root/cambox/intercom-cambox.example.toml" \
  "$root/cambox/button-vectors.json" \
  "$root/cambox/README.md" \
  "$root/cambox/status-sample.json" \
  "$stage/"
"$stage/intercom-cambox" --check-config --config "$stage/intercom-cambox.example.toml"

mkdir -p "$out"
# The same files always give the same bytes.
tar --sort=name --mtime='UTC 2026-01-01' --owner=0 --group=0 --numeric-owner --format=gnu \
  -C "$stage" -cf - README.md button-vectors.json intercom-cambox intercom-cambox.example.toml \
  intercom-cambox.service status-sample.json | gzip -n > "$out/$name"
(cd "$out" && sha256sum "$name" > "$name.sha256" && cat "$name.sha256")
