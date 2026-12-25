#!/bin/bash
# Vérifie que le bip de tests::audio_video_sync commence à 1,000 s (à 15 ms près) sur la piste du micro.
set -e
s=$(ffmpeg -hide_banner -copyts -i "$1" -map 0:a:2 -af aresample=async=1:first_pts=0,silencedetect=n=-20dB:d=0.1 -f null - 2>&1 | sed -n 's/.*silence_end: \([0-9.]*\).*/\1/p' | head -1)
echo "bip entendu à $s s"
awk -v s="$s" 'BEGIN { exit !(s > 0.985 && s < 1.015) }'
