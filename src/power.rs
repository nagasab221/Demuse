//! Putting the computer to sleep, or shutting it down.

use std::process::{Command, Stdio};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Power {
    Sleep,
    ShutDown,
}

pub fn run(p: Power) -> Result<(), String> {
    let ways: &[&[&str]] = match p {
        Power::Sleep => &[&["systemctl", "suspend"]],
        // Plasma's own way closes programs properly; the other always works.
        Power::ShutDown => &[
            &["busctl", "--user", "call", "org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown", "logoutAndShutdown"],
            &["systemctl", "poweroff"],
        ],
    };
    let mut why = String::new();
    for w in ways {
        match Command::new(w[0]).args(&w[1..]).stdin(Stdio::null()).output() {
            Ok(o) if o.status.success() => return Ok(()),
            Ok(o) => why = String::from_utf8_lossy(&o.stderr).trim().to_string(),
            Err(e) => why = e.to_string(),
        }
    }
    Err(why)
}
