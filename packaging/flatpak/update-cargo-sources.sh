#!/usr/bin/env bash
# Generate packaging/flatpak/cargo-sources.json from Cargo.lock.
# Run from anywhere; the output file is gitignored.
set -euo pipefail

GEN_SHA256=0a2db6be87d75910facef28ab46d4d6460802e8419ab850d0caa6a364d26b380 # sha256 of the script at that commit
GEN_COMMIT=9d86d336a39b9af38b86f114b6ce5820fe260f91 # flatpak/flatpak-builder-tools master, 2026-12-09

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "The generator needs Python's aiohttp and tomlkit (for example: pip install aiohttp tomlkit)."
echo "This script never installs them."

curl -fsSL -o "$tmp/flatpak-cargo-generator.py" \
  "https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/${GEN_COMMIT}/cargo/flatpak-cargo-generator.py"

actual="$(shasum -a 256 "$tmp/flatpak-cargo-generator.py" | cut -d' ' -f1)"
if [ "$actual" != "$GEN_SHA256" ]; then
  echo "flatpak-cargo-generator.py sha256 mismatch: expected $GEN_SHA256, got $actual" >&2
  exit 1
fi

cd "$root"
python3 "$tmp/flatpak-cargo-generator.py" Cargo.lock -o packaging/flatpak/cargo-sources.json
echo "Wrote packaging/flatpak/cargo-sources.json"
