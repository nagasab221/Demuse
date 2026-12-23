# Demuse

A small, fast downloader for Linux, for videos and for MEGA, written in Rust with
egui. Paste a link anywhere in the window and it opens the right page.

**Videos** from YouTube, Twitch, Kick, Instagram, Reddit and everything else
[yt-dlp](https://github.com/yt-dlp/yt-dlp) knows:

- Pick a resolution with its size next to it, or sound only (M4A, MP3).
- Subtitles, playlists with a tick for each video, several links at once.
- Files that play everywhere (H.264 in MP4) unless you'd rather have the best.
- Recordings of live streams from Twitch and Kick come out ready for editing: one
  MP4 that starts at zero, with sound and picture in sync. Pauses in the stream
  are cut out of both, silence fills what's missing from only the sound, and
  Kick's opening advert is left out. The picture isn't encoded again.
- Pause, resume, retry; every file is checked to play until its end.
- Sites that want a login can use Firefox's, if you allow it.
- Never goes through the free proxies.

Needs `yt-dlp` and `ffmpeg`, and for YouTube `deno`. Some sites also need
`python-curl_cffi`.

**MEGA**:

- Paste a file or folder link, tick what you want, download.
- Every link is a download of its own, with its files under it and its own
  progress. New ones wait for those before them.
- **Skip copies**: one tick leaves out files the link holds more than once, even
  when they were renamed and uploaded separately.
- **Smart proxy**: finds, tests and ranks public proxies by itself, and uses
  them together with your own connection. When MEGA's transfer limit stops that
  one, the proxies carry on. Contents are encrypted end to end; proxies never
  see the key.
- Live speed with a limiter next to it: presets or your own number.
- Closes to the system tray, and can start there when you log in.
- Sort by name, size or date, group by folder, search, select several files,
  right-click for what can be done with them.
- **High priority** files start at once and get the connections first.
- Can sleep or shut down once when everything has finished.
- Pause, resume, reorder, retry. Progress survives a crash or a power cut, and
  every file is checked against MEGA's own checksum.

The look follows [Ohman](https://github.com/P4R1H/Ohman); the type is IBM Plex (OFL).

## Install

    cargo build --release
    ./target/release/demuse install      # app menu entry, ~/.local/bin/demuse

`demuse uninstall` takes it out again.

## Command line

    demuse <link>                        open the window with a link
    demuse ls <link>                     list what's in it
    demuse copies <link>                 list files it holds more than once
    demuse get <link> --to <folder>      download without the window
    demuse verify <link> <folder>        check files you already have

## Development

`src/video` runs yt-dlp, `src/engine` downloads from MEGA, `src/mega` speaks its
API and crypto, `src/net.rs` is the HTTP and proxy client, `src/app` is the
window. `cargo test` runs the engine against a fake MEGA server and fake proxies,
and the videos against a stand-in for yt-dlp. Debug builds take scripted input
for off-screen UI checks; see `src/app/testing.rs`.
