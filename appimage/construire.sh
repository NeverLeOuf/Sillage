#!/bin/bash
# Assemble l'AppImage. Usage : appimage/construire.sh <programme> <composants> <fichier de sortie>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); prog=$1; P=$2/prefixe; out=$3
D=$(mktemp -d)/AppDir; U=$D/usr; S=/usr/lib/x86_64-linux-gnu
mkdir -p $U/{bin,lib/gstreamer-1.0,share/licenses}
cp "$prog" $U/bin/sillage; ln -s usr/bin/sillage $D/AppRun
for p in coreelements pipewire va videoparsersbad videorate videoconvertscale ${ESSAI:+svtav1}; do cp $P/lib/gstreamer-1.0/libgst$p.so $U/lib/gstreamer-1.0/; done
# Bibliothèques GStreamer réellement utilisées.
export LD_LIBRARY_PATH=$P/lib
for l in $(ldd $U/bin/sillage $U/lib/gstreamer-1.0/*.so | awk '{print $3}' | grep "^$P/lib" | sort -u); do cp -L $l $U/lib/; done
cp -L $S/liborc-0.4.so.0 $U/lib/
unset LD_LIBRARY_PATH
# Encodeur logiciel des essais, et PipeWire si celui du système est trop ancien.
[ -z "${ESSAI:-}" ] || cp -L $S/libSvtAv1Enc.so.1 $U/lib/
[ -z "${PW_INCLUS:-}" ] || cp -L $2/pw-*/b/src/pipewire/libpipewire-0.3.so.0 $U/lib/
# Chaque bibliothèque cherche d'abord ses voisines de l'AppImage, jamais celles du dossier de compilation.
patchelf --set-rpath '$ORIGIN' $U/lib/*.so*; patchelf --set-rpath '$ORIGIN/..' $U/lib/gstreamer-1.0/*.so
# libva, libdrm et libpipewire viennent du système : ils doivent correspondre à son pilote et à son bureau.
# GLib aussi : ses bibliothèques (glib, gobject, gio...) doivent toutes avoir la même version, et une GLib
# plus récente que celle de la compilation convient toujours.
strip --strip-unneeded $U/bin/* $U/lib/*.so* $U/lib/gstreamer-1.0/*.so 2>/dev/null || true
cp $here/FDK-AAC.txt $U/share/licenses/
cp $here/../assets/LICENCES-POLICES.txt $U/share/licenses/
cp $P/{GStreamer-LGPL,PipeWire-MIT,SOURCES}.txt $U/share/licenses/
cp /usr/share/doc/liborc-0.4-0t64/copyright $U/share/licenses/liborc.txt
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
