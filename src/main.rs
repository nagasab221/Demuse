use demuse::cli;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let word = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let result = match word(0) {
        "ls" => cli::ls(word(1)),
        "copies" => cli::copies(word(1)),
        "get" => cli::get(&args[1..]),
        "verify" => cli::verify(word(1), std::path::Path::new(word(2))),
        "-h" | "--help" | "help" => {
            print!("{}", cli::HELP);
            Ok(())
        }
        #[cfg(feature = "gui")]
        "install" => demuse::install::install().map_err(|e| e.to_string()),
        #[cfg(feature = "gui")]
        "uninstall" => demuse::install::uninstall().map_err(|e| e.to_string()),
        #[cfg(feature = "gui")]
        "--hidden" => window("", true),
        #[cfg(feature = "gui")]
        link => window(link, false),
        #[cfg(not(feature = "gui"))]
        _ => Err("this build has no window; see demuse --help".into()),
    };
    if let Err(e) = result {
        eprintln!("demuse: {e}");
        std::process::exit(1);
    }
}

#[cfg(feature = "gui")]
fn window(link: &str, hidden: bool) -> Result<(), String> {
    use demuse::engine::{store::Store, Engine};
    // Whoever is running already has another idea of where a short path begins.
    let whole = std::path::Path::new(link).canonicalize().ok().filter(|p| !link.is_empty() && p.is_file()).map(|p| p.display().to_string());
    let link = whole.as_deref().unwrap_or(link);
    let custom_data = std::env::var("DEMUSE_DATA").ok();
    let tag = custom_data.map(|d| format!("-{:x}", d.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32))).unwrap_or_default();
    let Some(inbox) = demuse::single::claim(&tag, (!hidden).then_some(link)) else { return Ok(()) };
    let store = Store::open(Store::default_dir()).map_err(|e| format!("can't use the data folder: {e}"))?;
    let eng = Engine::start(store, Default::default()).map_err(|e| e.to_string())?;
    let vids = demuse::video::Videos::start(Store::open(Store::default_dir()).map_err(|e| e.to_string())?, eng.clone()).map_err(|e| format!("can't get ready for videos: {e}"))?;
    let files = demuse::web::Files::start(Store::open(Store::default_dir().join("files")).map_err(|e| e.to_string())?, eng.clone()).map_err(|e| format!("can't get ready for downloads: {e}"))?;
    let torrents = demuse::torrent::Torrents::start(Store::open(Store::default_dir().join("torrents")).map_err(|e| e.to_string())?, eng.clone()).map_err(|e| format!("can't get ready for torrents: {e}"))?;
    let unpacker = demuse::unpack::Unpacker::start(Store::open(Store::default_dir()).map_err(|e| e.to_string())?, eng.clone(), files.clone(), torrents.clone());
    let converter = demuse::convert::Converter::start(vids.tools().clone(), eng.clone());
    let link = Some(link.to_string()).filter(|l| !l.is_empty());
    demuse::app::tray::run(demuse::app::Parts { eng, vids, files, torrents, unpacker, converter }, link, inbox, hidden)
}
