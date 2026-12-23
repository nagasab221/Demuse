//! What only torrents have: the details below their list, the tree of files,
//! and a few questions.

use super::cards::Card;
use super::list::{backdrop, figure, open_path, write};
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
    part: Part,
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
        Panel { part: Part::General, tree: Tree::default(), moving: vec![], trackers: String::new(), files: None, port: None }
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

/// The line below a torrent's name.
pub fn about(r: &Row) -> String {
    let j = &r.j;
    let peers = |n: u64, all: i64, one: &str, many: &str| if all > n as i64 { format!("{n} of {all} {many}") } else if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let mut s = vec![];
    if r.running {
        if j.status.0 != Status::Done {
            s.push(peers(r.live.seeds, r.live.known_seeds, "seed", "seeds"));
        }
        s.push(peers(r.live.peers.saturating_sub(if j.status.0 != Status::Done { r.live.seeds } else { 0 }), r.live.known_peers, "peer", "peers"));
        if r.up > 512.0 && j.status.0 != Status::Done {
            s.push(format!("{} up", fmt::speed(r.up)));
        }
    }
    if j.given > 0 {
        s.push(format!("shared {}, ratio {:.2}", fmt::size(j.given), r.ratio()));
    }
    let files = j.files.len();
    if s.is_empty() {
        s.push(if files > 1 { format!("Torrent · {files} files") } else { "Torrent".into() });
    }
    s.join(" · ")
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

pub fn icon(j: &Card) -> Option<Icon> {
    let t = j.torrent.as_ref()?;
    Some(if t.film { Icon::Video } else if t.packed { Icon::Extract } else { Icon::Magnet })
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
    /// Draws the files into `area`. `done` tells how much of each is there.
    #[allow(clippy::too_many_arguments)]
    pub fn show(&mut self, ui: &mut Ui, p: &Palette, id: u64, info: &Info, prio: &str, done: Option<&[u64]>, fixed: bool, area: Rect) -> Option<Did> {
        if self.of != id {
            *self = Tree { of: id, ..Tree::default() };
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
                let mut x = rect.left() + 4.0 + depth as f32 * 18.0;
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
                let mut end = figure(ui, pos2(rect.right() - 6.0, mid), fmt::size(size), p.sub).min(rect.right() - 66.0);
                if let Some(d) = done.filter(|_| wanted > 0) {
                    let got: u64 = files.iter().map(|i| d.get(*i).copied().unwrap_or(0)).sum();
                    let s = if got >= size { "Done".into() } else { percent(got, size) };
                    end = figure(ui, pos2(end - 14.0, mid), s, if got >= size { p.ok } else { p.sub }).min(end - 52.0);
                }
                let level = files.first().map(|i| prio_of(prio, *i)).filter(|a| files.iter().all(|i| prio_of(prio, *i) == *a));
                let word = match level {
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
                }
                let font = if matches!(n, Node::Dir { .. }) { theme::medium(12.5) } else { theme::sans(12.5) };
                let shown = if find.is_empty() { name } else { &key };
                let (cut, _) = write(ui, pos2(x, mid), end - 14.0, shown, font, if wanted > 0 { p.ink } else { p.faint });
                match n {
                    Node::Dir { path, .. } if r.clicked() => if !self.turned.remove(path) {
                        self.turned.insert(path.clone());
                    },
                    Node::File { i, .. } if r.double_clicked() && done.is_some() => did = Some(Did::Open(*i)),
                    Node::File { i, .. } if r.clicked() && done.is_none() && !fixed => did = Some(Did::Prio(vec![*i], if wanted > 0 { 0 } else { 4 })),
                    _ => {}
                }
                if r.secondary_clicked() {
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
    /// The box for links, with a button for files.
    pub(super) fn torrent_box(&mut self, ui: &mut Ui, hint: &str) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let mut side = ui.new_child(egui::UiBuilder::new().id_salt("open-file").max_rect(rect).layout(Layout::right_to_left(Align::Center)));
        let r = w::button(&mut side, "Open file", Kind::Soft, self.panel.files.is_none());
        let mut line = ui.new_child(egui::UiBuilder::new().id_salt("link-line").max_rect(rect.with_max_x(r.rect.left() - 6.0)));
        self.link_box(&mut line, hint);
        {
            if r.on_hover_text("Choose torrent files from this computer").clicked() {
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let _ = tx.send(rfd::FileDialog::new().set_title("Open torrent files").add_filter("Torrent files", &["torrent"]).pick_files());
                    ctx.request_repaint();
                });
                self.panel.files = Some(rx);
            }
        }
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

    /// The details of one torrent at the bottom of `area`; returns what's left
    /// for the list.
    pub(super) fn torrent_panel(&mut self, ui: &mut Ui, p: &Palette, r: &Row, area: Rect) -> Rect {
        if area.height() < 180.0 {
            return area;
        }
        let tall = (area.height() * 0.56).clamp(110.0, 260.0);
        let rect = area.with_min_y(area.bottom() - tall);
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, p.track));
        let head = Rect::from_min_size(rect.min + vec2(0.0, 4.0), vec2(rect.width(), 28.0));
        let mut top = ui.new_child(egui::UiBuilder::new().id_salt("panel-head").max_rect(head).layout(Layout::left_to_right(Align::Center)));
        top.spacing_mut().item_spacing.x = 18.0;
        for (part, name) in [(Part::General, "General"), (Part::Files, "Files"), (Part::Peers, "Peers"), (Part::Trackers, "Trackers"), (Part::Pieces, "Progress")] {
            if w::tab(&mut top, name, self.panel.part == part).clicked() {
                self.panel.part = part;
            }
        }
        let id = r.j.id;
        top.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if icons::button(ui, Icon::Close, "Hide the details").clicked() {
                self.cards[Side::Torrents as usize].unselect();
            }
            if self.panel.part == Part::Trackers && r.j.extracted.is_none() && w::button(ui, "Add", Kind::Soft, true).clicked() {
                self.prompt = Some(Prompt { text: self.panel.trackers.clone(), ..Prompt::trackers(vec![id], &r.j.name) });
            }
            if self.panel.part == Part::Files && r.j.files.len() > 8 {
                w::field(ui, "tree-search", &mut self.panel.tree.search, "Filter by name", 170.0);
            }
        });
        let body = Rect::from_min_max(pos2(rect.left(), head.bottom() + 6.0), rect.max);
        let d = self.torrents.detail(id, self.panel.part);
        // What was asked for before may be about another one.
        let d = if d.id == id { d } else { Arc::default() };
        match self.panel.part {
            Part::General => self.torrent_facts(ui, p, r, d.info.as_deref(), body),
            Part::Files => match self.torrents.contents(id) {
                Some((j, info)) if !info.files.is_empty() => {
                    let mut tree = std::mem::take(&mut self.panel.tree);
                    match tree.show(ui, p, id, &info, &j.prio, Some(&j.files), j.extracted.is_some(), body) {
                        Some(Did::Prio(f, to)) => self.torrents.choose(id, &with_prio(&info, &j.prio, &f, to)),
                        Some(Did::Open(i)) if j.files.get(i).is_some_and(|n| *n >= info.files[i].size) => open_path(&j.dest.join(info.path(i, &j.names))),
                        Some(Did::Folder(i)) => {
                            let at = j.dest.join(info.path(i, &j.names));
                            open_path(at.parent().filter(|d| d.is_dir()).unwrap_or(&j.dest));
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
            Part::Peers => table(ui, p, body, ("peers", id), &[(0.0, "Address"), (0.30, "Program"), (0.62, "Has"), (0.80, "Down"), (1.0, "Up")], d.peers.len(), |i| {
                let x = &d.peers[i];
                let s = |n: u64| if n > 512 { fmt::speed(n as f64) } else { String::new() };
                let name = if x.web { "Web server".into() } else if x.connecting { "Connecting".into() } else { x.client.clone() };
                (vec![x.ip.clone(), name, if x.web { String::new() } else { format!("{}%", x.progress / 10_000) }, s(x.down), s(x.up)], x.connecting, None)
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
                    (vec![t.url.clone(), state, n(t.seeds), n(t.peers)], t.state == "error", Some("Remove this tracker"))
                });
                if let Some(t) = gone.and_then(|i| d.trackers.get(i)) {
                    self.torrents.untrack(id, &t.url);
                }
            }
            Part::Pieces if d.map.is_empty() => nothing(ui, p, body, "Pieces show up here while it runs"),
            Part::Pieces => pieces(ui, p, body, &d.map),
        }
        area.with_max_y(rect.top())
    }

    fn torrent_facts(&mut self, ui: &mut Ui, p: &Palette, r: &Row, info: Option<&Info>, body: Rect) {
        let j = &r.j;
        let date = |n: u64| if n == 0 { String::new() } else { fmt::date(n) };
        let live = |s: String| if r.running { s } else { String::new() };
        let done = j.status.0 == Status::Done;
        let share = match j.share {
            Some(Share::Forever) => "Never stops".into(),
            _ if j.sharing => "On".to_string(),
            _ if done => "Off".into(),
            _ => String::new(),
        };
        let left = [
            ("Saved in", self.torrents.target(j.id).unwrap_or(j.dest.clone()).display().to_string()),
            ("Remaining", if done { String::new() } else { fmt::size(j.size.saturating_sub(j.done)) }),
            ("Downloaded", if j.got > 0 { fmt::size(j.got) } else { String::new() }),
            ("Uploaded", format!("{} (ratio {:.2})", fmt::size(j.given), r.ratio())),
            ("Wasted", if r.live.wasted > 1 << 20 { fmt::size(r.live.wasted) } else { String::new() }),
            ("Sharing", share),
            ("Note", info.map(|i| i.comment.replace('\n', " ")).unwrap_or_default()),
        ];
        let all = |n: u64, all: i64| if all > n as i64 { format!("{n} connected, {all} in all") } else { format!("{n} connected") };
        let right = [
            ("Seeds", live(all(r.live.seeds, r.live.known_seeds))),
            ("Peers", live(all(r.live.peers.saturating_sub(r.live.seeds), r.live.known_peers))),
            ("Copies around", if done { String::new() } else { live(format!("{:.2}", r.live.copies as f64 / 1000.0)) }),
            ("Last seen whole", if done { String::new() } else { date(j.seen) }),
            ("Added", date(j.added)),
            ("Finished", date(j.finished)),
            ("Private", info.filter(|i| i.private).map(|_| "Only its trackers know who has it".into()).unwrap_or_default()),
        ];
        let half = body.width() * 0.56;
        for (x, w, facts) in [(body.left(), half - 16.0, &left[..]), (body.left() + half, body.width() - half - 6.0, &right[..])] {
            for (n, (name, text)) in facts.iter().filter(|f| !f.1.is_empty()).enumerate() {
                let y = body.top() + 11.0 + n as f32 * 21.0;
                if y + 9.0 > body.bottom() {
                    break;
                }
                write(ui, pos2(x, y), x + 100.0, name, theme::sans(12.5), p.sub);
                let (cut, end) = write(ui, pos2(x + 104.0, y), x + w, text, theme::sans(12.5), p.ink);
                if cut {
                    ui.interact(Rect::from_min_max(pos2(x + 104.0, y - 10.0), pos2(end, y + 10.0)), egui::Id::new(("fact", name)), Sense::hover()).on_hover_text(text);
                }
            }
        }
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
            ui.add(egui::Label::new(RichText::new(&q.name).color(p.sub)).truncate());
            ui.add_space(8.0);
            let field = if many {
                let f = egui::Frame::NONE.fill(p.sunken).corner_radius(8).inner_margin(10.0).show(ui, |ui| {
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
        setting(ui, p, "Save to", &s.torrent_dest.display().to_string(), |ui| {
            if w::button(ui, "Change", Kind::Soft, self.folder_choice.is_none()).clicked() {
                self.choose_folder(ui.ctx(), &s.torrent_dest, Folder::Torrent);
            }
        });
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
        turn(ui, "Find peers without trackers", "DHT, a directory kept by everyone together", s.torrent_dht, |s| &mut s.torrent_dht);
        turn(ui, "Ask peers for more peers", "PeX", s.torrent_pex, |s| &mut s.torrent_pex);
        turn(ui, "Find peers in this network", "LPD, for other computers at home", s.torrent_lan, |s| &mut s.torrent_lan);
        turn(ui, "Give way to other traffic", "uTP, which slows down when the line is busy", s.torrent_utp, |s| &mut s.torrent_utp);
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
        let r = vpicker::drop_down(ui, now.map_or("Custom", |i| all[i]));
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

/// Lines with a cell for each column, from a part of the width on; the last
/// ones at most end there. Returns the line whose cross was clicked.
fn table(ui: &mut Ui, p: &Palette, body: Rect, id: (&str, u64), cols: &[(f32, &str)], n: usize, row: impl Fn(usize) -> (Vec<String>, bool, Option<&'static str>)) -> Option<usize> {
    let room = body.width() - 34.0;
    // The first two are words, the others figures that end at their place.
    let place = |i: usize| body.left() + 2.0 + cols[i].0 * room;
    let words = |cells: &[String], y: f32, color: Color32| {
        let mut cut = false;
        for (i, c) in cells.iter().enumerate() {
            if i < 2 {
                let end = if i == 0 { place(1) - 12.0 } else { place(2) - 56.0 };
                cut |= write(ui, pos2(place(i), y), end, c, theme::sans(12.0), color).0;
            } else {
                figure(ui, pos2(place(i), y), c.clone(), color);
            }
        }
        cut
    };
    words(&cols.iter().map(|c| c.1.to_string()).collect::<Vec<_>>(), body.top() + 8.0, p.faint);
    let mut inner = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(body.with_min_y(body.top() + 18.0)));
    inner.spacing_mut().item_spacing.y = 0.0;
    let mut hit = None;
    let clip = body.with_min_y(body.top() + 18.0);
    egui::ScrollArea::vertical().id_salt(id).auto_shrink(false).max_height(clip.height()).min_scrolled_height(clip.height()).show_rows(&mut inner, 21.0, n, |ui, range| {
        for i in range {
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 10.0, 21.0), Sense::hover());
            let (cells, dim, cross) = row(i);
            let over = r.contains_pointer();
            backdrop(ui, p, rect, over, false);
            let y = rect.center().y;
            let mut cut = false;
            for (k, c) in cells.iter().enumerate() {
                let color = if k == 0 && !dim { p.ink } else { p.sub };
                if k < 2 {
                    let end = if k == 0 { place(1) - 12.0 } else { place(2) - 56.0 };
                    cut |= write(ui, pos2(place(k), y), end, c, theme::sans(12.0), color).0;
                } else {
                    figure(ui, pos2(place(k), y), c.clone(), color);
                }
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
