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
