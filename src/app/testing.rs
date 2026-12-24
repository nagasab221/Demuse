//! Debug builds only: scripted input and made-up data, so the window can be
//! checked from screenshots without a real download.
//!
//! `DEMUSE_SCRIPT` holds `;`-separated steps: `wait MS`, `move X Y`,
//! `click X Y` (or `rclick`, `ctrlclick`, `shiftclick`), `size W H`, `type TEXT`, `paste TEXT`, `key NAME`, `shot NAME` (a PPM in
//! `DEMUSE_SHOTS`), `close` (like the X), `quit`. `DEMUSE_DEMO=1` fills the list with samples.

use crate::engine::pool::State;
use crate::engine::store::{Op, Status};
use crate::engine::{op_rows, ProxyRow, RouteView, Row, View};
use crate::net::{ProxyAddr, Scheme};
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2};
use std::time::{Duration, Instant};

pub struct Script {
    steps: std::vec::IntoIter<String>,
    until: Instant,
    shot: Option<String>,
}

impl Script {
    pub fn from_env() -> Option<Script> {
        let s = std::env::var("DEMUSE_SCRIPT").ok()?;
        let steps: Vec<String> = s.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        Some(Script { steps: steps.into_iter(), until: Instant::now() + Duration::from_millis(700), shot: None })
    }

    /// Takes the next step if it's time; true to quit.
    pub fn step(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) -> bool {
        ctx.request_repaint();
        if let Some(name) = &self.shot {
            let Some(image) = raw.events.iter().find_map(|e| if let Event::Screenshot { image, .. } = e { Some(image.clone()) } else { None }) else { return false };
            let mut out = format!("P6\n{} {}\n255\n", image.size[0], image.size[1]).into_bytes();
            image.pixels.iter().for_each(|c| out.extend([c.r(), c.g(), c.b()]));
            let dir = std::env::var("DEMUSE_SHOTS").unwrap_or("/tmp".into());
            std::fs::write(format!("{dir}/{name}.ppm"), out).expect("screenshot");
            self.shot = None;
        }
        if Instant::now() < self.until {
            return false;
        }
        let Some(step) = self.steps.next() else { return false };
        self.until = Instant::now() + Duration::from_millis(120);
        let (cmd, rest) = step.split_once(' ').unwrap_or((&step, ""));
        let mut xy = rest.split(' ').filter_map(|n| n.parse::<f32>().ok());
        let mut at = || Pos2::new(xy.next().unwrap_or(0.0), xy.next().unwrap_or(0.0));
        match cmd {
            "wait" => self.until = Instant::now() + Duration::from_millis(rest.parse().unwrap_or(100)),
            "move" => raw.events.push(Event::PointerMoved(at())),
            "click" | "rclick" | "ctrlclick" | "shiftclick" => {
                let pos = at();
                let button = if cmd == "rclick" { PointerButton::Secondary } else { PointerButton::Primary };
                raw.modifiers = match cmd {
                    "ctrlclick" => Modifiers::CTRL | Modifiers::COMMAND,
                    "shiftclick" => Modifiers::SHIFT,
                    _ => Modifiers::NONE,
                };
                raw.events.push(Event::PointerMoved(pos));
                for pressed in [true, false] {
                    raw.events.push(Event::PointerButton { pos, button, pressed, modifiers: raw.modifiers });
                }
            }
            "size" => {
                let size = at().to_vec2();
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            }
            "type" => raw.events.push(Event::Text(rest.into())),
            "paste" => raw.events.push(Event::Paste(rest.into())),
            "key" => {
                let (modifiers, name) = match rest.strip_prefix("Ctrl+") {
                    Some(k) => (Modifiers::CTRL | Modifiers::COMMAND, k),
                    None => (Modifiers::NONE, rest),
                };
                if let Some(key) = Key::from_name(name) {
                    for pressed in [true, false] {
                        raw.events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
                    }
                }
            }
            "shot" => {
                self.shot = Some(rest.into());
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
            }
            "close" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            "quit" => return true,
            _ => eprintln!("unknown step: {step}"),
        }
        false
    }
}

pub fn demo_videos() -> crate::video::View {
    use crate::video::{ytdlp::Quality, Job, Row, View};
    const MB: u64 = 1 << 20;
    let set = Some((90, "MIT 6.034 Artificial Intelligence, Fall 2010".to_string()));
    let samples = [
        ("Caminandes 3: Llamigos", "Blender Studio", "YouTube", Status::Active, 45, 98, 1_270_000.0, None, None),
        ("1. Introduction and Scope", "MIT OpenCourseWare", "YouTube", Status::Checking, 140, 140, 0.0, None, set.clone()),
        ("2. Reasoning: Goal Trees and Problem Solving, with the questions from the audience and a look at what the next lecture is going to be about", "MIT OpenCourseWare", "YouTube", Status::Active, 0, 0, 0.0, None, set.clone()),
        ("3. Reasoning: Goal Trees and Rule-Based Expert Systems", "MIT OpenCourseWare", "YouTube", Status::Queued, 0, 0, 0.0, None, set.clone()),
        ("4. Search: Depth-First, Hill Climbing, Beam", "MIT OpenCourseWare", "YouTube", Status::Done, 131, 131, 0.0, None, set),
        ("Sunrise over the harbour", "harbour.views", "Instagram", Status::Queued, 3, 12, 0.0, Some("Can't reach the site"), None),
        ("How a mechanical watch works", "r/videos", "Reddit", Status::Paused, 20, 61, 0.0, None, None),
        ("Behind the scenes, for members", "Blender Studio", "YouTube", Status::Failed, 0, 0, 0.0, Some("Needs a login. Turn on “Use my browser's login” in the settings"), None),
        ("Morning walk", "Field Notes", "SoundCloud", Status::Done, 5, 5, 0.0, None, None),
    ];
    let rows = samples.into_iter().enumerate().map(|(i, s)| Row {
        speed: s.6, again: (i == 5).then_some(12), synced: (i == 1).then_some(42),
        j: Job {
            id: i as u64 + 1, url: "https://x.y/z".into(), index: None, title: s.0.into(), by: s.1.into(), site: s.2.into(), secs: Some(37 << i.min(7)), thumb: None,
            quality: if i == 8 { Quality::Mp3 } else { Quality::Lines(1080) }, subs: None, extra: Default::default(), login: false, set: s.8, name: s.0.into(), dest: "/tmp".into(), work: "/tmp/x".into(),
            status: s.3, error: s.7.map(String::from), done: s.4 * MB, size: s.5 * MB, lines: None, target: Some("/tmp/x".into()), high: i == 0, note: None, vod: i == 1, sure: false, info: None, key: String::new(), added: crate::now() - 300 - i as u64 * 4100, finished: 0, took: 0,
        },
    }).collect();
    View { rows, speed: 1_276_000.0, history: (0..120).map(|i| 1.1e6 + ((i as f32) * 0.21).sin() * 2.4e5).collect() }
}

pub fn demo_files() -> crate::web::View {
    use crate::web::{Job, Row, View};
    const MB: u64 = 1 << 20;
    let set = Some((91, "Course material".to_string()));
    let drive = "https://drive.google.com/file/d/abcdefghijklmnopqrstuvwxyz/view";
    let samples = [
        ("debian-13.2.0-amd64-netinst.iso", "https://cdimage.debian.org/x.iso", Status::Active, 412, 783, 1_040_000.0, None, None),
        ("Common Voice, recordings of spoken English with all transcripts, checked and sorted by speaker, December edition.tar.zst", "https://data.example.org/x", Status::Active, 300, 2210, 236_000.0, None, None),
        ("Router firmware 24.10.bin", "https://old.example.com/x", Status::Active, 80, 200, 90_000.0, None, None),
        ("Slides.pptx", drive, Status::Checking, 48, 48, 0.0, None, set.clone()),
        ("Lecture 2.mp4", drive, Status::Queued, 0, 731, 0.0, None, set),
        ("game-setup.exe", "https://cdn.example.net/x", Status::Failed, 5120, 8120, 0.0, Some("This link has stopped working. Paste a new one to continue"), None),
        ("driver.zip", "https://example.com/x", Status::Queued, 12, 90, 0.0, Some("No internet connection"), None),
        ("song.flac", "https://example.com/x", Status::Paused, 12, 30, 0.0, None, None),
        ("report.pdf", drive, Status::Done, 3, 3, 0.0, None, None),
        ("Game assets.zip", "https://example.com/x", Status::Done, 1400, 1400, 0.0, None, None),
        ("Textures.part1.rar", "https://example.com/x", Status::Done, 2900, 2900, 0.0, None, None),
        ("Locked.7z", "https://example.com/x", Status::Done, 90, 90, 0.0, None, None),
        ("Huge.tar.zst", "https://example.com/x", Status::Done, 5100, 5100, 0.0, None, None),
        ("Project.zip", "https://example.com/x", Status::Done, 77, 77, 0.0, None, None),
    ];
    let rows = samples.into_iter().enumerate().map(|(i, s)| Row {
        speed: s.5, again: (i == 6).then_some(4), passing: (i == 2).then_some(37),
        j: Job {
            id: i as u64 + 1, url: s.1.into(), name: s.0.into(), dest: "/tmp".into(), part: "/tmp/x".into(), target: Some("/tmp/x".into()), size: s.4 * MB, done: s.3 * MB, mark: None, login: false, pass: None,
            status: s.2, error: s.6.map(String::from), stale: i == 5, note: None, high: i == 1, set: s.7, extracted: i == 13, inner: None, added: crate::now() - i as u64 * 1900, finished: 0, took: 0,
        },
    }).collect();
    View { rows, speed: 1_276_000.0, history: (0..120).map(|i| 1.1e6 + ((i as f32) * 0.17).sin() * 2.1e5).collect() }
}

pub fn demo_unpacking() -> std::collections::HashMap<(crate::unpack::List, u64), crate::unpack::State> {
    use crate::unpack::{List::Files, Progress, State};
    [((Files, 11), State::Running(Progress { done: 1200 << 20, size: 3400 << 20, speed: 21e6, at: (1, 1), files: (56, 1140), left: Some(131), still: false })), ((Files, 12), State::Password(false)), ((Files, 13), State::Failed("Not enough space to extract: needs 9.10 GB and 3.00 GB to spare, 8.42 GB free".into()))].into()
}

pub fn demo_torrents() -> crate::torrent::View {
    use crate::engine::store::Share;
    use crate::torrent::{Job, Live, Row, State, View};
    const MB: u64 = 1 << 20;
    // Name, status, done, size, speed, up, seeds, peers, film, archive
    let samples = [
        ("Sintel (2010) 4K", Status::Active, 1312, 2890, 1_050_000.0, 84_000.0, 41, 58, true, false),
        ("debian-13.2.0-amd64-DVD-1.iso", Status::Active, 210, 3790, 226_000.0, 12_000.0, 12, 14, false, false),
        ("Tears of Steel (2012) 4K", Status::Active, 0, 0, 0.0, 0.0, 0, 3, false, false),
        ("Public domain classics in EPUB with covers and illustrations, collected and proofread by volunteers, volumes 1 to 90", Status::Queued, 0, 8100, 0.0, 0.0, 0, 0, false, false),
        ("Cosmos Laundromat (2015)", Status::Checking, 700, 700, 0.0, 0.0, 0, 0, false, false),
        ("Librivox, short stories", Status::Paused, 81, 300, 0.0, 0.0, 0, 0, false, false),
        ("Open map tiles, Europe", Status::Failed, 12, 4000, 0.0, 0.0, 0, 0, false, false),
        ("Big Buck Bunny", Status::Done, 691, 691, 0.0, 311_000.0, 0, 6, true, false),
        ("Free game assets", Status::Done, 1500, 1500, 0.0, 0.0, 0, 0, false, true),
        ("Free icon set", Status::Done, 420, 420, 0.0, 0.0, 0, 0, false, true),
    ];
    let rows = samples.into_iter().enumerate().map(|(i, s)| Row {
        speed: s.4, up: s.5, again: None, running: s.1 == Status::Active || i == 7, alone: false, film: s.8, packed: s.9,
        live: Live { peers: s.7, seeds: s.6, known_peers: 210, known_seeds: 95, copies: 41_200, wasted: 0 },
        task: (s.1 == Status::Checking).then_some(("Checking", 37)),
        j: Job {
            id: i as u64 + 1, name: s.0.into(), dest: "/tmp".into(), status: State(s.1), known: i != 2, placed: true, size: s.3 * MB, done: s.2 * MB, got: s.2 * MB, given: if i == 0 || i == 7 { 390 * MB } else { 0 }, files: vec![0; 3], added: crate::now() - 60 - i as u64 * 2700,
            high: i == 1, sharing: i == 7, share: (i == 7).then_some(Share::Forever), error: (i == 6).then(|| "Not enough space: needs 3.89 GB, 1.10 GB free".into()), extracted: (i == 9).then(|| "/tmp/Assets".into()), ..Default::default()
        },
    }).collect();
    View { rows, speed: 1_276_000.0, up: 407_000.0, history: (0..120).map(|i| 1.1e6 + ((i as f32) * 0.13).sin() * 2.6e5).collect(), port: 51413, deaf: None }
}

pub fn demo(mut v: View) -> View {
    const MB: u64 = 1 << 20;
    let sample = [
        ("Lecture 01 - Introduction.mp4", 812, 590, Status::Active, 702.0, None),
        ("Lecture 02 - Anatomy of the orbit, eyelids and lacrimal system with clinical correlations (full recording).mp4", 1311, 208, Status::Active, 544.0, None),
        ("Lecture 03 - Cornea.mp4", 940, 12, Status::Active, 0.0, None),
        ("Slides week 1.pdf", 38, 38, Status::Checking, 0.0, None),
        ("Dataset.tar.zst", 4200, 1900, Status::Failed, 0.0, Some("Not enough space: needs 2.25 GB, 1.10 GB free")),
        ("Lecture 04 - Lens.mp4", 875, 310, Status::Paused, 0.0, None),
    ];
    v.rows = sample.iter().enumerate().map(|(i, s)| Row {
        id: i as u64, op: 2, name: s.0.into(), folder: v.settings.dest.join("Ophthalmology").join(if i < 3 { "Lectures" } else { "Extras" }), high: i == 1, time: 1_700_000_000 + i as u64 * 4_000_000, target: "/tmp/x".into(), size: s.1 * MB, done: s.2 * MB, status: s.3,
        speed: s.4 * 1024.0, error: s.5.map(String::from), conns: if s.3 == Status::Active { 6 } else { 0 }, extracted: false, added: crate::now() - 90_000, finished: 0, took: 0,
    }).collect();
    for i in 5..40u64 {
        let done = i < 12;
        v.rows.push(Row {
            id: 100 + i, op: 2, name: format!("Lecture {i:02} - Recording.mp4"), folder: v.settings.dest.join("Ophthalmology").join(if i < 20 { "Lectures" } else { "Revision" }),
            high: i == 30, time: 1_710_000_000 + (i * 7 % 11) * 3_000_000, target: "/tmp/x".into(), size: (600 + i * 13) * MB,
            done: if done { (600 + i * 13) * MB } else { 0 }, speed: 0.0, status: if done { Status::Done } else { Status::Queued }, error: None, conns: 0, extracted: false, added: crate::now() - 90_000, finished: 0, took: 0,
        });
    }
    let first = Row { done: 0, status: Status::Queued, speed: 0.0, conns: 0, high: false, error: None, ..v.rows[0].clone() };
    for i in 0..8u64 {
        v.rows.insert(0, Row { id: 200 + i, op: 1, name: format!("Photo {i}.jpg"), folder: v.settings.dest.join("Holiday"), size: 5 * MB, done: 5 * MB, status: Status::Done, ..first.clone() });
    }
    v.rows.push(Row { id: 300, op: 3, name: "Textbook.pdf".into(), folder: v.settings.dest.clone(), size: 96 * MB, ..first.clone() });
    for i in 0..3u64 {
        v.rows.push(Row { id: 310 + i, op: 4, name: format!("Seminar {i}.mp4"), folder: v.settings.dest.join("Seminars"), size: 400 * MB, ..first.clone() });
    }
    v.rows.push(Row { id: 320, op: 5, name: "Atlas.zip".into(), folder: v.settings.dest.clone(), size: 1900 * MB, done: 1900 * MB, status: Status::Done, ..first.clone() });
    v.rows.push(Row { id: 321, op: 6, name: "Notes.rar".into(), folder: v.settings.dest.clone(), size: 900 * MB, done: 333 * MB, status: Status::Paused, ..first.clone() });
    let op = |id, title: &str| Op { id, title: title.into(), share: None };
    v.ops = op_rows(&v.rows, &[op(1, "Holiday"), op(2, "Ophthalmology"), op(3, "Textbook.pdf"), op(4, "Seminars"), op(5, "Atlas.zip"), op(6, "Notes.rar")]);
    v.speed = 1_276_000.0;
    v.history = (0..120).map(|i| 1.1e6 + ((i as f32) * 0.21).sin() * 2.4e5 + ((i as f32) * 0.07).cos() * 1.8e5).collect();
    v.route = RouteView::Proxies { resets_in: Some(12_786) };
    let states = [State::Good, State::Good, State::Good, State::Ready, State::Ready, State::Limited, State::Limited];
    v.proxies = (0..28u8).map(|i| {
        let s = states[(i as usize / 4).min(6)];
        ProxyRow {
            addr: ProxyAddr::parse(&format!("{}8.8.{i}.4:{}", if i % 5 == 1 { "socks5://" } else { "" }, 1080 + i as u16), Scheme::Http).unwrap(),
            state: s, conns: if s == State::Good { (12 - i) as usize } else { (i == 13) as usize },
            speed: if s == State::Good { 240_000.0 / (i + 1) as f64 } else { 0.0 }, bytes: if s == State::Good { (90 - i as u64 * 7) * MB } else { 0 },
            mega: i % 3 != 1, torrents: i % 3 > 0,
            wait: (s == State::Limited).then_some(3000 + i as u64 * 400),
        }
    }).collect();
    if std::env::var("DEMUSE_DEMO").is_ok_and(|d| d == "end") {
        (v.power, v.power_in) = (Some(crate::power::Power::Sleep), Some(42));
    }
    v.finder.running = true;
    (v.finder.tested, v.finder.total) = (5267, 14237);
    v
}
