//! Choosing how to download a video, or which ones of a playlist.

use super::thumbs::Key;
use super::*;
use crate::video::extra::{self, Extra, Sponsors, Voice};
use crate::video::link;
use crate::video::ytdlp::{self, Found, Item, Quality, Subs, Trouble};
use crate::video::Wish;
use crate::web::{Entry, Kin};
use super::relink::Ask;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

/// Offered for playlists, whose videos aren't looked at one by one.
const USUAL: [Quality; 7] = [Quality::Best, Quality::Lines(2160), Quality::Lines(1440), Quality::Lines(1080), Quality::Lines(720), Quality::Lines(480), Quality::Lines(360)];
const SOUNDS: [Quality; 4] = [Quality::M4a, Quality::Mp3, Quality::Opus, Quality::Flac];
/// Where the choices start, right of their names.
const LABEL: f32 = 92.0;
const LANGUAGES: [(&str, &str); 12] = [("en", "English"), ("ar", "Arabic"), ("zh-Hans", "Chinese"), ("fr", "French"), ("de", "German"), ("hi", "Hindi"), ("it", "Italian"), ("ja", "Japanese"), ("ko", "Korean"), ("pt", "Portuguese"), ("ru", "Russian"), ("es", "Spanish")];
const ROW: f32 = 46.0;

struct Pick {
    item: Item,
    on: bool,
    /// On the list already, or in the folder.
    queued: bool,
    have: bool,
    kin: Option<Kin>,
}

/// What's known about a video's sponsors.
enum Spots {
    Unasked,
    Asking(Receiver<Option<Vec<(f64, f64)>>>),
    /// How many, and how long they are together.
    Known(usize, u64),
    Unknown,
}

pub struct VPicker {
    /// What to download as it is if there's no video on it.
    pages: Vec<Entry>,
    rx: Receiver<(usize, Result<Found, Trouble>)>,
    cancel: Arc<AtomicBool>,
    links: Vec<String>,
    /// Links still being looked up.
    left: usize,
    parts: Vec<Option<Found>>,
    /// The first link that failed, and how many did.
    trouble: Option<Trouble>,
    failed: usize,
    picks: Vec<Pick>,
    /// The playlist's name, if it's one.
    list: Option<String>,
    cut: bool,
    quality: Quality,
    /// What was chosen last of each kind, for going back and forth.
    picture: Quality,
    sound: Quality,
    subs: Option<Subs>,
    voice: Option<Voice>,
    sponsors: Sponsors,
    spots: Spots,
    cover: bool,
    /// Only a part of it, from and to as typed.
    part: bool,
    from: String,
    to: String,
    /// How high its dialog has to be.
    tall: f32,
    /// The languages' filter, while their menu is open.
    find: String,
    search: String,
    dest: String,
    folder: bool,
    ready: bool,
}

impl Drop for VPicker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl VPicker {
    pub fn open(eng: &Engine, vids: &Arc<Videos>, links: Vec<String>, window: Arc<Mutex<Option<egui::Context>>>) -> VPicker {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let login = eng.with_settings(|s| s.login);
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..links.len().min(3) {
            let (tx, c, vids, links, next, window) = (tx.clone(), cancel.clone(), vids.clone(), links.clone(), next.clone(), window.clone());
            std::thread::spawn(move || {
                while let Some((i, l)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|i| Some((i, links.get(i)?))) {
                    let mut r = ytdlp::probe(vids.tools(), l, false, &c);
                    // Without the login first: it's best used sparingly.
                    if login && r == Err(Trouble::Login) {
                        r = ytdlp::probe(vids.tools(), l, true, &c);
                    }
                    if tx.send((i, r)).is_err() {
                        return;
                    }
                    if let Some(c) = &*window.lock().unwrap_or_else(|p| p.into_inner()) {
                        c.request_repaint();
                    }
                }
            });
        }
        eng.with_settings(|s| VPicker {
            pages: vec![],
            rx,
            cancel,
            left: links.len(),
            parts: links.iter().map(|_| None).collect(),
            trouble: links.is_empty().then(|| Trouble::Final("That isn't a link to a video".into())),
            links,
            failed: 0,
            picks: vec![],
            list: None,
            cut: false,
            quality: s.video_quality,
            picture: if matches!(s.video_quality, Quality::Best | Quality::Lines(_)) { s.video_quality } else { Quality::Lines(1080) },
            sound: s.video_sound,
            subs: s.video_subs.clone(),
            voice: s.video_voice.clone(),
            sponsors: s.video_sponsors,
            spots: Spots::Unasked,
            cover: s.video_cover,
            part: false,
            from: "0:00".into(),
            to: String::new(),
            tall: 380.0,
            find: String::new(),
            search: String::new(),
            dest: s.video_dest.display().to_string(),
            folder: s.video_folder,
            ready: false,
        })
    }

    /// Looks for videos on web pages.
    pub fn open_pages(eng: &Engine, vids: &Arc<Videos>, pages: Vec<Entry>, window: Arc<Mutex<Option<egui::Context>>>) -> VPicker {
        let links = pages.iter().map(|e| e.link.clone()).collect();
        let mut pk = VPicker::open(eng, vids, links, window);
        pk.pages = pages;
        pk
    }

    pub fn set_dest(&mut self, dir: &std::path::Path, vids: &Videos) {
        self.dest = dir.display().to_string();
        self.recheck(vids);
    }

    fn single(&self) -> bool {
        self.picks.len() == 1
    }

    /// How large its dialog is.
    pub fn size(&self) -> egui::Vec2 {
        match self.picks.len() {
            0 if self.left == 0 => vec2(520.0, FITS),
            0 => vec2(470.0, FITS),
            1 => vec2(604.0, self.tall),
            n => vec2(680.0, (n as f32 * ROW + 340.0).min(590.0)),
        }
    }

    /// Returns true once, when all links have been looked at.
    fn poll(&mut self, vids: &Videos, eng: &Engine) -> bool {
        while let Ok((i, r)) = self.rx.try_recv() {
            self.left -= 1;
            match r {
                Ok(f) => self.parts[i] = Some(f),
                Err(t) => {
                    self.failed += 1;
                    self.trouble.get_or_insert(t);
                }
            }
        }
        if self.left > 0 || self.ready {
            return false;
        }
        self.ready = true;
        let found: Vec<Found> = self.parts.drain(..).flatten().collect();
        if let [one] = &found[..] {
            (self.list, self.cut) = (one.list.clone(), one.cut);
        }
        for item in found.into_iter().flat_map(|f| f.items) {
            // One that's still coming needs no question.
            let kin = vids.kin(&item).filter(|k| !k.going);
            let queued = vids.waiting_for(&item) && kin.is_none();
            self.picks.push(Pick { kin, on: !queued && !item.live && !(item.vod && self.list.is_some()), item, queued, have: false });
        }
        if self.single() {
            self.picks[0].on = !self.picks[0].item.live;
            let i = self.picks[0].item.clone();
            self.quality = fitting(&i, self.quality);
            self.subs = eng.with_settings(|s| s.video_subs.clone()).and_then(|s| same_language(&i.subs, &s));
            // The original goes without saying.
            let want = self.voice.take();
            self.voice = want.and_then(|w| i.voices.iter().skip(1).find(|v| v.code == w.code).or(i.voices.iter().skip(1).find(|v| extra::root(&v.code) == extra::root(&w.code))).cloned());
            self.to = i.secs.map(fmt::clock).unwrap_or_default();
        }
        self.recheck(vids);
        true
    }

    /// Unticks a playlist's videos that are in the chosen folder already.
    fn recheck(&mut self, vids: &Videos) {
        let items: Vec<&Item> = self.picks.iter().map(|p| &p.item).collect();
        let have = vids.have(&items, &self.wish());
        let one = self.single();
        for (p, have) in self.picks.iter_mut().zip(have) {
            if p.have != have {
                p.have = have;
                if !one {
                    // A streamer's recordings are hours long each, so those are
                    // for picking.
                    p.on = !have && !p.queued && !p.item.live && !(p.item.vod && self.list.is_some());
                }
            }
        }
    }

    /// Whether SponsorBlock knows any of them.
    fn youtube(&self) -> bool {
        self.picks.iter().any(|k| k.item.key.starts_with("Youtube:") || k.item.site == "YouTube")
    }

    /// The part that was typed in; `None` if that isn't one.
    fn range(&self) -> Option<(u64, u64)> {
        let (a, b) = (extra::seconds(&self.from)?, extra::seconds(&self.to)?);
        let most = self.picks.first()?.item.secs.unwrap_or(u64::MAX);
        (a < b && a < most).then_some((a, b.min(most)))
    }

    fn parted(&self) -> bool {
        self.part && self.single() && self.quality != Quality::Subs
    }

    fn wish(&self) -> Wish {
        let part = self.range().filter(|_| self.parted());
        Wish {
            later: false,
            extra: Extra {
                voice: self.voice.clone().filter(|_| self.quality != Quality::Subs),
                part,
                sponsors: if part.is_none() && self.quality != Quality::Subs && self.youtube() { self.sponsors } else { Sponsors::Keep },
                cover: self.cover && self.quality.audio(),
            },
            quality: self.quality,
            subs: self.subs.clone(),
            dest: PathBuf::from(self.dest.trim()),
            folder: self.list.clone().filter(|_| self.folder && !self.single()),
            list: self.list.clone().filter(|_| !self.single()),
            total: self.picks.len(),
        }
    }
}

/// The quality that comes closest to what was chosen last time.
fn fitting(i: &Item, last: Quality) -> Quality {
    let best = i.choices.first().map(|c| c.short);
    match last {
        q if q.audio() || q == Quality::Subs => q,
        _ if best.is_none() && i.audio.is_some() => Quality::M4a,
        Quality::Lines(n) => i.choices.iter().find(|c| c.lines <= n).or(i.choices.last()).map_or(Quality::Best, |c| Quality::Lines(c.short)),
        _ => best.map_or(Quality::Best, Quality::Lines),
    }
}

/// The same language in this video, preferably not made by a machine.
fn same_language(of: &[Subs], want: &Subs) -> Option<Subs> {
    let root = |c: &str| c.split('-').next().unwrap_or(c).to_string();
    of.iter().find(|s| !s.auto && s.code == want.code)
        .or_else(|| of.iter().find(|s| !s.auto && root(&s.code) == root(&want.code)))
        .or_else(|| of.iter().find(|s| s.code.trim_end_matches("-orig") == want.code.trim_end_matches("-orig")))
        .cloned()
}

/// A choice with its name before it.
fn line<R>(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.add_space(9.0);
    beside(ui, rect, name, add)
}

fn beside<R>(ui: &mut Ui, rect: Rect, name: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = w::pal(ui);
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, name, theme::sans(12.5), p.sub);
    let mut slot = ui.new_child(egui::UiBuilder::new().id_salt(name).max_rect(rect.with_min_x(rect.left() + LABEL)).layout(Layout::left_to_right(Align::Center)));
    slot.spacing_mut().item_spacing.x = 8.0;
    add(&mut slot)
}

/// A tick with words after it, which can be clicked as well.
fn tick(ui: &mut Ui, on: bool, text: &str) -> bool {
    let p = w::pal(ui);
    let a = w::check(ui, on).clicked();
    ui.add_space(-4.0);
    a | ui.add(egui::Label::new(RichText::new(text).font(theme::sans(12.5)).color(p.ink)).selectable(false).sense(Sense::click())).clicked()
}

/// A sound file's name in the menu, with what isn't obvious about it.
fn sound_name(q: Quality) -> String {
    match q {
        Quality::Flac => "FLAC, large and no better".into(),
        q => q.name(),
    }
}

impl App {
    pub(super) fn pick_video(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(mut pk) = self.vpicker.take() else { return };
        if pk.poll(&self.vids, &self.eng) && pk.single() {
            if let Some(k) = pk.picks[0].kin.clone() {
                self.ask = Some(Ask { side: Side::Videos, kins: vec![(0, k)], then: false });
            }
        }
        let menu = egui::Popup::is_any_open(ui.ctx()) || self.asking();
        let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape)) && !menu && self.folder_choice.is_none();
        if !pk.picks.is_empty() {
            close |= if pk.single() { self.pick_one(ui, p, &mut pk, menu) } else { self.pick_several(ui, p, &mut pk, menu) };
        } else if let Some(t) = pk.trouble.clone().filter(|_| pk.left == 0) {
            close |= self.cant_open(ui, p, &mut pk, &t);
        } else {
            header(ui, p, "Looking at the link", "");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                ui.add_space(4.0);
                let what = match pk.links.len() {
                    1 => pk.links[0].clone(),
                    n => format!("{} of {n} links", n - pk.left),
                };
                ui.add(egui::Label::new(RichText::new(what).color(p.sub)).truncate());
            });
            ui.add_space(14.0);
            close |= ends(ui, |ui| w::button(ui, "Cancel", Kind::Soft, true).clicked());
        }
        // It may have been replaced by another link's.
        if !close && self.vpicker.is_none() {
            self.vpicker = Some(pk);
        }
    }

    fn cant_open(&mut self, ui: &mut Ui, p: &Palette, pk: &mut VPicker, t: &Trouble) -> bool {
        let (on, key) = self.eng.with_settings(|s| (s.login, s.browser.clone()));
        let browser = self.browser_name(&key);
        let page = pk.pages.iter().any(|e| e.source.is_some()) && matches!(t, Trouble::Final(_) | Trouble::Missing);
        let ask = *t == Trouble::Login && !on;
        header(ui, p, if ask { "This one needs a login" } else if page { "No video found on this page" } else { "Can't open this link" }, "");
        ui.add_space(4.0);
        let text = match t {
            _ if page && *t != Trouble::Missing => "This link leads to a web page, not to a file. For a file, copy the link of its download button instead.".to_string(),
            Trouble::Login if on => format!("The site wants a login, and the one from {browser} didn't do. Check that you're logged in to it there, then try again."),
            Trouble::Login => format!("The site only shows this to people who are logged in. If you're logged in to it in {browser}, Demuse can use that login. It only goes to the site itself, and only when the site asks for one."),
            Trouble::Missing => format!("yt-dlp isn't installed. It's what downloads the videos. Install it with:\n{}", sys::install()),
            t => t.to_string(),
        };
        ui.set_max_width(ui.available_width().min(520.0));
        ui.label(RichText::new(text).color(p.sub));
        if let Some(l) = pk.links.first() {
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(l).font(theme::sans(12.0)).color(p.faint)).truncate());
        }
        ui.add_space(16.0);
        let back = self.from_firefox(&pk.links);
        let first = if back.is_empty() { Kind::Primary } else { Kind::Soft };
        ends(ui, |ui| {
            if !back.is_empty() && w::button(ui, super::dpicker::IN_FIREFOX, Kind::Primary, true).clicked() && self.to_firefox(&back) {
                return true;
            }
            let again = if ask {
                let yes = w::button(ui, "Use my login", first, true).clicked();
                if yes {
                    self.eng.set(|s| s.login = true);
                }
                yes
            } else {
                !pk.links.is_empty() && w::button(ui, "Try again", first, true).clicked()
            };
            if again {
                let mut new = VPicker::open(&self.eng, &self.vids, pk.links.clone(), self.window.clone());
                new.pages = std::mem::take(&mut pk.pages);
                self.vpicker = Some(new);
            }
            if page && w::button(ui, "Download the page itself", Kind::Soft, true).clicked() {
                let named = |e: Entry| if e.name.to_lowercase().ends_with(".html") { e } else { Entry { name: format!("{}.html", e.name), ..e } };
                let all: Vec<Entry> = pk.pages.drain(..).filter(|e| e.source.is_some()).map(named).collect();
                let dest = self.eng.with_settings(|s| s.file_dest.clone());
                self.wake(Side::Files);
                self.files.add(&all, &dest, None);
                self.show_new();
                return true;
            }
            if *t == Trouble::Missing && w::button(ui, "Copy command", Kind::Soft, true).clicked() {
                ui.ctx().copy_text(sys::install().into());
            }
            w::button(ui, "Back", Kind::Soft, true).clicked()
        })
    }

    /// The page for a single video. Returns true once it's done with.
    fn pick_one(&mut self, ui: &mut Ui, p: &Palette, pk: &mut VPicker, menu: bool) -> bool {
        let top = ui.cursor().top();
        header(ui, p, "Download video", "");
        let i = pk.picks[0].item.clone();
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 63.0), Sense::hover());
        let pic = Rect::from_min_size(rect.min, vec2(112.0, 63.0));
        ui.painter().rect_filled(pic, 4, p.sunken);
        if !self.thumbs.paint(ui, pic, Key::Page(i.thumb.clone().unwrap_or_default(), true), i.thumb.as_deref(), 4) {
            icons::paint(ui.painter(), pic.center(), Icon::Video, p.faint);
        }
        if let Some(s) = i.secs {
            stamp(ui, pic, &fmt::clock(s), 10.5);
        }
        let x = pic.right() + 13.0;
        let mut job = egui::text::LayoutJob::simple(list::legible(ui, &i.title, &theme::semibold(14.0)).into_owned(), theme::semibold(14.0), p.ink, rect.right() - x);
        job.wrap.max_rows = 2;
        let g = ui.painter().layout_job(job);
        let y = rect.top() + 1.0 + g.size().y;
        ui.painter().galley(pos2(x, rect.top() + 1.0), g, p.ink);
        let note = match &pk.picks[0] {
            k if k.queued => "Already on the list",
            k if k.have => "Already in the folder",
            _ => "",
        };
        let about = [i.by.as_str(), i.site.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let (_, right) = list::write(ui, pos2(x, y + 11.0), rect.right() - 130.0, &about, theme::sans(12.5), p.sub);
        ui.painter().text(pos2(right + if about.is_empty() { 0.0 } else { 12.0 }, y + 11.0), Align2::LEFT_CENTER, note, theme::sans(12.5), p.warn);
        if let Some(l) = pk.links.first().and_then(|l| link::playlist(l)).filter(|_| pk.links.len() == 1) {
            let at = Rect::from_min_max(pos2(x, rect.bottom() - 13.0), pos2(rect.right(), rect.bottom() + 13.0));
            let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("whole-list").max_rect(at).layout(Layout::right_to_left(Align::Center)));
            if w::button(&mut slot, "Show the whole playlist", Kind::Link, true).clicked() {
                self.vpicker = Some(VPicker::open(&self.eng, &self.vids, vec![l], self.window.clone()));
            }
        }
        ui.add_space(16.0);
        if i.live {
            ui.label(RichText::new("This is a live broadcast. It can be downloaded once it has ended.").color(p.warn));
            ui.add_space(12.0);
        } else {
            self.choices(ui, p, pk, &i);
        }
        if self.save_row(ui, "vpick-dest", &mut pk.dest, Folder::VideoPicker, LABEL) {
            pk.recheck(&self.vids);
        }
        ui.add_space(14.0);
        let size = match pk.quality {
            Quality::Subs | Quality::Flac => None,
            q if q.audio() => i.audio,
            q => i.choices.iter().find(|c| Quality::Lines(c.short) == q).and_then(|c| c.size),
        };
        let part = pk.range().filter(|_| pk.parted());
        let info = size.map(|n| format!("About {}", fmt::size(crate::video::share(n, part, i.secs)))).unwrap_or_default();
        let end = self.go(ui, p, pk, &info, !i.live && (!pk.parted() || part.is_some()), menu);
        pk.tall = ui.cursor().top() - top + EDGE;
        end
    }

    /// What can be chosen for a single video.
    fn choices(&mut self, ui: &mut Ui, p: &Palette, pk: &mut VPicker, i: &Item) {
        const WIDE: f32 = 250.0;
        let video = !i.choices.is_empty() || i.audio.is_none();
        self.save_as(ui, pk, video, !i.subs.is_empty(), "Subtitles only");
        let before = pk.quality;
        if pk.quality.audio() {
            line(ui, "Format", |ui| {
                self.sounds(ui, pk, WIDE, i.audio);
                self.covers(ui, pk);
            });
        } else if pk.quality != Quality::Subs && !i.choices.is_empty() {
            let name = |c: &ytdlp::Choice| {
                let n = format!("{}{}", Quality::Lines(c.lines).name(), if c.fps >= 48 { c.fps.to_string() } else { String::new() });
                c.size.map_or(n.clone(), |s| format!("{n} · {}", fmt::size(s)))
            };
            line(ui, "Quality", |ui| {
                let now = i.choices.iter().find(|c| Quality::Lines(c.short) == pk.quality).or(i.choices.first());
                let r = w::drop_down(ui, &now.map(name).unwrap_or_default(), WIDE);
                w::menu(&r, WIDE - 6.0, false, |ui| {
                    for c in &i.choices {
                        let q = Quality::Lines(c.short);
                        if w::menu_item(ui, &name(c), if q == pk.quality { Mark::Tick } else { Mark::None }) {
                            pk.quality = q;
                            // Remembered by its common name, for other videos.
                            pk.picture = Quality::Lines(c.lines);
                            self.eng.set(|s| s.video_quality = pk.picture);
                        }
                    }
                });
            });
        }
        if pk.quality != Quality::Subs && !i.voices.is_empty() {
            line(ui, "Language", |ui| self.languages(ui, pk, &i.voices, WIDE));
        }
        if !pk.quality.audio() && !i.subs.is_empty() {
            line(ui, "Subtitles", |ui| self.subtitles(ui, pk, &i.subs, WIDE));
        }
        if let (Some(secs), true) = (i.secs.filter(|s| *s > 1), pk.quality != Quality::Subs) {
            line(ui, "Part", |ui| part(ui, p, pk, secs));
        }
        if pk.youtube() && pk.quality != Quality::Subs {
            line(ui, "Sponsors", |ui| {
                // Its marks are for the whole of it.
                if pk.part {
                    ui.label(RichText::new("Kept, as it's only a part").font(theme::sans(12.5)).color(p.faint));
                    return;
                }
                self.sponsors(ui, pk, &["Keep", "Mark as chapters", "Cut out"]);
                let text = pk.spotted(i);
                ui.label(RichText::new(text).font(theme::sans(12.5)).color(p.sub));
            });
        }
        if before != pk.quality {
            pk.recheck(&self.vids);
        }
    }

    fn save_as(&mut self, ui: &mut Ui, pk: &mut VPicker, video: bool, subs: bool, text: &str) {
        line(ui, "Save as", |ui| self.kinds(ui, pk, video, subs, text));
    }

    /// Picture and sound, only sound, or only the subtitles.
    fn kinds(&mut self, ui: &mut Ui, pk: &mut VPicker, video: bool, subs: bool, text: &str) {
        let all: Vec<(&str, u8)> = [("Video", 0, video), ("Sound", 1, true), (text, 2, subs)].into_iter().filter(|k| k.2).map(|k| (k.0, k.1)).collect();
        let now = if pk.quality.audio() { 1 } else if pk.quality == Quality::Subs { 2 } else { 0 };
        let names: Vec<&str> = all.iter().map(|k| k.0).collect();
        let Some(i) = w::segmented(ui, "save-as", &names, all.iter().position(|k| k.1 == now).unwrap_or(0), 0.0) else { return };
        pk.quality = match all[i].1 {
            0 if pk.single() => fitting(&pk.picks[0].item, pk.picture),
            0 => pk.picture,
            1 => pk.sound,
            _ => Quality::Subs,
        };
        if pk.quality == Quality::Subs && pk.subs.is_none() {
            pk.subs = if pk.single() { pk.picks[0].item.subs.first().cloned() } else { Some(usual_subs().remove(0)) };
        }
        if pk.quality != Quality::Subs {
            let q = if pk.quality.audio() { pk.sound } else { pk.picture };
            self.eng.set(|s| s.video_quality = q);
        }
        pk.recheck(&self.vids);
    }

    fn sounds(&mut self, ui: &mut Ui, pk: &mut VPicker, width: f32, size: Option<u64>) {
        let name = |q: Quality| match size.filter(|_| q != Quality::Flac) {
            Some(n) => format!("{} · {}", sound_name(q), fmt::size(n)),
            None => sound_name(q),
        };
        let r = w::drop_down(ui, &name(pk.quality), width);
        w::menu(&r, width.max(190.0) - 6.0, false, |ui| {
            for q in SOUNDS {
                if w::menu_item(ui, &name(q), if q == pk.quality { Mark::Tick } else { Mark::None }) {
                    (pk.quality, pk.sound) = (q, q);
                    self.eng.set(|s| (s.video_quality, s.video_sound) = (q, q));
                    pk.recheck(&self.vids);
                }
            }
        });
    }

    fn covers(&mut self, ui: &mut Ui, pk: &mut VPicker) {
        if tick(ui, pk.cover, "With cover") {
            pk.cover = !pk.cover;
            let on = pk.cover;
            self.eng.set(|s| s.video_cover = on);
        }
    }

    fn sponsors(&mut self, ui: &mut Ui, pk: &mut VPicker, names: &[&str]) {
        const ALL: [Sponsors; 3] = [Sponsors::Keep, Sponsors::Mark, Sponsors::Cut];
        if let Some(i) = w::segmented(ui, "sponsors", names, ALL.iter().position(|a| *a == pk.sponsors).unwrap_or(0), 0.0) {
            pk.sponsors = ALL[i];
            self.eng.set(|s| s.video_sponsors = ALL[i]);
        }
    }

    /// The language it's spoken in. The first of `all` is the original.
    fn languages(&mut self, ui: &mut Ui, pk: &mut VPicker, all: &[Voice], width: f32) {
        let one = pk.single();
        let first = if one { format!("{} (original)", all[0].name) } else { "Original".to_string() };
        let r = w::drop_down(ui, pk.voice.as_ref().map_or(&first, |v| &v.name), width);
        let mut chosen = None;
        w::menu(&r, width.max(190.0) - 6.0, false, |ui| {
            egui::ScrollArea::vertical().max_height(210.0).show(ui, |ui| {
                if w::menu_item(ui, &first, if pk.voice.is_none() { Mark::Tick } else { Mark::None }) {
                    chosen = Some(None);
                }
                for v in all.iter().skip(one as usize) {
                    if w::menu_item(ui, &v.name, if pk.voice.as_ref() == Some(v) { Mark::Tick } else { Mark::None }) {
                        chosen = Some(Some(v.clone()));
                    }
                }
            });
        });
        if let Some(v) = chosen {
            pk.voice = v.clone();
            self.eng.set(|s| s.video_voice = v);
        }
    }

    /// The language of the subtitles.
    fn subtitles(&mut self, ui: &mut Ui, pk: &mut VPicker, all: &[Subs], width: f32) {
        let p = w::pal(ui);
        let title = |s: &Subs, flag: bool| if s.auto && flag { format!("{} (automatic)", s.name) } else { s.name.clone() };
        // Which are automatic isn't known for a whole playlist.
        let told = pk.single();
        let only = pk.quality == Quality::Subs;
        let r = w::drop_down(ui, &pk.subs.as_ref().map_or("None".into(), |s| title(s, told)), width);
        let mut chosen = None;
        let open = w::menu(&r, width.max(190.0) - 6.0, true, |ui| {
            if all.len() > 12 {
                w::field(ui, "subs-find", &mut pk.find, "Find a language", ui.available_width());
                ui.add_space(3.0);
            }
            let find = pk.find.trim().to_lowercase();
            egui::ScrollArea::vertical().max_height(210.0).show(ui, |ui| {
                if find.is_empty() && !only && w::menu_item(ui, "None", if pk.subs.is_none() { Mark::Tick } else { Mark::None }) {
                    chosen = Some(None);
                }
                let mut lined = false;
                for s in all.iter().filter(|s| find.is_empty() || s.name.to_lowercase().contains(&find) || s.code.starts_with(&find)) {
                    if told && s.auto && !std::mem::replace(&mut lined, true) {
                        w::menu_line(ui);
                        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                        ui.painter().text(pos2(rect.left() + 9.0, rect.center().y), Align2::LEFT_CENTER, "Written by a machine", theme::sans(11.5), p.sub);
                    }
                    if w::menu_item(ui, &s.name, if pk.subs.as_ref() == Some(s) { Mark::Tick } else { Mark::None }) {
                        chosen = Some(Some(s.clone()));
                    }
                }
            });
            if chosen.is_some() {
                ui.close();
            }
        });
        if !open {
            pk.find.clear();
        }
        if let Some(s) = chosen {
            pk.subs = s.clone();
            // Subtitles alone say nothing about wanting them in a video.
            if !only {
                self.eng.set(|x| x.video_subs = s);
            }
        }
    }

    /// The page for a playlist, or for several links.
    fn pick_several(&mut self, ui: &mut Ui, p: &Palette, pk: &mut VPicker, menu: bool) -> bool {
        let n = pk.picks.len();
        let title = pk.list.clone().unwrap_or(format!("{n} videos"));
        let have = pk.picks.iter().filter(|k| k.have).count();
        let mut note = vec![];
        if pk.cut {
            note.push(format!("the first {n}"));
        } else if pk.list.is_some() {
            note.push(format!("{n} videos"));
        }
        if have > 0 {
            note.push(format!("{have} already downloaded"));
        }
        if pk.failed > 0 {
            note.push(format!("{} couldn't be opened", if pk.failed == 1 { "1 link".into() } else { format!("{} links", pk.failed) }));
        }
        header(ui, p, &title, &note.join(" · "));

        let find = pk.search.trim().to_lowercase();
        let shown: Vec<usize> = (0..n).filter(|i| find.is_empty() || pk.picks[*i].item.title.to_lowercase().contains(&find)).collect();
        let can = |k: &Pick| !k.queued && !k.item.live;
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            let all = shown.iter().any(|i| can(&pk.picks[*i])) && shown.iter().all(|i| pk.picks[*i].on || !can(&pk.picks[*i]));
            let label = |ui: &mut Ui| ui.add(egui::Label::new(RichText::new(if find.is_empty() { "All videos" } else { "All that match" }).color(p.sub)).selectable(false).sense(Sense::click()));
            if w::check(ui, all).clicked() | label(ui).clicked() {
                shown.iter().for_each(|i| pk.picks[*i].on = !all && can(&pk.picks[*i]));
            }
            if n > 8 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| w::field(ui, "vpick-search", &mut pk.search, "Filter by title", 200.0));
            }
        });
        ui.add_space(6.0);
        w::hairline(ui);
        let tall = (ui.available_height() - 187.0).max(ROW);
        egui::ScrollArea::vertical().id_salt("vpick").max_height(tall).min_scrolled_height(tall).auto_shrink(false).show_rows(ui, ROW, shown.len(), |ui, range| {
            for i in &shown[range] {
                self.pick_row(ui, p, &mut pk.picks[*i]);
            }
        });
        w::hairline(ui);
        ui.add_space(10.0);
        const WIDE: f32 = 204.0;
        let pair = |ui: &mut Ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
            ui.add_space(8.0);
            let half = rect.width() / 2.0 + 14.0;
            (rect.with_max_x(rect.left() + half - 14.0), rect.with_min_x(rect.left() + half))
        };
        let (a, b) = pair(ui);
        beside(ui, a, "Save as", |ui| self.kinds(ui, pk, true, true, "Subtitles"));
        match pk.quality {
            Quality::Subs => {}
            q if q.audio() => beside(ui, b, "Format", |ui| self.sounds(ui, pk, WIDE, None)),
            q => beside(ui, b, "Quality", |ui| {
                let r = w::drop_down(ui, &q.name(), WIDE);
                w::menu(&r, WIDE - 6.0, false, |ui| {
                    for q in USUAL {
                        if w::menu_item(ui, &q.name(), if q == pk.quality { Mark::Tick } else { Mark::None }) {
                            (pk.quality, pk.picture) = (q, q);
                            self.eng.set(|s| s.video_quality = q);
                            pk.recheck(&self.vids);
                        }
                    }
                });
            }),
        }
        let (a, b) = pair(ui);
        if pk.quality.audio() {
            beside(ui, a, "Cover", |ui| self.covers(ui, pk));
        } else {
            beside(ui, a, "Subtitles", |ui| self.subtitles(ui, pk, &usual_subs(), WIDE));
        }
        if pk.quality != Quality::Subs {
            let all: Vec<Voice> = LANGUAGES.iter().map(|(c, n)| Voice { code: extra::root(c).into(), name: n.to_string() }).collect();
            beside(ui, b, "Language", |ui| self.languages(ui, pk, &all, WIDE));
        }
        let (a, b) = pair(ui);
        let sponsors = pk.youtube() && pk.quality != Quality::Subs;
        if sponsors {
            beside(ui, a, "Sponsors", |ui| self.sponsors(ui, pk, &["Keep", "Mark", "Cut out"]));
        }
        if pk.list.is_some() {
            beside(ui, if sponsors { b } else { a }, "Folder", |ui| if tick(ui, pk.folder, "Its own, numbered") {
                pk.folder = !pk.folder;
                let on = pk.folder;
                self.eng.set(|s| s.video_folder = on);
                pk.recheck(&self.vids);
            });
        }
        if self.save_row(ui, "vpick-dest", &mut pk.dest, Folder::VideoPicker, LABEL) {
            pk.recheck(&self.vids);
        }
        ui.add_space(12.0);
        let on = pk.picks.iter().filter(|k| k.on).count();
        let info = match on {
            0 => "Nothing selected".into(),
            1 => "1 video".into(),
            n => format!("{n} videos"),
        };
        self.go(ui, p, pk, &info, on > 0, menu)
    }

    fn pick_row(&mut self, ui: &mut Ui, p: &Palette, k: &mut Pick) {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
        let can = !k.queued && !k.item.live;
        if resp.hovered() && can {
            ui.painter().rect_filled(rect, 6, p.pill.gamma_multiply(0.6));
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let mid = rect.center().y;
        let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)));
        let ticked = w::check(&mut slot, k.on).clicked();
        let pic = Rect::from_center_size(pos2(rect.left() + 30.0 + 32.0, mid), vec2(64.0, 36.0));
        ui.painter().rect_filled(pic, 5, p.sunken);
        if !self.thumbs.paint(ui, pic, Key::Page(k.item.thumb.clone().unwrap_or_default(), false), k.item.thumb.as_deref(), 5) {
            icons::paint(ui.painter(), pic.center(), Icon::Video, p.faint);
        }
        let note = match () {
            _ if k.item.live => "Live now".into(),
            _ if k.queued => "On the list".into(),
            _ if k.have => "Already downloaded".into(),
            _ => k.item.secs.map(fmt::clock).unwrap_or_default(),
        };
        let end = ui.painter().text(pos2(rect.right() - 8.0, mid), Align2::RIGHT_CENTER, note, theme::sans(12.0), p.sub).left();
        let (cut, _) = list::write(ui, pos2(pic.right() + 12.0, mid), end - 14.0, &k.item.title, theme::sans(13.0), if can { p.ink } else { p.sub });
        if (ticked || resp.clicked()) && can {
            k.on = !k.on;
        }
        if cut {
            resp.on_hover_text(&k.item.title);
        }
    }

    /// The last line, with the buttons that end it.
    fn go(&mut self, ui: &mut Ui, p: &Palette, pk: &mut VPicker, info: &str, can: bool, busy: bool) -> bool {
        let can = can && std::path::Path::new(pk.dest.trim()).is_absolute();
        let Some(go) = foot(ui, (info, p.sub), true, can, !busy, |_| {}) else { return false };
        let kins: Vec<(usize, Kin)> = pk.picks.iter().enumerate().filter(|(_, k)| k.on).filter_map(|(i, k)| Some((i, k.kin.clone()?))).collect();
        if !kins.is_empty() && go == Go::Now {
            self.ask = Some(Ask { side: Side::Videos, kins, then: true });
            return false;
        }
        self.add_videos(pk, &[], go == Go::Later);
        true
    }

    fn add_videos(&mut self, pk: &VPicker, except: &[usize], later: bool) {
        let items: Vec<Item> = pk.picks.iter().enumerate().filter(|(i, k)| k.on && !except.contains(i)).map(|(_, k)| k.item.clone()).collect();
        if !later {
            self.wake(Side::Videos);
        }
        let wish = Wish { later, ..pk.wish() };
        self.used(&wish.dest);
        if self.vids.add(&items, &wish) == 0 && except.is_empty() {
            self.eng.notify("That's already on the list, in the same quality.".into());
        }
        self.show_new();
    }

    pub(super) fn settle_videos(&mut self, ask: &Ask, yes: bool) {
        let Some(mut pk) = self.vpicker.take() else { return };
        if yes {
            ask.kins.iter().for_each(|(i, k)| self.vids.adopt(k.id, &pk.picks[*i].item));
            self.show_new();
        }
        if ask.then {
            let except: Vec<usize> = if yes { ask.kins.iter().map(|k| k.0).collect() } else { vec![] };
            self.add_videos(&pk, &except, false);
        } else if !yes {
            pk.picks.iter_mut().for_each(|k| k.kin = None);
            self.vpicker = Some(pk);
        }
    }
}

impl VPicker {
    /// How much of it is marked as sponsored; asked once that matters.
    fn spotted(&mut self, i: &Item) -> String {
        if self.sponsors == Sponsors::Keep {
            return String::new();
        }
        if let (Spots::Unasked, Some(id)) = (&self.spots, i.key.strip_prefix("Youtube:")) {
            let (tx, rx) = std::sync::mpsc::channel();
            let id = id.to_string();
            std::thread::spawn(move || tx.send(extra::sponsored(&id)));
            self.spots = Spots::Asking(rx);
        }
        if let Spots::Asking(rx) = &self.spots {
            match rx.try_recv() {
                Ok(Some(s)) => self.spots = Spots::Known(s.len(), s.iter().map(|s| s.1 - s.0).sum::<f64>().round() as u64),
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => self.spots = Spots::Unknown,
                _ => {}
            }
        }
        match self.spots {
            Spots::Known(0, _) => "None found".into(),
            Spots::Known(n, s) => format!("{n} found, {}", fmt::clock(s)),
            Spots::Unknown => "SponsorBlock doesn't answer".into(),
            _ => "Looking".into(),
        }
    }
}

fn usual_subs() -> Vec<Subs> {
    LANGUAGES.iter().map(|(c, n)| Subs { code: c.to_string(), name: n.to_string(), auto: true }).collect()
}

/// From when to when, typed or drawn on a bar.
fn part(ui: &mut Ui, p: &Palette, pk: &mut VPicker, secs: u64) {
    if tick(ui, pk.part, if pk.part { "Only from" } else { "Only a part of it" }) {
        pk.part = !pk.part;
    }
    if !pk.part {
        return;
    }
    w::field(ui, "part-from", &mut pk.from, "0:00", 62.0);
    ui.label(RichText::new("to").font(theme::sans(12.5)).color(p.sub));
    w::field(ui, "part-to", &mut pk.to, &fmt::clock(secs), 62.0);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click_and_drag());
    let bar = Rect::from_min_max(pos2(rect.left() + 6.0, rect.center().y - 2.5), pos2(rect.right() - 6.0, rect.center().y + 2.5));
    let range = pk.range();
    if let Some(at) = r.interact_pointer_pos() {
        let s = (((at.x - bar.left()) / bar.width()).clamp(0.0, 1.0) as f64 * secs as f64).round() as u64;
        let (a, b) = range.unwrap_or((0, secs));
        let id = r.id.with("end");
        // The nearer end follows the mouse, and stays the one until it's let go.
        if r.drag_started() || r.clicked() {
            ui.data_mut(|d| d.insert_temp(id, s.abs_diff(b) < s.abs_diff(a) || a == b));
        }
        if ui.data(|d| d.get_temp(id)).unwrap_or(false) {
            pk.to = fmt::clock(s.max(a + 1).min(secs));
        } else {
            pk.from = fmt::clock(s.min(b.saturating_sub(1)));
        }
    }
    if r.hovered() || r.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    ui.painter().rect_filled(bar, 2, p.track);
    let Some((a, b)) = pk.range() else { return };
    let x = |s: u64| egui::lerp(bar.x_range(), s as f32 / secs as f32);
    ui.painter().rect_filled(Rect::from_min_max(pos2(x(a), bar.top()), pos2(x(b).max(x(a) + 2.0), bar.bottom())), 2, p.accent);
    for s in [a, b] {
        ui.painter().circle_filled(pos2(x(s), bar.center().y), 5.0, p.ink);
    }
}

/// A video's length, in the corner of its picture.
pub(super) fn stamp(ui: &Ui, pic: Rect, text: &str, size: f32) {
    let g = ui.painter().layout_no_wrap(text.into(), theme::mono(size), Color32::WHITE);
    let r = Rect::from_min_max(pic.right_bottom() - g.size() - vec2(9.0, 5.0), pic.right_bottom() - vec2(3.0, 3.0));
    ui.painter().rect_filled(r, 4, Color32::from_black_alpha(190));
    ui.painter().galley(r.center() - g.size() / 2.0, g, Color32::WHITE);
}
