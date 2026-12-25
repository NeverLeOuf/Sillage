#!/bin/bash
# Essaie les AppImages sur un Arch à jour (le système des utilisateurs de CachyOS), dans un conteneur.
# Usage : tests/arch.sh <AppImage livrée> <AppImage d'essai>
set -eo pipefail
here=$(cd "$(dirname "$0")" && pwd)
export APPIMAGE_EXTRACT_AND_RUN=1 PY=/usr/bin/python3 WPC=/usr/share/wireplumber HOME=$(mktemp -d)
pacman -Q glib2 pipewire wireplumber mesa libva gstreamer
echo "== AppImage livrée : toutes ses bibliothèques se chargent =="
MOTEUR=1 FAUX_ECRAN= XDG_RUNTIME_DIR=$(mktemp -d) dbus-run-session "$1" essai 2>&1 | tee /tmp/livree.txt
# Sans carte AMD ni bureau, elle doit aller jusqu'à la recherche de la carte.
grep -q "aucune carte AMD" /tmp/livree.txt
! grep -iE "symbol|cannot open shared|Failed to load|manque ou est trop ancien" /tmp/livree.txt
echo "== AppImage d'essai : enregistrement et clip complets =="
export GST_DEBUG=2,pipewire*:4 GST_DEBUG_FILE=/tmp/gst.log GST_DEBUG_NO_COLOR=1
# Bloqué au bout de 25 secondes : on montre où.
(sleep 25; p=$(pgrep -f 'moteur codec=av1' | while read -r q; do [ "$(cat /proc/$q/comm)" = AppRun ] || [ "$(cat /proc/$q/comm)" = sillage ] && echo $q; done | tail -1)
 [ -z "$p" ] || gdb -batch -ex 'set debuginfod enabled off' -ex 'thread apply all bt 25' -p "$p" >/tmp/blocage.txt 2>&1) &
dbus-run-session "$here/moteur.sh" "$2" codec=av1 clip=15 fenetre clips enregistrer 5 clip arreter 1 2>&1 | grep -v Svt
n=0
while read -r f; do
    ffprobe -v error -count_frames -show_entries stream=codec_name,nb_read_frames,duration -of compact "$f" | tee /tmp/flux.txt
    [ "$(grep -c codec_name=aac /tmp/flux.txt)" = 4 ] && [ "$(sed -n 's/.*av1.*nb_read_frames=//p' /tmp/flux.txt)" -gt 200 ]
    n=$((n + 1))
done < <(find / -name '*.mp4' -path '*Sillage*' 2>/dev/null)
[ $n = 2 ] && echo "Arch : tout est bon"
