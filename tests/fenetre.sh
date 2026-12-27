#!/bin/bash
# Ouvre la vraie fenêtre sur le faux PC, choisit une source et le mode Compétitif, enregistre 4 secondes et
# photographie chaque étape.
# Usage : dbus-run-session tests/moteur.sh tests/fenetre.sh ; images dans /tmp/u1.png à u3.png
export LIBGL_ALWAYS_SOFTWARE=1 DISPLAY=:77; unset WAYLAND_DISPLAY
Xvfb :77 -screen 0 1280x800x24 >/dev/null 2>&1 & X=$!; sleep 1
"${SILLAGE:-target/debug/sillage}" >/tmp/ui.log 2>&1 & P=$!
sleep 5
s() { import -window root /tmp/u$1.png; }
c() { xdotool mousemove $1 $2; sleep 0.3; xdotool click 1; }
xdotool windowfocus "$(xdotool search --name '^Sillage$' | tail -1)"
c 370 349; sleep 4; s 1
# L'alerte « image copiée » décale tout : on la ferme.
c 1167 19; sleep 1
c 1040 90; sleep 1; c 1047 34; sleep 4; s 2; c 1000 34; sleep 2
c 38 90; sleep 2; s 3
# Le lecteur, sur la vidéo tout juste enregistrée.
c 210 120; sleep 2; xdotool key space; sleep 1; s 4
ps -o rss,pcpu,etimes -p $P
kill $P; sleep 1; kill $X
