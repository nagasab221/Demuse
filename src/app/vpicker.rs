//! Choosing how to download a video, or which ones of a playlist.

use super::thumbs::Key;
use super::*;
use crate::video::link;
use crate::video::ytdlp::{self, Found, Item, Quality, Subs, Trouble};
use crate::video::Wish;
use crate::web::{Entry, Kin};
use super::relink::Ask;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

/// Offered for playlists, whose videos aren't looked at one by one.
const USUAL: [Quality; 8] = [Quality::Best, Quality::Lines(2160), Quality::Lines(1080), Quality::Lines(720), Quality::Lines(480), Quality::Lines(360), Quality::M4a, Quality::Mp3];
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
    subs: Option<Subs>,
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
            subs: s.video_subs.clone(),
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

    fn wish(&self) -> Wish {
        Wish {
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
        q if q.audio() => q,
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

/// One choice of quality, with its size under it.
fn tile(ui: &mut Ui, name: &str, note: &str, on: bool, width: f32, height: f32) -> bool {
    let p = w::pal(ui);
    let (rect, r) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let t = w::hover_t(ui, &r, !on);
    let k = ui.ctx().animate_bool_with_time(r.id.with("on"), on, 0.12);
    ui.painter().rect_filled(rect, 9, mix(mix(p.sunken, p.pill, t), mix(p.card, p.accent, 0.2), k));
    ui.painter().rect_stroke(rect, 9, Stroke::new(1.5, Color32::TRANSPARENT.lerp_to_gamma(p.accent, k)), egui::StrokeKind::Inside);
    let c = rect.center();
    let up = if note.is_empty() { 0.0 } else { 8.0 };
    ui.painter().text(c - vec2(0.0, up), Align2::CENTER_CENTER, name, theme::medium(13.0), p.ink);
    if !note.is_empty() {
        ui.painter().text(c + vec2(0.0, 9.5), Align2::CENTER_CENTER, note, theme::sans(11.5), p.sub);
    }
    r.clicked()
}

fn caption(ui: &mut Ui, text: &str) {
    let p = w::pal(ui);
    ui.label(RichText::new(text).font(theme::sans(12.0)).color(p.sub));
    ui.add_space(6.0);
}

/// A button that opens a menu, showing what's chosen.
pub(super) fn drop_down(ui: &mut Ui, text: &str) -> egui::Response {
    let p = w::pal(ui);
    let g = ui.painter().layout_no_wrap(text.into(), theme::medium(12.5), Color32::PLACEHOLDER);
    let (rect, r) = ui.allocate_exact_size(vec2(g.size().x + 34.0, 28.0), Sense::click());
    let t = w::hover_t(ui, &r, true);
    ui.painter().rect_filled(rect, 8, mix(p.sunken, p.pill, t));
    ui.painter().galley(pos2(rect.left() + 11.0, rect.center().y - g.size().y / 2.0), g, p.ink);
    icons::paint(ui.painter(), pos2(rect.right() - 14.0, rect.center().y), Icon::Down, p.sub);
    r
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
            close |= w::button(ui, "Cancel", Kind::Soft, true).clicked();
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
            Trouble::Missing => format!("yt-dlp isn't installed. It's what downloads the videos. Install it with:\n{}", INSTALL),
            t => t.to_string(),
        };
        ui.set_max_width(520.0);
        ui.label(RichText::new(text).color(p.sub));
        if let Some(l) = pk.links.first() {
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(l).font(theme::sans(12.0)).color(p.faint)).truncate());
        }
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let again = if ask {
                let yes = w::button(ui, "Use my login", Kind::Primary, true).clicked();
                if yes {
                    self.eng.set(|s| s.login = true);
                }
                yes
            } else {
                !pk.links.is_empty() && w::button(ui, "Try again", Kind::Primary, true).clicked()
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
                self.files.add(&all, &dest, None);
                self.go_to(Page::Downloads);
                return true;
            }
            if *t == Trouble::Missing && w::button(ui, "Copy command", Kind::Soft, true).clicked() {
                ui.ctx().copy_text(INSTALL.into());
            }
            w::button(ui, "Back", Kind::Soft, true).clicked()
        })
        .inner
    }

    /// The page for a single video. Returns true once it's done with.
    fn pick_one(&mut self, ui: &mut Ui, p: &Palette, pk: &mut VPicker, menu: bool) -> bool {
        header(ui, p, "Download video", "");
        let i = pk.picks[0].item.clone();
        let bottom = 92.0;
        let tall = (ui.available_height() - bottom).max(80.0);
        egui::ScrollArea::vertical().id_salt("one-video").max_height(tall).min_scrolled_height(tall).auto_shrink(false).show(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 126.0), Sense::hover());
            let pic = Rect::from_min_size(rect.min, vec2(224.0, 126.0));
            ui.painter().rect_filled(pic, 10, p.sunken);
            if !self.thumbs.paint(ui, pic, Key::Page(i.thumb.clone().unwrap_or_default(), true), i.thumb.as_deref(), 10) {
                icons::paint_large(ui.painter(), pic.center(), Icon::Video, 1.6, p.faint);
            }
            if let Some(s) = i.secs {
                stamp(ui, pic, &fmt::clock(s), 11.5);
            }
            let x = pic.right() + 18.0;
            let mut job = egui::text::LayoutJob::simple(list::legible(ui, &i.title, &theme::semibold(16.0)).into_owned(), theme::semibold(16.0), p.ink, rect.right() - x);
            job.wrap.max_rows = 3;
            let g = ui.painter().layout_job(job);
            let y = rect.top() + 2.0 + g.size().y;
            ui.painter().galley(pos2(x, rect.top()), g, p.ink);
            let about = [i.by.as_str(), i.site.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            list::write(ui, pos2(x, y + 13.0), rect.right(), &about, theme::sans(12.5), p.sub);
            let note = match &pk.picks[0] {
                k if k.queued => Some("Already on the list"),
                k if k.have => Some("Already in the folder"),
                _ => None,
            };
            if let Some(n) = note {
                ui.painter().text(pos2(x, y + 34.0), Align2::LEFT_CENTER, n, theme::sans(12.5), p.warn);
            }
            if let Some(l) = pk.links.first().and_then(|l| link::playlist(l)).filter(|_| pk.links.len() == 1) {
                let at = Rect::from_min_max(pos2(x, rect.bottom() - 28.0), rect.right_bottom());
                let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(at).layout(Layout::left_to_right(Align::Center)));
                if w::button(&mut slot, "Show the whole playlist", Kind::Soft, true).clicked() {
                    self.vpicker = Some(VPicker::open(&self.eng, &self.vids, vec![l], self.window.clone()));
                }
            }
            ui.add_space(18.0);
            if i.live {
                ui.label(RichText::new("This is a live broadcast. It can be downloaded once it has ended.").color(p.warn));
                return;
            }

            let mut picture: Vec<(Quality, String, Option<u64>)> = i.choices.iter()
                .map(|c| (Quality::Lines(c.short), format!("{}{}", Quality::Lines(c.lines).name(), if c.fps >= 48 { c.fps.to_string() } else { String::new() }), c.size)).collect();
            if picture.is_empty() && i.audio.is_none() {
                picture.push((Quality::Best, "Best".into(), None));
            }
            let sound = [(Quality::M4a, "M4A".to_string(), i.audio), (Quality::Mp3, "MP3".to_string(), None)];
            for (name, some) in [("Video", &picture[..]), ("Sound only", &sound[..])] {
                if some.is_empty() {
                    continue;
                }
                caption(ui, name);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for (q, name, size) in some {
                        if tile(ui, name, &size.map(fmt::size).unwrap_or_default(), pk.quality == *q, 84.0, 46.0) {
                            pk.quality = *q;
                            pk.recheck(&self.vids);
                            // Remembered by its common name, for other videos.
                            let common = i.choices.iter().find(|c| Quality::Lines(c.short) == *q).map_or(*q, |c| Quality::Lines(c.lines));
                            self.eng.set(|s| s.video_quality = common);
                        }
                    }
                });
                ui.add_space(12.0);
            }
            if !pk.quality.audio() && !i.subs.is_empty() {
                self.subtitles(ui, pk, &i.subs);
            }
        });
        let label = match i.choices.iter().find(|c| Quality::Lines(c.short) == pk.quality).map_or(i.audio.filter(|_| pk.quality == Quality::M4a), |c| c.size) {
            Some(n) => format!("Download · {}", fmt::size(n)),
            None => "Download".into(),
        };
        self.go(ui, p, pk, &label, !i.live, menu)
    }

    /// The language of the subtitles.
    fn subtitles(&mut self, ui: &mut Ui, pk: &mut VPicker, all: &[Subs]) {
        let p = w::pal(ui);
        ui.allocate_ui_with_layout(vec2(ui.available_width().min(400.0), 28.0), Layout::left_to_right(Align::Center), |ui| {
            ui.label(RichText::new("Subtitles").font(theme::sans(12.5)).color(p.sub));
            ui.add_space(4.0);
            let title = |s: &Subs, flag: bool| if s.auto && flag { format!("{} (automatic)", s.name) } else { s.name.clone() };
            // Which are automatic isn't known for a whole playlist.
            let told = pk.single();
            let r = drop_down(ui, &pk.subs.as_ref().map_or("None".into(), |s| title(s, told)));
            let mut chosen = None;
            let open = w::menu(&r, 230.0, true, |ui| {
                if all.len() > 12 {
                    w::field(ui, "subs-find", &mut pk.find, "Find a language", ui.available_width());
                    ui.add_space(3.0);
                }
                let find = pk.find.trim().to_lowercase();
                egui::ScrollArea::vertical().max_height(210.0).show(ui, |ui| {
                    if find.is_empty() && w::menu_item(ui, "None", if pk.subs.is_none() { Mark::Tick } else { Mark::None }) {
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
                self.eng.set(|x| x.video_subs = s);
            }
        });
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
        let audio = pk.quality.audio();
        let tall = (ui.available_height() - 92.0 - 98.0).max(ROW);
        egui::ScrollArea::vertical().id_salt("vpick").max_height(tall).min_scrolled_height(tall).auto_shrink(false).show_rows(ui, ROW, shown.len(), |ui, range| {
            for i in &shown[range] {
                self.pick_row(ui, p, &mut pk.picks[*i]);
            }
        });
        w::hairline(ui);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let wide = ((ui.available_width() - 7.0 * 6.0) / 8.0).min(92.0);
            for q in USUAL {
                if tile(ui, &q.name(), "", pk.quality == q, wide, 30.0) {
                    pk.quality = q;
                    self.eng.set(|s| s.video_quality = q);
                    pk.recheck(&self.vids);
                }
            }
        });
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::left_to_right(Align::Center), |ui| {
            if !audio {
                let all: Vec<Subs> = LANGUAGES.iter().map(|(c, n)| Subs { code: c.to_string(), name: n.to_string(), auto: true }).collect();
                self.subtitles(ui, pk, &all);
            }
            if pk.list.is_some() {
                ui.add_space(if audio { 0.0 } else { 14.0 });
                let r = w::check(ui, pk.folder).clicked();
                let l = ui.add(egui::Label::new(RichText::new("In a folder of its own, numbered").font(theme::sans(12.5)).color(p.sub)).selectable(false).sense(Sense::click()));
                if r || l.clicked() {
                    pk.folder = !pk.folder;
                    let on = pk.folder;
                    self.eng.set(|s| s.video_folder = on);
                    pk.recheck(&self.vids);
                }
            }
        });
        ui.add_space(8.0);
        let on = pk.picks.iter().filter(|k| k.on).count();
        let label = match on {
            0 => "Nothing selected".into(),
            1 => "Download 1 video".into(),
            n => format!("Download {n} videos"),
        };
        self.go(ui, p, pk, &label, on > 0, menu)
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

    /// Where to save, and the button that starts it.
    fn go(&mut self, ui: &mut Ui, p: &Palette, pk: &mut VPicker, label: &str, can: bool, busy: bool) -> bool {
        w::hairline(ui);
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::left_to_right(Align::Center), |ui| {
            ui.label(RichText::new("Save to").color(p.sub));
            ui.add_space(4.0);
            let r = w::field(ui, "vpick-dest", &mut pk.dest, "Folder", (ui.available_width() - 75.0).max(60.0));
            if r.lost_focus() {
                pk.recheck(&self.vids);
            }
            if w::button(ui, "Browse", Kind::Soft, self.folder_choice.is_none()).clicked() {
                let d = PathBuf::from(&pk.dest);
                self.choose_folder(ui.ctx(), &d, Folder::VideoPicker);
            }
        });
        ui.add_space(8.0);
        let can = can && std::path::Path::new(pk.dest.trim()).is_absolute();
        // With nothing being typed or open, Enter is enough.
        let enter = !busy && ui.ctx().memory(|m| m.focused()).is_none() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let start = w::button(ui, label, Kind::Primary, can).clicked() || enter && can;
            if start {
                let kins: Vec<(usize, Kin)> = pk.picks.iter().enumerate().filter(|(_, k)| k.on).filter_map(|(i, k)| Some((i, k.kin.clone()?))).collect();
                if !kins.is_empty() {
                    self.ask = Some(Ask { side: Side::Videos, kins, then: true });
                    return false;
                }
                self.add_videos(pk, &[]);
            }
            start | w::button(ui, "Cancel", Kind::Soft, true).clicked()
        })
        .inner
    }

    fn add_videos(&mut self, pk: &VPicker, except: &[usize]) {
        let items: Vec<Item> = pk.picks.iter().enumerate().filter(|(i, k)| k.on && !except.contains(i)).map(|(_, k)| k.item.clone()).collect();
        if self.vids.add(&items, &pk.wish()) == 0 && except.is_empty() {
            self.eng.notify("That's already on the list, in the same quality.".into());
        }
        self.cards[Side::Videos as usize].show_all();
    }

    pub(super) fn settle_videos(&mut self, ask: &Ask, yes: bool) {
        let Some(mut pk) = self.vpicker.take() else { return };
        if yes {
            ask.kins.iter().for_each(|(i, k)| self.vids.adopt(k.id, &pk.picks[*i].item));
            self.cards[Side::Videos as usize].show_all();
        }
        if ask.then {
            let except: Vec<usize> = if yes { ask.kins.iter().map(|k| k.0).collect() } else { vec![] };
            self.add_videos(&pk, &except);
        } else if !yes {
            pk.picks.iter_mut().for_each(|k| k.kin = None);
            self.vpicker = Some(pk);
        }
    }
}

/// A video's length, in the corner of its picture.
pub(super) fn stamp(ui: &Ui, pic: Rect, text: &str, size: f32) {
    let g = ui.painter().layout_no_wrap(text.into(), theme::mono(size), Color32::WHITE);
    let r = Rect::from_min_max(pic.right_bottom() - g.size() - vec2(9.0, 5.0), pic.right_bottom() - vec2(3.0, 3.0));
    ui.painter().rect_filled(r, 4, Color32::from_black_alpha(190));
    ui.painter().galley(r.center() - g.size() / 2.0, g, Color32::WHITE);
}
