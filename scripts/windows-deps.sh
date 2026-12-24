#!/bin/sh
# Fetches and builds what a Windows version of Demuse is made with, on Linux
# and without installing anything: a compiler (llvm-mingw), OpenSSL, the engine
# for torrents, the programs that come with Demuse there, and NSIS for the
# installer. Needed once; takes a few minutes. Everything goes into
# ~/.cache/demuse-build/windows. With "small", only what compiling needs.
set -eu
BASE=${XDG_CACHE_HOME:-$HOME/.cache}/demuse-build/windows
mkdir -p "$BASE"
cd "$BASE"
JOBS=$(nproc)

# name, sha256, link
get() {
    [ -f "$1" ] && echo "$2  $1" | sha256sum -c - >/dev/null 2>&1 && return
    echo "Fetching $1"
    curl -fL --retry 5 -C - -sS -o "$1.part" "$3"
    echo "$2  $1.part" | sha256sum -c - >/dev/null || { echo "$1 isn't what it should be" >&2; exit 1; }
    mv "$1.part" "$1"
}

P=
LLVM=20261215
get llvm.tar.xz 7f4e94c4c3a22644d55d161c15c3c0cb4aae2373a83af87e460bb8c0af7058be "https://github.com/mstorsjo/llvm-mingw/releases/download/$LLVM/llvm-mingw-$LLVM-ucrt-ubuntu-22.04-x86_64.tar.xz" & P="$P $!"
SSL=3.5.10
get openssl.tar.gz 809c73022dfbda5dc7c6c6908cb838d59cbbace61c02f4e6b5cbf0b3c456ca03 "https://github.com/openssl/openssl/releases/download/openssl-$SSL/openssl-$SSL.tar.gz" & P="$P $!"
LT=2.1.3
get libtorrent.tar.gz de05681acc564651211b4351af7d633a7a225587f0604611d657729dec299ae6 "https://github.com/arvidn/libtorrent/releases/download/v$LT/libtorrent-rasterbar-$LT.tar.gz" & P="$P $!"
get 7z.exe 9b697f65ecc2d9b0152f5ee96d72dde522a7827690349d9307935dacf40f42ec "https://github.com/ip7z/7zip/releases/download/26.06/7z2606-x64.exe" & P="$P $!"
if [ "${1:-}" != small ]; then
    get nsis.zip c7d27f780ddb6cffb4730138cd1591e841f4b7edb155856901cdf5f214394fa1 "https://downloads.sourceforge.net/project/nsis/NSIS%203/3.11/nsis-3.11.zip" & P="$P $!"
    # What videos and archives need. yt-dlp keeps itself up to date later on.
    get yt-dlp.exe 4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6 "https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.12/yt-dlp.exe" & P="$P $!"
    get ffmpeg.7z 835b9a733445ba7a56a37a26cf7bde84e2f3ce7da2a8ec984276bb2abb1b922c "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-essentials_build.7z" & P="$P $!"
    get deno.zip a450f28de01bcad49005eb4a1963883e871c19a0a1f642292882e5d079f3482d "https://github.com/denoland/deno/releases/download/v2.9.10/deno-x86_64-pc-windows-msvc.zip" & P="$P $!"
fi
for p in $P; do wait "$p"; done

[ -x llvm/bin/x86_64-w64-mingw32-clang ] || { rm -rf llvm llvm.new; mkdir llvm.new; tar -xf llvm.tar.xz -C llvm.new --strip-components=1; mv llvm.new llvm; }
PATH=$BASE/llvm/bin:$PATH
H=x86_64-w64-mingw32

if [ ! -f "openssl-$SSL/done" ]; then
    echo "Building OpenSSL"
    rm -rf work-ssl "openssl-$SSL"; mkdir work-ssl
    tar -xf openssl.tar.gz -C work-ssl --strip-components=1
    (cd work-ssl
    CC=clang AR=llvm-ar RANLIB=llvm-ranlib RC=windres ./Configure mingw64 --cross-compile-prefix=$H- no-shared no-tests no-apps no-docs no-module no-legacy no-engine --prefix="$BASE/openssl-$SSL" --libdir=lib --openssldir='C:/Windows/System32/demuse-no-openssl' >/dev/null
    make -j"$JOBS" build_libs >../ssl.log 2>&1 && make install_dev >>../ssl.log 2>&1) || { tail -20 ssl.log >&2; exit 1; }
    rm -rf work-ssl; touch "openssl-$SSL/done"
fi

OUT=$BASE/libtorrent-$LT-split
if [ ! -f "$OUT/done" ]; then
    echo "Building the torrent engine"
    if [ -d /usr/include/boost ]; then BOOST=/usr/include; else BOOST=$BASE/../boost/usr/include; fi
    [ -d "$BOOST/boost" ] || { echo "Run scripts/torrent-engine.sh first: it fetches Boost's headers" >&2; exit 1; }
    # Only Boost, without anything else of this system.
    rm -rf boost work-lt "$OUT"; mkdir boost work-lt; ln -s "$(realpath "$BOOST/boost")" boost/boost
    tar -xf libtorrent.tar.gz -C work-lt --strip-components=1
    # See torrent-engine.sh.
    sed -i 's/(peer_connection \&\& !ps\.proxy_peer_connections)/(peer_connection \&\& !ps.proxy_peer_connections \&\& ps.username != "demuse")/' work-lt/src/instantiate_connection.cpp
    sed -i 's/^\tm_proxy_settings = ps;\r\{0,1\}$/\tm_proxy_settings = ps.username == "demuse" ? aux::proxy_settings() : ps;/' work-lt/src/udp_socket.cpp
    # Lets the part file be on another drive than the download.
    sed -i 's/^\t\tTORRENT_ASSERT(!is_complete(rhs));$/\t\tif (is_complete(rhs)) return std::string(rhs);/' work-lt/src/path.cpp
    grep -q 'if (is_complete(rhs)) return' work-lt/src/path.cpp || { echo "libtorrent has changed; the path patch doesn't fit" >&2; exit 1; }
    [ "$(cat work-lt/src/instantiate_connection.cpp work-lt/src/udp_socket.cpp | grep -c '"demuse"')" -ge 2 ] || { echo "libtorrent has changed; the patch doesn't fit" >&2; exit 1; }
    { cmake -S work-lt -B work-lt/out -DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR=x86_64 -DCMAKE_C_COMPILER=$H-clang -DCMAKE_CXX_COMPILER=$H-clang++ -DCMAKE_RC_COMPILER=$H-windres \
        -DCMAKE_FIND_ROOT_PATH="$BASE/llvm/$H" -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DCMAKE_CXX_STANDARD=17 -DCMAKE_CXX_FLAGS='-include algorithm' \
        -DBoost_INCLUDE_DIR="$BASE/boost" -DBoost_NO_BOOST_CMAKE=ON -DCMAKE_POLICY_DEFAULT_CMP0167=OLD \
        -DOPENSSL_ROOT_DIR="$BASE/openssl-$SSL" -DOPENSSL_INCLUDE_DIR="$BASE/openssl-$SSL/include" -DOPENSSL_SSL_LIBRARY="$BASE/openssl-$SSL/lib/libssl.a" -DOPENSSL_CRYPTO_LIBRARY="$BASE/openssl-$SSL/lib/libcrypto.a" -DOPENSSL_USE_STATIC_LIBS=ON \
        -DCMAKE_INSTALL_PREFIX="$OUT" -DCMAKE_INSTALL_LIBDIR=lib && cmake --build work-lt/out -j "$JOBS" && cmake --install work-lt/out; } >lt.log 2>&1 || { grep -E "error|Error" lt.log | head -20 >&2; tail -5 lt.log >&2; exit 1; }
    echo "$BASE/boost" > "$OUT/boost"; echo "$BASE/openssl-$SSL" > "$OUT/openssl"
    rm -rf work-lt; touch "$OUT/done"
fi
if [ "${1:-}" != small ] && [ ! -f tools.done ]; then
    rm -rf tools licenses unpacked; mkdir tools licenses unpacked
    x() { 7z x -y -bso0 -bsp0 "-ounpacked/$2" "$1"; }
    x 7z.exe 7z; x ffmpeg.7z ffmpeg; x deno.zip deno
    [ -d nsis ] || { x nsis.zip nsis; mv unpacked/nsis/nsis-* nsis; }
    cp yt-dlp.exe unpacked/7z/7z.exe unpacked/7z/7z.dll unpacked/deno/deno.exe unpacked/ffmpeg/*/bin/ffmpeg.exe unpacked/ffmpeg/*/bin/ffprobe.exe tools/
    cp unpacked/7z/License.txt licenses/7-Zip.txt
    cp unpacked/ffmpeg/*/LICENSE licenses/FFmpeg.txt
    tar -xOf libtorrent.tar.gz "libtorrent-rasterbar-$LT/COPYING" > licenses/libtorrent.txt
    tar -xOf openssl.tar.gz "openssl-$SSL/LICENSE.txt" > licenses/OpenSSL.txt
    cat > licenses/README.txt <<'T'
Demuse comes with these programs, each under its own license:

yt-dlp    https://github.com/yt-dlp/yt-dlp         Unlicense
FFmpeg    https://ffmpeg.org                       GPL 3, see FFmpeg.txt
          built by https://www.gyan.dev/ffmpeg/builds, source at
          https://github.com/FFmpeg/FFmpeg
Deno      https://github.com/denoland/deno         MIT
7-Zip     https://www.7-zip.org                    LGPL and others, see 7-Zip.txt

and has these built in:

libtorrent  https://github.com/arvidn/libtorrent   BSD, see libtorrent.txt
OpenSSL     https://www.openssl.org                Apache 2.0, see OpenSSL.txt
libdatachannel  https://github.com/paullouisageneau/libdatachannel  MPL 2.0
libjuice    https://github.com/paullouisageneau/libjuice            MPL 2.0
usrsctp     https://github.com/sctplab/usrsctp     BSD
Boost       https://www.boost.org                  Boost Software License
T
    rm -rf unpacked; touch tools.done
fi
echo "Everything for Windows is ready in $BASE"
