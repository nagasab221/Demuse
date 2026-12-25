#[cfg(feature = "gui")]
pub mod app;
#[cfg(feature = "gui")]
pub mod browser;
pub mod cli;
pub mod convert;
pub mod engine;
pub mod fmt;
#[cfg(feature = "gui")]
#[cfg_attr(windows, path = "install_windows.rs")]
pub mod install;
pub mod login;
pub mod mega;
pub mod net;
pub mod order;
pub mod power;
#[cfg(feature = "gui")]
pub mod single;
pub mod sys;
#[cfg(feature = "gui")]
pub mod ui;
pub mod torrent;
pub mod trash;
pub mod pace;
pub mod unpack;
#[cfg(feature = "gui")]
pub mod update;
pub mod video;
pub mod web;

/// The time in seconds since 1970, by this computer's clock.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
