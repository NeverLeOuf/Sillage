#!/bin/bash
# Construit les fichiers Linux et Windows d'une même version (numéro lu dans Cargo.toml).
# Usage : ./release.sh <dossier de sortie>
set -euo pipefail
cd "$(dirname "$0")"; out=$(realpath -m "$1"); v=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
l=x86_64-unknown-linux-musl; w=x86_64-pc-windows-gnu; d="$out/v$v"; t=$(mktemp -d)
[ -e "$d" ] && { echo "v$v existe déjà : changez le numéro dans Cargo.toml"; exit 1; }
cargo build --release --target $l; cargo build --release --target $w
mkdir -p "$d" "$t/sillage-linux" "$t/sillage-windows"
cp target/$l/release/sillage LICENCE-AMF.txt "$t/sillage-linux/"; cp LISEZMOI-LINUX.txt "$t/sillage-linux/LISEZMOI.txt"
cp target/$w/release/sillage.exe "$t/sillage-windows/"
for f in LISEZMOI.txt LICENCE-AMF.txt; do (printf '\xef\xbb\xbf'; sed 's/\r*$/\r/' $f) > "$t/sillage-windows/$f"; done
tar -C "$t" --owner=0 --group=0 -czf "$d/sillage-linux-v$v.tar.gz" sillage-linux
(cd "$t" && python3 -m zipfile -c "$d/sillage-windows-v$v.zip" sillage-windows/)
rm -r "$t"; ls -l "$d"
