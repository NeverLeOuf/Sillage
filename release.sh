#!/bin/bash
# Construit les fichiers Linux et Windows d'une même version (numéro lu dans Cargo.toml).
# Demande les paquets listés dans .github/workflows/release.yml.
# Usage : ./release.sh <dossier de sortie>
set -euo pipefail
cd "$(dirname "$0")"; out=$(realpath -m "$1"); v=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
w=x86_64-pc-windows-gnu; d="$out/v$v"; t=$(mktemp -d)
[ -e "$d" ] && { echo "v$v existe déjà : changez le numéro dans Cargo.toml"; exit 1; }
c=$(realpath -m "${COMPOSANTS:-target/composants}"); appimage/composants.sh "$c"
PKG_CONFIG_PATH="$c/prefixe/lib/pkgconfig" cargo build --locked --release
cargo build --locked --release --target $w
mkdir -p "$d" "$t/sillage-windows"
appimage/construire.sh target/release/sillage "$c" "$d/Sillage-v$v-x86_64.AppImage"
cp target/$w/release/sillage.exe "$t/sillage-windows/"
for f in LISEZMOI.txt LICENCE-AMF.txt assets/LICENCES-POLICES.txt; do (printf '\xef\xbb\xbf'; sed 's/\r*$/\r/' $f) > "$t/sillage-windows/$(basename $f)"; done
(cd "$t" && python3 -m zipfile -c "$d/sillage-windows-v$v.zip" sillage-windows/)
rm -r "$t"; ls -l "$d"
