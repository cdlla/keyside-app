#!/usr/bin/env bash
# Usage: make-test-clip.sh <WxH> <seconds> <out>
set -euo pipefail
ffmpeg -hide_banner -loglevel error -y -f lavfi -i "testsrc2=size=$1:rate=30" -t "$2" \
  -c:v libx264 -profile:v baseline -level 4.1 -pix_fmt yuv420p -bf 0 -g 15 -keyint_min 15 -sc_threshold 0 \
  -tune zerolatency -x264-params aud=1:repeat-headers=1 -f h264 "$3"
