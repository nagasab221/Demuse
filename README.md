# Demuse

A small, fast download manager for Linux: ordinary links and Google Drive, videos,
and MEGA. Written in Rust with egui. Paste a link anywhere in the window and it
opens the right page.

**Everything**:

- **Continues with a new link.** When a link stops working, or the site can't
  resume, paste a fresh one: Demuse sees that you have part of that file already,
  compares the contents and offers to go on from there. Works for files, videos
  and MEGA. "Change link" in the right-click menu does the same.
- Waits when the network is gone and carries on by itself once it's back.
- One speed limit for all pages, at the bottom left. The snail next to it slows
  everything to 30 KB/s without dropping connections.
- Pause, resume, reorder, retry; progress survives a crash or a power cut.
- Pages that need a login can use the one in your browser (Firefox, Chrome,
  Chromium, Brave, Edge, Vivaldi, Opera), if you allow it in the settings.

**Downloads**:

- Up to eight connections per file, fewer when a server doesn't want that.
- Google Drive files and whole shared folders. Google's own documents arrive as
  Office files. When a file's daily limit is used up, it's tried again later.
- Checked against the size and, when the server names one, the checksum.
- A link to a web page is searched for a video.

**Videos** from YouTube, Twitch, Kick, Instagram, Reddit and everything else
[yt-dlp](https://github.com/yt-dlp/yt-dlp) knows:

- Pick a resolution with its size next to it, or sound only (M4A, MP3).
- Subtitles, playlists with a tick for each video, several links at once.
- Files that play everywhere (H.264 in MP4) unless you'd rather have the best.
- Recordings of live streams from Twitch and Kick come out ready for editing: one
  MP4 that starts at zero, with sound and picture in sync. Pauses in the stream
  are cut out of both, silence fills what's missing from only the sound, and
  Kick's opening advert is left out. The picture isn't encoded again.
- Every file is checked to play until its end.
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
- Closes to the system tray, and can start there when you log in.
- Sort by name, size or date, group by folder, search, select several files,
  right-click for what can be done with them.
- **High priority** files start at once and get the connections first.
- Can sleep or shut down once when everything has finished.
- Every file is checked against MEGA's own checksum.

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

`src/web` downloads ordinary links and Google Drive, `src/video` runs yt-dlp, `src/engine` downloads from MEGA, `src/mega` speaks its
API and crypto, `src/net.rs` is the HTTP and proxy client, `src/app` is the
window. `cargo test` runs everything against local servers: a fake MEGA with fake
proxies, a web server that misbehaves in many ways, and a stand-in for yt-dlp. Debug builds take scripted input
for off-screen UI checks; see `src/app/testing.rs`.
