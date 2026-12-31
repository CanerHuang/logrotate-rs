//! The two output formats.
//!
//! ```text
//! <time> <LEVEL> <message> key=value …
//! {"time":"…","level":"…","key":value,…,"message":"…"}
//! ```

use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::time::{Duration, SystemTime};

use crate::time::{Zone, push_time};

/// Severity of a line, lowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn upper(self) -> &'static [u8] {
        match self {
            Level::Trace => b"TRACE",
            Level::Debug => b"DEBUG",
            Level::Info => b"INFO",
            Level::Warn => b"WARN",
            Level::Error => b"ERROR",
        }
    }

    fn lower(self) -> &'static [u8] {
        match self {
            Level::Trace => b"trace",
            Level::Debug => b"debug",
            Level::Info => b"info",
            Level::Warn => b"warn",
            Level::Error => b"error",
        }
    }
}

/// Value of a field. The macros convert with `From`, or with
/// [`Value::display`] for `key = %value`.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub enum Value<'a> {
    /// `null`
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(&'a str),
    /// Written in milliseconds, e.g. `1.234567`.
    Duration(Duration),
    Time(SystemTime),
    /// Written as a string.
    Display(&'a dyn fmt::Display),
}

impl<'a> Value<'a> {
    pub fn display(v: &'a dyn fmt::Display) -> Self {
        Value::Display(v)
    }
}

macro_rules! from {
    ($($variant:ident($as:ty): $($t:ty)+;)+) => {$($(
        impl From<$t> for Value<'_> {
            fn from(v: $t) -> Self {
                Value::$variant(v as $as)
            }
        }
    )+)+};
}

from! {
    Int(i64): i8 i16 i32 i64 isize;
    Uint(u64): u8 u16 u32 u64 usize;
    Float(f64): f64;
    Bool(bool): bool;
    Duration(Duration): Duration;
    Time(SystemTime): SystemTime;
}

impl<'a> From<&'a str> for Value<'a> {
    fn from(v: &'a str) -> Self {
        Value::Str(v)
    }
}

impl<'a> From<&'a String> for Value<'a> {
    fn from(v: &'a String) -> Self {
        Value::Str(v)
    }
}

impl<'a, T: Into<Value<'a>>> From<Option<T>> for Value<'a> {
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Null, Into::into)
    }
}

pub(crate) struct Line<'a> {
    pub stamp: &'a [u8],
    pub zone: Zone,
    pub level: Level,
    pub message: fmt::Arguments<'a>,
    pub fields: &'a [(&'a str, Value<'a>)],
}

impl Line<'_> {
    pub fn text(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.stamp);
        out.push(b' ');
        out.extend_from_slice(self.level.upper());
        out.push(b' ');
        push_args(out, self.message, push_text);
        for (key, value) in self.fields {
            out.push(b' ');
            push_text(out, key);
            out.push(b'=');
            match value {
                Value::Str(s) => push_text(out, s),
                Value::Display(d) => push_args(out, format_args!("{d}"), push_text),
                v => push_scalar(out, v, self.zone, b""),
            }
        }
        out.push(b'\n');
    }

    pub fn json(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"{\"time\":\"");
        out.extend_from_slice(self.stamp);
        out.extend_from_slice(b"\",\"level\":\"");
        out.extend_from_slice(self.level.lower());
        out.push(b'"');
        for (key, value) in self.fields {
            out.extend_from_slice(b",\"");
            push_json(out, key);
            out.extend_from_slice(b"\":");
            match value {
                Value::Str(s) => {
                    out.push(b'"');
                    push_json(out, s);
                    out.push(b'"');
                }
                Value::Display(d) => {
                    out.push(b'"');
                    push_args(out, format_args!("{d}"), push_json);
                    out.push(b'"');
                }
                v => push_scalar(out, v, self.zone, b"\""),
            }
        }
        // An empty message is left out.
        const MESSAGE: &[u8] = b",\"message\":\"";
        let start = out.len();
        out.extend_from_slice(MESSAGE);
        push_args(out, self.message, push_json);
        if out.len() == start + MESSAGE.len() {
            out.truncate(start);
        } else {
            out.push(b'"');
        }
        out.extend_from_slice(b"}\n");
    }
}

type Push = fn(&mut Vec<u8>, &str);

fn push_args(out: &mut Vec<u8>, args: fmt::Arguments<'_>, push: Push) {
    struct Escaped<'a>(&'a mut Vec<u8>, Push);
    impl fmt::Write for Escaped<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            (self.1)(self.0, s);
            Ok(())
        }
    }
    match args.as_str() {
        Some(s) => push(out, s),
        // An error can only come from a Display impl; keep what it wrote.
        None => drop(Escaped(out, push).write_fmt(args)),
    }
}

/// Appends `s`, replacing the bytes that `special` marks.
#[inline]
fn push_escaped(out: &mut Vec<u8>, s: &str, special: &[bool; 256]) {
    let b = s.as_bytes();
    let mut from = 0;
    for (i, &c) in b.iter().enumerate() {
        if !special[usize::from(c)] {
            continue;
        }
        out.extend_from_slice(&b[from..i]);
        from = i + 1;
        match c {
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            c => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let hex = [HEX[usize::from(c >> 4)], HEX[usize::from(c & 15)]];
                out.extend_from_slice(b"\\u00");
                out.extend_from_slice(&hex);
            }
        }
    }
    out.extend_from_slice(&b[from..]);
}

/// Text keeps everything but line breaks, so that one entry is always one line.
fn push_text(out: &mut Vec<u8>, s: &str) {
    const SPECIAL: [bool; 256] = marks(b"\n\r", 0);
    push_escaped(out, s, &SPECIAL);
}

fn push_json(out: &mut Vec<u8>, s: &str) {
    const SPECIAL: [bool; 256] = marks(b"\"\\'<", 0x20);
    push_escaped(out, s, &SPECIAL);
}

/// Marks `chars` and every byte below `below`.
const fn marks(chars: &[u8], below: usize) -> [bool; 256] {
    let mut t = [false; 256];
    let mut i = 0;
    while i < below {
        t[i] = true;
        i += 1;
    }
    i = 0;
    while i < chars.len() {
        t[chars[i] as usize] = true;
        i += 1;
    }
    t
}

/// Everything but strings. `quote` goes around the values that are not JSON
/// literals.
fn push_scalar(out: &mut Vec<u8>, v: &Value<'_>, zone: Zone, quote: &[u8]) {
    // Writing to a Vec cannot fail.
    match *v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if b { b"true" } else { b"false" }),
        Value::Int(n) => drop(write!(out, "{n}")),
        Value::Uint(n) => drop(write!(out, "{n}")),
        Value::Float(f) if f.is_finite() => push_float(out, f),
        Value::Float(f) => {
            out.extend_from_slice(quote);
            out.extend_from_slice(match f {
                f64::INFINITY => b"+Inf",
                f64::NEG_INFINITY => b"-Inf",
                _ => b"NaN",
            });
            out.extend_from_slice(quote);
        }
        Value::Duration(d) => {
            drop(write!(out, "{}", d.as_millis()));
            match d.subsec_nanos() % 1_000_000 {
                0 => {}
                n => drop(write!(out, ".{n:06}")),
            }
        }
        Value::Time(t) => {
            out.extend_from_slice(quote);
            push_time(out, zone, t);
            out.extend_from_slice(quote);
        }
        Value::Str(_) | Value::Display(_) => unreachable!("strings are escaped by the caller"),
    }
}

fn push_float(out: &mut Vec<u8>, f: f64) {
    let abs = f.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        let s = format!("{f:e}");
        let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
        let sign = if exp.starts_with('-') { "" } else { "+" };
        drop(write!(out, "{mantissa}e{sign}{exp}"));
    } else {
        drop(write!(out, "{f}"));
    }
}
