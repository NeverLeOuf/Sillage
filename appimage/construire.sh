#!/bin/bash
# Assemble l'AppImage. Usage : appimage/construire.sh <programme> <composants> <fichier de sortie>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); prog=$1; P=$2/prefixe; out=$3
D=$(mktemp -d)/AppDir; U=$D/usr; S=/usr/lib/x86_64-linux-gnu
mkdir -p $U/{bin,lib/gstreamer-1.0,libexec,share/licenses}
cp "$prog" $U/bin/sillage; ln -s usr/bin/sillage $D/AppRun
cp $P/bin/gst-{launch,inspect}-1.0 $U/bin/; cp $P/libexec/gstreamer-1.0/gst-plugin-scanner $U/libexec/
for p in coreelements isomp4 pipewire va videoparsersbad videorate ${ESSAI:+svtav1 videoconvertscale}; do cp $P/lib/gstreamer-1.0/libgst$p.so $U/lib/gstreamer-1.0/; done
# Bibliothèques GStreamer réellement utilisées, plus GLib.
export LD_LIBRARY_PATH=$P/lib
for l in $(ldd $U/bin/gst-* $U/lib/gstreamer-1.0/*.so $U/libexec/* | awk '{print $3}' | grep "^$P/lib" | sort -u); do cp -L $l $U/lib/; done
for l in glib-2.0.so.0 gobject-2.0.so.0 gmodule-2.0.so.0 ffi.so.8 pcre2-8.so.0 orc-0.4.so.0; do cp -L $S/lib$l $U/lib/; done
unset LD_LIBRARY_PATH
# Essai sur un système dont PipeWire est trop ancien.
[ -z "${ESSAI:-}" ] || cp -L $2/pw-*/b/src/pipewire/libpipewire-0.3.so.0 $U/lib/
# libva, libdrm et libpipewire viennent du système : ils doivent correspondre à son pilote et à son bureau.
strip --strip-unneeded $U/bin/* $U/lib/*.so* $U/lib/gstreamer-1.0/*.so $U/libexec/* 2>/dev/null || true
cp $P/{GStreamer-LGPL,PipeWire-MIT,SOURCES}.txt $U/share/licenses/
for p in libglib2.0-0t64 libffi8 libpcre2-8-0 liborc-0.4-0t64; do cp /usr/share/doc/$p/copyright $U/share/licenses/$p.txt; done
cp $here/sillage.png $D/; ln -s sillage.png $D/.DirIcon
cat > $D/sillage.desktop <<F
[Desktop Entry]
Type=Application
Name=Sillage
Comment=Enregistreur de jeu léger
Exec=sillage
Icon=sillage
Categories=AudioVideo;Recorder;
Terminal=false
StartupWMClass=sillage
F
R=$P/runtime
[ -f $R ] || curl -sSfL -o $R https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
echo "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d  $R" | sha256sum -c --quiet
mksquashfs $D $D.sq -root-owned -noappend -comp zstd -quiet -no-progress
mkdir -p "$(dirname "$out")"; cat $R $D.sq > "$out"; chmod +x "$out"; rm -r "$(dirname $D)"
