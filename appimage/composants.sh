#!/bin/bash
# Compile les seuls morceaux de GStreamer et de PipeWire dont Sillage a besoin.
# Usage : appimage/composants.sh <dossier de travail>   ->   <dossier>/prefixe
set -euo pipefail
GST=1.28.10; PW=1.6.12
mkdir -p "$1"; cd "$1"; P=$PWD/prefixe
[ -f "$P/fini-$GST-$PW" ] && exit 0
[ -d venv ] || python3 -m venv venv; . venv/bin/activate; pip -q install 'meson>=1.4,<2' packaging setuptools
clone() { [ -d "$3" ] || git clone -q --depth 1 -b "$2" "https://github.com/$1" "$3"; }
clone GStreamer/gstreamer $GST gst & clone PipeWire/pipewire $PW pw-$PW & wait
[ -f gst/b/build.ninja ] || meson setup gst/b gst --prefix="$P" --libdir=lib --buildtype=release -Dauto_features=disabled --wrap-mode=nofallback \
  -Dbase=enabled -Dgood=enabled -Dbad=enabled -Dtools=enabled \
  -Dgstreamer:tools=enabled -Dgstreamer:check=enabled -Dgstreamer:coretracers=disabled \
  -Dgst-plugins-base:videorate=enabled -Dgst-plugins-base:videoconvertscale=enabled \
  -Dgst-plugins-good:isomp4=enabled -Dgst-plugins-bad:va=enabled -Dgst-plugins-bad:videoparsers=enabled \
  ${ESSAI:+-Dgst-plugins-bad:svtav1=enabled} >gst.log 2>&1 || { tail -30 gst.log; exit 1; }
ninja -C gst/b install >>gst.log 2>&1 || { tail -30 gst.log; exit 1; }
export PKG_CONFIG_PATH="$P/lib/pkgconfig"
[ -f pw-$PW/b/build.ninja ] || meson setup pw-$PW/b pw-$PW --prefix="$P" --libdir=lib --buildtype=release -Dauto_features=disabled \
  -Dgstreamer=enabled -Dsession-managers=[] -Dexamples=disabled -Dtests=disabled >pw.log 2>&1 || { tail -30 pw.log; exit 1; }
ninja -C pw-$PW/b src/gst/libgstpipewire.so >>pw.log 2>&1 || { tail -30 pw.log; exit 1; }
cp pw-$PW/b/src/gst/libgstpipewire.so "$P/lib/gstreamer-1.0/"
cp gst/subprojects/gstreamer/COPYING "$P/GStreamer-LGPL.txt"; cp pw-$PW/COPYING "$P/PipeWire-MIT.txt"
cat > "$P/SOURCES.txt" <<F
Sources des composants libres inclus, compilés sans modification :
GStreamer $GST (LGPL 2.1) : https://github.com/GStreamer/gstreamer/tree/$GST
PipeWire $PW (MIT) : https://github.com/PipeWire/pipewire/tree/$PW
GLib, libffi, PCRE2 et Orc : paquets sources d'Ubuntu 24.04, https://packages.ubuntu.com/noble/
F
touch "$P/fini-$GST-$PW"
