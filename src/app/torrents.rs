//! What only torrents have: the details below their list, the tree of files,
//! and a few questions.

use super::pane::peers;
use super::list::{backdrop, figure, open_path, show_files, write};
use super::*;
use crate::engine::store::{Encrypt, Share};
use crate::torrent::meta::{prio_of, Info};
use crate::torrent::{Part, Row};
use crate::install;
use crate::unpack::List;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

const LINE: f32 = 24.0;

/// What the details keep between frames.
pub struct Panel {
    tree: Tree,
    /// Torrents to be moved, once a folder is chosen.
    pub moving: Vec<u64>,
    /// The trackers added last; the next torrent often gets the same.
    trackers: String,
    files: Option<Receiver<Option<Vec<PathBuf>>>>,
    /// The port, while it's being typed.
    port: Option<String>,
}

impl Panel {
    pub fn new() -> Panel {
        Panel { tree: Tree::default(), moving: vec![], trackers: String::new(), files: None, port: None }
    }
}

/// Whether the system opens torrents with Demuse, which takes a moment to ask.
pub struct Default {
    /// Whether it does, and whether somebody chose that.
    here: Arc<Mutex<Option<(bool, bool)>>>,
    asking: bool,
}

impl Default {
    pub fn look(window: &Arc<Mutex<Option<egui::Context>>>) -> Default {
        let (here, w) = (Arc::new(Mutex::new(None)), window.clone());
        let h = here.clone();
        std::thread::spawn(move || {
            *h.lock().unwrap() = Some((install::torrents_open_here(), install::torrents_chosen()));
            if let Some(c) = &*w.lock().unwrap_or_else(|p| p.into_inner()) {
                c.request_repaint();
            }
        });
        Default { here, asking: false }
    }

    fn is(&self) -> Option<bool> {
        self.here.lock().unwrap().map(|h| h.0)
    }
}

enum Asks {
    Password(List, u64),
    Trackers(Vec<u64>),
    /// Trackers for every torrent.
    Always,
    Rename(u64),
}

/// A question that's answered in words.
pub struct Prompt {
    asks: Asks,
    title: &'static str,
    name: String,
    text: String,
    fresh: bool,
}

impl Prompt {
    pub fn password(list: List, id: u64, name: &str) -> Prompt {
        Prompt { asks: Asks::Password(list, id), title: "This archive has a password", name: name.into(), text: String::new(), fresh: true }
    }

    pub fn trackers(ids: Vec<u64>, name: &str) -> Prompt {
        let name = if ids.len() == 1 { name.into() } else { format!("{} torrents", ids.len()) };
        Prompt { asks: Asks::Trackers(ids), title: "Add trackers", name, text: String::new(), fresh: true }
    }

    pub fn rename(id: u64, name: &str) -> Prompt {
        Prompt { asks: Asks::Rename(id), title: "Rename", name: "Its folder or file gets this name too".into(), text: name.into(), fresh: true }
    }
}

/// Why a running torrent has no speed.
pub fn doing(r: Option<&Row>) -> &'static str {
    match r {
        Some(r) if r.alone => "Nobody found yet, still looking",
        Some(r) if !r.j.known => "Getting the file list",
        Some(r) if r.live.peers == 0 => "Looking for peers",
        _ => "Connecting",
    }
}

// ── A torrent's files ────────────────────────────────────────────────────────

#[derive(Default)]
pub struct Tree {
    /// Which torrent it's about.
    of: u64,
    pub search: String,
    /// Folders that aren't as they begin: open, or closed if there are many.
    turned: HashSet<String>,
    menu: Option<egui::Pos2>,
    menu_for: Vec<usize>,
    /// Files are only taken or left, without priorities.
    plain: bool,
}

/// What was done in a tree.
pub enum Did {
    /// These files got this priority.
    Prio(Vec<usize>, u8),
    Open(usize),
    Folder(usize),
    Play(usize),
}

enum Node {
    Dir { path: String, depth: usize, files: Vec<usize>, open: bool },
    File { i: usize, depth: usize },
}

/// A folder's own folders and files.
#[derive(Default)]
struct Dir {
    dirs: BTreeMap<String, Dir>,
    files: Vec<usize>,
}

impl Dir {
    fn all(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.dirs.values().flat_map(|d| d.all()).collect();
        v.extend(&self.files);
        v
    }

    fn list(&self, at: &str, depth: usize, open: &dyn Fn(&str) -> bool, out: &mut Vec<Node>) {
        for (n, d) in &self.dirs {
            let path = if at.is_empty() { n.clone() } else { format!("{at}/{n}") };
            let o = open(&path);
            out.push(Node::Dir { path: path.clone(), depth, files: d.all(), open: o });
            if o {
                d.list(&path, depth + 1, open, out);
            }
        }
        out.extend(self.files.iter().map(|i| Node::File { i: *i, depth }));
    }
}

const PRIOS: [(u8, &str); 4] = [(7, "High"), (4, "Normal"), (1, "Low"), (0, "Skip")];

/// The same priorities with some changed.
pub fn with_prio(info: &Info, prio: &str, files: &[usize], to: u8) -> String {
    let mut d: Vec<u8> = (0..info.files.len()).map(|i| b'0' + prio_of(prio, i)).collect();
    files.iter().for_each(|i| d[*i] = b'0' + to);
    String::from_utf8(d).expect("digits")
}

impl Tree {
    pub fn plain() -> Tree {
        Tree { plain: true, ..Tree::default() }
    }

    /// Draws the files into `area`. `done` tells how much of each is there.
    #[allow(clippy::too_many_arguments)]
    pub fn show(&mut self, ui: &mut Ui, p: &Palette, id: u64, info: &Info, prio: &str, done: Option<&[u64]>, fixed: bool, area: Rect) -> Option<Did> {
        if self.of != id {
            *self = Tree { of: id, plain: self.plain, ..Tree::default() };
        }
        let find = self.search.trim().to_lowercase();
        let mut nodes = vec![];
        if find.is_empty() {
            let mut top = Dir::default();
            for (i, f) in info.files.iter().enumerate().filter(|f| !f.1.pad) {
                let mut d = &mut top;
                let mut parts: Vec<&str> = f.path.split('/').collect();
                parts.pop();
                for x in parts.iter().skip(info.folder as usize) {
                    d = d.dirs.entry(x.to_string()).or_default();
                }
                d.files.push(i);
            }
            // With many files, folders begin closed.
            let many = info.files.len() > 60;
            top.list("", 0, &|d| many == self.turned.contains(d), &mut nodes);
        } else {
            nodes.extend((0..info.files.len()).filter(|i| !info.files[*i].pad && info.files[*i].path.to_lowercase().contains(&find)).map(|i| Node::File { i, depth: 0 }));
        }
        let mut did = None;
        let mut new = false;
        let mut inner = ui.new_child(egui::UiBuilder::new().id_salt(("tree", id)).max_rect(area));
        if nodes.is_empty() {
            inner.painter().text(area.center(), Align2::CENTER_CENTER, "No files match", theme::sans(12.5), p.sub);
        }
        inner.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt(("tree-scroll", id)).auto_shrink(false).max_height(area.height()).min_scrolled_height(area.height()).show_rows(&mut inner, LINE, nodes.len(), |ui, range| {
            for n in &nodes[range] {
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width() - 10.0, LINE), Sense::hover());
                let (key, depth, files) = match n {
                    Node::Dir { path, depth, files, .. } => (path.clone(), *depth, files.clone()),
                    Node::File { i, depth } => (info.files[*i].path.clone(), *depth, vec![*i]),
                };
                let r = ui.interact(rect, egui::Id::new(("tree-row", id, matches!(n, Node::Dir { .. }), &key)), Sense::click());
                backdrop(ui, p, rect, r.hovered() || r.contains_pointer(), false);
                let mid = rect.center().y;
                let mut x = rect.left() + 8.0 + depth as f32 * 18.0;
                let wanted = files.iter().filter(|i| prio_of(prio, **i) > 0).count();
                if !fixed {
                    let mut slot = ui.new_child(egui::UiBuilder::new().id_salt(("tick", &key)).max_rect(Rect::from_min_max(pos2(x, rect.top()), rect.max)).layout(Layout::left_to_right(Align::Center)));
                    let c = w::check(&mut slot, wanted == files.len());
                    if wanted > 0 && wanted < files.len() {
                        ui.painter().rect_filled(Rect::from_center_size(c.rect.center(), vec2(7.0, 1.8)), 1, p.accent);
                    }
                    if c.clicked() {
                        did = Some(Did::Prio(files.clone(), if wanted == files.len() { 0 } else { 4 }));
                    }
                    x += 25.0;
                }
                let size: u64 = files.iter().map(|i| info.files[*i].size).sum();
                let mut end = figure(ui, pos2(rect.right() - 8.0, mid), fmt::size(size), p.sub).min(rect.right() - 68.0);
                if let Some(d) = done.filter(|_| wanted > 0) {
                    let got: u64 = files.iter().map(|i| d.get(*i).copied().unwrap_or(0)).sum();
                    end -= 116.0;
                    if got >= size { write(ui, pos2(end, mid), end + 100.0, "Done", theme::sans(12.5), p.faint); } else { bar(ui, p, pos2(end, mid), got as f64 / size as f64) }
                }
                let level = files.first().map(|i| prio_of(prio, *i)).filter(|a| files.iter().all(|i| prio_of(prio, *i) == *a));
                let word = match level {
                    _ if self.plain => "",
                    Some(4) => "",
                    Some(l) => PRIOS.iter().find(|x| x.0 == l).map_or("", |x| x.1),
                    None => "Mixed",
                };
                if !word.is_empty() {
                    end = figure(ui, pos2(end - 14.0, mid), word.into(), if level == Some(7) { p.accent } else { p.sub });
                }
                let name = key.rsplit('/').next().unwrap_or(&key);
                if let Node::Dir { open, .. } = n {
                    icons::paint(ui.painter(), pos2(x + 5.0, mid), if *open { Icon::Down } else { Icon::Right }, p.sub);
                    x += 17.0;
                } else {
                    let icon = if crate::unpack::is_archive(name) { Icon::Extract } else { super::cards::icon_for(name) };
                    icons::tile(ui.painter(), p, pos2(x + 9.0, mid), icon);
                    x += 25.0;
                }
                let font = if matches!(n, Node::Dir { .. }) { theme::medium(12.5) } else { theme::sans(12.5) };
                let shown = if find.is_empty() { name } else { &key };
                let (cut, _) = write(ui, pos2(x, mid), end - 14.0, shown, font, if wanted > 0 || self.plain { p.ink } else { p.faint });
                match n {
                    Node::Dir { path, .. } if r.clicked() => if !self.turned.remove(path) {
                        self.turned.insert(path.clone());
                    },
                    Node::File { i, .. } if r.double_clicked() && done.is_some() => did = Some(Did::Open(*i)),
                    Node::File { i, .. } if r.clicked() && done.is_none() && !fixed => did = Some(Did::Prio(vec![*i], if wanted > 0 { 0 } else { 4 })),
                    _ => {}
                }
                if r.secondary_clicked() && !self.plain {
                    (self.menu, self.menu_for, new) = (r.interact_pointer_pos(), files, true);
                }
                if cut {
                    r.on_hover_text(&key);
                }
            }
        });
        let mut at = self.menu;
        w::menu_at(ui.ctx(), "tree-menu", &mut at, new, 170.0, |ui| {
            let f = &self.menu_for;
            if let ([i], Some(d)) = (&f[..], done) {
                let whole = d.get(*i).is_some_and(|n| *n >= info.files[*i].size);
                if whole && w::menu_item(ui, "Open", Mark::None) {
                    did = Some(Did::Open(*i));
                }
                if crate::torrent::stream::kind(&info.files[*i].path).is_some() && !fixed && w::menu_item(ui, if whole { "Play" } else { "Play while it downloads" }, Mark::None) {
                    did = Some(Did::Play(*i));
                }
                if w::menu_item(ui, "Open its folder", Mark::None) {
                    did = Some(Did::Folder(*i));
                }
                w::menu_line(ui);
            }
            for (l, name) in PRIOS.iter().filter(|_| !fixed) {
                let now = f.iter().all(|i| prio_of(prio, *i) == *l);
                if w::menu_item(ui, name, if now { Mark::Tick } else { Mark::None }) {
                    did = Some(Did::Prio(f.clone(), *l));
                }
            }
        });
        self.menu = at;
        did
    }
}

impl App {
    /// Asks for torrent files from this computer.
    pub(super) fn choose_torrents(&mut self, ctx: &egui::Context) {
        if self.panel.files.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(rfd::FileDialog::new().set_title("Open torrent files").add_filter("Torrent files", &["torrent"]).pick_files());
            ctx.request_repaint();
        });
        self.panel.files = Some(rx);
    }

    pub(super) fn poll_torrent_files(&mut self) {
        match self.panel.files.as_ref().map(|r| r.try_recv()) {
            Some(Ok(f)) => {
                self.panel.files = None;
                if let Some(f) = f.filter(|f| !f.is_empty()) {
                    self.open_link(&f.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n"));
                }
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => self.panel.files = None,
            _ => {}
        }
    }

    /// What only a torrent has to show, below its tabs. `head` is the strip
    /// they're in.
    pub(super) fn torrent_part(&mut self, ui: &mut Ui, head: &mut Ui, p: &Palette, r: &Row, part: Part, body: Rect) {
        let id = r.j.id;
        if part == Part::Trackers && r.j.extracted.is_none() && w::button(head, "Add trackers", Kind::Quiet, true).clicked() {
            self.prompt = Some(Prompt { text: self.panel.trackers.clone(), ..Prompt::trackers(vec![id], &r.j.name) });
        }
        if part == Part::Files && r.j.files.len() > 8 {
            w::field(head, "tree-search", &mut self.panel.tree.search, "Filter by name", 170.0);
        }
        let d = self.torrents.detail(id, part);
        // What was asked for before may be about another one.
        let d = if d.id == id { d } else { Arc::default() };
        match part {
            Part::General => {}
            Part::Files => match self.torrents.contents(id) {
                Some((j, info)) if !info.files.is_empty() => {
                    let mut tree = std::mem::take(&mut self.panel.tree);
                    match tree.show(ui, p, id, &info, &j.prio, Some(&j.files), j.extracted.is_some(), body) {
                        Some(Did::Prio(f, to)) => self.torrents.choose(id, &with_prio(&info, &j.prio, &f, to)),
                        Some(Did::Open(i)) if j.files.get(i).is_some_and(|n| *n >= info.files[i].size) => open_path(&j.dest.join(info.path(i, &j.names))),
                        Some(Did::Folder(i)) => {
                            let at = j.dest.join(info.path(i, &j.names));
                            if !show_files(vec![at.clone()]) {
                                open_path(at.parent().filter(|d| d.is_dir()).unwrap_or(&j.dest));
                            }
                        }
                        Some(Did::Play(i)) => if let Err(e) = self.torrents.play(id, Some(i)) {
                            self.eng.notify(e);
                        },
                        _ => {}
                    }
                    self.panel.tree = tree;
                }
                _ => nothing(ui, p, body, "The file list isn't here yet"),
            },
            Part::Peers if d.peers.is_empty() => nothing(ui, p, body, if r.running { "Nobody is connected yet" } else { "Peers show up here while it runs" }),
            Part::Peers => table(ui, p, body, ("peers", id), &[(0.0, "Address"), (0.30, "Program"), (0.70, "Has"), (0.85, "Down"), (1.0, "Up")], d.peers.len(), |i| {
                let x = &d.peers[i];
                let s = |n: u64| if n > 512 { fmt::speed(n as f64) } else { String::new() };
                let name = if x.web { "Web server".into() } else if x.connecting { "Connecting".into() } else { x.client.clone() };
                Cells { words: vec![x.ip.clone(), name, String::new(), s(x.down), s(x.up)], dim: x.connecting, cross: None, bar: (!x.web && !x.connecting).then_some(x.progress as f64 / 1e6) }
            }).map_or((), |_| ()),
            Part::Trackers if d.trackers.is_empty() => {
                let s = if r.running { "It has no trackers. Peers are found in other ways" } else { "Trackers show up here while it runs" };
                nothing(ui, p, body, s);
            }
            Part::Trackers => {
                let gone = table(ui, p, body, ("trackers", id), &[(0.0, "Tracker"), (0.50, "Status"), (0.84, "Seeds"), (0.95, "Peers")], d.trackers.len(), |i| {
                    let t = &d.trackers[i];
                    let n = |n: i64| if n >= 0 { n.to_string() } else { String::new() };
                    let state = match t.state.as_str() {
                        "ok" if t.next > 0 => format!("Works, next in {}", fmt::time(t.next as u64)),
                        "ok" => "Works".into(),
                        "updating" => "Asking".into(),
                        "error" if t.error.is_empty() => "No answer".into(),
                        "error" if t.error.contains("skipping") || t.error.contains("timed out") => "Can't be reached".into(),
                        "error" => t.error.clone(),
                        _ => "Not asked yet".into(),
                    };
                    Cells { words: vec![t.url.clone(), state, n(t.seeds), n(t.peers)], dim: t.state == "error", cross: Some("Remove this tracker"), bar: None }
                });
                if let Some(t) = gone.and_then(|i| d.trackers.get(i)) {
                    self.torrents.untrack(id, &t.url);
                }
            }
            Part::Pieces if d.map.is_empty() => nothing(ui, p, body, "Pieces show up here while it runs"),
            Part::Pieces => pieces(ui, p, body, &d.map),
        }
    }

    pub(super) fn torrent_facts(&self, r: &Row) -> Vec<(&'static str, String)> {
        let j = &r.j;
        let d = self.torrents.detail(j.id, Part::General);
        let info = d.info.as_deref().filter(|_| d.id == j.id);
        let date = |n: u64| if n == 0 { String::new() } else { fmt::day(n) };
        let live = |s: String| if r.running { s } else { String::new() };
        let done = j.status.0 == Status::Done;
        let share = match j.share {
            Some(Share::Forever) => "Never stops".into(),
            _ if j.sharing => "On".to_string(),
            _ if done => "Off".into(),
            _ => String::new(),
        };
        vec![
            ("Seeds", if done { String::new() } else { live(peers(r.live.seeds, r.live.known_seeds)) }),
            ("Peers", live(peers(r.live.peers.saturating_sub(r.live.seeds), r.live.known_peers))),
            ("Shared", format!("{}, ratio {:.2}", fmt::size(j.given), r.ratio())),
            ("Added", date(j.added)),
            ("Finished", date(j.finished)),
            ("Sharing", share),
            ("Copies around", if done { String::new() } else { live(format!("{:.2}", r.live.copies as f64 / 1000.0)) }),
            ("Last seen whole", if done { String::new() } else { date(j.seen) }),
            ("Downloaded", if j.got > 0 { fmt::size(j.got) } else { String::new() }),
            ("Wasted", if r.live.wasted > 1 << 20 { fmt::size(r.live.wasted) } else { String::new() }),
            ("Private", info.filter(|i| i.private).map(|_| "Only its trackers know who has it".into()).unwrap_or_default()),
            ("Note", info.map(|i| i.comment.replace('\n', " ")).unwrap_or_default()),
        ]
    }

    pub(super) fn prompt_question(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(mut q) = self.prompt.take() else { return };
        if q.fresh && q.text.is_empty() && matches!(q.asks, Asks::Trackers(_)) {
            q.text = self.panel.trackers.clone();
        }
        let many = matches!(q.asks, Asks::Trackers(_) | Asks::Always);
        let r = w::modal("prompt", ctx).show(ctx, |ui| {
            ui.set_width(if many { 460.0 } else { 370.0 });
            ui.heading(q.title);
            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new(theme::in_order(&q.name)).color(p.sub)).truncate());
            ui.add_space(8.0);
            let field = if many {
                let f = egui::Frame::NONE.fill(p.field).stroke(Stroke::new(1.0, p.track)).corner_radius(w::ROUND).inner_margin(9.0).show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                        ui.add(egui::TextEdit::multiline(&mut q.text).id(egui::Id::new("prompt-text")).frame(egui::Frame::NONE).font(theme::sans(12.5)).desired_rows(6).desired_width(f32::INFINITY)
                            .hint_text(RichText::new("One on each line, such as udp://tracker.example.org:1337/announce").font(theme::sans(12.5)).color(p.faint)))
                    }).inner
                });
                f.inner
            } else {
                w::field(ui, "prompt-text", &mut q.text, if matches!(q.asks, Asks::Password(..)) { "Password" } else { "Name" }, ui.available_width())
            };
            if q.fresh {
                field.request_focus();
                q.fresh = false;
            }
            w::select_all_on_focus(ui, &field, &q.text);
            ui.add_space(10.0);
            let enter = !many && field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let can = matches!(q.asks, Asks::Always) || !q.text.trim().is_empty();
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let word = match q.asks {
                    Asks::Password(..) => "Extract",
                    Asks::Trackers(_) => "Add",
                    Asks::Always => "Save",
                    Asks::Rename(_) => "Rename",
                };
                if w::button(ui, word, Kind::Primary, can).clicked() || enter && can {
                    return Some(true);
                }
                w::button(ui, "Cancel", Kind::Soft, true).clicked().then_some(false)
            })
            .inner
        });
        match r.inner {
            Some(true) => match q.asks {
                Asks::Password(list, id) => self.unpacker.add(list, id, Some(&q.text)),
                Asks::Rename(id) => self.torrents.rename(id, q.text.trim()),
                Asks::Always => self.eng.set(|s| s.torrent_trackers = q.text.trim().into()),
                Asks::Trackers(ids) => {
                    let all = crate::torrent::meta::trackers(&q.text);
                    if all.is_empty() {
                        self.eng.notify("There's no tracker's address in that.".into());
                    }
                    ids.iter().for_each(|i| _ = self.torrents.track(*i, &all));
                    self.panel.trackers = q.text;
                }
            },
            Some(false) => {}
            None if r.should_close() => {}
            None => self.prompt = Some(q),
        }
    }

    /// Asks once, at the first look at the window, and never again.
    pub(super) fn default_question(&mut self, ctx: &egui::Context, p: &Palette, v: &View) {
        if !v.settings.torrent_asked {
            let chosen = self.default.here.lock().unwrap().map(|h| h.1);
            if let (Some(chosen), false) = (chosen, self.asking() || self.picking().contains(&true)) {
                self.eng.set(|s| s.torrent_asked = true);
                self.default.asking = !chosen;
            }
        }
        if !self.default.asking {
            return;
        }
        let r = w::modal("default", ctx).show(ctx, |ui| {
            ui.set_width(350.0);
            ui.heading("Open torrents with Demuse?");
            ui.add_space(2.0);
            ui.label(RichText::new("Magnet links in your browser and torrent files would open here. You can change this later in the settings.").color(p.sub));
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                if w::button(ui, "Make it the default", Kind::Primary, true).clicked() {
                    return Some(true);
                }
                w::button(ui, "No, thanks", Kind::Soft, true).clicked().then_some(false)
            })
            .inner
        });
        if r.inner == Some(true) {
            self.make_default();
        }
        if r.inner.is_some() || r.should_close() {
            self.default.asking = false;
        }
    }

    fn make_default(&mut self) {
        match install::open_torrents_here() {
            Ok(()) => *self.default.here.lock().unwrap() = Some((true, true)),
            Err(e) => self.eng.notify(e),
        }
    }

    pub(super) fn torrent_settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        use panels::{group, setting, stepper};
        let s = &v.settings;
        group(ui, p, "Torrents");
        self.save_to(ui, p, &s.torrent_dest, Folder::Torrent);
        let here = self.default.is();
        setting(ui, p, "Default torrent app", if here == Some(true) { "Magnet links and torrent files open in Demuse" } else { "Opens magnet links and torrent files in Demuse" }, |ui| match here {
            Some(true) => _ = ui.label(RichText::new("Yes").color(p.sub)),
            Some(false) => if w::button(ui, "Make default", Kind::Soft, true).clicked() {
                self.make_default();
            },
            None => {}
        });
        setting(ui, p, "Torrents at the same time", "Finished ones that are being shared don't count", |ui| {
            if let Some(n) = stepper(ui, p, s.max_torrents, 1, 20, 1) {
                self.eng.set(|s| s.max_torrents = n);
            }
        });
        group(ui, p, "Sharing");
        let ways = [("Stop sharing", Share::Never, 0), ("Share up to ratio 1", Share::Ratio, 100), ("Share up to ratio 2", Share::Ratio, 200), ("Keep sharing", Share::Forever, 0)];
        pick(ui, p, "When one is finished", "Sharing gives others what you got from them", &ways.map(|w| w.0), ways.iter().position(|w| w.1 == s.share && (w.1 != Share::Ratio || w.2 == s.share_ratio)), &mut |i| self.eng.set(|s| {
            s.share = ways[i].1;
            if ways[i].1 == Share::Ratio {
                s.share_ratio = ways[i].2;
            }
        }));
        let limits: [u64; 8] = [0, 50 * KB, 100 * KB, 250 * KB, 500 * KB, 1024 * KB, 2048 * KB, 5120 * KB];
        let names = limits.map(|n| if n == 0 { "No limit".to_string() } else { limit_name(n) });
        pick(ui, p, "Upload limit", "While downloading as well as after", &names.each_ref().map(|s| s.as_str()), limits.iter().position(|n| *n == s.upload_limit), &mut |i| self.eng.set(|s| s.upload_limit = limits[i]));
        group(ui, p, "Torrent files");
        let watched = s.watch_folder.as_ref().map(|f| f.display().to_string());
        setting(ui, p, "Watch a folder", watched.as_deref().unwrap_or("Torrent files that appear in it open by themselves"), |ui| {
            if w::button(ui, if watched.is_some() { "Change" } else { "Choose" }, Kind::Soft, self.folder_choice.is_none()).clicked() {
                self.choose_folder(ui.ctx(), s.watch_folder.as_ref().unwrap_or(&s.torrent_dest), Folder::Watch);
            }
            ui.add_space(6.0);
            if watched.is_some() && w::button(ui, "Stop", Kind::Soft, true).clicked() {
                self.eng.set(|s| s.watch_folder = None);
            }
        });
        let eng = self.eng.clone();
        let turn = |ui: &mut Ui, name: &str, about: &str, on: bool, f: fn(&mut crate::engine::store::Settings) -> &mut bool| {
            setting(ui, p, name, about, |ui| if w::switch(ui, on).clicked() {
                eng.set(|s| *f(s) = !on);
            });
        };
        if watched.is_some() {
            turn(ui, "Start those without asking", "They download whole, to the usual folder", s.watch_quiet, |s| &mut s.watch_quiet);
        }
        turn(ui, "Delete torrent files", "Once what they're for has been downloaded", s.torrent_tidy, |s| &mut s.torrent_tidy);
        group(ui, p, "Connection");
        setting(ui, p, "Port", if s.torrent_port == 0 { "Chosen when the first torrent starts" } else { "Others connect to you through it" }, |ui| {
            let mut t = self.panel.port.take().unwrap_or(s.torrent_port.to_string());
            let r = w::field(ui, "torrent-port", &mut t, "", 76.0);
            if r.lost_focus() {
                if let Some(n) = t.trim().parse::<u16>().ok().filter(|n| *n >= 1024) {
                    self.eng.set(|s| s.torrent_port = n);
                }
            } else if r.has_focus() {
                self.panel.port = Some(t);
            }
        });
        turn(ui, "Open the port in the router", "Through UPnP or NAT-PMP, where the router allows it", s.torrent_upnp, |s| &mut s.torrent_upnp);
        setting(ui, p, "Connections", "In total, for all torrents", |ui| {
            if let Some(n) = stepper(ui, p, s.torrent_conns, 30, 500, 10) {
                self.eng.set(|s| s.torrent_conns = n);
            }
        });
        let enc = [("Off", Encrypt::Off), ("Preferred", Encrypt::Prefer), ("Required", Encrypt::Require)];
        pick(ui, p, "Encryption", "Hides from the provider what's transferred. Required finds fewer peers", &enc.map(|e| e.0), enc.iter().position(|e| e.1 == s.encrypt), &mut |i| self.eng.set(|s| s.encrypt = enc[i].1));
        turn(ui, "Give way to other traffic", "uTP, which slows down when the line is busy", s.torrent_utp, |s| &mut s.torrent_utp);
        group(ui, p, "Finding peers");
        turn(ui, "Find peers without trackers", "DHT, a directory kept by everyone together", s.torrent_dht, |s| &mut s.torrent_dht);
        turn(ui, "Ask peers for more peers", "PeX", s.torrent_pex, |s| &mut s.torrent_pex);
        turn(ui, "Find peers in this network", "LPD, for other computers at home", s.torrent_lan, |s| &mut s.torrent_lan);
        turn(ui, "Ask public trackers", "Finds peers sooner, and for torrents without trackers. Never for private ones", s.torrent_public, |s| &mut s.torrent_public);
        let n = crate::torrent::meta::trackers(&s.torrent_trackers).len();
        setting(ui, p, "Extra trackers", &if n == 0 { "For every torrent that isn't private".into() } else { format!("{n} for every torrent that isn't private") }, |ui| {
            if w::button(ui, "Edit", Kind::Soft, true).clicked() {
                self.prompt = Some(Prompt { asks: Asks::Always, title: "Extra trackers", name: "Every torrent that isn't private asks them too".into(), text: s.torrent_trackers.clone(), fresh: true });
            }
        });
    }
}

/// A setting with a list of choices.
fn pick(ui: &mut Ui, p: &Palette, name: &str, about: &str, all: &[&str], now: Option<usize>, set: &mut dyn FnMut(usize)) {
    panels::setting(ui, p, name, about, |ui| {
        let r = w::drop_down(ui, now.map_or("Custom", |i| all[i]), 150.0);
        w::menu(&r, 160.0, false, |ui| {
            for (i, a) in all.iter().enumerate() {
                if w::menu_item(ui, a, if now == Some(i) { Mark::Tick } else { Mark::None }) {
                    set(i);
                }
            }
        });
    });
}

fn nothing(ui: &Ui, p: &Palette, body: Rect, text: &str) {
    ui.painter().text(body.center() - vec2(0.0, 8.0), Align2::CENTER_CENTER, text, theme::sans(12.5), p.sub);
}

/// A small bar from `at` on, with how much that is next to it.
fn bar(ui: &Ui, p: &Palette, at: egui::Pos2, part: f64) {
    list::progress_bar(ui, p, Rect::from_min_max(at - vec2(0.0, 2.5), at + vec2(60.0, 2.5)), part, p.accent);
    ui.painter().text(at + vec2(67.0, 0.0), Align2::LEFT_CENTER, format!("{}%", (part.clamp(0.0, 1.0) * 100.0 + 1e-9).floor()), theme::sans(12.0), p.sub);
}

/// One line of a table.
struct Cells {
    words: Vec<String>,
    dim: bool,
    /// Can be taken off, which this says.
    cross: Option<&'static str>,
    /// The third column shows how much that is.
    bar: Option<f64>,
}

/// Lines with a cell for each column, from a part of the width on; the last
/// ones at most end there. Returns the line whose cross was clicked.
fn table(ui: &mut Ui, p: &Palette, body: Rect, id: (&str, u64), cols: &[(f32, &str)], n: usize, row: impl Fn(usize) -> Cells) -> Option<usize> {
    const HEAD: f32 = 21.0;
    const LINE: f32 = 23.0;
    // The cross needs some at the end.
    let room = body.width() - if cols.len() == 5 { 30.0 } else { 46.0 };
    // The first two are words, the others figures that end at their place.
    let place = |i: usize| body.left() + 9.0 + cols[i].0 * room;
    // Where the bars begin, if there are any.
    let bars = (cols.len() == 5).then(|| place(2) - 98.0);
    let second = bars.unwrap_or(place(2) - 42.0) - 14.0;
    let y = body.top() + HEAD / 2.0 - 2.0;
    for (i, c) in cols.iter().enumerate() {
        let (at, a) = match i {
            0 | 1 => (place(i), Align2::LEFT_CENTER),
            2 if bars.is_some() => (place(2) - 98.0, Align2::LEFT_CENTER),
            _ => (place(i), Align2::RIGHT_CENTER),
        };
        ui.painter().text(pos2(at, y), a, c.1, theme::medium(12.0), p.sub);
    }
    ui.painter().hline(body.left() + 9.0..=body.right() - 9.0, body.top() + HEAD - 2.5, Stroke::new(1.0, p.line));
    let mut inner = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(body.with_min_y(body.top() + HEAD)));
    inner.spacing_mut().item_spacing.y = 0.0;
    let mut hit = None;
    let clip = body.with_min_y(body.top() + HEAD);
    egui::ScrollArea::vertical().id_salt(id).auto_shrink(false).max_height(clip.height()).min_scrolled_height(clip.height()).show_rows(&mut inner, LINE, n, |ui, range| {
        for i in range {
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 10.0, LINE), Sense::hover());
            let Cells { words: cells, dim, cross, bar: part } = row(i);
            let over = r.contains_pointer();
            backdrop(ui, p, rect, over, false);
            let y = rect.center().y;
            let mut cut = false;
            for (k, c) in cells.iter().enumerate() {
                let color = if k == 0 && !dim { p.ink } else { p.sub };
                if k < 2 {
                    let end = if k == 0 { place(1) - 12.0 } else { second };
                    cut |= write(ui, pos2(place(k), y), end, c, theme::sans(12.5), color).0;
                } else {
                    figure(ui, pos2(place(k), y), c.clone(), color);
                }
            }
            if let (Some(n), Some(x)) = (part, bars) {
                bar(ui, p, pos2(x, y), n);
            }
            if let Some(tip) = cross.filter(|_| over) {
                let at = Rect::from_center_size(pos2(rect.right() - 11.0, y), vec2(20.0, 20.0));
                let mut slot = ui.new_child(egui::UiBuilder::new().id_salt(("cross", i)).max_rect(at).layout(Layout::left_to_right(Align::Center)));
                if icons::button(&mut slot, Icon::Close, tip).clicked() {
                    hit = Some(i);
                }
            }
            if cut {
                r.on_hover_text(format!("{}\n{}", cells[0], cells[1]));
            }
        }
    });
    hit
}

/// A square for every piece, or for a few together if there are many.
fn pieces(ui: &Ui, p: &Palette, body: Rect, map: &str) {
    let map = map.as_bytes();
    let (step, side) = (9.0, 7.5);
    let across = ((body.width() - 8.0) / step).floor().max(1.0) as usize;
    let down = ((body.height() - 24.0) / step).floor().max(1.0) as usize;
    let cells = map.len().min(across * down);
    let there = map.iter().filter(|c| **c == b'2').count();
    write(ui, pos2(body.left(), body.top() + 7.0), body.right(), &format!("{there} of {} pieces", map.len()), theme::sans(12.0), p.sub);
    for c in 0..cells {
        let part = &map[c * map.len() / cells..((c + 1) * map.len() / cells).max(c * map.len() / cells + 1)];
        let have = part.iter().filter(|x| **x == b'2').count() as f32 / part.len() as f32;
        let color = if have == 0.0 && part.contains(&b'1') { p.warn } else { mix(p.track, p.accent, have) };
        let at = pos2(body.left() + (c % across) as f32 * step, body.top() + 20.0 + (c / across) as f32 * step);
        ui.painter().rect_filled(Rect::from_min_size(at, egui::Vec2::splat(side)), 2, color);
    }
}
