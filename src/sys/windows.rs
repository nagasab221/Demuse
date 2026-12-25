use super::{Local, Place};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::net::TcpStream;
use std::ops::{Deref, DerefMut};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, AsRawSocket, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Networking::WinSock as ws;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY, SW_SHOWNORMAL};

/// What the place for deleted files is called here.
pub const TRASH: &str = "the Recycle Bin";
pub const TO_TRASH: &str = "Move to Recycle Bin";
/// What gets the programs that videos need.
pub fn install() -> &'static str {
    "winget install yt-dlp.yt-dlp"
}

/// Text the way Windows takes it.
pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// A path that every function of Windows understands.
fn wide_path(p: &Path) -> Vec<u16> {
    wide(p).into_iter().map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c }).collect()
}

fn from_wide(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|c| *c == 0).unwrap_or(w.len())])
}

fn check(ok: i32) -> io::Result<()> {
    if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

// ── Places ───────────────────────────────────────────────────────────────────

pub fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

fn folder(id: &GUID) -> Option<PathBuf> {
    let mut p = null_mut();
    unsafe {
        let r = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as u32, null_mut(), &mut p);
        let out = (r == 0 && !p.is_null()).then(|| {
            let n = (0..).take_while(|i| *p.add(*i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, n)))
        });
        CoTaskMemFree(p.cast());
        out
    }
}

pub(super) fn known(p: Place) -> Option<PathBuf> {
    folder(match p {
        Place::Downloads => &FOLDERID_Downloads,
        Place::Videos => &FOLDERID_Videos,
        Place::Music => &FOLDERID_Music,
        Place::Pictures => &FOLDERID_Pictures,
        Place::Documents => &FOLDERID_Documents,
        Place::Desktop => &FOLDERID_Desktop,
    })
}

/// Where programs keep their data for this user.
pub fn data() -> PathBuf {
    folder(&FOLDERID_LocalAppData).or_else(|| std::env::var_os("LOCALAPPDATA").map(Into::into)).unwrap_or_else(|| home().unwrap_or_default().join("AppData\\Local"))
}

/// Where a file that's only needed for a moment is nobody else's.
pub fn private_dir() -> Option<PathBuf> {
    None
}

/// The programs that came with Demuse.
pub fn own_tools() -> Option<PathBuf> {
    static AT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    AT.get_or_init(|| std::env::current_exe().ok()?.parent().map(|d| d.join("tools")).filter(|d| d.is_dir())).clone()
}

/// Whether a text begins like a whole path.
pub fn is_path(s: &str) -> bool {
    let b = s.as_bytes();
    s.starts_with("\\\\") || b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

/// The path in a file:// link, which has a slash before the drive.
pub fn from_link(rest: &str) -> String {
    match rest.strip_prefix('/') {
        Some(r) if is_path(r) => r.replace('/', "\\"),
        _ => format!("\\\\{}", rest.trim_start_matches('/').replace('/', "\\")),
    }
}

/// A path from the top on, for something that's there.
pub fn whole(p: &Path) -> Option<PathBuf> {
    std::path::absolute(p).ok().filter(|p| p.exists())
}

/// A path the way people write it.
pub fn shown(p: &Path) -> String {
    p.display().to_string().replace('/', "\\")
}

// ── Files ────────────────────────────────────────────────────────────────────

/// Reading and writing at a place in a file, whatever else happens to it.
pub trait FileExt {
    fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize>;
    fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize>;

    fn read_exact_at(&self, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
        while !buf.is_empty() {
            match self.read_at(buf, at) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => (buf, at) = (&mut buf[n..], at + n as u64),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn write_all_at(&self, mut buf: &[u8], mut at: u64) -> io::Result<()> {
        while !buf.is_empty() {
            match self.write_at(buf, at) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => (buf, at) = (&buf[n..], at + n as u64),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

impl FileExt for File {
    fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_read(self, buf, at)
    }
    fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_write(self, buf, at)
    }
}

/// For a new file that only this user may read, as everything in the user's
/// own folder is.
pub fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    o
}

pub fn lock_up(_: &Path) {}

/// Makes sure that a folder can be moved and removed.
pub fn unlock(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Lets a file be written anywhere without what's before it. Windows would
/// first fill all of that with zeros, which takes minutes for a large one.
pub fn loose(f: &File) {
    let mut n = 0;
    unsafe { DeviceIoControl(f.as_raw_handle(), FSCTL_SET_SPARSE, null(), 0, null_mut(), 0, &mut n, null_mut()) };
}

/// Moves a file or folder, in place of a file that's there already. Virus
/// scanners hold on to new files for a moment, so it's tried more than once.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut wait = 10;
    loop {
        match fs::rename(from, to) {
            Err(e) if wait < 1500 && matches!(e.raw_os_error().map(|n| n as u32), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)) => {
                std::thread::sleep(Duration::from_millis(wait));
                wait *= 2;
            }
            r => return r,
        }
    }
}

/// Whether nothing of a file is on the disk.
pub fn unwritten(p: &Path) -> bool {
    let mut high = 0;
    let low = unsafe { GetCompressedFileSizeW(wide_path(p).as_ptr(), &mut high) };
    if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != NO_ERROR {
        return !p.is_file();
    }
    low == 0 && high == 0
}

/// Waits until everything in a folder is really written.
pub fn settle(dir: &Path) -> io::Result<()> {
    for f in fs::read_dir(dir)?.flatten() {
        let kind = f.file_type()?;
        if kind.is_dir() {
            settle(&f.path())?;
        } else if kind.is_file() {
            match OpenOptions::new().write(true).open(f.path()) {
                Ok(f) => f.sync_all()?,
                // Can't be written to, so not flushed either.
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

pub fn free_space(dir: &Path) -> Option<u64> {
    let mut free = 0u64;
    let mut d = wide_path(dir);
    // Shares want it at the end, and nobody else minds.
    d.pop();
    if d.last() != Some(&(b'\\' as u16)) {
        d.push(b'\\' as u16);
    }
    d.push(0);
    (unsafe { GetDiskFreeSpaceExW(d.as_ptr(), &mut free, null_mut(), null_mut()) } != 0).then_some(free)
}

/// Which drive something is on, or would be.
pub fn drive(p: &Path) -> Option<u64> {
    let mut b = [0u16; 512];
    let ok = unsafe { GetVolumePathNameW(wide_path(p).as_ptr(), b.as_mut_ptr(), b.len() as u32) };
    (ok != 0).then(|| from_wide(&b).to_lowercase().bytes().fold(5381u64, |h, b| h.wrapping_mul(33) ^ b as u64))
}

/// Moves a file or folder to the Recycle Bin. Where there's none, Windows asks
/// before it deletes for good.
pub fn recycle(p: &Path) -> io::Result<()> {
    fs::symlink_metadata(p)?;
    let mut from = wide_path(&std::path::absolute(p)?);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: null_mut(),
        lpszProgressTitle: null(),
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    match r {
        _ if fs::symlink_metadata(p).is_err() => Ok(()),
        0 if op.fAnyOperationsAborted != 0 => Err(io::Error::other("it was cancelled")),
        0x20 | 5 => Err(io::Error::other("another program is using it")),
        _ => Err(io::Error::other("Windows can't move it there")),
    }
}

// ── Time ─────────────────────────────────────────────────────────────────────

pub fn local(unix: u64) -> Option<Local> {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    let at = unix as libc::time_t;
    (unsafe { libc::localtime_s(&mut t, &at) } == 0).then(|| Local::of(&t))
}

// ── Connections ──────────────────────────────────────────────────────────────

/// Sets how much the system takes in before anyone asks for it.
pub fn take_in(s: &TcpStream, most: i32) {
    unsafe { ws::setsockopt(s.as_raw_socket() as ws::SOCKET, ws::SOL_SOCKET, ws::SO_RCVBUF, (&raw const most).cast(), 4) };
}

/// How much has arrived that nobody has read yet.
pub fn arrived(s: &TcpStream) -> usize {
    let mut n = 0u32;
    unsafe { ws::ioctlsocket(s.as_raw_socket() as ws::SOCKET, ws::FIONREAD, &mut n) };
    n as usize
}

pub mod dial {
    //! Many connections at once, begun without waiting for any.
    use std::net::SocketAddr;
    use windows_sys::Win32::Networking::WinSock::*;

    pub struct Call(SOCKET);

    impl Drop for Call {
        fn drop(&mut self) {
            unsafe { closesocket(self.0) };
        }
    }

    /// Starts connecting without waiting for the result.
    pub fn begin(addr: SocketAddr) -> Option<Call> {
        static READY: std::sync::Once = std::sync::Once::new();
        READY.call_once(|| {
            let mut d: WSADATA = unsafe { std::mem::zeroed() };
            unsafe { WSAStartup(0x202, &mut d) };
        });
        let SocketAddr::V4(v4) = addr else { return None };
        unsafe {
            let s = WSASocketW(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP, std::ptr::null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
            if s == INVALID_SOCKET {
                return None;
            }
            let c = Call(s);
            let mut on = 1u32;
            if ioctlsocket(s, FIONBIO, &mut on) != 0 {
                return None;
            }
            let mut sa: SOCKADDR_IN = std::mem::zeroed();
            sa.sin_family = AF_INET;
            sa.sin_port = v4.port().to_be();
            sa.sin_addr.S_un.S_addr = u32::from(*v4.ip()).to_be();
            let r = connect(s, (&raw const sa).cast(), size_of::<SOCKADDR_IN>() as i32);
            (r == 0 || WSAGetLastError() == WSAEWOULDBLOCK).then_some(c)
        }
    }

    /// Waits for a moment; says of each whether there's an answer.
    pub fn poll<'a>(all: impl Iterator<Item = &'a Call>, ms: i32) -> Vec<bool> {
        let mut polls: Vec<_> = all.map(|c| WSAPOLLFD { fd: c.0, events: POLLOUT, revents: 0 }).collect();
        if polls.is_empty() {
            return vec![];
        }
        unsafe { WSAPoll(polls.as_mut_ptr(), polls.len() as u32, ms) };
        polls.iter().map(|p| p.revents != 0).collect()
    }

    /// Whether the answer was yes.
    pub fn connected(c: &Call) -> bool {
        let (mut err, mut len) = (0i32, 4i32);
        let r = unsafe { getsockopt(c.0, SOL_SOCKET, SO_ERROR, (&raw mut err).cast(), &mut len) };
        // A refused one may not say so here, but it has nobody at its end.
        let mut to: SOCKADDR_IN = unsafe { std::mem::zeroed() };
        let mut n = size_of::<SOCKADDR_IN>() as i32;
        r == 0 && err == 0 && unsafe { getpeername(c.0, (&raw mut to).cast(), &mut n) } == 0
    }

    pub fn raise_limit() {}
}

// ── Programs ─────────────────────────────────────────────────────────────────

/// A program that ends with Demuse, together with what it starts.
pub struct Proc {
    child: Child,
    /// Windows ends everything in it once this is closed.
    job: Option<OwnedHandle>,
}

impl Deref for Proc {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.child
    }
}
impl DerefMut for Proc {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

pub fn spawn(c: &mut Command) -> io::Result<Proc> {
    let child = quiet(c).spawn()?;
    let job = unsafe {
        let j = CreateJobObjectW(null(), null());
        (!j.is_null()).then(|| {
            let j = OwnedHandle::from_raw_handle(j);
            let mut l: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(j.as_raw_handle(), JobObjectExtendedLimitInformation, (&raw const l).cast(), size_of_val(&l) as u32);
            AssignProcessToJobObject(j.as_raw_handle(), child.as_raw_handle());
            j
        })
    };
    Ok(Proc { child, job })
}

impl Proc {
    fn others(&self) -> Vec<u32> {
        #[repr(C)]
        struct List {
            head: JOBOBJECT_BASIC_PROCESS_ID_LIST,
            more: [usize; 63],
        }
        let Some(j) = &self.job else { return vec![] };
        unsafe {
            let mut l: List = std::mem::zeroed();
            if QueryInformationJobObject(j.as_raw_handle(), JobObjectBasicProcessIdList, (&raw mut l).cast(), size_of::<List>() as u32, null_mut()) == 0 {
                return vec![];
            }
            let ids = std::slice::from_raw_parts((&raw const l.head.ProcessIdList).cast::<usize>(), (l.head.NumberOfProcessIdsInList as usize).min(64));
            ids.iter().map(|i| *i as u32).filter(|i| *i != self.child.id()).collect()
        }
    }

    /// Asks it to stop. What it started ends first: yt-dlp only cleans up
    /// after itself once the part that does the work is gone.
    pub fn stop(&self) {
        let others = self.others();
        for id in &others {
            unsafe {
                let p = OpenProcess(PROCESS_TERMINATE, 0, *id);
                if !p.is_null() {
                    TerminateProcess(p, 1);
                    CloseHandle(p);
                }
            }
        }
        if others.is_empty() {
            self.end();
        }
    }

    /// Ends it, and everything it started.
    pub fn end(&self) {
        unsafe {
            match &self.job {
                Some(j) => TerminateJobObject(j.as_raw_handle(), 1),
                None => TerminateProcess(self.child.as_raw_handle(), 1),
            }
        };
    }

    /// Has it let everything else go first.
    pub fn humble(&self) {
        unsafe { SetPriorityClass(self.child.as_raw_handle(), BELOW_NORMAL_PRIORITY_CLASS) };
    }

    /// How much it has written so far.
    pub fn written(&self) -> Option<u64> {
        let mut n: IO_COUNTERS = unsafe { std::mem::zeroed() };
        (unsafe { GetProcessIoCounters(self.child.as_raw_handle(), &mut n) } != 0).then_some(n.WriteTransferCount)
    }
}

/// Keeps a program that's only asked something from showing a window.
pub fn quiet(c: &mut Command) -> &mut Command {
    c.creation_flags(CREATE_NO_WINDOW)
}

/// Starts a program that lives on without this one. Firefox ends all that its
/// helpers started, unless they say otherwise.
pub fn apart(c: &mut Command) -> io::Result<()> {
    use windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    if c.creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB).spawn().is_ok() {
        return Ok(());
    }
    c.creation_flags(CREATE_NO_WINDOW).spawn().map(|_| ())
}

/// Whom a program that was started by [`start_again`] has to wait for.
const AFTER: &str = "DEMUSE_AFTER";

/// Starts a program that begins once this one has ended.
pub fn start_again(c: &mut Command) -> io::Result<()> {
    apart(c.env(AFTER, std::process::id().to_string()))
}

/// Waits for the one that was there before. Has to be called before there are
/// threads.
pub fn wait_for_last() {
    let Some(id) = std::env::var(AFTER).ok().and_then(|v| v.parse().ok()) else { return };
    std::env::remove_var(AFTER);
    unsafe {
        let p = OpenProcess(PROCESS_SYNCHRONIZE, 0, id);
        if !p.is_null() {
            WaitForSingleObject(p, 30_000);
            CloseHandle(p);
        }
    }
}

fn execute(what: &Path, with: Option<&str>) -> bool {
    let (what, with) = (wide_path(what), with.map(wide));
    let r = unsafe { ShellExecuteW(null_mut(), null(), what.as_ptr(), with.as_ref().map_or(null(), |w| w.as_ptr()), null(), SW_SHOWNORMAL) };
    r as usize > 32
}

/// Opens a file or folder with whatever Windows uses for it.
pub fn open(path: &Path) {
    let p = path.to_path_buf();
    // Takes a while when a program starts for it.
    std::thread::spawn(move || execute(&p, None));
}

/// Opens the folder that these files are in, with them highlighted. They have to
/// be in the same one.
pub fn show(files: Vec<PathBuf>) {
    std::thread::spawn(move || {
        let Some(dir) = files.first().and_then(|f| f.parent()) else { return };
        if !highlight(dir, &files) {
            execute(dir, None);
        }
    });
}

fn highlight(dir: &Path, files: &[PathBuf]) -> bool {
    // Windows has names of its own for what's in folders.
    let named = |p: &Path| Some(unsafe { ILCreateFromPathW(wide_path(p).as_ptr()) }).filter(|i| !i.is_null());
    unsafe {
        let com = CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) >= 0;
        let whole: Vec<_> = files.iter().filter_map(|f| named(f)).collect();
        let names: Vec<_> = whole.iter().map(|i| ILFindLastID(*i).cast_const()).collect();
        let at = named(dir);
        // Without any names, it would highlight the folder in the one around it.
        let ok = !names.is_empty() && at.is_some_and(|at| SHOpenFolderAndSelectItems(at, names.len() as u32, names.as_ptr(), 0) >= 0);
        whole.into_iter().chain(at).for_each(|i| ILFree(i));
        if com {
            CoUninitialize();
        }
        ok
    }
}

/// Opens a page of Windows' own settings.
pub fn open_settings(page: &str) -> bool {
    let page = wide(page);
    unsafe { ShellExecuteW(null_mut(), null(), page.as_ptr(), null(), null(), SW_SHOWNORMAL) as usize > 32 }
}

/// The program that's set for a kind of file, such as ".mkv".
fn set_for(ending: &str, what: ASSOCSTR) -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    let r = unsafe { AssocQueryStringW(ASSOCF_NOTRUNCATE as ASSOCF, what, wide(ending).as_ptr(), null(), b.as_mut_ptr(), &mut n) };
    (r == 0).then(|| from_wide(&b)).filter(|s| !s.is_empty())
}

/// What handles a kind of file or link, by its name in the registry.
pub fn handler(of: &str) -> Option<String> {
    set_for(of, ASSOCSTR_PROGID)
}

/// Plays a link. The program that's set for this kind of file gets it if it
/// can play links, or else one that can.
pub fn play(link: &str, ending: &str) -> bool {
    const KNOWN: [&str; 10] = ["vlc.exe", "mpv.exe", "mpvnet.exe", "mpc-hc64.exe", "mpc-hc.exe", "mpc-be64.exe", "potplayermini64.exe", "smplayer.exe", "kmplayer64.exe", "wmplayer.exe"];
    let set = set_for(&format!(".{ending}"), ASSOCSTR_EXECUTABLE).map(PathBuf::from).filter(|p| p.file_name().is_some_and(|n| KNOWN.contains(&n.to_string_lossy().to_lowercase().as_str())));
    let below = |v: &str, p: &str| std::env::var_os(v).map(|d| Path::new(&d).join(p));
    let rest = [
        below("ProgramFiles", "VideoLAN\\VLC\\vlc.exe"),
        below("ProgramFiles(x86)", "VideoLAN\\VLC\\vlc.exe"),
        super::program(&["mpv", "vlc"]),
        below("ProgramFiles", "MPC-HC\\mpc-hc64.exe"),
        below("ProgramFiles", "DAUM\\PotPlayer\\PotPlayerMini64.exe"),
        below("ProgramFiles", "Windows Media Player\\wmplayer.exe"),
    ];
    set.into_iter().chain(rest.into_iter().flatten()).filter(|p| p.is_file()).any(|p| Command::new(p).arg(link).spawn().is_ok())
}

/// Runs what the user typed, as a terminal would.
pub fn shell(line: &str) -> Command {
    let mut c = Command::new("cmd");
    // As it is: quoting it once more would change it.
    c.raw_arg("/D /S /C \"").raw_arg(line).raw_arg("\"").creation_flags(CREATE_NO_WINDOW);
    c
}

/// The browser that opens links, by any of its names.
pub fn usual_browser() -> String {
    reg::text(HKEY_CURRENT_USER, "Software\\Microsoft\\Windows\\Shell\\Associations\\UrlAssociations\\https\\UserChoice", "ProgId").unwrap_or_default().to_lowercase()
}

/// The system's fonts for scripts that Demuse's own don't have, and which font
/// of the file it is.
pub fn fonts() -> Vec<(PathBuf, u32)> {
    let at = folder(&FOLDERID_Fonts).unwrap_or("C:\\Windows\\Fonts".into());
    // Arabic and Hebrew, Japanese, Chinese, Korean, Hindi and Bengali, Thai.
    let want = [&["segoeui.ttf", "arial.ttf"][..], &["YuGothR.ttc", "msgothic.ttc", "meiryo.ttc"], &["msyh.ttc", "simsun.ttc"], &["malgun.ttf"], &["Nirmala.ttc", "Nirmala.ttf"], &["LeelawUI.ttf", "tahoma.ttf"]];
    want.iter().filter_map(|w| w.iter().map(|f| at.join(f)).find(|f| f.is_file())).map(|f| (f, 0)).collect()
}

/// Says why there's no window.
pub fn alert(why: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let hint = if why.to_lowercase().contains("opengl") || why.contains("glutin") { "\n\nThe driver of the graphics card is missing or too old." } else { "" };
    unsafe { MessageBoxW(null_mut(), wide(format!("Demuse can't open: {why}{hint}")).as_ptr(), wide("Demuse").as_ptr(), MB_OK | MB_ICONERROR) };
}

/// Lets what the command line prints be seen in the terminal it was started
/// from. Programs with a window don't have one of their own.
pub fn terminal() {
    use windows_sys::Win32::System::Console::*;
    unsafe {
        if !GetStdHandle(STD_OUTPUT_HANDLE).is_null() || AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let h = CreateFileW(wide("CONOUT$").as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
            SetStdHandle(which, h);
        }
    }
    println!();
}

/// Settings that Windows keeps for this user.
pub mod reg {
    use super::*;
    pub use windows_sys::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER};

    fn raw(root: HKEY, key: &str, name: &str, kinds: u32) -> Option<Vec<u8>> {
        let (key, name) = (wide(key), wide(name));
        let mut n = 0u32;
        unsafe {
            if RegGetValueW(root, key.as_ptr(), name.as_ptr(), kinds, null_mut(), null_mut(), &mut n) != 0 {
                return None;
            }
            let mut b = vec![0u8; n as usize];
            (RegGetValueW(root, key.as_ptr(), name.as_ptr(), kinds, null_mut(), b.as_mut_ptr().cast(), &mut n) == 0).then(|| {
                b.truncate(n as usize);
                b
            })
        }
    }

    pub fn text(root: HKEY, key: &str, name: &str) -> Option<String> {
        let b = raw(root, key, name, RRF_RT_REG_SZ)?;
        Some(from_wide(&b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()))
    }

    pub fn bytes(root: HKEY, key: &str, name: &str) -> Option<Vec<u8>> {
        raw(root, key, name, RRF_RT_REG_BINARY)
    }

    fn done(r: u32) -> io::Result<()> {
        if r == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(r as i32)) }
    }

    /// Writes a text for this user; an empty name is the key's own value.
    pub fn set(key: &str, name: &str, value: &str) -> io::Result<()> {
        let v = wide(value);
        done(unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), REG_SZ, v.as_ptr().cast(), v.len() as u32 * 2) })
    }

    pub fn remove(key: &str, name: &str) -> io::Result<()> {
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr()) } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            r => done(r),
        }
    }

    /// Removes a key with everything below it.
    pub fn remove_key(key: &str) -> io::Result<()> {
        match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(key).as_ptr()) } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            r => done(r),
        }
    }
}

/// Tells Windows that programs for kinds of files have changed.
pub fn associations_changed() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}

// ── One Demuse at a time ─────────────────────────────────────────────────────

/// Where later starts of Demuse leave their message for the first one.
pub struct Door(Option<OwnedHandle>);

impl Door {
    /// Takes the place of the only instance, or passes `message` to the one
    /// that has it and returns `None`.
    pub fn claim(tag: &str, message: &str) -> Option<Door> {
        use std::io::Write;
        let name = Self::name(tag);
        for _ in 0..40 {
            match OpenOptions::new().write(true).open(&name) {
                Ok(mut f) => {
                    // The other one may come to the front now.
                    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
                    let _ = f.write_all(message.as_bytes());
                    let _ = f.flush();
                    return None;
                }
                // It's busy with somebody else.
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => {
                    let h = unsafe { CreateNamedPipeW(wide(&name).as_ptr(), PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 0, 64 * 1024, 1000, null()) };
                    if h != INVALID_HANDLE_VALUE {
                        return Some(Door(Some(unsafe { OwnedHandle::from_raw_handle(h) })));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        Some(Door(None))
    }

    /// Passes `message` to the only instance, if there's one.
    pub fn tell(tag: &str, message: &str) -> bool {
        use std::io::Write;
        for _ in 0..40 {
            match OpenOptions::new().write(true).open(Self::name(tag)) {
                Ok(mut f) => {
                    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
                    return f.write_all(message.as_bytes()).and_then(|_| f.flush()).is_ok();
                }
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => return false,
            }
        }
        false
    }

    fn name(tag: &str) -> String {
        format!("\\\\.\\pipe\\demuse{tag}-{}", std::env::var("USERNAME").unwrap_or_default().replace('\\', "_"))
    }

    /// Waits for the next message; `None` if there won't be any.
    pub fn next(&mut self) -> Option<String> {
        let h = self.0.as_ref()?.as_raw_handle();
        unsafe {
            if ConnectNamedPipe(h, null_mut()) == 0 && GetLastError() != ERROR_PIPE_CONNECTED {
                // Someone who came and went before it was looked at.
                if GetLastError() != ERROR_NO_DATA {
                    return None;
                }
            }
            let (mut all, mut b, mut n) = (vec![], [0u8; 4096], 0u32);
            while all.len() < 64 * 1024 && ReadFile(h, b.as_mut_ptr(), b.len() as u32, &mut n, null_mut()) != 0 && n > 0 {
                all.extend_from_slice(&b[..n as usize]);
            }
            DisconnectNamedPipe(h);
            Some(String::from_utf8_lossy(&all).into_owned())
        }
    }
}

// ── The computer ─────────────────────────────────────────────────────────────

pub fn can_hibernate() -> bool {
    unsafe { windows_sys::Win32::System::Power::IsPwrHibernateAllowed() }
}

/// Sleeps, or hibernates.
pub fn sleep(deep: bool) -> io::Result<()> {
    check(unsafe { windows_sys::Win32::System::Power::SetSuspendState(deep, false, false) as i32 })
}

pub fn lock_screen() -> io::Result<()> {
    check(unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_paths() {
        assert!(is_path("C:\\a b\\c.torrent") && is_path("d:/x") && is_path("\\\\server\\x") && !is_path("magnet:?xt") && !is_path("c:") && !is_path("/home"));
        assert_eq!(from_link("/C:/My%20films/a.torrent"), "C:\\My%20films\\a.torrent");
        assert_eq!(from_link("server/share/a"), "\\\\server\\share\\a");
        assert!(super::super::place(Place::Downloads).is_absolute() && data().is_absolute());
    }

    #[test]
    fn keeps_settings_and_finds_them_again() {
        let key = format!("Software\\DemuseTest{}", std::process::id());
        reg::set(&key, "a b", "ä \"x\"").unwrap();
        assert_eq!(reg::text(HKEY_CURRENT_USER, &key, "a b").as_deref(), Some("ä \"x\""));
        reg::remove(&key, "a b").unwrap();
        reg::remove(&key, "a b").unwrap();
        assert_eq!(reg::text(HKEY_CURRENT_USER, &key, "a b"), None);
        reg::remove_key(&key).unwrap();
    }

    #[test]
    fn passes_messages_on() {
        let tag = format!("-test{}", std::process::id());
        let mut d = Door::claim(&tag, "").unwrap();
        for m in ["https://a.b/ü", "", "x"] {
            let (t, m2) = (tag.clone(), m.to_string());
            let h = std::thread::spawn(move || Door::claim(&t, &m2).is_none());
            assert_eq!(d.next().as_deref(), Some(m));
            assert!(h.join().unwrap());
        }
    }

    #[test]
    fn programs_end_with_all_they_started() {
        let mut p = spawn(shell("ping -n 30 127.0.0.1").stdout(std::process::Stdio::null())).unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        let t = std::time::Instant::now();
        assert!(crate::video::ytdlp::wait(&mut p, &true.into(), None).unwrap().is_none());
        assert!(t.elapsed() < Duration::from_secs(8));
        while !p.others().is_empty() { assert!(t.elapsed() < Duration::from_secs(12)); std::thread::sleep(Duration::from_millis(50)) }
    }
}
