#!/bin/sh
# Packs Demuse for other Linux computers: target/linux/demuse-x.y.z-linux-x86_64.tar.gz,
# which get.sh fetches. It runs where the C library is as new as here or newer, so
# the workflow builds it on an old one. OpenSSL is built in, as systems have
# different ones; this needs its static library (part of libssl-dev).
set -eu
cd "$(dirname "$0")/.."
./scripts/torrent-engine.sh
SSL=$(dirname "$(cc -print-file-name=libssl.a)")
[ -f "$SSL/libssl.a" ] || { echo "Please install OpenSSL's static library first (package libssl-dev)" >&2; exit 1; }
DEMUSE_STATIC_SSL=$(realpath "$SSL") cargo build --release --locked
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
OpenSSL         https://www.openssl.org                             Apache 2.0
Boost           https://www.boost.org                               Boost Software License
IBM Plex        https://github.com/IBM/plex                         OFL
Noto Sans       https://github.com/notofonts                        OFL
T
tar --format=ustar -czf "$OUT/$NAME.tar.gz" -C "$OUT" "$NAME"
ls -l "$OUT/$NAME.tar.gz"
