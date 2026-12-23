//! What a link to an ordinary file leads to, or to several, before it's
//! downloaded.

use super::cards::kind_of;
use super::relink::Ask;
use super::*;
use crate::torrent::meta::{self, wants, Info};
use crate::web::zip;
use crate::web::{self, get::Source, Entry, Files, Found, Kin, Trouble};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Where the fields start, right of their names.
const LABEL: f32 = 72.0;
const ROW: f32 = 25.0;
/// What can be had of a ZIP.
const HOW: [&str; 2] = ["Whole ZIP", "Choose files"];
/// Gives a link back to where it was clicked.
pub(super) const IN_FIREFOX: &str = "Download in Firefox";
/// Of a folder with more files than this, not every size is looked up.
const LOOKED_UP: usize = 300;

struct Pick {
    e: Entry,
    on: bool,
    /// On the list already, or in the folder.
    queued: bool,
    have: bool,
    kin: Option<Kin>,
}

/// What a ZIP holds, while single files are chosen from it.
struct Inside {
    /// Whether that's wanted, or all of it after all.
    on: bool,
    all: Option<Result<(Info, zip::Contents), String>>,
    prio: String,
    tree: torrents::Tree,
}

enum News {
    /// About a ZIP.
    Inside(Result<zip::Contents, Trouble>),
    Found(usize, Box<Result<Found, Trouble>>, Option<Kin>),
    /// About one file of a folder.
    Detail(usize, Box<Option<Source>>, Option<Kin>),
}

pub struct DPicker {
    rx: Receiver<News>,
    tx: std::sync::mpsc::Sender<News>,
    cancel: Arc<AtomicBool>,
    links: Vec<String>,
    left: usize,
    parts: Vec<Option<(Found, Option<Kin>)>>,
    trouble: Option<Trouble>,
    failed: usize,
    /// The links that didn't work.
    lost: Vec<String>,
    /// Folders inside a shared one that stayed closed.
    missing: usize,
    picks: Vec<Pick>,
    /// Web pages, which may have a video.
    pages: Vec<Entry>,
    /// The shared folder's name, if it's one.
    folder: Option<String>,
    search: String,
    inside: Option<Inside>,
    /// How high its dialog has to be.
    tall: f32,
    dest: String,
    ready: bool,
}

impl Drop for DPicker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Does `f` for every number below `n`, a few at a time.
fn each(n: usize, wake: Arc<Mutex<Option<egui::Context>>>, f: impl Fn(usize) -> bool + Send + Sync + 'static) {
    let (next, f) = (Arc::new(AtomicUsize::new(0)), Arc::new(f));
    for _ in 0..n.min(4) {
        let (next, f, wake) = (next.clone(), f.clone(), wake.clone());
        std::thread::spawn(move || loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= n || !f(i) {
                return;
            }
            if let Some(c) = &*wake.lock().unwrap_or_else(|p| p.into_inner()) {
                c.request_repaint();
            }
        });
    }
}

impl DPicker {
    pub fn open(eng: &Engine, files: &Arc<Files>, links: Vec<String>, window: Arc<Mutex<Option<egui::Context>>>) -> DPicker {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (t, c, f, l) = (tx.clone(), cancel.clone(), files.clone(), links.clone());
        each(links.len(), window, move |i| {
            let r = f.look(&l[i], &c);
            let kin = if let Ok(Found::File(e)) = &r { f.kin(e, &c) } else { None };
            t.send(News::Found(i, Box::new(r), kin)).is_ok() && !c.load(Ordering::Relaxed)
        });
        DPicker {
            rx, tx, cancel,
            left: links.len(),
            parts: links.iter().map(|_| None).collect(),
            links,
            trouble: None,
            failed: 0,
            lost: vec![],
            missing: 0,
            picks: vec![],
            pages: vec![],
            folder: None,
            search: String::new(),
            inside: None,
            tall: 200.0,
            dest: eng.with_settings(|s| s.file_dest.display().to_string()),
            ready: false,
        }
    }

    pub fn links(&self) -> &[String] {
        &self.links
    }

    pub fn set_dest(&mut self, dir: &std::path::Path) {
        self.dest = dir.display().to_string();
        self.recheck();
    }

    fn single(&self) -> bool {
        self.picks.len() == 1 && self.folder.is_none()
    }

    /// How large its dialog is.
    pub fn size(&self) -> egui::Vec2 {
        match self.picks.len() {
            0 if self.left == 0 => vec2(480.0, FITS),
            0 => vec2(470.0, FITS),
            1 if self.inside.as_ref().is_some_and(|x| x.on) => vec2(600.0, 460.0),
            1 if self.single() => vec2(540.0, self.tall),
            n => vec2(640.0, (n as f32 * ROW + 192.0).min(560.0)),
        }
    }

    /// Returns true once, when everything has been looked at.
    fn poll(&mut self, files: &Arc<Files>, window: &Arc<Mutex<Option<egui::Context>>>) -> bool {
        while let Ok(n) = self.rx.try_recv() {
            match n {
                News::Inside(r) => if let Some(x) = &mut self.inside {
                    x.all = Some(r.map(|c| (listed(&c), c)).map_err(|t| t.to_string()));
                },
                News::Found(i, r, kin) => {
                    self.left -= 1;
                    match *r {
                        Ok(f) => self.parts[i] = Some((f, kin)),
                        // Some sites turn away everything but a browser, which
                        // yt-dlp can pass for.
                        Err(Trouble::Refused) if !self.links[i].rsplit('/').next().is_some_and(|n| n.contains('.')) => {
                            self.parts[i] = Some((Found::Page(Entry { link: self.links[i].clone(), ..Default::default() }), None));
                        }
                        Err(t) => {
                            self.failed += 1;
                            self.lost.push(self.links[i].clone());
                            self.trouble.get_or_insert(t);
                        }
                    }
                }
                News::Detail(i, s, kin) => {
                    if let Some(k) = self.picks.get_mut(i) {
                        if let Some(s) = *s {
                            // What Drive calls it in the folder is nicer.
                            k.e.source = Some(s);
                        }
                        k.kin = k.kin.take().or(kin);
                    }
                }
            }
        }
        if self.left > 0 || self.ready {
            return false;
        }
        self.ready = true;
        let one = self.parts.len() == 1;
        for (f, kin) in std::mem::take(&mut self.parts).into_iter().flatten() {
            match f {
                Found::Page(e) => self.pages.push(e),
                Found::File(e) => self.picks.push(Pick { queued: kin.as_ref().is_some_and(|k| k.same), e, on: true, have: false, kin }),
                Found::Folder(l) => {
                    if one {
                        self.folder = Some(l.name);
                    }
                    self.missing += l.missing;
                    let no = AtomicBool::new(false);
                    // The same link is all that can be told so far.
                    self.picks.extend(l.files.into_iter().map(|e| {
                        let kin = files.kin(&e, &no);
                        Pick { queued: kin.as_ref().is_some_and(|k| k.same), e, on: true, have: false, kin }
                    }));
                }
            }
        }
        if !self.single() {
            self.picks.iter_mut().for_each(|k| k.on = !k.queued);
        }
        self.recheck();
        let ask: Vec<(usize, Entry)> = self.picks.iter().enumerate().filter(|(_, k)| k.e.source.is_none() && k.e.known.is_none()).take(LOOKED_UP).map(|(i, k)| (i, k.e.clone())).collect();
        let (t, c, f) = (self.tx.clone(), self.cancel.clone(), files.clone());
        each(ask.len(), window.clone(), move |n| {
            let (i, e) = &ask[n];
            let s = f.detail(e, &c);
            let kin = s.is_some().then(|| f.kin(&Entry { source: s.clone(), ..e.clone() }, &c)).flatten();
            t.send(News::Detail(*i, Box::new(s), kin)).is_ok() && !c.load(Ordering::Relaxed)
        });
        true
    }

    /// Whether files can be taken out of it one by one.
    fn opens(&self) -> bool {
        self.single() && self.picks[0].e.source.as_ref().is_some_and(|s| s.ranges && s.size.is_some_and(|n| n > 22) && (zip::is_zip(&s.name) || zip::is_zip(&self.picks[0].e.name)))
    }

    /// Begins to look into it.
    fn look_inside(&mut self, window: &Arc<Mutex<Option<egui::Context>>>) {
        let Some(s) = self.picks[0].e.source.clone() else { return };
        self.inside = Some(Inside { on: true, all: None, prio: String::new(), tree: torrents::Tree::plain() });
        let (t, c) = (self.tx.clone(), self.cancel.clone());
        each(1, window.clone(), move |_| {
            let p = crate::net::Patience { cancel: &c, connect: Duration::from_secs(12), stall: Duration::from_secs(20) };
            t.send(News::Inside(zip::list(&s, p))).is_ok()
        });
    }

    /// The chosen files out of a ZIP, as downloads of their own.
    fn taken(&self) -> Vec<Entry> {
        let Some(Inside { on: true, all: Some(Ok((i, c))), prio, .. }) = &self.inside else { return vec![] };
        c.files.iter().enumerate().filter(|(i, _)| wants(prio, *i)).map(|(_, m)| {
            let mut path: Vec<String> = m.path.split('/').skip(i.folder as usize).map(String::from).collect();
            Entry { name: path.pop().unwrap_or_default(), path, inner: Some(m.clone()), ..self.picks[0].e.clone() }
        }).collect()
    }

    /// Unticks files that are in the chosen folder already.
    fn recheck(&mut self) {
        let (dest, one) = (PathBuf::from(self.dest.trim()), self.single());
        for k in &mut self.picks {
            let have = Files::have(&k.e, &dest, self.folder.as_deref());
            if k.have != have {
                k.have = have;
                if !one {
                    k.on = !have && !k.queued;
                }
            }
        }
    }

    fn lines(&self) -> Vec<Result<usize, String>> {
        let find = self.search.trim().to_lowercase();
        let mut dirs: Vec<(&[String], Vec<usize>)> = vec![];
        for (i, k) in self.picks.iter().enumerate().filter(|(_, k)| find.is_empty() || k.e.name.to_lowercase().contains(&find)) {
            match dirs.iter_mut().find(|d| d.0 == k.e.path) {
                Some(d) => d.1.push(i),
                None => dirs.push((&k.e.path, vec![i])),
            }
        }
        dirs.into_iter().flat_map(|(path, all)| (!path.is_empty()).then(|| Err(path.join(" / "))).into_iter().chain(all.into_iter().map(Ok))).collect()
    }
}

/// The files of a ZIP the way the tree of files wants them.
fn listed(c: &zip::Contents) -> Info {
    // One folder around everything says nothing new.
    let top = c.files.first().and_then(|f| f.path.split_once('/')).map(|x| format!("{}/", x.0)).filter(|t| c.files.iter().all(|f| f.path.starts_with(t)));
    Info { folder: top.is_some(), files: c.files.iter().map(|m| meta::File { path: m.path.clone(), size: m.size, first: 0, pad: false }).collect(), ..Default::default() }
}

impl App {
    pub(super) fn pick_download(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(mut pk) = self.dpicker.take() else { return };
        if pk.poll(&self.files, &self.window) {
            // A torrent file is only the beginning.
            let mut torrents = vec![];
            pk.picks.retain(|k| {
                let is = k.e.name.to_lowercase().ends_with(".torrent") && k.e.size().is_none_or(|n| n < 64 << 20);
                if is {
                    torrents.push(tpicker::Src::Link(k.e.link.clone()));
                }
                !is
            });
            if !torrents.is_empty() {
                self.tpicker = Some(tpicker::TPicker::open(&self.eng, &self.torrents, &self.files, torrents, self.window.clone()));
                if pk.picks.is_empty() {
                    self.front = Side::Torrents;
                    if pk.pages.is_empty() && pk.trouble.is_none() {
                        return;
                    }
                }
            }
            if !pk.pages.is_empty() {
                // Those may have a video.
                let alone = pk.picks.is_empty() && pk.trouble.is_none();
                self.vpicker = Some(vpicker::VPicker::open_pages(&self.eng, &self.vids, std::mem::take(&mut pk.pages), self.window.clone()));
                if alone {
                    self.front = Side::Videos;
                    return;
                }
                let n = pk.links.len();
                self.eng.notify(format!("Some of these {n} links are web pages. They're being checked for videos next."));
                if pk.picks.is_empty() {
                    self.front = Side::Videos;
                    return;
                }
            }
            if let (true, Some(k)) = (pk.single(), pk.picks.first().and_then(|k| k.kin.clone())) {
                if k.same && k.going {
                    let at = if k.size > 0 { format!(", at {}", percent(k.done, k.size)) } else { String::new() };
                    self.eng.notify(format!("{} is on the list already{at}.", k.name));
                    self.show_new();
                    return;
                }
                self.ask = Some(Ask { side: Side::Files, kins: vec![(0, k)], then: false });
            }
        }
        let idle = !self.asking() && self.folder_choice.is_none() && !egui::Popup::is_any_open(ui.ctx());
        let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape)) && idle;
        if !pk.picks.is_empty() {
            close |= self.choose_files(ui, p, &mut pk, idle);
        } else if let Some(t) = pk.trouble.clone().filter(|_| pk.left == 0) {
            close |= self.no_file(ui, p, &mut pk, &t);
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
            let back = self.from_firefox(&pk.links);
            close |= ends(ui, |ui| w::button(ui, "Cancel", Kind::Soft, true).clicked() | (!back.is_empty() && w::button(ui, IN_FIREFOX, Kind::Soft, true).clicked() && self.to_firefox(&back)));
        }
        // It may have been replaced by another link's.
        if !close && self.dpicker.is_none() {
            self.dpicker = Some(pk);
        }
    }

    fn no_file(&mut self, ui: &mut Ui, p: &Palette, pk: &mut DPicker, t: &Trouble) -> bool {
        let (on, key) = self.eng.with_settings(|s| (s.login, s.browser.clone()));
        let refused = matches!(t, Trouble::Login | Trouble::Refused);
        let ask = refused && !on;
        let title = match t {
            Trouble::Login => "This one needs a login",
            Trouble::Stale(_) => "This link has stopped working",
            _ => "Can't open this link",
        };
        header(ui, p, title, "");
        ui.add_space(4.0);
        ui.set_max_width(ui.available_width().min(520.0));
        let text = match t {
            _ if ask => format!("{t}. If you're logged in to it in {}, Demuse can use that login. It only goes to the site itself, and only when the site asks for one.", self.browser_name(&key)),
            _ if refused => format!("{t}. The login from {} didn't do. Check that you're logged in there, or get a fresh link.", self.browser_name(&key)),
            t => t.to_string(),
        };
        ui.label(RichText::new(text).color(p.sub));
        ui.add_space(6.0);
        ui.add(egui::Label::new(RichText::new(&pk.links[0]).font(theme::sans(12.0)).color(p.faint)).truncate());
        ui.add_space(16.0);
        let back = self.from_firefox(&pk.links);
        ends(ui, |ui| {
            // It knows this link, and has its own logins.
            if !back.is_empty() && w::button(ui, IN_FIREFOX, Kind::Primary, true).clicked() && self.to_firefox(&back) {
                return true;
            }
            let yes = w::button(ui, if ask { "Use my login" } else { "Try again" }, if back.is_empty() { Kind::Primary } else { Kind::Soft }, true).clicked();
            if yes {
                if ask {
                    self.eng.set(|s| s.login = true);
                }
                self.dpicker = Some(DPicker::open(&self.eng, &self.files, pk.links.clone(), self.window.clone()));
            }
            w::button(ui, "Back", Kind::Soft, true).clicked()
        })
    }

    /// Returns true once it's done with.
    fn choose_files(&mut self, ui: &mut Ui, p: &Palette, pk: &mut DPicker, idle: bool) -> bool {
        let top = ui.cursor().top();
        let one = pk.single();
        if pk.inside.as_ref().is_some_and(|x| x.on) {
            return self.choose_inside(ui, p, pk, idle);
        }
        if one {
            header(ui, p, "Download file", "");
            self.one_file(ui, p, pk);
        } else {
            self.many_files(ui, p, pk);
        }
        if self.save_row(ui, "dpick-dest", &mut pk.dest, Folder::FilePicker, if one { LABEL } else { 0.0 }) {
            pk.recheck();
        }
        ui.add_space(14.0);
        let on: Vec<&Pick> = pk.picks.iter().filter(|k| k.on).collect();
        // Only when it's known of all.
        let size: Option<u64> = on.iter().map(|k| k.e.size()).sum();
        let mut info = match on.len() {
            0 => "Nothing selected".into(),
            _ if one => String::new(),
            1 => "1 file".into(),
            n => format!("{n} files"),
        };
        if let Some(n) = size.filter(|n| *n > 0) {
            info += &format!("{}{}", if one { "" } else { ", " }, fmt::size(n));
        }
        let can = !on.is_empty() && std::path::Path::new(pk.dest.trim()).is_absolute() && on.iter().all(|k| !k.e.name.trim().is_empty());
        // Of several, those that Demuse can't open.
        let back = self.from_firefox(if pk.lost.is_empty() { &pk.links } else { &pk.lost });
        let mut leave = false;
        let go = foot(ui, (&info, p.sub), true, can, idle, |ui| {
            leave = !back.is_empty() && w::button(ui, if pk.lost.is_empty() { IN_FIREFOX } else { "Rest in Firefox" }, Kind::Soft, true).clicked();
        });
        pk.tall = ui.cursor().top() - top + EDGE;
        if leave && self.to_firefox(&back) {
            if pk.lost.is_empty() {
                return true;
            }
            pk.links.retain(|l| !pk.lost.contains(l));
            (pk.failed, pk.lost) = (0, vec![]);
        }
        let Some(go) = go else { return false };
        let kins: Vec<(usize, Kin)> = pk.picks.iter().enumerate().filter(|(_, k)| k.on).filter_map(|(i, k)| Some((i, k.kin.clone()?))).collect();
        if kins.is_empty() || go == Go::Later {
            self.add_files(pk, &[], go == Go::Later);
            return true;
        }
        self.ask = Some(Ask { side: Side::Files, kins, then: true });
        false
    }

    /// Returns true once it's done with.
    fn choose_inside(&mut self, ui: &mut Ui, p: &Palette, pk: &mut DPicker, idle: bool) -> bool {
        let Some(mut x) = pk.inside.take() else { return false };
        let k = &pk.picks[0];
        let whole = k.e.source.as_ref().and_then(|s| s.size).unwrap_or(0);
        let count = match &x.all {
            Some(Ok((i, _))) if !i.files.is_empty() => format!(" · {} {}", list::thousands(i.files.len()), if i.files.len() == 1 { "file" } else { "files" }),
            _ => String::new(),
        };
        header(ui, p, &k.e.name, &format!("{} · {}{count}", web::site(&k.e.link), fmt::size(whole)));
        let ready = matches!(&x.all, Some(Ok((i, _))) if !i.files.is_empty());
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            if let (Some(Ok((info, _))), true) = (&x.all, ready) {
                let find = x.tree.search.trim().to_lowercase();
                let shown: Vec<usize> = (0..info.files.len()).filter(|i| find.is_empty() || info.files[*i].path.to_lowercase().contains(&find)).collect();
                let on = !shown.is_empty() && shown.iter().all(|i| wants(&x.prio, *i));
                ui.add_space(4.0);
                let label = |ui: &mut Ui| ui.add(egui::Label::new(RichText::new(if find.is_empty() { "All files" } else { "All that match" }).color(p.sub)).selectable(false).sense(Sense::click()));
                if w::check(ui, on).clicked() | label(ui).clicked() {
                    x.prio = torrents::with_prio(info, &x.prio, &shown, if on { 0 } else { 4 });
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if w::segmented(ui, "zip-how", &HOW, 1, 0.0) == Some(0) {
                    x.on = false;
                }
                if ready {
                    w::field(ui, "zip-search", &mut x.tree.search, "Filter by name", 170.0);
                }
            });
        });
        ui.add_space(6.0);
        w::hairline(ui);
        let area = ui.available_rect_before_wrap();
        let area = area.with_max_y(area.bottom() - 84.0);
        let mut closed = 0;
        let say = |ui: &Ui, text: &str| {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, text, theme::sans(12.5), p.sub);
        };
        match &x.all {
            None => {
                say(ui, "Looking inside");
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            Some(Err(e)) => say(ui, &format!("Can't look inside: {}", e.trim_end_matches('.'))),
            Some(Ok((i, c))) if i.files.is_empty() => say(ui, if c.closed > 0 { "Its files need a password, so only the whole ZIP can be downloaded" } else { "It's empty" }),
            Some(Ok((i, c))) => {
                closed = c.closed;
                if x.prio.is_empty() {
                    x.prio = "0".repeat(i.files.len());
                }
                if let Some(torrents::Did::Prio(f, to)) = x.tree.show(ui, p, u64::MAX, i, &x.prio, None, false, area) {
                    x.prio = torrents::with_prio(i, &x.prio, &f, to);
                }
            }
        }
        ui.allocate_rect(area, Sense::hover());
        w::hairline(ui);
        ui.add_space(8.0);
        self.save_row(ui, "dpick-dest", &mut pk.dest, Folder::FilePicker, 0.0);
        ui.add_space(12.0);
        pk.inside = Some(x);
        let all = pk.taken();
        let mut info = match all.len() {
            0 if ready => "Nothing selected".into(),
            0 => String::new(),
            n => format!("{} {}, {} to download", list::thousands(n), if n == 1 { "file" } else { "files" }, fmt::size(all.iter().filter_map(|e| e.inner.as_ref()).map(|m| m.packed).sum())),
        };
        if closed > 0 && all.is_empty() {
            info = format!("{closed} more can't be taken out alone");
        }
        let can = !all.is_empty() && std::path::Path::new(pk.dest.trim()).is_absolute();
        let Some(go) = foot(ui, (&info, p.sub), true, can, idle, |_| {}) else { return false };
        if go == Go::Now {
            self.wake(Side::Files);
        }
        let dest = std::path::Path::new(pk.dest.trim());
        self.used(dest);
        // Several belong together, in a folder like the ZIP's.
        let folder = pk.picks[0].e.name.trim().rsplit_once('.').map_or("ZIP", |n| n.0).to_string();
        self.files.put(&all, dest, (all.len() > 1).then_some(folder.as_str()), go == Go::Later);
        self.show_new();
        true
    }

    fn one_file(&mut self, ui: &mut Ui, p: &Palette, pk: &mut DPicker) {
        let opens = pk.opens();
        let mut look = false;
        let k = &mut pk.picks[0];
        let resumes = k.e.source.as_ref().is_none_or(|s| s.ranges || s.size.is_some_and(|n| n < 8 << 20));
        let line = |ui: &mut Ui, name: &str| {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
            ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, name, theme::sans(12.5), p.sub);
            rect.with_min_x(rect.left() + LABEL)
        };
        let rect = line(ui, "Name");
        let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("dpick-name").max_rect(rect));
        w::field(&mut slot, "dpick-name", &mut k.e.name, "Name", rect.width());
        ui.add_space(5.0);
        let rect = line(ui, "From");
        let about = format!("{}, {}", web::site(&k.e.link), kind_of(&k.e.name));
        list::write(ui, rect.left_center(), rect.right(), &about, theme::sans(12.5), p.ink);
        if opens {
            ui.add_space(5.0);
            let rect = line(ui, "Take");
            let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("dpick-take").max_rect(rect).layout(Layout::left_to_right(Align::Center)));
            look = w::segmented(&mut slot, "zip-how", &HOW, 0, 0.0) == Some(1);
        }
        let notes = [
            (k.have, "Already in the folder. This one gets another name.", p.warn),
            (!resumes, "This site can only send the file from its start. After a break, Demuse fetches that part again, but nothing you have is lost.", p.sub),
        ];
        for (_, text, color) in notes.into_iter().filter(|n| n.0) {
            ui.horizontal(|ui| {
                ui.add_space(LABEL);
                ui.add(egui::Label::new(RichText::new(text).font(theme::sans(12.5)).color(color)).wrap());
            });
            ui.add_space(4.0);
        }
        ui.add_space(5.0);
        if look {
            match &mut pk.inside {
                Some(x) if !matches!(x.all, Some(Err(_))) => x.on = true,
                _ => pk.look_inside(&self.window),
            }
        }
    }

    fn many_files(&mut self, ui: &mut Ui, p: &Palette, pk: &mut DPicker) {
        let n = pk.picks.len();
        let have = pk.picks.iter().filter(|k| k.have).count();
        let mut note = vec![if n == 1 { "1 file".into() } else { format!("{n} files") }];
        if have > 0 {
            note.push(format!("{have} already downloaded"));
        }
        if pk.failed > 0 {
            note.push(if pk.failed == 1 { "1 link couldn't be opened".into() } else { format!("{} links couldn't be opened", pk.failed) });
        }
        if pk.missing > 0 {
            note.push(if pk.missing == 1 { "1 folder couldn't be opened".into() } else { format!("{} folders couldn't be opened", pk.missing) });
        }
        header(ui, p, &pk.folder.clone().unwrap_or("Download files".into()), &note.join(" · "));
        let lines = pk.lines();
        let shown: Vec<usize> = lines.iter().filter_map(|l| l.as_ref().ok().copied()).collect();
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            let can = |k: &Pick| !k.queued;
            let all = shown.iter().any(|i| can(&pk.picks[*i])) && shown.iter().all(|i| pk.picks[*i].on || !can(&pk.picks[*i]));
            let label = |ui: &mut Ui| ui.add(egui::Label::new(RichText::new(if pk.search.trim().is_empty() { "All files" } else { "All that match" }).color(p.sub)).selectable(false).sense(Sense::click()));
            if w::check(ui, all).clicked() | label(ui).clicked() {
                shown.iter().for_each(|i| pk.picks[*i].on = !all && can(&pk.picks[*i]));
            }
            if n > 8 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| w::field(ui, "dpick-search", &mut pk.search, "Filter by name", 200.0));
            }
        });
        ui.add_space(6.0);
        w::hairline(ui);
        let tall = (ui.available_height() - 75.0).max(50.0);
        egui::ScrollArea::vertical().id_salt("dpick").max_height(tall).min_scrolled_height(tall).auto_shrink(false).show_rows(ui, ROW, lines.len(), |ui, range| {
            for l in &lines[range] {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                let mid = rect.center().y;
                let i = match l {
                    Ok(i) => *i,
                    Err(dir) => {
                        icons::paint(ui.painter(), pos2(rect.left() + 9.0, mid), Icon::Folder, p.sub);
                        list::write(ui, pos2(rect.left() + 26.0, mid), rect.right(), dir, theme::medium(12.5), p.sub);
                        continue;
                    }
                };
                let k = &mut pk.picks[i];
                if resp.hovered() && !k.queued {
                    ui.painter().rect_filled(rect, 6, p.pill.gamma_multiply(0.6));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let indent = if k.e.path.is_empty() { 0.0 } else { 16.0 };
                let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(rect.translate(vec2(indent, 0.0))).layout(Layout::left_to_right(Align::Center)));
                let ticked = w::check(&mut slot, k.on).clicked();
                let note = match &k.kin {
                    _ if k.queued => "On the list".into(),
                    Some(kin) => format!("{} there", percent(kin.done, kin.size)),
                    _ if k.have => "Already downloaded".into(),
                    _ => k.e.size().map(fmt::size).unwrap_or_default(),
                };
                let end = ui.painter().text(pos2(rect.right() - 8.0, mid), Align2::RIGHT_CENTER, note, theme::sans(12.0), p.sub).left();
                let (cut, _) = list::write(ui, pos2(rect.left() + indent + 26.0, mid), end - 14.0, &k.e.name, theme::sans(13.0), if k.queued { p.sub } else { p.ink });
                if (ticked || resp.clicked()) && !k.queued {
                    k.on = !k.on;
                }
                if cut {
                    resp.on_hover_text(&k.e.name);
                }
            }
        });
    }

    /// Puts what's ticked on the list, except for those that something else
    /// was done with.
    fn add_files(&mut self, pk: &DPicker, except: &[usize], later: bool) {
        let all: Vec<Entry> = pk.picks.iter().enumerate().filter(|(i, k)| k.on && !except.contains(i)).map(|(_, k)| Entry { name: k.e.name.trim().into(), ..k.e.clone() }).collect();
        if !later {
            self.wake(Side::Files);
        }
        let dest = std::path::Path::new(pk.dest.trim());
        self.used(dest);
        self.files.put(&all, dest, pk.folder.as_deref(), later);
        self.show_new();
    }

    pub(super) fn settle_files(&mut self, ask: &Ask, yes: bool) {
        let Some(mut pk) = self.dpicker.take() else { return };
        if yes {
            ask.kins.iter().for_each(|(i, k)| self.files.adopt(k.id, &pk.picks[*i].e));
            self.show_new();
        }
        if ask.then {
            let except: Vec<usize> = if yes { ask.kins.iter().map(|k| k.0).collect() } else { vec![] };
            self.add_files(&pk, &except, false);
        } else if !yes {
            pk.picks.iter_mut().for_each(|k| k.kin = None);
            self.dpicker = Some(pk);
        }
    }
}
