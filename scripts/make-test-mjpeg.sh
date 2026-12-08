#!/usr/bin/env bash
# Usage: make-test-mjpeg.sh <out-dir>
# Writes frame-00.jpg .. frame-09.jpg (320x240 test pattern) into <out-dir>.
set -euo pipefail
mkdir -p "$1"
ffmpeg -hide_banner -loglevel error -y -f lavfi -i "testsrc2=size=320x240:rate=10" -frames:v 10 -q:v 8 \
  -start_number 0 "$1/frame-%02d.jpg"
