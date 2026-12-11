#!/bin/sh
# release-notes.sh VERSION: prints a release's notes, which are its section of CHANGELOG.md and how to install it.
# A version with a suffix, such as 0.2.0-test.1, needs no section.
set -eu
cd "$(dirname "$0")/.."
version=$1
repo=https://github.com/cdlla/keyside-app

changes=$(awk -v version="$version" '/^## / { on = ($2 == version); next } on' CHANGELOG.md)
case "$version" in
  *-*) download=$repo/releases/download/v$version ;;
  *)
    [ -n "$changes" ] || { echo "CHANGELOG.md has no section for $version" >&2; exit 1; }
    download=$repo/releases/latest/download
    ;;
esac

echo "Keyside is a desktop client for [PiKVM](https://pikvm.org), for Linux and macOS."
if [ -n "$changes" ]; then
  printf '\n## What is new\n%s\n' "$changes"
fi
cat <<END

## Install

**Linux**, on 64-bit Intel and AMD. Run the last two commands again to update:

\`\`\`sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user -y flathub org.gnome.Platform//51
curl -fLO $download/keyside-x86_64.flatpak
flatpak install --user -y --reinstall ./keyside-x86_64.flatpak
\`\`\`

**macOS:** [build it from source]($repo#install).
END
