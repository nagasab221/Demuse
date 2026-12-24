#!/bin/sh
# Packs Demuse for other Linux computers: target/linux/demuse-x.y.z-linux-x86_64.tar.gz,
# which get.sh fetches. It runs where the system's libraries are as new as here or
# newer, so the workflow builds it on an old one.
set -eu
cd "$(dirname "$0")/.."
./scripts/torrent-engine.sh
cargo build --release --locked
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
NAME=demuse-$VERSION-linux-x86_64
OUT=target/linux
rm -rf "$OUT"; mkdir -p "$OUT/$NAME"
cp target/release/demuse LICENSE "$OUT/$NAME/"
cat > "$OUT/$NAME/THIRD-PARTY.txt" <<'T'
Demuse has these built in, each under its own license:

libtorrent      https://github.com/arvidn/libtorrent                BSD
libdatachannel  https://github.com/paullouisageneau/libdatachannel  MPL 2.0
libjuice        https://github.com/paullouisageneau/libjuice        MPL 2.0
usrsctp         https://github.com/sctplab/usrsctp                  BSD
Boost           https://www.boost.org                               Boost Software License
IBM Plex        https://github.com/IBM/plex                         OFL
Noto Sans       https://github.com/notofonts                        OFL
T
tar -czf "$OUT/$NAME.tar.gz" -C "$OUT" "$NAME"
ls -l "$OUT/$NAME.tar.gz"
