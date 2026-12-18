//! One Demuse at a time: a second start hands its link to the first.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

pub struct Inbox(Option<UnixListener>);

fn socket(tag: &str) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("demuse{tag}.sock"))
}

/// Takes the place of the only instance, or passes `link` to the one that's
/// running and returns `None`. `tag` keeps separate data folders apart.
pub fn claim(tag: &str, link: &str) -> Option<Inbox> {
    let path = socket(tag);
    if let Ok(mut s) = UnixStream::connect(&path) {
        let _ = s.write_all(link.as_bytes());
        return None;
    }
    let _ = std::fs::remove_file(&path); // left behind by a crash
    Some(Inbox(UnixListener::bind(path).ok()))
}

impl Inbox {
    #[cfg(feature = "gui")]
    pub fn listen(self, ctx: eframe::egui::Context) -> Receiver<String> {
        let (tx, rx) = channel();
        if let Some(l) = self.0 {
            std::thread::spawn(move || {
                for mut s in l.incoming().flatten() {
                    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut text = String::new();
                    let _ = (&mut s).take(64 * 1024).read_to_string(&mut text);
                    if tx.send(text).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
        rx
    }
}
