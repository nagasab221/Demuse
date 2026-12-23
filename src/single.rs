//! One Demuse at a time: a second start hands its link to the first.

use crate::sys::Door;

/// Sent by a start that only wanted Demuse to be running.
const QUIET: &str = "quiet";
/// Sent by the installer, which can't replace a program that's running.
pub const QUIT: &str = "\u{4}quit";

pub struct Inbox(Door);

/// Takes the place of the only instance, or passes `link` to the one that's
/// running and returns `None`. Without a link, not even an empty one, that one
/// isn't disturbed. `tag` keeps separate data folders apart.
pub fn claim(tag: &str, link: Option<&str>) -> Option<Inbox> {
    Door::claim(tag, link.unwrap_or(QUIET)).map(Inbox)
}

impl Inbox {
    /// Calls `got` with the link, or nothing, of every later start.
    pub fn listen(mut self, got: impl Fn(String) + Send + 'static) {
        std::thread::spawn(move || {
            while let Some(text) = self.0.next() {
                if text != QUIET {
                    got(text);
                }
            }
        });
    }
}
