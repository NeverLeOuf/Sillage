#!/bin/bash
# Ouvre la vraie fenêtre sur le faux PC, ajoute une caméra, enregistre 4 secondes et photographie chaque étape.
# Usage : CAMERA=jpeg dbus-run-session tests/moteur.sh tests/fenetre.sh ; images dans /tmp/u1.png à u4.png
export LIBGL_ALWAYS_SOFTWARE=1 DISPLAY=:77; unset WAYLAND_DISPLAY
Xvfb :77 -screen 0 1280x800x24 >/dev/null 2>&1 & X=$!; sleep 1
"${SILLAGE:-target/debug/sillage}" >/tmp/ui.log 2>&1 & P=$!
sleep 5
s() { import -window root /tmp/u$1.png; }
c() { xdotool mousemove $1 $2; sleep 0.3; xdotool click 1; }
c 520 380; sleep 4; c 1123 274; sleep 2; s 1
c 1100 310; sleep 3; s 2
c 1030 70; sleep 4; s 3; c 1030 70; sleep 2
c 141 20; sleep 2; s 4
ps -o rss,pcpu,etimes -p $P
kill $P; sleep 1; kill $X
