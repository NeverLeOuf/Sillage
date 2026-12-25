#!/bin/bash
# Faux PC avec du son : une sortie, un micro (440 Hz faible), un jeu (fort) et Discord (moyen), puis lance "$@".
# Usage : dbus-run-session tests/son.sh <commande...>
export XDG_RUNTIME_DIR=$(mktemp -d); chmod 700 $XDG_RUNTIME_DIR
${PW:-pipewire} >/tmp/pw.log 2>&1 & sleep 0.7; WIREPLUMBER_CONFIG_DIR=${WPC:-/usr/share/wireplumber} wireplumber >/tmp/wp.log 2>&1 & sleep 1.5
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=sortie media.class=Audio/Sink object.linger=true audio.position=[FL FR] }' >/dev/null
tone() { gst-launch-1.0 -q audiotestsrc is-live=true freq=$1 volume=$2 ! audio/x-raw,rate=48000,channels=$3 ! audioconvert ! pipewiresink "${@:4}" >/dev/null 2>&1 & }
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=micro media.class=Audio/Source/Virtual object.linger=true audio.position=[MONO] }' >/dev/null
sleep 0.5
tone 440 0.1 1 stream-properties='p,node.name=voix-du-joueur,node.autoconnect=false'
sleep 1.5; pw-link voix-du-joueur:output_MONO micro:input_MONO || pw-link -o
tone 220 0.6 2 client-name=jeu stream-properties='p,node.name=mon-jeu,application.name=mon-jeu'
tone 880 0.3 2 client-name=Discord stream-properties='p,node.name=WEBRTC_VoiceEngine,application.name=Discord'
sleep 1.5
"$@"
[ -z "$DUMP" ] || pw-link -l
kill $(jobs -p) 2>/dev/null
