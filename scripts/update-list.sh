#!/bin/bash
# Writes and signs update.txt, by which an installed Demuse finds out about a
# new version:
#   update-list.sh KEY VERSION NOTES KIND=NAME:SIZE:SHA256[:TOOLS]...
# KEY is an Ed25519 key (openssl genpkey -algorithm ed25519), and NOTES a file
# with what's new, a line each. "windows-x86_64-setup" is what Windows gets
# instead if the programs that come along have changed, which TOOLS says.
set -euo pipefail
key=$1; shift
dir=$(mktemp -d); trap 'rm -rf "$dir"' EXIT
python3 - "$@" > "$dir/list" <<'P'
import json, sys
version, notes, files, setup = sys.argv[1], open(sys.argv[2], encoding="utf-8").read(), {}, None
for x in sys.argv[3:]:
    kind, rest = x.split("=", 1)
    name, size, sha, *tools = rest.split(":")
    assert len(sha) == 64 and int(size) > 0, x
    f = {"name": name, "size": int(size), "sha256": sha}
    if kind.endswith("-setup"):
        setup = kind[:-6], f
    else:
        files[kind] = f | ({"tools": tools[0]} if tools else {})
if setup:
    files[setup[0]]["setup"] = setup[1]
lines = [l.strip().removeprefix("- ") for l in notes.splitlines() if l.strip()]
print(json.dumps({"version": version, "notes": lines, "files": files}, ensure_ascii=False))
P
openssl pkeyutl -sign -rawin -inkey "$key" -in "$dir/list" -out "$dir/sig"
base64 -w0 < "$dir/sig"; echo; cat "$dir/list"
