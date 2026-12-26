#!/bin/bash
# Vérifie que l'AppImage se lance sur un Arch à jour (le système de base de CachyOS), dans un conteneur.
# Les bibliothèques du système y sont plus récentes que celles d'Ubuntu, où elle est construite.
# L'image et le son ne se testent pas ici : PipeWire ne fait rien circuler dans ce conteneur.
# Usage : tests/arch.sh <AppImage>
set -eo pipefail
export APPIMAGE_EXTRACT_AND_RUN=1 HOME=$(mktemp -d) XDG_RUNTIME_DIR=$(mktemp -d)
pacman -Q glib2 pipewire mesa libva
dbus-run-session "$1" essai 2>&1 | tee /tmp/lancement.txt
# Sans carte AMD, elle doit aller jusqu'à la recherche de la carte.
grep -q "aucune carte AMD" /tmp/lancement.txt
! grep -iE "symbol|cannot open shared|Failed to load|trop ancien" /tmp/lancement.txt
# La fenêtre s'ouvre et reste ouverte, avec le moteur simulé et un dessin sans carte graphique.
pacman -S --noconfirm --needed xorg-server-xvfb libxkbcommon libxkbcommon-x11 libxcursor libxi libxrandr >/dev/null
Xvfb :9 -screen 0 1280x800x24 >/dev/null 2>&1 & sleep 1
DISPLAY=:9 timeout 8 "$1" demo >/tmp/fenetre.txt 2>&1 || [ $? = 124 ] || { cat /tmp/fenetre.txt; exit 1; }
! grep "n'a pas pu s'ouvrir" /tmp/fenetre.txt
