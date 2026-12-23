//! The icon in the tray of a Linux desktop.

use super::{picture, Hand, Now, Pick, ICONS};
use ksni::blocking::TrayMethods;
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{MenuItem, OfflineReason, ToolTip};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone)]
pub struct Icon(ksni::blocking::Handle<Tray>);

struct Tray {
    hand: Hand,
    icons: Vec<ksni::Icon>,
    shown: Arc<AtomicBool>,
    now: Now,
}

impl Icon {
    /// Puts the icon there; `shown` says whether anyone shows it.
    pub fn start(hand: Hand, shown: Arc<AtomicBool>) -> Option<Icon> {
        let argb = |png: &&[u8]| {
            let i = picture(png);
            ksni::Icon { width: i.width as i32, height: i.height as i32, data: i.rgba.chunks_exact(4).flat_map(|c| [c[3], c[0], c[1], c[2]]).collect() }
        };
        let now = hand.now();
        Tray { hand, icons: ICONS.iter().map(argb).collect(), shown, now }.assume_sni_available(true).spawn().ok().map(Icon)
    }

    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    pub fn update(&self, now: Now) {
        self.0.update(move |t| t.now = now);
    }

    pub fn close(self) {
        self.0.shutdown().wait();
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "demuse".into()
    }
    fn title(&self) -> String {
        "Demuse".into()
    }
    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: "Demuse".into(), description: self.now.tip.clone(), ..Default::default() }
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons.clone()
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.hand.toggle();
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        self.now.menu().into_iter().map(|line| {
            let Some((label, tick, pick)) = line else { return MenuItem::Separator };
            let act = Box::new(move |t: &mut Self| {
                t.hand.does(pick);
                t.now = t.hand.now();
            });
            if let Some(checked) = tick {
                return CheckmarkItem { label: label.into(), checked, activate: act, ..Default::default() }.into();
            }
            let icon = match pick {
                Pick::Open => "window",
                Pick::Pause(true) => "media-playback-pause",
                Pick::Pause(false) => "media-playback-start",
                Pick::Stay => "dialog-cancel",
                Pick::Quit | Pick::Snail => "application-exit",
            };
            StandardItem { label: label.into(), icon_name: icon.into(), activate: act, ..Default::default() }.into()
        }).collect()
    }
    fn watcher_online(&self) {
        self.shown.store(true, Ordering::Relaxed);
    }
    fn watcher_offline(&self, _: OfflineReason) -> bool {
        self.shown.store(false, Ordering::Relaxed);
        true // at login the tray may come after us
    }
}
