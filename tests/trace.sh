#!/bin/bash
export APPIMAGE_EXTRACT_AND_RUN=1 PY=/usr/bin/python3 WPC=/usr/share/wireplumber HOME=$(mktemp -d) WIREPLUMBER_DEBUG=3
here=$PWD/tests
export FAUSSE_CARTE=1 GST_REGISTRY_FORK=no MOTEUR=1
unset FAUX_ECRAN
cat > /tmp/dedans.sh <<'F'
A=$PWD/paquets/essai.AppImage
echo "##### son"; timeout 20 $A son
/usr/bin/python3 tests/portail.py >/tmp/portail.log 2>&1 & sleep 1
echo "##### capture"; timeout 60 $A moteur codec=av1 clip=15 fenetre clips enregistrer 4 clip arreter 1 2>&1 | grep -v Svt
F
timeout 100 dbus-run-session tests/son.sh bash /tmp/dedans.sh 2>&1 | cut -c1-250
find $HOME /root -name '*.mp4' | while read -r f; do echo "$f"; ffprobe -v error -count_frames -show_entries stream=codec_name,nb_read_frames,duration -of compact "$f"; done
cat /tmp/portail.log | tail -5
exit 1
