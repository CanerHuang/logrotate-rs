//! Calendar time without external crates: line timestamps and file-name stamps.

use std::ffi::{c_char, c_int, c_long};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
compile_error!("logrotate supports 64-bit Linux only (`Tm` below mirrors its C ABI)");

/// Time zone used for a timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// The system's local time.
    Local,
    Utc,
}

impl Zone {
    /// Seconds east of UTC at `sec`.
    fn offset(self, sec: i64) -> i64 {
        match self {
            Zone::Utc => 0,
            Zone::Local => local_offset(sec),
        }
    }
}

#[repr(C)]
struct Tm {
    sec: c_int,
    min: c_int,
    hour: c_int,
    mday: c_int,
    mon: c_int,
    year: c_int,
    wday: c_int,
    yday: c_int,
    isdst: c_int,
    gmtoff: c_long,
    zone: *const c_char,
}

unsafe extern "C" {
    fn localtime_r(time: *const c_long, out: *mut Tm) -> *mut Tm;
}

fn local_offset(sec: i64) -> i64 {
    let mut tm = std::mem::MaybeUninit::<Tm>::uninit();
    // SAFETY: both pointers are valid for the call; time_t is c_long on 64-bit
    // Linux, and `Tm` has the layout of struct tm in glibc and musl. `tm` is
    // read only when the call reports that it filled it in.
    unsafe { if localtime_r(&sec, tm.as_mut_ptr()).is_null() { 0 } else { tm.assume_init().gmtoff } }
}

/// Unix time as (seconds, nanoseconds), also for times before 1970.
pub(crate) fn unix(t: SystemTime) -> (i64, u32) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            match d.subsec_nanos() {
                0 => (-(d.as_secs() as i64), 0),
                n => (-(d.as_secs() as i64) - 1, 1_000_000_000 - n),
            }
        }
    }
}

// Days <-> civil date, from Howard Hinnant's "chrono-Compatible Low-Level Date
// Algorithms".
fn date(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, doy - (153 * mp + 2) / 5 + 1)
}

fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Writes `n` as `out.len()` decimal digits.
fn digits(out: &mut [u8], mut n: i64) {
    for b in out.iter_mut().rev() {
        *b = b'0' + (n % 10) as u8;
        n /= 10;
    }
}

/// Writes `YYYY-MM-DDTHH?MM?SS`, `sep` standing between the time parts.
fn date_time(out: &mut [u8], civil_sec: i64, sep: u8) {
    let (y, m, d) = date(civil_sec.div_euclid(86_400));
    let s = civil_sec.rem_euclid(86_400);
    out[..19].copy_from_slice(b"0000-00-00T00-00-00");
    digits(&mut out[0..4], y);
    digits(&mut out[5..7], m);
    digits(&mut out[8..10], d);
    digits(&mut out[11..13], s / 3600);
    digits(&mut out[14..16], s / 60 % 60);
    digits(&mut out[17..19], s % 60);
    out[13] = sep;
    out[16] = sep;
}

/// Formats line timestamps such as `2026-12-31T14:38:20.033+08:00` (`Z` when
/// the offset is zero). Everything but the milliseconds is kept for as long as
/// the second does not change.
#[derive(Default)]
pub(crate) struct LineClock {
    key: Option<(Zone, i64)>,
    buf: [u8; 29],
    len: usize,
}

impl LineClock {
    pub fn stamp(&mut self, zone: Zone, sec: i64, nanos: u32) -> &[u8] {
        if self.key != Some((zone, sec)) {
            let offset = zone.offset(sec);
            date_time(&mut self.buf, sec + offset, b':');
            self.buf[19] = b'.';
            self.len = 23 + push_offset(&mut self.buf[23..], offset);
            self.key = Some((zone, sec));
        }
        digits(&mut self.buf[20..23], i64::from(nanos / 1_000_000));
        &self.buf[..self.len]
    }
}

fn push_offset(out: &mut [u8], offset: i64) -> usize {
    if offset == 0 {
        out[0] = b'Z';
        return 1;
    }
    let minutes = offset.abs() / 60;
    out[0] = if offset < 0 { b'-' } else { b'+' };
    digits(&mut out[1..3], minutes / 60);
    out[3] = b':';
    digits(&mut out[4..6], minutes % 60);
    6
}

/// A time as a field value: like a line timestamp, but without trailing zeros
/// in the fraction.
pub(crate) fn push_time(out: &mut Vec<u8>, zone: Zone, t: SystemTime) {
    let (sec, nanos) = unix(t);
    let mut clock = LineClock::default();
    let s = clock.stamp(zone, sec, nanos);
    let mut end = 23;
    while s[end - 1] == b'0' && end > 20 {
        end -= 1;
    }
    if end == 20 {
        end = 19; // no fraction: drop the point as well
    }
    out.extend_from_slice(&s[..end]);
    out.extend_from_slice(&s[23..]);
}

/// Wall-clock milliseconds in `zone`, the number a file-name stamp stands for.
pub(crate) fn civil_millis(zone: Zone, t: SystemTime) -> i64 {
    let (sec, nanos) = unix(t);
    (sec + zone.offset(sec)) * 1000 + i64::from(nanos / 1_000_000)
}

/// `2026-12-31T06-37-22.075`
pub(crate) fn file_stamp(civil_ms: i64) -> String {
    let mut b = [b'.'; 23];
    date_time(&mut b, civil_ms.div_euclid(1000), b'-');
    digits(&mut b[20..23], civil_ms.rem_euclid(1000));
    b.iter().map(|&c| char::from(c)).collect()
}

/// Reverses [`file_stamp`]. The milliseconds may be missing.
pub(crate) fn parse_file_stamp(s: &str) -> Option<i64> {
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = s.get(from..to)?;
        part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?
    };
    let ms = match s.len() {
        19 => 0,
        23 => num(20, 23)?,
        _ => return None,
    };
    let sec = days(num(0, 4)?, num(5, 7)?, num(8, 10)?) * 86_400
        + num(11, 13)? * 3600
        + num(14, 16)? * 60
        + num(17, 19)?;
    let civil_ms = sec * 1000 + ms;
    // Formatting it again rejects wrong separators and dates like 02-31.
    file_stamp(civil_ms).starts_with(s).then_some(civil_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn line(sec: i64, nanos: u32) -> String {
        String::from_utf8(LineClock::default().stamp(Zone::Utc, sec, nanos).to_vec()).unwrap()
    }

    #[test]
    fn line_stamps() {
        assert_eq!(line(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(line(951_782_400, 7_999_999), "2000-02-29T00:00:00.007Z");
        assert_eq!(line(1_798_698_622, 75_000_000), "2026-12-31T06:30:22.075Z");
        assert_eq!(line(-1, 999_000_000), "1969-12-31T23:59:59.999Z");
    }

    #[test]
    fn cached_second_keeps_updating_millis() {
        let mut c = LineClock::default();
        assert!(c.stamp(Zone::Utc, 5, 1_000_000).ends_with(b"05.001Z"));
        assert!(c.stamp(Zone::Utc, 5, 999_000_000).ends_with(b"05.999Z"));
        assert!(c.stamp(Zone::Utc, 6, 0).ends_with(b"06.000Z"));
    }

    #[test]
    fn offsets() {
        let mut b = [0; 6];
        for (offset, want) in [(28_800, "+08:00"), (-12_600, "-03:30"), (20_700, "+05:45"), (0, "Z")] {
            let n = push_offset(&mut b, offset);
            assert_eq!(std::str::from_utf8(&b[..n]).unwrap(), want);
        }
    }

    #[test]
    fn time_values_drop_trailing_zeros() {
        for (ms, want) in [(0, "00Z"), (500, "00.5Z"), (120, "00.12Z"), (7, "00.007Z")] {
            let mut out = Vec::new();
            push_time(&mut out, Zone::Utc, UNIX_EPOCH + Duration::from_millis(ms));
            assert_eq!(String::from_utf8(out).unwrap(), format!("1970-01-01T00:00:{want}"));
        }
    }

    #[test]
    fn file_stamps_round_trip_and_sort() {
        let mut last = String::new();
        for i in 0..5000 {
            let ms = 1_700_000_000_000 + i * 86_399_999;
            let s = file_stamp(ms);
            assert_eq!(parse_file_stamp(&s), Some(ms));
            assert!(s > last);
            last = s;
        }
        assert_eq!(parse_file_stamp("1970-01-02T00-00-01"), Some(86_401_000));
        for bad in [
            "",
            "error",
            "2026-02-31T00-00-00",
            "2026-01-01T00:00:00",
            "2026-01-01T00-00-00,123",
            "+026-01-01T00-00-00",
            "２０２６-01-01",
        ] {
            assert_eq!(parse_file_stamp(bad), None, "{bad}");
        }
    }
}
