#!/bin/bash
# Makes a new version and puts it online, where every Demuse finds it.
# Before: raise the version in Cargo.toml, say what's new in docs/news.txt, and
# commit. GitHub builds and tries everything (about 15 minutes) and prepares the
# release; this signs it here and only then puts it online. If it was
# interrupted, run it again: it goes on from there.
# The key is only on this computer. Without it no installed Demuse takes an
# update any more, so keep a copy of it.
set -euo pipefail
cd "$(dirname "$0")/.."
key=${DEMUSE_KEY_FILE:-$HOME/.config/demuse-dev/update-key.pem}
repo=nagasab221/Demuse
v=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
dir=$(mktemp -d); trap 'rm -rf "$dir"' EXIT
die() { echo "$1" >&2; exit 1; }

awk -v v="$v" '$0 == v { on = 1; next } /^[0-9]/ { on = 0 } on && NF' docs/news.txt > "$dir/notes"
[ -s "$dir/notes" ] || die "docs/news.txt says nothing about $v."
[ "$(git branch --show-current)" = main ] || die "Only main is released."
[ -z "$(git status --porcelain)" ] || die "Something isn't committed yet."
# The key has to be the one the program knows.
[ "$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | xxd -p -c 64)" = "$(sed -n 's/^const KEY: &str = "\(.*\)";/\1/p' src/update.rs)" ] || die "That's not the key Demuse knows."

git fetch -q origin
if ! git ls-remote --exit-code origin "refs/tags/v$v" >/dev/null; then
    git push -q origin main
    git tag -f "v$v"
    git push -q origin "v$v"
    echo "GitHub is building $v."
fi
release() { gh api "repos/$repo/releases" --jq ".[] | select(.tag_name == \"v$v\") | $1"; }
if [ -z "$(release .id)" ]; then
    run=
    for _ in $(seq 24); do
        run=$(gh run list -R "$repo" --branch "v$v" --limit 1 --json databaseId --jq '.[0].databaseId // empty')
        [ -z "$run" ] || break
        sleep 5
    done
    [ -n "$run" ] || die "GitHub didn't start anything for v$v."
    gh run watch -R "$repo" "$run" --exit-status --interval 20 >/dev/null || die "Something went wrong: gh run view $run --log-failed"
fi
[ "$(release .draft)" = true ] || die "Version $v is online already."

# GitHub says what it has; the signature vouches for exactly that.
item() { release ".assets[] | select(.name == \"$1\") | \"\(.name):\(.size):\(.digest | ltrimstr(\"sha256:\"))\"" | grep . || die "$1 is missing."; }
linux=$(item "demuse-$v-linux-x86_64.tar.gz")
windows=$(item "demuse-$v-windows-x86_64.tar.gz")
setup=$(item "Demuse-Setup-$v.exe")
./scripts/update-list.sh "$key" "$v" "$dir/notes" "linux-x86_64=$linux" "windows-x86_64=$windows:$(./scripts/windows-tools.sh)" "windows-x86_64-setup=$setup" > "$dir/update.txt"
cat > "$dir/body" <<T
**Windows** 10 or 11, 64-bit: download \`Demuse-Setup-$v.exe\` below and run it. It isn't signed, so Windows may say that it protected your PC: "More info", then "Run anyway". It updates an older one and keeps your list and settings.

**Linux**, 64-bit (Ubuntu 22.04, Debian 12 or newer, Fedora, Arch):

\`\`\`sh
curl -fsSL https://raw.githubusercontent.com/$repo/main/get.sh | sh
\`\`\`

From 0.2.0 on, an installed Demuse finds new versions by itself. The other files below are for that.

What's new:

$(cat "$dir/notes")
T
gh release upload -R "$repo" "v$v" "$dir/update.txt" --clobber
gh release edit -R "$repo" "v$v" --notes-file "$dir/body" --draft=false --latest
echo "Version $v is online."
