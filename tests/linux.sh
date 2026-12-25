#!/bin/bash
# Essai de bout en bout sans carte AMD : faux portail, vrai PipeWire, encodeur logiciel.
# Usage : dbus-run-session tests/linux.sh <programme> <saisies au menu>
export XDG_RUNTIME_DIR=$(mktemp -d) FAUSSE_CARTE=1; chmod 700 $XDG_RUNTIME_DIR
pipewire >/tmp/pw.log 2>&1 & sleep 0.7; WIREPLUMBER_CONFIG_DIR=${WPC:-/usr/share/wireplumber} wireplumber >/tmp/wp.log 2>&1 & sleep 1.5
${PY:-/usr/bin/python3.12} $(dirname $0)/portail.py >/tmp/portail.log 2>&1 & sleep 0.7
if [ -n "$FAUX_JEU" ]; then python3 $(dirname $0)/faux_jeu.py $FAUX_JEU & fi
printf "$2" | timeout 110 $1
pkill -f 'node.name=ecran'; kill $(jobs -p) 2>/dev/null
