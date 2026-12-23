//! What can happen once everything has finished: putting the computer to
//! sleep, shutting it down, or whatever a command does.

use crate::sys;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Power {
    Sleep,
    Hibernate,
    ShutDown,
    Lock,
    Command,
}

impl Power {
    pub const ALL: [Power; 5] = [Power::Sleep, Power::Hibernate, Power::ShutDown, Power::Lock, Power::Command];

    pub fn name(self) -> &'static str {
        match self {
            Power::Sleep => "Sleep",
            Power::Hibernate => "Hibernate",
            Power::ShutDown => "Shut down",
            Power::Lock => "Lock the screen",
            Power::Command => "Run a command",
        }
    }

    pub fn failed(self) -> &'static str {
        match self {
            Power::Sleep => "Couldn't put the computer to sleep",
            Power::Hibernate => "Couldn't hibernate",
            Power::ShutDown => "Couldn't shut the computer down",
            Power::Lock => "Couldn't lock the screen",
            Power::Command => "The command for afterwards failed",
        }
    }

    /// The way out of it.
    pub fn not(self) -> &'static str {
        match self {
            Power::Sleep => "Don't sleep when finished",
            Power::Hibernate => "Don't hibernate when finished",
            Power::ShutDown => "Don't shut down when finished",
            Power::Lock => "Don't lock when finished",
            Power::Command => "Don't run the command when finished",
        }
    }

    /// What's about to happen, and how to have it at once.
    pub fn soon(self) -> (&'static str, &'static str) {
        match self {
            Power::Sleep => ("Going to sleep", "Sleep now"),
            Power::Hibernate => ("Hibernating", "Hibernate now"),
            Power::ShutDown => ("Shutting down", "Shut down now"),
            Power::Lock => ("Locking the screen", "Lock now"),
            Power::Command => ("Running your command", "Run it now"),
        }
    }

    /// Hibernating takes swap space that many computers don't have.
    pub fn possible(self) -> bool {
        static CAN: OnceLock<bool> = OnceLock::new();
        self != Power::Hibernate || *CAN.get_or_init(can_hibernate)
    }
}

#[cfg(windows)]
use sys::can_hibernate;

#[cfg(not(windows))]
fn can_hibernate() -> bool {
    let o = Command::new("busctl").args(["call", "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager", "CanHibernate"]).stdin(Stdio::null()).output();
    o.is_ok_and(|o| ["yes", "challenge"].iter().any(|w| String::from_utf8_lossy(&o.stdout).contains(w)))
}

#[cfg(not(windows))]
pub fn run(p: Power) -> Result<(), String> {
    let ways: &[&[&str]] = match p {
        Power::Sleep => &[&["systemctl", "suspend"]],
        Power::Hibernate => &[&["systemctl", "hibernate"]],
        Power::Lock => &[
            &["busctl", "--user", "call", "org.freedesktop.ScreenSaver", "/ScreenSaver", "org.freedesktop.ScreenSaver", "Lock"],
            &["loginctl", "lock-session"],
        ],
        // Plasma's own way closes programs properly; the other always works.
        Power::ShutDown => &[
            &["busctl", "--user", "call", "org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown", "logoutAndShutdown"],
            &["systemctl", "poweroff"],
        ],
        Power::Command => return Ok(()),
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

#[cfg(windows)]
pub fn run(p: Power) -> Result<(), String> {
    match p {
        Power::Sleep => sys::sleep(false),
        Power::Hibernate => sys::sleep(true),
        Power::Lock => sys::lock_screen(),
        // Programs get the time to close properly.
        Power::ShutDown => sys::quiet(Command::new("shutdown").args(["/s", "/t", "0"])).stdin(Stdio::null()).output().and_then(|o| {
            if o.status.success() { Ok(()) } else { Err(std::io::Error::other(String::from_utf8_lossy(&o.stderr).trim().to_string())) }
        }),
        Power::Command => Ok(()),
    }.map_err(|e| e.to_string())
}

/// Runs what the user typed, as a terminal would.
pub fn command(line: &str) -> Result<(), String> {
    if line.trim().is_empty() {
        return Ok(());
    }
    let mut c = sys::shell(line);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(h) = sys::home() {
        c.current_dir(h);
    }
    match c.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(match s.code() {
            Some(127 | 9009) => "there's no such program".into(),
            Some(n) => format!("it ended with error {n}"),
            None => "it was stopped".into(),
        }),
        Err(e) => Err(e.to_string()),
    }
}
