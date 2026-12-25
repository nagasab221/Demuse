#!/bin/sh
# Says which set of other programs (7-Zip, FFmpeg, Deno) the installer brings.
# An installed Demuse that has another one fetches the whole installer as its
# update. yt-dlp isn't part of it, as it keeps itself up to date.
sed -nE 's/^ *get (7z\.exe|ffmpeg\.7z|deno\.zip) ([0-9a-f]{64}) .*/\1 \2/p' "$(dirname "$0")/windows-deps.sh" | sha256sum | cut -c1-12
