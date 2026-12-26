#!/bin/bash
# Essai complet du moteur sans carte AMD : faux portail, faux son, serveur RTMP local, encodeur logiciel.
# Usage : dbus-run-session tests/moteur.sh <programme> <mots de « sillage moteur »...>
here=$(cd "$(dirname "$0")" && pwd)
export FAUSSE_CARTE=1 GST_REGISTRY_FORK=no
if [ -z "$FAUX_ECRAN" ]; then
    gcc -O2 -w "$here/faux_kwin.c" -o /tmp/faux_kwin_test $(pkg-config --cflags --libs libpipewire-0.3) || exit 1
    export FAUX_ECRAN="/tmp/faux_kwin_test ${HZ:-144} 0x0200000000000002 0"
fi
if [ -z "$MOTEUR" ]; then exec env MOTEUR=1 "$here/son.sh" "$0" "$@"; fi
${PY:-/usr/bin/python3.12} "$here/portail.py" >/tmp/portail.log 2>&1 & sleep 0.7
# Caméra factice : « jpeg » ou « raw ».
[ -z "$CAMERA" ] || { f=video/x-raw,format=YUY2,width=1280,height=720,framerate=30/1
    [ $CAMERA = raw ] && enc= || { enc='! jpegenc'; f=video/x-raw,format=I420,width=1280,height=720,framerate=30/1; }
    gst-launch-1.0 -q videotestsrc is-live=true pattern=smpte ! $f $enc ! pipewiresink mode=provide stream-properties='p,media.class=Video/Source,media.role=Camera,node.name=webcam,node.description=Webcam' >/tmp/cam.log 2>&1 & sleep 1; }
rm -f /tmp/stream.flv
[ -z "$RTMP" ] || { timeout 60 ffmpeg -v warning -y -listen 1 -i rtmp://127.0.0.1:19350/app/cle -c copy /tmp/stream.flv >/tmp/rtmp.log 2>&1 & sleep 0.5; }
timeout 100 "$1" moteur "${@:2}"
sleep 1; pkill -f faux_kwin_test; kill $(jobs -p) 2>/dev/null
