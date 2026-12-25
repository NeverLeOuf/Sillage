#!/bin/bash
# Fabrique dans /tmp/s les petits flux vidéo lus par « cargo test » (demande ffmpeg).
set -e; mkdir -p /tmp/s; cd /tmp/s
f() { ffmpeg -v error -y -f lavfi -i "testsrc2=s=$1:r=60:d=2.5" -g 60 -bf 0 -pix_fmt yuv420p "${@:2}"; }
f 1920x1080 -c:v libx264 -preset ultrafast -x264-params aud=1 a.h264
f 1920x1080 -c:v libx265 -preset ultrafast -x265-params aud=1:log-level=0 a.hevc
f 1920x1080 -c:v libsvtav1 -preset 12 -svtav1-params pred-struct=1 -f obu a.av1
f 1920x1082 -c:v libsvtav1 -preset 12 -svtav1-params pred-struct=1 -f obu b.av1
