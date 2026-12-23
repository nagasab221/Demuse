//! Continuing what's there already with another link: the question when a new
//! link leads to an unfinished download, and "Change link".

use super::*;
use crate::web::Kin;
use std::sync::atomic::Ordering;

/// Unfinished downloads that a link could continue.
pub struct Ask {
    pub side: Side,
    /// The picker's places of what's offered, and what each would continue.
    pub kins: Vec<(usize, Kin)>,
    /// The rest is to be downloaded as well, as that was already chosen.
    pub then: bool,
}

/// A new link for one download, while it's asked for and checked.
pub struct Relink {
    side: Side,
    id: u64,
    name: String,
    text: String,
    error: Option<String>,
    check: Option<Receiver<Result<(), String>>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Relink {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Relink {
    pub fn new(side: Side, id: u64, name: &str) -> Relink {
        Relink { side, id, name: name.into(), text: String::new(), error: None, check: None, cancel: Arc::default() }
    }
}

/// "63% of", as well as that can be told.
fn share(k: &Kin) -> String {
    if k.size > 0 { format!("{} of", percent(k.done, k.size)) } else { "part of".into() }
}

impl App {
    /// A question is open, so keys and links aren't for the page behind it.
    pub(super) fn asking(&self) -> bool {
        self.removing.is_some() || self.relink.is_some() || self.ask.is_some() || self.prompt.is_some()
    }

    /// Something is open above the list, which gets no keys then.
    pub(super) fn covered(&self) -> bool {
        self.asking() || self.adding.is_some() || self.tool.is_some() || self.picking().contains(&true)
    }

    pub(super) fn continue_question(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(ask) = &self.ask else { return };
        let thing = if ask.side == Side::Videos { "video" } else { "file" };
        let (title, about, name) = match &ask.kins[..] {
            [(_, k)] if k.going => (format!("This {thing} is downloading already"), format!("It's at {} Use the new link for it?", if k.size > 0 { format!("{}.", percent(k.done, k.size)) } else { "work.".into() }), k.name.clone()),
            [(_, k)] if k.done > 0 => (format!("You already have {} this {thing}", share(k)), "Continue it with this link?".into(), k.name.clone()),
            [(_, k)] => (format!("This {thing} is on the list already"), "Try it again with this link?".into(), k.name.clone()),
            many => (format!("You already have parts of {} of these {thing}s", many.len()), "Continue them with this link?".into(), many.iter().take(3).map(|k| k.1.name.as_str()).collect::<Vec<_>>().join(", ")),
        };
        // The very same link a second time would only be the same download.
        let apart = ask.kins.iter().any(|k| !k.1.same);
        let r = w::modal("continue", ctx).show(ctx, |ui| {
            ui.set_width(370.0);
            ui.heading(title);
            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new(theme::in_order(&name)).color(p.sub)).truncate());
            ui.label(about);
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                if w::button(ui, "Continue", Kind::Primary, true).clicked() || enter {
                    return Some(true);
                }
                w::button(ui, if apart { "Download separately" } else { "Cancel" }, Kind::Soft, true).clicked().then_some(false)
            })
            .inner
        });
        let Some(yes) = r.inner.or(r.should_close().then_some(false)) else { return };
        // Closing the question without an answer starts nothing.
        let answered = r.inner.is_some();
        let Some(ask) = self.ask.take() else { return };
        if !answered && ask.then {
            return;
        }
        match ask.side {
            Side::Files => self.settle_files(&ask, yes),
            Side::Videos => self.settle_videos(&ask, yes),
            Side::Mega => self.settle_mega(&ask, yes),
            Side::Torrents => {}
        }
        if !yes && !apart {
            self.close_picker(ask.side);
        }
    }

    pub(super) fn close_picker(&mut self, side: Side) {
        match side {
            Side::Files => self.dpicker = None,
            Side::Videos => self.vpicker = None,
            Side::Mega => self.picker = None,
            Side::Torrents => self.tpicker = None,
        }
    }

    pub(super) fn relink_question(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(mut l) = self.relink.take() else { return };
        if let Some(r) = l.check.as_ref().and_then(|c| c.try_recv().ok()) {
            l.check = None;
            match r {
                Ok(()) => return,
                Err(e) => l.error = Some(e),
            }
        }
        let checking = l.check.is_some();
        let r = w::modal("relink", ctx).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.heading("Continue with a new link");
            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new(theme::in_order(&l.name)).color(p.sub)).truncate());
            ui.add_space(8.0);
            // A pasted link takes the place of what's in the box, focused or not.
            let whole = |e: &egui::Event| match e {
                egui::Event::Paste(t) if has_link(t) => Some(t.trim().to_string()),
                _ => None,
            };
            let new = ui.input_mut(|i| {
                let t = i.events.iter().find_map(whole);
                i.events.retain(|e| whole(e).is_none());
                t
            }).filter(|_| !checking);
            let pasted = new.is_some();
            if let Some(t) = new {
                (l.text, l.error) = (t, None);
            }
            let r = w::field(ui, "relink-text", &mut l.text, "Paste the new link here", ui.available_width());
            if l.text.is_empty() && !checking && l.error.is_none() && !r.has_focus() {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if r.changed() {
                l.error = None;
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if checking {
                    ui.add(egui::Spinner::new().size(13.0).color(p.accent));
                    ui.label(RichText::new("Checking that it's the same one…").color(p.sub));
                } else if let Some(e) = &l.error {
                    ui.add(egui::Label::new(RichText::new(e).color(p.danger)).wrap());
                } else {
                    ui.label(RichText::new("What you have already is kept.").color(p.sub));
                }
            });
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let can = !checking && !l.text.trim().is_empty();
                let go = (w::button(ui, "Continue", Kind::Primary, can).clicked() || enter || pasted) && can;
                (go, w::button(ui, "Cancel", Kind::Soft, true).clicked())
            })
            .inner
        });
        let (go, close) = r.inner;
        if go {
            let (tx, rx) = std::sync::mpsc::channel();
            let (eng, vids, files) = (self.eng.clone(), self.vids.clone(), self.files.clone());
            let (side, id, text, cancel, ctx) = (l.side, l.id, l.text.clone(), l.cancel.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(match side {
                    Side::Files => files.relink(id, &text, &cancel),
                    Side::Videos => vids.relink(id, &text, &cancel),
                    Side::Mega => eng.relink(id, &text, &cancel),
                    Side::Torrents => Err("Torrents don't need another link".into()),
                });
                ctx.request_repaint();
            });
            (l.check, l.error) = (Some(rx), None);
        }
        if !close && !r.should_close() {
            self.relink = Some(l);
        }
    }
}
