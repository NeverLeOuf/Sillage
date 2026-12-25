#!/bin/bash
export APPIMAGE_EXTRACT_AND_RUN=1 PY=/usr/bin/python3 WPC=/usr/share/wireplumber HOME=$(mktemp -d) WIREPLUMBER_DEBUG=3
here=$PWD/tests
cat > /tmp/dedans.sh <<'F'
(sleep 9; echo "=== liens"; pw-link -l; pw-cli ls Node | grep -E "id |node.name|media.class"; pw-dump | grep -A60 -i '"node.name": "\(faux\|kwin\|sillage\|pipewiresrc\)' | head -150) >/tmp/graphe.txt 2>&1 &
PIPEWIRE_DEBUG=3 timeout 20 "$@"
F
chmod +x /tmp/dedans.sh
sed -i 's#^timeout 100 "$1"#bash /tmp/dedans.sh "$1"#' tests/moteur.sh
timeout 40 dbus-run-session tests/moteur.sh $PWD/paquets/essai.AppImage codec=av1 fenetre 1 >/tmp/sortie.txt 2>&1
echo "##### sortie"; grep -v Svt /tmp/sortie.txt | tail -60 | cut -c1-260
echo "##### graphe"; cat /tmp/graphe.txt | head -120
echo "##### portail"; cat /tmp/portail.log
echo "##### wp"; grep -v alsa /tmp/wp.log | grep -iE "video|faux|sillage|pipewiresrc|warn|^E|^W" | tail -50 | cut -c1-260
echo "##### pw"; tail -20 /tmp/pw.log | cut -c1-260
exit 1
