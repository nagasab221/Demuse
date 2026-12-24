#!/bin/sh
# Gets the newest finished Demuse and installs it for this user. No root.
#   curl -fsSL https://raw.githubusercontent.com/nagasab221/Demuse/main/get.sh | sh
# Take it off again:
#   curl -fsSL https://raw.githubusercontent.com/nagasab221/Demuse/main/get.sh | sh -s -- --remove
set -eu

fail() {
    echo "$1" >&2
    exit 1
}

has() {
    command -v "$1" >/dev/null 2>&1
}

# All in one piece, so that nothing runs if only half of this arrives.
main() {
    from="https://github.com/nagasab221/Demuse/releases"
    bin="$HOME/.local/bin/demuse"
    if [ "${1:-}" = "--remove" ]; then
        [ -x "$bin" ] || fail "Demuse isn't installed in $bin."
        "$bin" uninstall
        return
    fi
    [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || fail "There's only a finished Demuse for 64-bit Linux (x86_64)."
    for c in curl tar gzip; do
        has "$c" || fail "Please install '$c' first."
    done
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' EXIT
    trap 'exit 1' INT TERM
    # DEMUSE_FILE is a package that's already here, for trying this out.
    if [ -n "${DEMUSE_FILE:-}" ]; then
        cp "$DEMUSE_FILE" "$dir/d.tar.gz"
    else
        # The newest one's address ends with its version.
        v=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$from/latest") || fail "GitHub can't be reached."
        v=${v##*/v}
        case "$v" in [0-9]*.[0-9]*) ;; *) fail "The newest version wasn't found. See $from" ;; esac
        echo "Downloading Demuse $v…"
        curl -fL --progress-bar -o "$dir/d.tar.gz" "$from/download/v$v/demuse-$v-linux-x86_64.tar.gz" || fail "The download didn't work. Try again."
    fi
    mkdir "$dir/new"
    tar -xzf "$dir/d.tar.gz" -C "$dir/new" --strip-components=1 || fail "The download is damaged. Try again."
    "$dir/new/demuse" help >/dev/null 2>&1 || fail "Demuse doesn't start on this system. It needs glibc 2.35 and OpenSSL 3, or newer (such as Ubuntu 22.04 or Debian 12)."
    "$dir/new/demuse" install

    # What Demuse uses, but doesn't bring along.
    miss=
    for c in yt-dlp ffmpeg deno; do has "$c" || miss="$miss $c"; done
    has 7z || has 7zz || has 7za || miss="$miss 7zip"
    has bsdtar || miss="$miss bsdtar"
    [ -z "$miss" ] || echo "For videos and archives, also install these from your system's packages:$miss"
    case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo "To type 'demuse' in a terminal, add ~/.local/bin to your PATH. The app menu works without." ;; esac
}

main "$@"
