#!/bin/sh
# Packs the Firefox extension into target/demuse.xpi. With "install", it's then
# put into Firefox's own folder, which takes sudo: it's on from then on, for all
# profiles. Arch and its relatives let extensions in there that Mozilla hasn't
# signed; Firefox elsewhere may not. "uninstall" takes it away again.
set -eu
cd "$(dirname "$0")/.."
ID=$(sed -n 's/.*"id": "\(.*\)".*/\1/p' extension/manifest.json)
FOX=/usr/lib/firefox
[ -d "$FOX" ] || FOX=/usr/lib64/firefox
AT="$FOX/browser/extensions/$ID.xpi"
if [ "${1:-}" = uninstall ]; then
    sudo rm -f "$AT"
    echo "Removed. Firefox notices when it starts the next time."
    exit
fi
mkdir -p target
rm -f target/demuse.xpi
(cd extension && 7z a -tzip -mx9 -bso0 -bsp0 ../target/demuse.xpi ./*)
echo "Packed: $PWD/target/demuse.xpi"
if [ "${1:-}" = install ]; then
    [ -d "$FOX" ] || { echo "Firefox isn't in $FOX" >&2; exit 1; }
    sudo install -Dm644 target/demuse.xpi "$AT"
    echo "Installed. It is there once Firefox has been restarted."
fi
