#!/usr/bin/env bash
# Generate packaging/flatpak/cargo-sources.json from Cargo.lock.
# Run from anywhere; the output file is gitignored.
set -euo pipefail

GEN_COMMIT=9d86d336a39b9af38b86f114b6ce5820fe260f91 # flatpak/flatpak-builder-tools master, 2026-12-09

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "The generator needs Python's aiohttp and tomlkit (for example: pip install aiohttp tomlkit)."
echo "This script never installs them."

curl -fsSL -o "$tmp/flatpak-cargo-generator.py" \
  "https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/${GEN_COMMIT}/cargo/flatpak-cargo-generator.py"

cd "$root"
python3 "$tmp/flatpak-cargo-generator.py" Cargo.lock -o packaging/flatpak/cargo-sources.json
echo "Wrote packaging/flatpak/cargo-sources.json"
