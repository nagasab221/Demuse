use super::{Local, Place};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::net::TcpStream;
use std::ops::{Deref, DerefMut};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

/// Reading and writing at a place in a file, whatever else happens to it.
pub use std::os::unix::fs::FileExt;

/// What the place for deleted files is called here.
pub const TRASH: &str = "the trash";
pub const TO_TRASH: &str = "Move to trash";
/// What gets the programs that videos need, on this system.
pub fn install() -> &'static str {
    static HERE: OnceLock<&str> = OnceLock::new();
    HERE.get_or_init(|| install_on(&fs::read_to_string("/etc/os-release").unwrap_or_default()))
}

/// The same by what a system says about itself. Only Arch keeps all of it up to
/// date: elsewhere yt-dlp is often too old to work and deno isn't there at all,
/// so that they come from yt-dlp's own packages.
fn install_on(about: &str) -> &'static str {
    let said = |key: &str| about.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=')).unwrap_or("").trim_matches(['"', '\'']);
    // Its own name, then those that it's made from.
    for name in said("ID").split_whitespace().chain(said("ID_LIKE").split_whitespace()) {
        match name {
            "arch" => return "sudo pacman -S --needed yt-dlp ffmpeg deno python-curl_cffi",
            "debian" | "ubuntu" => return "sudo apt install -y ffmpeg pipx && pipx install 'yt-dlp[default,curl-cffi,deno]'",
            // By its file, as it may be there from another source already.
            "fedora" => return "sudo dnf install -y /usr/bin/ffmpeg pipx && pipx install 'yt-dlp[default,curl-cffi,deno]'",
            _ => {}
        }
    }
    "pipx install 'yt-dlp[default,curl-cffi,deno]'"
}

/// Programs that are installed for one user only are in here, but not every
/// desktop looks there, or only after the next login. Has to be called before
/// there are threads.
pub fn own_programs() {
    let Some(dir) = home().map(|h| h.join(".local/bin")) else { return };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut all: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if !all.contains(&dir) {
        all.push(dir);
        if let Ok(p) = std::env::join_paths(all) {
            std::env::set_var("PATH", p);
        }
    }
}

/// The OpenSSL that's built into the package looks for certificates where the
/// system has them that it was built on. Others have them elsewhere. Has to be
/// called before there are threads.
pub fn certificates() {
    if option_env!("DEMUSE_STATIC_SSL").is_none() || std::env::var_os("SSL_CERT_FILE").is_some() {
        return;
    }
    let known = ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/cert.pem", "/etc/ssl/ca-bundle.pem"];
    if let Some(f) = known.iter().find(|f| Path::new(f).is_file()) {
        std::env::set_var("SSL_CERT_FILE", f);
    }
}

// ── Places ───────────────────────────────────────────────────────────────────

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub(super) fn known(_: Place) -> Option<PathBuf> {
    None
}

/// Where programs keep their data for this user.
pub fn data() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home().unwrap_or_default().join(".local/share"))
}

/// Where a file that's only needed for a moment is nobody else's: in memory.
pub fn private_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir())
}

/// Programs that came with Demuse: none, as the system has them.
pub fn own_tools() -> Option<PathBuf> {
    None
}

/// Whether a text begins like a whole path.
pub fn is_path(s: &str) -> bool {
    s.starts_with('/')
}

/// The path in a file:// link.
pub fn from_link(rest: &str) -> String {
    rest.into()
}

/// A path from the top on, for something that's there.
pub fn whole(p: &Path) -> Option<PathBuf> {
    p.canonicalize().ok()
}

/// A path the way people write it.
pub fn shown(p: &Path) -> String {
    match home().and_then(|h| p.strip_prefix(h).ok().map(|r| r.display().to_string())) {
        Some(r) if r.is_empty() => "~".into(),
        Some(r) => format!("~/{r}"),
        None => p.display().to_string(),
    }
}

// ── Files ────────────────────────────────────────────────────────────────────

/// For a new file that only this user may read.
pub fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    o.mode(0o600)
}

/// Keeps a folder to this user.
pub fn lock_up(dir: &Path) {
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
}

/// Makes sure that a folder can be moved and removed.
pub fn unlock(dir: &Path) -> io::Result<()> {
    let mode = fs::metadata(dir)?.permissions().mode();
    if mode & 0o700 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700))?;
    }
    Ok(())
}

/// Lets a file be written anywhere without what's before it: always so here.
pub fn loose(_: &File) {}

/// Moves a file or folder, in place of a file that's there already.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Whether nothing of a file is on the disk.
pub fn unwritten(p: &Path) -> bool {
    fs::metadata(p).map_or(true, |m| m.blocks() == 0)
}

/// Waits until everything in a folder is really written.
pub fn settle(dir: &Path) -> io::Result<()> {
    let f = File::open(dir)?;
    // Only takes the open folder's number.
    if unsafe { libc::syncfs(f.as_raw_fd()) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub fn free_space(dir: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

/// Which drive something is on, or would be.
pub fn drive(p: &Path) -> Option<u64> {
    p.ancestors().find_map(|a| fs::metadata(a).ok()).map(|m| m.dev())
}

// ── Time ─────────────────────────────────────────────────────────────────────

pub fn local(unix: u64) -> Option<Local> {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    let at = unix as libc::time_t;
    (!unsafe { libc::localtime_r(&at, &mut t) }.is_null()).then(|| Local::of(&t))
}

// ── Connections ──────────────────────────────────────────────────────────────

/// Sets how much the system takes in before anyone asks for it.
pub fn take_in(s: &TcpStream, most: i32) {
    unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, (&raw const most).cast(), size_of::<libc::c_int>() as u32) };
}

/// How much has arrived that nobody has read yet.
pub fn arrived(s: &TcpStream) -> usize {
    let mut n: libc::c_int = 0;
    unsafe { libc::ioctl(s.as_raw_fd(), libc::FIONREAD, &mut n) };
    n.max(0) as usize
}

pub mod dial {
    //! Many connections at once, begun without waiting for any.
    use std::net::SocketAddr;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    pub struct Call(OwnedFd);

    /// Starts connecting without waiting for the result.
    pub fn begin(addr: SocketAddr) -> Option<Call> {
        let SocketAddr::V4(v4) = addr else { return None };
        unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0);
            if fd < 0 {
                return None;
            }
            let fd = OwnedFd::from_raw_fd(fd);
            let sa = libc::sockaddr_in {
                sin_family: libc::AF_INET as libc::sa_family_t,
                sin_port: v4.port().to_be(),
                sin_addr: libc::in_addr { s_addr: u32::from(*v4.ip()).to_be() },
                sin_zero: [0; 8],
            };
            let r = libc::connect(fd.as_raw_fd(), (&raw const sa).cast(), size_of::<libc::sockaddr_in>() as libc::socklen_t);
            (r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINPROGRESS)).then_some(Call(fd))
        }
    }

    /// Waits for a moment; says of each whether there's an answer.
    pub fn poll<'a>(all: impl Iterator<Item = &'a Call>, ms: i32) -> Vec<bool> {
        let mut polls: Vec<_> = all.map(|c| libc::pollfd { fd: c.0.as_raw_fd(), events: libc::POLLOUT, revents: 0 }).collect();
        unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, ms) };
        polls.iter().map(|p| p.revents != 0).collect()
    }

    /// Whether the answer was yes.
    pub fn connected(c: &Call) -> bool {
        let mut err: libc::c_int = 0;
        let mut len = size_of::<libc::c_int>() as libc::socklen_t;
        let r = unsafe { libc::getsockopt(c.0.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut err).cast(), &mut len) };
        r == 0 && err == 0
    }

    /// Lets this process hold more than the usual 1024 connections and files.
    pub fn raise_limit() {
        unsafe {
            let mut l: libc::rlimit = std::mem::zeroed();
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 {
                l.rlim_cur = l.rlim_max.min(8192);
                libc::setrlimit(libc::RLIMIT_NOFILE, &l);
            }
        }
    }
}

// ── Programs ─────────────────────────────────────────────────────────────────

/// A program that ends with Demuse, together with what it starts.
pub struct Proc(Child);

impl Deref for Proc {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}
impl DerefMut for Proc {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

pub fn spawn(c: &mut Command) -> io::Result<Proc> {
    c.process_group(0);
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    c.spawn().map(Proc)
}

impl Proc {
    fn signal(&self, sig: i32) {
        unsafe { libc::kill(-(self.0.id() as i32), sig) };
    }

    /// Asks it to stop.
    pub fn stop(&self) {
        self.signal(libc::SIGINT);
    }

    /// Ends it, and everything it started.
    pub fn end(&self) {
        self.signal(libc::SIGKILL);
    }

    /// Has it let everything else go first.
    pub fn humble(&self) {
        unsafe { libc::setpriority(libc::PRIO_PGRP, self.0.id(), 10) };
    }

    /// How much it has written so far.
    pub fn written(&self) -> Option<u64> {
        fs::read_to_string(format!("/proc/{}/io", self.0.id())).ok()?.lines().find_map(|l| l.strip_prefix("wchar: ")?.parse().ok())
    }
}

/// Keeps a program that's only asked something from showing a window.
pub fn quiet(c: &mut Command) -> &mut Command {
    c
}

/// Starts a program that lives on without this one.
pub fn apart(c: &mut Command) -> io::Result<()> {
    c.process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ())
}

/// Becomes another program. Only returns if that didn't work.
pub fn start_again(c: &mut Command) -> io::Result<()> {
    Err(c.exec())
}

/// Opens a file or folder with whatever the desktop uses for it.
pub fn open(path: &Path) {
    let run = Command::new("xdg-open").arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    if let Ok(mut c) = run {
        std::thread::spawn(move || _ = c.wait());
    }
}

/// Opens the folder that these files are in, with them highlighted. They have to
/// be in the same one.
pub fn show(files: Vec<PathBuf>) {
    std::thread::spawn(move || {
        // What file managers have agreed on for this. An argument can't be endless.
        let mut list = String::from("array:string:");
        for f in &files {
            let link = link_to(f);
            if list.len() + link.len() > 100_000 {
                break;
            }
            if !list.ends_with(':') {
                list.push(',');
            }
            list.push_str(&link);
        }
        let shown = Command::new("dbus-send")
            .args(["--session", "--print-reply", "--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems", &list, "string:"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !shown.is_ok_and(|s| s.success()) {
            if let Some(dir) = files.first().and_then(|f| f.parent()) {
                open(dir);
            }
        }
    });
}

/// A file:// link, without the commas that dbus-send would split it at.
fn link_to(p: &Path) -> String {
    let mut s = String::from("file://");
    for b in p.as_os_str().as_bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => s.push(*b as char),
            b => s.push_str(&format!("%{b:02X}")),
        }
    }
    s
}

/// Runs what the user typed, as a terminal would.
pub fn shell(line: &str) -> Command {
    let mut c = Command::new("sh");
    c.args(["-c", line]).process_group(0);
    c
}

/// The browser that opens links, by any of its names.
pub fn usual_browser() -> String {
    let all = home().and_then(|h| fs::read_to_string(h.join(".config/mimeapps.list")).ok()).unwrap_or_default();
    all.lines().find_map(|l| l.strip_prefix("x-scheme-handler/https=")).unwrap_or("").to_lowercase()
}

/// The system's fonts for scripts that Demuse's own don't have, and which font
/// of the file it is.
pub fn fonts() -> Vec<(PathBuf, u32)> {
    let want = ["Noto Sans Arabic,sans:lang=ar", "Noto Sans Hebrew,sans:lang=he", "Noto Sans CJK JP,sans:lang=ja", "Noto Sans CJK SC,sans:lang=zh-cn", "Noto Sans CJK KR,sans:lang=ko", "Noto Sans Devanagari,sans:lang=hi", "Noto Sans Thai,sans:lang=th", "Noto Sans Bengali,sans:lang=bn"];
    let asked: Vec<_> = want.iter().map(|w| Command::new("fc-match").args(["-f", "%{file}\n%{index}", w]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()).collect();
    asked.into_iter().flatten().filter_map(|c| {
        let o = c.wait_with_output().ok()?;
        let s = String::from_utf8_lossy(&o.stdout).into_owned();
        let (file, index) = s.split_once('\n')?;
        // The upper half says which variant of a variable font it is.
        Some((file.into(), index.trim().parse::<u32>().unwrap_or(0) & 0xffff))
    }).collect()
}

// ── One Demuse at a time ─────────────────────────────────────────────────────

use std::os::unix::net::{UnixListener, UnixStream};

/// Where later starts of Demuse leave their message for the first one.
pub struct Door(Option<UnixListener>);

impl Door {
    /// Takes the place of the only instance, or passes `message` to the one
    /// that has it and returns `None`.
    pub fn claim(tag: &str, message: &str) -> Option<Door> {
        use std::io::Write;
        let path = private_dir().unwrap_or_else(std::env::temp_dir).join(format!("demuse{tag}.sock"));
        if let Ok(mut s) = UnixStream::connect(&path) {
            let _ = s.write_all(message.as_bytes());
            return None;
        }
        let _ = fs::remove_file(&path); // left behind by a crash
        Some(Door(UnixListener::bind(path).ok()))
    }

    /// Passes `message` to the only instance, if there's one.
    pub fn tell(tag: &str, message: &str) -> bool {
        use std::io::Write;
        let path = private_dir().unwrap_or_else(std::env::temp_dir).join(format!("demuse{tag}.sock"));
        UnixStream::connect(path).and_then(|mut s| s.write_all(message.as_bytes())).is_ok()
    }

    /// Waits for the next message; `None` if there won't be any.
    pub fn next(&mut self) -> Option<String> {
        use std::io::Read;
        let (mut s, _) = self.0.as_ref()?.accept().ok()?;
        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(1)));
        let mut text = String::new();
        let _ = (&mut s).take(64 * 1024).read_to_string(&mut text);
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_for_videos_fits_the_system() {
        let arch = "NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n";
        let mint = "NAME=\"Linux Mint\"\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\n";
        assert!(install_on(arch).starts_with("sudo pacman "));
        assert!(install_on("ID=arch").starts_with("sudo pacman "));
        assert!(install_on(mint).starts_with("sudo apt "));
        assert!(install_on("PRETTY_NAME=\"Debian\"\nVERSION_ID=\"13\"\nID=debian\n").starts_with("sudo apt "));
        assert!(install_on("ID='fedora'").starts_with("sudo dnf "));
        assert!(install_on("ID=nixos").starts_with("pipx "));
        assert!(install_on("").starts_with("pipx "));
    }

    #[test]
    fn links_to_files_are_whole() {
        assert_eq!(link_to(Path::new("/home/a/b, c%/\u{fc} #1.mp4")), "file:///home/a/b%2C%20c%25/%C3%BC%20%231.mp4");
    }
}
