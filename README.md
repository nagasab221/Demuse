# Demuse

A small, fast download manager for Linux and Windows: ordinary links and Google Drive,
torrents, videos and MEGA, all on one list. Written in Rust with egui. Free, no ads,
no accounts.

![The list with files, torrents and videos in progress, and the speed below](docs/img/list.png)

Paste a link anywhere in the window and it asks what matters for that kind.

## Install

**Windows** 10 or 11, 64-bit: download `Demuse-Setup-x.y.z.exe` from the
[latest release](https://github.com/nagasab221/Demuse/releases/latest) and run it.

**Linux**, 64-bit: paste this into a terminal.

```sh
curl -fsSL https://raw.githubusercontent.com/nagasab221/Demuse/main/get.sh | sh
```

Both install for your user only, without an administrator or root. More about
[Windows](#more-about-windows) and [Linux](#more-about-linux) is below.

## What it does

| | |
|---|---|
| ![Files of a MEGA folder, with a tick for each](docs/img/pick.png) | ![The Proxies page in the settings](docs/img/proxies.png) |
| Tick what you want before it's downloaded | Proxies: off, smart or your own |

![The same list in light colours](docs/img/light.png)

**Everything**:

- One list for all of it, by state: in progress, waiting, finished, failed. The
  details below show speed, time left and a graph for what's selected.
- **Continues with a new link.** When a link stops working, or the site can't
  resume, paste a fresh one: Demuse sees that you have part of that file already,
  compares the contents and offers to go on from there. Works for files, videos
  and MEGA. "Change link" in the right-click menu does the same.
- Waits when the network is gone and carries on by itself once it's back.
- One speed limit for everything, at the bottom left. The snail next to it slows
  everything to 30 KB/s without dropping connections.
- Pause, resume, reorder, retry; progress survives a crash or a power cut.
- **Extracts archives** (zip, RAR, 7z, tar, in parts and with passwords) with one
  click, or automatically. The archive is deleted only when the program reported no
  error, every file is there in its full size and all of it is safely on the disk;
  the list then points to the new folder. 3 GB always stay free.
- Move finished files to the trash from the list, see when a file isn't where it was
  put any more, and have old entries leave the list by themselves.
- When everything has finished: sleep, hibernate, shut down, lock the screen or run a
  command, once.
- Converts videos, sound and pictures (MP4, MKV, WebM, MP3, M4A, Opus, FLAC, WAV,
  JPG, PNG, WebP, AVIF), without loss where only the wrapping changes.
- Proxies, all in one place in the settings: **off**, **smart** or **manual**.
  - Smart finds, tests and ranks free public proxies by itself. It only works for
    MEGA and torrents, together with your own connection or alone. Files and
    videos always use your own connection.
  - Manual is one HTTP or SOCKS5 proxy of your own, for everything. Nothing goes
    around it when it doesn't answer.
- The folders used lately are one click away, and "Later" adds something paused.
- Everything in the window can be 80 to 200 % large (Ctrl and +, − or 0).
- Sites that need a login can use the one in your browser (Firefox, Chrome,
  Chromium, Brave, Edge, Vivaldi, Opera), if you allow it in the settings.

**Downloads**:

- Up to eight connections per file, fewer when a server doesn't want that.
- Looks inside a ZIP before it's downloaded, and takes only the files you tick.
- Models from Hugging Face: find one or paste its link, and pick a version. Parts
  that belong together come together, and are checked against their checksum.
- Google Drive files and whole shared folders. Google's own documents arrive as
  Office files. When a file's daily limit is used up, it's tried again later.
- Checked against the size and, when the server names one, the checksum.
- A link to a web page is searched for a video.

**Torrents**, with [libtorrent](https://libtorrent.org) built in:

- Magnet links, torrent files, links to them, and a folder that's watched for new
  ones. Can be the system's program for torrents; it asks once.
- Shows what's inside first: tick files, set their priority, filter by name. A
  magnet link can also start right away.
- Plays films and music while they download, in your usual player.
- Details with files, peers, trackers and a map of the pieces.
- Sharing stops when a torrent is finished, at a ratio, or never.
- Move, rename, check again, add trackers, download in order, limit uploads.
- Continues with files you already have, and never writes over others.
- DHT, PeX, LPD, uTP, UPnP and NAT-PMP, encryption; v1, v2 and hybrid torrents.
- Can reach peers through the smart proxies, which helps where a provider slows
  torrents down. It isn't for hiding: peers are still found over your own
  connection. While a private torrent is active, they aren't used.

**Videos** from YouTube, Twitch, Kick, Instagram, Reddit and everything else
[yt-dlp](https://github.com/yt-dlp/yt-dlp) knows:

- Pick a resolution with its size next to it, or sound only (M4A,
  MP3, Opus, FLAC) with its cover, or only the subtitles.
- Download just a part of a video, from one moment to another.
- Choose the language that's spoken, where there are several.
- Sponsored parts of YouTube videos can be marked as chapters or cut out, with
  [SponsorBlock](https://sponsor.ajay.app).
- Subtitles, playlists with a tick for each video, several links at once.
- Files that play everywhere (H.264 in MP4) unless you'd rather have the best.
- Recordings of live streams from Twitch and Kick come out ready for editing: one
  MP4 that starts at zero, with sound and picture in sync. Pauses in the stream
  are cut out of both, and so are moments where only the picture is missing.
  Silence fills what's missing from only the sound, and Kick's opening advert is
  left out. The picture isn't encoded again. Their size is asked for piece by
  piece, so it's right from the start.
- Every file is checked to play until its end.

**MEGA**:

- Paste a file or folder link, tick what you want, download.
- Every folder is one line on the list, with its files in the details. New ones wait for those before them.
- **Skip copies**: one tick leaves out files the link holds more than once, even
  when they were renamed and uploaded separately.
- When MEGA's transfer limit stops your own connection, the smart proxies carry
  on. Contents are encrypted end to end; proxies never see the key.
- Closes to the system tray, and can start there when you log in.
- Sort by name, size or date, group by folder, search, select several files,
  right-click for what can be done with them.
- **High priority** files start at once and get the connections first.
- Every file is checked against MEGA's own checksum.

## More about Windows

- The installer brings all that Demuse needs: yt-dlp (which keeps itself up to date),
  FFmpeg, Deno and 7-Zip. When there's a new version, "Update" appears at the top;
  that keeps the list and the settings. So does running a newer installer.
- The installer isn't signed, so Windows may say that it protected your PC: "More
  info", then "Run anyway".
- With the first torrent, Windows asks whether Demuse may be reached from the
  network. Torrents also work without, but with fewer peers.
- "Default torrent app" opens Windows' own settings, where Demuse can be picked.
- Logins only come from Firefox and its relatives there; Chrome and Edge lock theirs.

## More about Linux

The one line downloads the finished program into `~/.local/bin` and adds it to the app
menu. When there's a new version, "Update" appears at the top. It needs glibc 2.35 or newer, which
Ubuntu 22.04, Debian 12 and everything since have. To take it off again, put
`-s -- --remove` after `sh`; the list and the settings stay.

It uses these programs from your system. If the ones for videos are missing, it shows the
command that gets them on yours:

| Program | For |
|---|---|
| `yt-dlp`, `ffmpeg` | Videos, converting |
| `deno` | YouTube |
| `curl_cffi` for Python | Some other sites |
| `7z` (7zip), `bsdtar` | Extracting archives |

Sites change often, so keep yt-dlp new: with the rest of the system on Arch, and with
`pipx upgrade yt-dlp` elsewhere.

To build it yourself, you need [Rust](https://rustup.rs), a C++ compiler, CMake and the
headers of OpenSSL (Boost's are fetched if they're missing):

    ./scripts/torrent-engine.sh          # once: builds libtorrent, takes a few minutes
    cargo build --release
    ./target/release/demuse install      # app menu entry, ~/.local/bin/demuse

## Firefox extension

- **Catches downloads.** What Firefox would download opens in Demuse instead, with
  the login of that site. Demuse is started if it isn't running, and if it can't be
  reached, Firefox downloads as ever. So it does with what a page made by itself or
  sent a form for, as those can't be asked for again. A click on the icon switches
  it off and on.
- **Download video** in the right-click menu of YouTube's player, also in Shorts.

On Arch and its relatives:

    ./target/release/demuse install      # tells Firefox where Demuse is
    ./scripts/extension.sh install       # asks for sudo; then restart Firefox

Elsewhere, and on Windows, Firefox only keeps extensions that Mozilla has signed:
upload `target/demuse.xpi` (made by `./scripts/extension.sh`) at
[addons.mozilla.org](https://addons.mozilla.org/developers/) with "On your own" and
open the signed file it gives back. Until then it can be loaded for one session at
`about:debugging`. For private windows, allow it in Firefox's settings for extensions.

What Demuse can't download, or shouldn't, goes back with “Download in Firefox”: it's in
the window for a new link, and next to the error of a download that doesn't work.
Firefox then opens the link as if there was no Demuse. A click on the extension's icon
leaves all downloads to Firefox until the next one.

The extension only talks to Demuse on this computer. A site's cookies are kept with
a download until it's finished.

## Command line

    demuse <link>                        open the window with a link
    demuse ls <link>                     list what's in it
    demuse copies <link>                 list files it holds more than once
    demuse get <link> --to <folder>      download without the window
    demuse verify <link> <folder>        check files you already have

## Building for Windows

    rustup target add x86_64-pc-windows-gnullvm
    ./scripts/windows.sh                 # target/windows/Demuse-Setup-x.y.z.exe

This works on Linux and installs nothing: a compiler, OpenSSL and all else go into
`~/.cache/demuse-build/windows`. It needs CMake, `7z`, and either `makensis` or Wine
for the installer. The workflow "Windows" on GitHub does the same, then installs
the result on a real Windows and runs all tests there. It also builds the package for
Linux (`scripts/linux.sh`). `scripts/release.sh` has it do
all that for a new version, then signs what came out, for `src/update.rs`, and puts it
online.

## Development

`src/web` downloads ordinary links and Google Drive, `src/torrent` looks after
torrents (`native/torrent.cpp` is its way to libtorrent), `src/unpack.rs` extracts
archives, `src/browser.rs` listens to the extension (`extension/`), `src/video` runs yt-dlp, `src/engine` downloads from MEGA, `src/mega` speaks its
API and crypto, `src/net.rs` is the HTTP and proxy client, `src/app` is the
window. What differs between Linux and Windows is in `src/sys`. `cargo test` runs everything against local servers: a fake MEGA with fake
proxies, a web server that misbehaves in many ways, a stand-in for yt-dlp, and pairs of
Demuses that share torrents with each other. Debug builds take scripted input
for off-screen UI checks; see `src/app/testing.rs`.

## Good to know

Demuse isn't made or approved by MEGA, Google, YouTube or any other site it can
download from. Please only download what you're allowed to, and mind the rules of the
site. The smart proxies are free public ones run by strangers; turn them off in the
settings if you don't want them.

## License

[MIT](LICENSE). The fonts, IBM Plex and Noto Sans, are under the
[OFL](assets/fonts/OFL-IBMPlex.txt).
