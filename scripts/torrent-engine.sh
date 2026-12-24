#!/bin/sh
# Builds libtorrent, the engine for torrents, as a static library that goes
# into Demuse itself. Needed once; takes a few minutes. Uses Boost's headers
# from the system if they're new enough, or fetches them without installing
# anything.
set -eu
V=2.1.3
SUM=de05681acc564651211b4351af7d633a7a225587f0604611d657729dec299ae6
BASE=${DEMUSE_NATIVE:-${XDG_CACHE_HOME:-$HOME/.cache}/demuse-build}
OUT=$BASE/libtorrent-$V-split
[ -f "$OUT/done" ] && { echo "The torrent engine is ready in $OUT"; exit 0; }
mkdir -p "$BASE"
WORK=$(mktemp -d "$BASE/work.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
if [ -f /usr/include/boost/json.hpp ]; then
    BOOST=/usr/include
else
    BOOST=$BASE/boost/usr/include
    if [ ! -d "$BOOST/boost" ]; then
        URL=$(pacman -Sp boost 2>/dev/null | grep '/boost-[0-9]' | head -n1) || true
        if [ -n "$URL" ]; then
            curl -fL -o "$WORK/boost.pkg" "$URL"
            mkdir -p "$BASE/boost"
            bsdtar -xf "$WORK/boost.pkg" -C "$BASE/boost" usr/include
        else
            curl -fL -o "$WORK/boost.tar.bz2" https://archives.boost.io/release/1.83.0/source/boost_1_83_0.tar.bz2
            echo "6478edfe2f3305127cffe8caf73ea0176c53769f4bf1585be237eb30798c3b8e  $WORK/boost.tar.bz2" | sha256sum -c - >/dev/null
            tar -xjf "$WORK/boost.tar.bz2" -C "$WORK" boost_1_83_0/boost
            mkdir -p "$BOOST"
            mv "$WORK/boost_1_83_0/boost" "$BOOST/boost"
        fi
    fi
fi
curl -fL -o "$WORK/lt.tar.gz" "https://github.com/arvidn/libtorrent/releases/download/v$V/libtorrent-rasterbar-$V.tar.gz"
echo "$SUM  $WORK/lt.tar.gz" | sha256sum -c - >/dev/null
tar -xf "$WORK/lt.tar.gz" -C "$WORK"
# Behind a proxy, libtorrent stops listening and sends everything through it.
# With the name "demuse", a proxy only gets the connections to peers that
# begin here, and everything else stays as it is.
cd "$WORK/libtorrent-rasterbar-$V/src"
sed -i 's/(peer_connection \&\& !ps\.proxy_peer_connections)/(peer_connection \&\& !ps.proxy_peer_connections \&\& ps.username != "demuse")/' instantiate_connection.cpp
sed -i 's/^\tm_proxy_settings = ps;\r\{0,1\}$/\tm_proxy_settings = ps.username == "demuse" ? aux::proxy_settings() : ps;/' udp_socket.cpp
[ "$(cat instantiate_connection.cpp udp_socket.cpp | grep -c '"demuse"')" -ge 2 ] || { echo "libtorrent has changed; the patch doesn't fit" >&2; exit 1; }
cd "$BASE"
cmake -S "$WORK/libtorrent-rasterbar-$V" -B "$WORK/build" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF \
    -DCMAKE_CXX_STANDARD=17 -Dfpic=ON -DBoost_INCLUDE_DIR="$BOOST" -DBoost_NO_BOOST_CMAKE=ON \
    -DCMAKE_POLICY_DEFAULT_CMP0167=OLD -DCMAKE_INSTALL_PREFIX="$OUT" -DCMAKE_INSTALL_LIBDIR=lib
cmake --build "$WORK/build" -j "$(nproc)"
cmake --install "$WORK/build" >/dev/null
echo "$BOOST" > "$OUT/boost"
touch "$OUT/done"
echo "The torrent engine is ready in $OUT"
