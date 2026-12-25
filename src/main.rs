// A program for the desktop: without this, Windows opens a terminal with it.
#![cfg_attr(windows, windows_subsystem = "windows")]

use demuse::cli;
#[cfg(feature = "gui")]
use demuse::single::tag;

fn main() {
    #[cfg(not(windows))]
    {
        demuse::sys::certificates();
        demuse::sys::own_programs();
    }
    #[cfg(windows)]
    demuse::sys::wait_for_last();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let word = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    #[cfg(windows)]
    if matches!(word(0), "ls" | "copies" | "get" | "verify" | "-h" | "--help" | "help") {
        demuse::sys::terminal();
    }
    let result = match word(0) {
        // This is how Firefox starts it, for the extension.
        #[cfg(feature = "gui")]
        _ if word(1) == demuse::browser::ID => demuse::browser::host(&tag()).map_err(|e| e.to_string()),
        "ls" => cli::ls(word(1)),
        "copies" => cli::copies(word(1)),
        "get" => cli::get(&args[1..]),
        "verify" => cli::verify(word(1), std::path::Path::new(word(2))),
        "--version" => {
            println!("Demuse {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "-h" | "--help" | "help" => {
            print!("{}", cli::HELP);
            Ok(())
        }
        #[cfg(feature = "gui")]
        "install" if word(1) == "--over" => demuse::install::over(std::path::Path::new(word(2))).map_err(|e| e.to_string()),
        #[cfg(feature = "gui")]
        "install" => demuse::install::install().map_err(|e| e.to_string()),
        #[cfg(feature = "gui")]
        "uninstall" => demuse::install::uninstall().map_err(|e| e.to_string()),
        #[cfg(feature = "gui")]
        "--quit" => {
            // Whoever is running hears of it, and otherwise there's nothing to do.
            demuse::single::claim(&tag(), Some(demuse::single::QUIT));
            demuse::browser::dismiss(&tag());
            Ok(())
        }
        #[cfg(feature = "gui")]
        "--hidden" => window("", true),
        #[cfg(feature = "gui")]
        link => window(link, false),
        #[cfg(not(feature = "gui"))]
        _ => Err("this build has no window; see demuse --help".into()),
    };
    if let Err(e) = result {
        eprintln!("demuse: {e}");
        // Started from its icon, nobody would see that.
        #[cfg(all(windows, feature = "gui"))]
        if !matches!(word(0), "ls" | "copies" | "get" | "verify" | "install" | "uninstall") && word(1) != demuse::browser::ID {
            demuse::sys::alert(&e);
        }
        std::process::exit(1);
    }
}

#[cfg(feature = "gui")]
fn window(link: &str, hidden: bool) -> Result<(), String> {
    use demuse::engine::{store::Store, Engine};
    // Whoever is running already has another idea of where a short path begins.
    let whole = Some(link).filter(|l| !l.is_empty()).and_then(|l| demuse::sys::whole(std::path::Path::new(l))).filter(|p| p.is_file()).map(|p| p.display().to_string());
    let link = whole.as_deref().unwrap_or(link);
    let Some(inbox) = demuse::single::claim(&tag(), (!hidden).then_some(link)) else { return Ok(()) };
    let store = Store::open(Store::default_dir()).map_err(|e| format!("can't use the data folder: {e}"))?;
    let eng = Engine::start(store, Default::default()).map_err(|e| e.to_string())?;
    let vids = demuse::video::Videos::start(Store::open(Store::default_dir()).map_err(|e| e.to_string())?, eng.clone()).map_err(|e| format!("can't get ready for videos: {e}"))?;
    demuse::video::ytdlp::keep_fresh(vids.tools().clone(), Store::default_dir());
    let files = demuse::web::Files::start(Store::open(Store::default_dir().join("files")).map_err(|e| e.to_string())?, eng.clone()).map_err(|e| format!("can't get ready for downloads: {e}"))?;
    let torrents = demuse::torrent::Torrents::start(Store::open(Store::default_dir().join("torrents")).map_err(|e| e.to_string())?, eng.clone()).map_err(|e| format!("can't get ready for torrents: {e}"))?;
    let unpacker = demuse::unpack::Unpacker::start(Store::open(Store::default_dir()).map_err(|e| e.to_string())?, eng.clone(), files.clone(), torrents.clone());
    let converter = demuse::convert::Converter::start(vids.tools().clone(), eng.clone());
    let link = Some(link.to_string()).filter(|l| !l.is_empty());
    demuse::app::tray::run(demuse::app::Parts { eng, vids, files, torrents, unpacker, converter }, link, inbox, hidden)
}
