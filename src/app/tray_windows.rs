//! The icon in Windows' notification area. It has a thread and a hidden window
//! of its own, which hears of clicks on it.

use super::{picture, Hand, Now, Pick, ICONS};
use crate::sys::wide;
use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLICK: u32 = WM_APP + 1;
const REFRESH: u32 = WM_APP + 2;
const END: u32 = WM_APP + 3;

#[derive(Clone)]
pub struct Icon {
    window: Arc<AtomicIsize>,
    now: Arc<Mutex<Now>>,
}

/// What the icon's thread knows.
struct Mine {
    hand: Hand,
    now: Arc<Mutex<Now>>,
    shown: Arc<AtomicBool>,
    icon: HICON,
    /// Windows' word for "the taskbar is new", such as after it crashed.
    anew: u32,
}

thread_local!(static MINE: RefCell<Option<Mine>> = const { RefCell::new(None) });

impl Icon {
    /// Puts the icon there; `shown` says whether anyone shows it.
    pub fn start(hand: Hand, shown: Arc<AtomicBool>) -> Option<Icon> {
        let now = Arc::new(Mutex::new(hand.now()));
        let (tx, rx) = channel();
        let n = now.clone();
        std::thread::Builder::new().name("tray".into()).spawn(move || unsafe {
            let class = wide("DemuseTray");
            let me = GetModuleHandleW(null());
            let c = WNDCLASSW { lpfnWndProc: Some(hear), hInstance: me, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
            RegisterClassW(&c);
            let anew = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            MINE.set(Some(Mine { hand, now: n, shown, icon: make_icon(), anew }));
            // Not a message-only one: those don't hear of a new taskbar.
            let w = CreateWindowExW(0, class.as_ptr(), wide("Demuse").as_ptr(), 0, 0, 0, 0, 0, null_mut(), null_mut(), me, null());
            let _ = tx.send(w as isize);
            if w.is_null() {
                return;
            }
            tell(w, NIM_ADD);
            let mut m: MSG = std::mem::zeroed();
            while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }).ok()?;
        let w = rx.recv().ok().filter(|w| *w != 0)?;
        Some(Icon { window: Arc::new(AtomicIsize::new(w)), now })
    }

    pub fn is_closed(&self) -> bool {
        self.window.load(Ordering::Relaxed) == 0
    }

    pub fn update(&self, now: Now) {
        *self.now.lock().unwrap_or_else(|p| p.into_inner()) = now;
        unsafe { PostMessageW(self.window.load(Ordering::Relaxed) as HWND, REFRESH, 0, 0) };
    }

    /// Takes it away; Windows would leave it there until the mouse is over it.
    pub fn close(self) {
        let w = self.window.swap(0, Ordering::Relaxed);
        unsafe { SendMessageTimeoutW(w as HWND, END, 0, 0, SMTO_NORMAL, 1000, null_mut()) };
    }
}

unsafe fn make_icon() -> HICON {
    // As large as the taskbar shows it, which depends on the screen.
    let want = GetSystemMetrics(SM_CXSMICON).max(16);
    let png = ICONS[if want <= 32 { 0 } else { 1 }];
    let p = picture(png);
    let bgra: Vec<u8> = p.rgba.chunks_exact(4).flat_map(|c| [c[2], c[1], c[0], c[3]]).collect();
    let mask = vec![0u8; (p.width.div_ceil(16) * 2 * p.height) as usize];
    CreateIcon(null_mut(), p.width as i32, p.height as i32, 1, 32, mask.as_ptr(), bgra.as_ptr())
}

/// Tells the taskbar what the icon looks like and says.
unsafe fn tell(w: HWND, how: u32) {
    MINE.with_borrow(|m| {
        let Some(m) = m else { return };
        let mut d: NOTIFYICONDATAW = std::mem::zeroed();
        d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        (d.hWnd, d.uID, d.uFlags, d.uCallbackMessage, d.hIcon) = (w, 1, NIF_ICON | NIF_MESSAGE | NIF_TIP, CLICK, m.icon);
        let tip = format!("Demuse\n{}", m.now.lock().unwrap_or_else(|p| p.into_inner()).tip);
        for (to, c) in d.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *to = c;
        }
        let ok = Shell_NotifyIconW(how, &d) != 0;
        if how == NIM_ADD {
            m.shown.store(ok, Ordering::Relaxed);
        }
    });
}

unsafe fn menu(w: HWND) {
    let Some(lines) = MINE.with_borrow(|m| m.as_ref().map(|m| m.hand.now().menu())) else { return };
    let m = CreatePopupMenu();
    for (i, line) in lines.iter().enumerate() {
        match line {
            None => AppendMenuW(m, MF_SEPARATOR, 0, null()),
            Some((text, tick, _)) => AppendMenuW(m, MF_STRING | if *tick == Some(true) { MF_CHECKED } else { 0 }, i + 1, wide(text).as_ptr()),
        };
    }
    SetMenuDefaultItem(m, 1, 0);
    let mut at = POINT { x: 0, y: 0 };
    GetCursorPos(&mut at);
    // Without this it wouldn't close on a click elsewhere.
    SetForegroundWindow(w);
    let n = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, 0, w, null());
    PostMessageW(w, WM_NULL, 0, 0);
    DestroyMenu(m);
    let pick: Option<Pick> = usize::try_from(n - 1).ok().and_then(|n| lines.get(n)).and_then(|l| l.map(|l| l.2));
    if let Some(p) = pick {
        does(p);
    }
}

fn does(p: Pick) {
    let hand = MINE.with_borrow(|m| m.as_ref().map(|m| m.hand.clone()));
    if let Some(h) = hand {
        h.does(p);
    }
}

unsafe extern "system" fn hear(w: HWND, what: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    let anew = MINE.with_borrow(|m| m.as_ref().map_or(0, |m| m.anew));
    match what {
        CLICK => match b as u32 {
            WM_LBUTTONUP => {
                let hand = MINE.with_borrow(|m| m.as_ref().map(|m| m.hand.clone()));
                if let Some(h) = hand {
                    h.toggle();
                }
            }
            WM_RBUTTONUP => menu(w),
            _ => {}
        },
        REFRESH => tell(w, NIM_MODIFY),
        END => {
            tell(w, NIM_DELETE);
            DestroyWindow(w);
        }
        WM_DESTROY => PostQuitMessage(0),
        // Signing out or shutting down: end properly while there's time.
        WM_ENDSESSION if a != 0 => {
            does(Pick::Quit);
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        _ if what == anew && anew != 0 => tell(w, NIM_ADD),
        _ => return DefWindowProcW(w, what, a, b),
    }
    0
}
