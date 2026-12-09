#!/bin/bash
# Launcher for PiKVM Desktop Viewer.app, installed as Contents/MacOS/pikvm-desktop-viewer by make-app.sh.
# Points GStreamer, GDK-Pixbuf and GLib at the bundled copies, then runs the real binary.
set -euo pipefail

RES="$(cd "$(dirname "$0")/../Resources" && pwd)"
CACHE="$HOME/Library/Caches/io.github.cdlla.pikvm-desktop-viewer"
mkdir -p "$CACHE"

export GST_PLUGIN_SYSTEM_PATH_1_0="$RES/lib/gstreamer-1.0"
export GST_PLUGIN_PATH_1_0="$RES/lib/gstreamer-1.0"
export GST_PLUGIN_SCANNER_1_0="$RES/libexec/gst-plugin-scanner"
export GST_REGISTRY_1_0="$CACHE/gst-registry.bin"
export XDG_DATA_DIRS="$RES/share"
# Only the bundled (empty) module folder: the bundled GLib has Homebrew's module path compiled in.
export GIO_MODULE_DIR="$RES/lib/gio/modules"
unset GIO_EXTRA_MODULES

# loaders.cache holds the placeholder @BUNDLE_RESOURCES@; write a copy with this bundle's path.
# Escape the characters sed treats specially in a replacement (and the | delimiter).
res_escaped="$(printf '%s' "$RES" | sed 's/[&|\\]/\\&/g')"
sed "s|@BUNDLE_RESOURCES@|$res_escaped|g" "$RES/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache" > "$CACHE/loaders.cache.$$"
mv -f "$CACHE/loaders.cache.$$" "$CACHE/loaders.cache"
export GDK_PIXBUF_MODULE_FILE="$CACHE/loaders.cache"

exec "$(dirname "$0")/pikvm-desktop-viewer-bin" "$@"
