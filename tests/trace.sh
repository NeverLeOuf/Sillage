#!/bin/bash
export APPIMAGE_EXTRACT_AND_RUN=1 PY=/usr/bin/python3 WPC=/usr/share/wireplumber HOME=$(mktemp -d) WIREPLUMBER_DEBUG=3
here=$PWD/tests
export FAUSSE_CARTE=1
essai() { # nom, classe, options du programme factice, lecteur
  echo "##### $1"
  sed "s#\"Video/Source\"#\"$2\"#; $3" tests/faux_kwin.c > /tmp/fk.c; gcc -O2 -w /tmp/fk.c -o /tmp/fk $(pkg-config --cflags --libs libpipewire-0.3) || return
  /tmp/fk 144 0x0200000000000002 0 >/tmp/noeud 2>/tmp/fk.err & sleep 1
  n=$(cat /tmp/noeud); echo "noeud $n"
  timeout -s INT 12 gst-launch-1.0 pipewiresrc path=$n num-buffers=30 ! video/x-raw ! fakesink 2>&1 | grep -E "Execution|ERROR|error|Interrupt" | head -5
  pw-dump | python3 -c "import json,sys; [print(o['info']['props'].get('node.name'),o['info'].get('state'),o['info'].get('error')) for o in json.load(sys.stdin) if o['type'].endswith('Node') and 'Video' in str(o['info']['props'].get('media.class'))]; "
  cat /tmp/fk.err | tail -3; pkill -x fk; sleep 1
}
export -f essai
cat > /tmp/dedans.sh <<'F'
essai "comme avant" Video/Source
essai "classe de KWin" Stream/Output/Video
essai "sans conversion" Stream/Output/Video "s/PW_STREAM_FLAG_ALLOC_BUFFERS/PW_STREAM_FLAG_ALLOC_BUFFERS | PW_STREAM_FLAG_NO_CONVERT/"
essai "sans modificateur" Video/Source "s/zzz//"
F
timeout 100 dbus-run-session tests/son.sh bash /tmp/dedans.sh 2>&1 | cut -c1-250
echo "##### noyau"; ls -ld /dev/shm; ulimit -a | grep -E "lock|open"
grep -iE "faux|error|fail" /tmp/pw.log /tmp/wp.log | grep -v rt.c | tail -20 | cut -c1-250
exit 1
