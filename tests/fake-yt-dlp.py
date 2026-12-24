#!/usr/bin/env python3
"""Stands in for yt-dlp in tests: takes the same arguments, says the same
things, and really downloads through the proxy it's given."""
import json, os, signal, sys, time, urllib.request, urllib.error

a = sys.argv[1:]
val = lambda k, d=None: a[a.index(k) + 1] if k in a else d
url = a[a.index("--") + 1]
kind = url.split("/")[3].split("?")[0]
login = "--cookies-from-browser" in a
signal.signal(signal.SIGINT, lambda *_: sys.exit(1))

def fail(m):
    print("ERROR: " + m, file=sys.stderr)
    sys.exit(1)

video = lambda u, t: {"id": t, "title": t, "extractor_key": "Fake", "duration": 60, "webpage_url": u, "formats": [
    {"format_id": "v", "ext": "mp4", "width": 1920, "height": 1080, "vcodec": "avc1", "acodec": "none", "protocol": "https", "filesize": 3000000},
    {"format_id": "a", "ext": "m4a", "vcodec": "none", "acodec": "mp4a", "protocol": "https", "filesize": 1000000}]}

if kind == "login" and not login:
    fail("[Fake] x: Account authentication is required. Use --cookies-from-browser")
if "-J" in a:
    if kind == "hang":
        time.sleep(60)
    if kind == "list":
        base = url.rsplit("/", 1)[0]
        print(json.dumps({"_type": "playlist", "title": "A: list", "extractor_key": "Fake", "entries": [
            {"_type": "url", "url": f"{base}/ok?{n}", "title": f"Part {n}", "id": str(n)} for n in range(3)]}))
    elif kind == "moved":
        print(json.dumps({"_type": "playlist", "title": "Post", "entries": [{"_type": "url", "url": url.replace("moved", "ok"), "title": "x"}]}))
    elif kind == "bad":
        print("null")
        fail("Unsupported URL: " + url)
    else:
        print(json.dumps(video(url, kind)))
    sys.exit()

work = val("-P")
if kind == "vod":
    # A recording made by the test, next to the work folders.
    assert "never" == val("--fixup") and "--embed-metadata" not in a and "-x" not in a
    out = os.path.join(work, "video.mp4")
    with open(os.path.join(work, "..", "..", "..", "vod.ts"), "rb") as f, open(out, "wb") as t:
        t.write(f.read())
    print("@I " + json.dumps({"format_id": "1080p60", "width": 320, "height": 1080, "duration": 27}))
    print("@D " + json.dumps(out))
    sys.exit()
if kind in ("pieces", "secret"):
    # A stream in 100 pieces, four at a time: what's underway counts as bytes,
    # but not as pieces, and the first ten are small.
    print("@I " + json.dumps({"format_id": "1080p60", "height": 1080, "duration": 1000, "protocol": "m3u8_native", "url": url.replace(kind, kind + ".m3u8")}), flush=True)
    sizes = [2_000_000 if n < 10 else 6_000_000 for n in range(100)]
    for n in range(60):
        for part in (0.5, 1.5, 2.5):
            done = sum(sizes[:n]) + int(part * sizes[n])
            print(f"@P 1080p60|downloading|{done}|NA|{done * 100 // (n + 1)}|{n}|100", flush=True)
            time.sleep(0.02)
    time.sleep(60)
if "--skip-download" in a:
    if kind != "silent":
        with open(os.path.join(work, f"video.{val('--sub-langs').split(',')[0]}.srt"), "w") as f:
            f.write("1\n00:00:01,000 --> 00:00:02,000\nHello\n")
    sys.exit()
if kind == "sponsors" and "--sponsorblock-remove" in a:
    fail("Preprocessing: Unable to communicate with SponsorBlock API: HTTP Error 502")
if kind == "subs" and "--write-subs" in a:
    fail("Unable to download video subtitles for 'en': HTTP Error 429: Too Many Requests")
opener = urllib.request.build_opener(urllib.request.ProxyHandler({"http": val("--proxy")}))
say = lambda s: print(s, flush=True)
audio = "-x" in a
parts = [("a", 1000000)] if audio else [("v", 3000000), ("a", 1000000)]
say("@I " + json.dumps({"format_id": "+".join(p[0] for p in parts), "width": 1920, "height": 1080, "duration": 60, "language": "en"}))
say("@R " + json.dumps([] if audio else [{"format_id": f, "filesize": n} for f, n in parts]))
whole = b""
for f, n in parts:
    path = os.path.join(work, f"video.f{f}.part")
    have = os.path.getsize(path) if os.path.exists(path) else 0
    if have < n:
        req = urllib.request.Request(url.replace(kind, kind + "-data", 1), headers={"Range": f"bytes={have}-{n - 1}"})
        try:
            r = opener.open(req, timeout=20)
        except urllib.error.HTTPError as e:
            fail(f"unable to download video data: HTTP Error {e.code}: {e.reason}")
        except OSError as e:
            fail(f"unable to download video data: {e}")
        with open(path, "ab", buffering=0) as out:
            while b := r.read(16384):
                out.write(b)
                have += len(b)
                say(f"@P {f}|downloading|{have}|{n}|NA|NA|NA")
    if have < n:
        fail(f"{have} bytes read, {n - have} more expected")
    say(f"@P {f}|finished|{n}|{n}|NA|NA|NA")
    whole += open(path, "rb").read()
say("@M Merger|started")
if kind == "merge":
    time.sleep(1.5)
out = os.path.join(work, "video." + (val("--audio-format") if audio else "mp4"))
with open(out, "wb") as f:
    f.write(whole if kind != "short" or "proto:m3u8" in val("-S") else whole[:5000])
say("@M MoveFiles|started")
say("@D " + json.dumps(out))
if "--sponsorblock-remove" in a:
    say("@L 52.5")
