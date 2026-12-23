//! Numbers the way people read them.

/// `1.04 GB`, with 1024-based units like file managers and MEGA itself.
pub fn size(n: u64) -> String {
    let (v, unit) = scale(n as f64);
    if unit == "B" {
        return format!("{n} B");
    }
    format!("{} {unit}", digits(v))
}

pub fn speed(n: f64) -> String {
    let (v, unit) = speed_parts(n);
    format!("{v} {unit}")
}

pub fn speed_parts(n: f64) -> (String, &'static str) {
    // Whole bytes per second are only noise.
    let (v, unit) = scale(n.max(0.0));
    match unit {
        "B" => (format!("{:.0}", v / 1024.0), "KB/s"),
        "KB" => (format!("{v:.0}"), "KB/s"),
        "MB" => (digits(v), "MB/s"),
        _ => (digits(v), "GB/s"),
    }
}

fn scale(mut v: f64) -> (f64, &'static str) {
    for u in ["B", "KB", "MB", "GB"] {
        if v < 1000.0 {
            return (v, u);
        }
        v /= 1024.0;
    }
    (v, "TB")
}

fn digits(v: f64) -> String {
    if v < 10.0 {
        format!("{v:.2}")
    } else if v < 100.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.0}")
    }
}

/// `3 Mar 2025`, by this computer's clock.
pub fn date(unix: u64) -> String {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    let at = unix as libc::time_t;
    if unsafe { libc::localtime_r(&at, &mut t) }.is_null() {
        return String::new();
    }
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][t.tm_mon.clamp(0, 11) as usize];
    format!("{} {month} {}", t.tm_mday, t.tm_year + 1900)
}

/// When something happened, as short as that can be said: `Today 13:20`,
/// `Yesterday`, `21 Dec`, and with its year if that's another one.
pub fn day(unix: u64) -> String {
    let local = |n: u64| {
        let mut t: libc::tm = unsafe { std::mem::zeroed() };
        let at = n as libc::time_t;
        (!unsafe { libc::localtime_r(&at, &mut t) }.is_null()).then_some(t)
    };
    let now = crate::now();
    let (Some(t), Some(n)) = (local(unix), local(now)) else { return String::new() };
    let same = |x: &libc::tm| (x.tm_year, x.tm_yday) == (t.tm_year, t.tm_yday);
    match () {
        _ if unix == 0 => String::new(),
        _ if same(&n) => format!("Today {}:{:02}", t.tm_hour, t.tm_min),
        _ if local(now.saturating_sub(86400)).is_some_and(|y| same(&y)) => "Yesterday".into(),
        _ if t.tm_year == n.tm_year => date(unix).rsplit_once(' ').map_or(String::new(), |d| d.0.into()),
        _ => date(unix),
    }
}

/// `2026-12-23T14:05:09`, by the clock on the wall.
pub fn stamp(unix: u64) -> String {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    let at = unix as libc::time_t;
    unsafe { libc::localtime_r(&at, &mut t) };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec)
}

/// How long a video is: "4:05", "1:02:33".
pub fn clock(s: u64) -> String {
    if s < 3600 { format!("{}:{:02}", s / 60, s % 60) } else { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) }
}

/// `45 s`, `12 min`, `3 h 20 min`, `2 d 4 h`.
pub fn time(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min", secs.div_ceil(60).min(59)),
        3600..=86399 => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
        _ => format!("{} d {} h", secs / 86400, secs % 86400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_well() {
        use super::*;
        assert_eq!(size(385), "385 B");
        assert_eq!(size(1 << 30), "1.00 GB");
        assert_eq!(speed(1_250_000.0), "1.19 MB/s");
        assert_eq!(speed(0.0), "0 KB/s");
        assert_eq!(time(3599), "59 min");
        assert_eq!(time(12_786), "3 h 33 min");
    }
}
