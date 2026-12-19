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
        link => window(link),
        #[cfg(not(feature = "gui"))]
        _ => Err("this build has no window; see demuse --help".into()),
    };
    if let Err(e) = result {
        eprintln!("demuse: {e}");
        std::process::exit(1);
    }
}

#[cfg(feature = "gui")]
fn window(link: &str) -> Result<(), String> {
    use demuse::engine::{store::Store, Engine};
    use eframe::egui;
    let custom_data = std::env::var("DEMUSE_DATA").ok();
    let tag = custom_data.map(|d| format!("-{:x}", d.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32))).unwrap_or_default();
    let Some(inbox) = demuse::single::claim(&tag, link) else { return Ok(()) };
    let store = Store::open(Store::default_dir()).map_err(|e| format!("can't use the data folder: {e}"))?;
    let eng = Engine::start(store, Default::default()).map_err(|e| e.to_string())?;
    let link = Some(link.to_string()).filter(|l| !l.is_empty());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Demuse")
            .with_app_id("demuse")
            .with_decorations(false)
            .with_inner_size([820.0, 520.0])
            .with_min_inner_size([660.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native("demuse", options, Box::new(move |cc| Ok(Box::new(demuse::app::App::new(cc, eng, link, inbox))))).map_err(|e| e.to_string())
}
