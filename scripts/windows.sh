#!/bin/sh
# Builds Demuse for Windows on Linux, and its installer:
# target/windows/Demuse-Setup-x.y.z.exe, and what updates fetch. The first time takes a while, as
# everything that's needed is fetched and built; nothing gets installed here.
# With "test", it only builds the tests, into target/windows/tests.
set -eu
cd "$(dirname "$0")/.."
./scripts/windows-deps.sh
BASE=${XDG_CACHE_HOME:-$HOME/.cache}/demuse-build/windows
HERE=$PWD
T=x86_64-pc-windows-gnullvm
OUT=$HERE/target/windows
export PATH="$BASE/llvm/bin:$PATH"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang
# Without DLLs that Windows doesn't have.
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS="-C target-feature=+crt-static"
export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang CXX_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang++ AR_x86_64_pc_windows_gnullvm=llvm-ar
mkdir -p "$OUT"

if [ "${1:-}" = test ]; then
    rm -rf "$OUT/tests"; mkdir -p "$OUT/tests"
    cargo test --locked --target $T --no-run 2>&1 | tee "$OUT/tests.log"
    sed -n 's/.*Executable \(unittests \)\{0,1\}\([a-z/]*\)\.rs (\(target.*\.exe\)).*/\2 \3/p' "$OUT/tests.log" | grep -v '^src/main ' | while read -r name f; do
        llvm-strip -o "$OUT/tests/$(basename "$name").exe" "$f"
    done
    cp tests/*.py "$OUT/tests/"
    exit
fi

cargo build --release --locked --target $T
FROM=$OUT/files
rm -rf "$FROM"; mkdir -p "$FROM/tools" "$FROM/licenses"
cp "target/$T/release/demuse.exe" assets/demuse.ico "$FROM/"
cp "$BASE"/tools/* "$FROM/tools/"
# Tells an update whether it has to bring the other programs too.
./scripts/windows-tools.sh > "$FROM/tools/set.txt"
cp "$BASE"/licenses/* "$FROM/licenses/"
cp LICENSE "$FROM/licenses/Demuse.txt"
(cd "$FROM" && for f in tools/* licenses/*; do printf 'Delete "$INSTDIR\\%s"\n' "$(printf %s "$f" | tr / '\\')"; done) > "$FROM/remove.nsh"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
SETUP=$OUT/Demuse-Setup-$VERSION.exe
rm -f "$SETUP"
if command -v makensis >/dev/null; then
    makensis -V2 "-DVERSION=$VERSION" "-DFROM=$FROM" "-DOUT=$SETUP" packaging/windows/demuse.nsi
else
    w() { printf 'Z:%s' "$1" | tr / '\\'; }
    WINEPREFIX=$BASE/wine WINEDEBUG=-all WINEDLLOVERRIDES="mscoree=;mshtml=" wine "$BASE/nsis/makensis.exe" /V2 "/DVERSION=$VERSION" "/DFROM=$(w "$FROM")" "/DOUT=$(w "$SETUP")" "$(w "$HERE/packaging/windows/demuse.nsi")"
fi
# What an installed Demuse fetches to update itself: only the program.
NAME=demuse-$VERSION-windows-x86_64
rm -rf "$OUT/$NAME" "$OUT"/demuse-*-windows-x86_64.tar.gz; mkdir "$OUT/$NAME"
cp "$FROM/demuse.exe" LICENSE "$OUT/$NAME/"
tar --format=ustar -czf "$OUT/$NAME.tar.gz" -C "$OUT" "$NAME"
rm -r "${OUT:?}/$NAME"
ls -l "$SETUP" "$OUT/$NAME.tar.gz"
