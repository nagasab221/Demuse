//! The command line: the same engine without a window.

use crate::engine::store::{ProxyMode, Status, Store};
use crate::engine::{totals, Engine, RouteView};
use crate::fmt;
use crate::mega::api::{Api, Listing};
use crate::mega::copies::{self, Clue};
use crate::mega::{crypto, link};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub const HELP: &str = "\
Demuse, a downloader for videos and MEGA. The commands are for MEGA links

  demuse                         open the window
  demuse <link>                  open the window with a MEGA or video link
  demuse --hidden                start with only the tray icon
  demuse ls <link>               list what a link holds
  demuse copies <link>           list the files it holds more than once
  demuse get <link> [options]    download without a window
      --to <folder>              where to (default: this folder)
      --only <text>              only files whose name contains this
      --proxies                  use proxies only, never your own connection
      --limit <KB/s>             speed limit
      --for <seconds>            stop after this long (progress is kept)
  demuse verify <link> <folder>  check downloaded files against MEGA's checksums
  demuse install                 add Demuse to the app menu
  demuse uninstall               remove it again
  demuse --version               say which version this is
";

fn list(text: &str) -> Result<Vec<Listing>, String> {
    let links = link::find_all(text);
    if links.is_empty() {
        return Err("That isn't a MEGA link".into());
    }
    links.iter().map(|l| Api::default().list(l, &AtomicBool::new(false)).map_err(|e| e.to_string())).collect()
}

pub fn ls(text: &str) -> Result<(), String> {
    for l in list(text)? {
        for f in &l.files {
            println!("{:>9}  {}", fmt::size(f.size), f.path.iter().chain([&f.name]).cloned().collect::<Vec<_>>().join("/"));
        }
        println!("{} files, {} in “{}”", l.files.len(), fmt::size(l.files.iter().map(|f| f.size).sum()), l.title);
    }
    Ok(())
}

/// Lists copies, each with the file it's a copy of.
pub fn copies(text: &str) -> Result<(), String> {
    let listings = list(text)?;
    let files: Vec<_> = listings.iter().flat_map(|l| &l.files).collect();
    let mut clues = vec![Clue::default(); files.len()];
    copies::look(&Api::default(), &files, true, &AtomicBool::new(false), |news| news.iter().for_each(|(i, c)| clues[*i].add(*c)));
    let (of, unsure) = copies::find(&files, &clues, |i| files[i].name.chars().count());
    let (mut n, mut size) = (0, 0);
    for (i, j) in of.iter().enumerate().filter_map(|(i, j)| Some((i, (*j)?))) {
        println!("{:>9}  {}  =  {}", fmt::size(files[i].size), files[i].name, files[j].name);
        n += 1;
        size += files[i].size;
    }
    println!("{n} copies, {}, among {} files; {unsure} more couldn't be compared", fmt::size(size), files.len());
    Ok(())
}

/// Compares files already on disk, found by name and size, with the checksums
/// in the link. Nothing is downloaded and no file is changed.
pub fn verify(text: &str, dir: &Path) -> Result<(), String> {
    let mut on_disk: HashMap<(String, u64), PathBuf> = HashMap::new();
    for e in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        if let Ok(m) = e.metadata() {
            on_disk.insert((e.file_name().to_string_lossy().into_owned(), m.len()), e.path());
        }
    }
    let (mut good, mut bad) = (0, 0);
    for f in list(text)?.iter().flat_map(|l| &l.files) {
        let Some(path) = on_disk.get(&(crate::engine::store::safe_name(&f.name), f.size)) else { continue };
        let mac = std::fs::File::open(path).and_then(|d| crypto::file_mac(&d, f.size, &f.key, &AtomicBool::new(false), &|_| {}));
        if matches!(mac, Ok(Some(m)) if m == f.key.mac) {
            good += 1;
        } else {
            bad += 1;
            println!("DAMAGED  {}", path.display());
        }
    }
    println!("{good} files match, {bad} damaged");
    if bad > 0 { Err("some files are damaged".into()) } else { Ok(()) }
}

pub fn get(args: &[String]) -> Result<(), String> {
    let (mut text, mut to, mut only, mut secs) = (String::new(), std::env::current_dir().unwrap_or_default(), None, None);
    let (mut proxies, mut limit) = (false, 0u64);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--to" => to = std::path::absolute(value()?).map_err(|e| e.to_string())?,
            "--only" => only = Some(value()?.to_lowercase()),
            "--proxies" => proxies = true,
            "--limit" => limit = value()?.parse::<u64>().map_err(|_| "--limit takes a number")? * 1024,
            "--for" => secs = Some(value()?.parse::<u64>().map_err(|_| "--for takes seconds")?),
            _ => text = a.clone(),
        }
    }
    let listings = list(&text)?;
    // Its own queue next to the files, apart from the window's.
    let store = Store::open(to.join(".demuse")).map_err(|e| e.to_string())?;
    if let Some(p) = std::fs::read(Store::default_dir().join("proxies.json")).ok().filter(|_| store.read("proxies.json").is_none()) {
        let _ = store.write("proxies.json", &p);
    }
    let eng = Engine::start_with(store.clone(), Api::default(), crate::engine::default_sources(), |s| {
        s.proxy_mode = if proxies { ProxyMode::Always } else { ProxyMode::Auto };
        s.limit = limit;
        s.paused = false;
    })
    .map_err(|e| e.to_string())?;
    for l in &listings {
        let want: Vec<_> = l
            .files
            .iter()
            .filter(|f| only.as_ref().is_none_or(|o| f.name.to_lowercase().contains(o)) && !Engine::already_have(l, f, &to))
            .cloned()
            .collect();
        eng.add(l, &want, &to);
    }
    let began = std::time::Instant::now();
    let result = loop {
        std::thread::sleep(Duration::from_millis(500));
        let v = eng.view();
        let (done, size, n) = totals(&v.rows);
        let count = |s| n.get(&s).copied().unwrap_or(0);
        let route = match v.route {
            RouteView::Direct => "direct".into(),
            RouteView::Both | RouteView::Proxies { .. } | RouteView::Limited { .. } => {
                let good = v.proxies.iter().filter(|p| p.state == crate::engine::pool::State::Good).count();
                format!("{good} proxies, tested {}/{}", v.finder.tested, v.finder.total)
            }
            RouteView::Offline => "offline".into(),
            RouteView::Idle => "idle".into(),
        };
        print!("\r\x1b[K{} of {}  {}  {}/{} files  {} connections, {route}", fmt::size(done), fmt::size(size), fmt::speed(v.speed), count(Status::Done), v.rows.len(), v.conns);
        let _ = std::io::stdout().flush();
        if count(Status::Done) + count(Status::Failed) == v.rows.len() {
            println!();
            for r in v.rows.iter().filter(|r| r.status == Status::Failed) {
                println!("failed: {}: {}", r.name, r.error.as_deref().unwrap_or(""));
            }
            break if count(Status::Failed) > 0 { Err("some files failed".into()) } else { Ok(()) };
        }
        if secs.is_some_and(|s| began.elapsed().as_secs() >= s) {
            println!("\nstopped; run the same command to continue");
            break Ok(());
        }
    };
    eng.shutdown();
    if result.is_ok() && eng.view().rows.iter().all(|r| r.status == Status::Done) {
        let _ = std::fs::remove_dir_all(&store.dir);
    }
    result
}
