//! Fast logging to size-rotated files, with live UDP forwarding. No
//! dependencies besides the standard library; 64-bit Linux only.
//!
//! ```no_run
//! use logrotate::{Config, Target, info, warn};
//!
//! fn main() -> std::io::Result<()> {
//!     let log = logrotate::init(Config {
//!         max_size: 4 << 20,
//!         max_backups: 12,
//!         ..Config::new("cache/event.log")
//!     })?;
//!     log.set_forward(&[Target::json(([10, 0, 0, 5], 5140))])?;
//!
//!     info!("service started");
//!     warn!(src = "web", status = 404, "GET {} failed", "/x");
//!     Ok(())
//! } // `log` goes out of scope: everything queued is written
//! ```
//!
//! Fields come first, the message last. `key = %value` takes anything that
//! implements `Display`, such as an error. `logger: &my_logger` as the first
//! argument writes to a [`Logger`] other than the global one.

mod file;
mod format;
mod logger;
mod queue;
mod time;

use std::io;
use std::ops::Deref;
use std::sync::OnceLock;

pub use format::{Level, Value};
pub use logger::{Config, Error, Format, Logger, OnError, Target};
pub use time::Zone;

static GLOBAL: OnceLock<Logger> = OnceLock::new();

/// Sets up the logger the macros write to. Works once per process; until then
/// the macros do nothing.
///
/// Keep the returned guard until the program ends, for example in `main`.
pub fn init(config: Config) -> io::Result<Guard> {
    let again = || io::Error::new(io::ErrorKind::AlreadyExists, "logrotate is already initialized");
    if GLOBAL.get().is_some() {
        return Err(again());
    }
    GLOBAL.set(Logger::new(config)?).map_err(|_| again())?;
    GLOBAL.get().map(Guard).ok_or_else(again)
}

/// The logger set up by [`init`].
#[inline]
pub fn logger() -> Option<&'static Logger> {
    GLOBAL.get()
}

/// Closes the global logger when dropped. Derefs to the [`Logger`].
#[must_use = "dropping the guard closes the log"]
pub struct Guard(&'static Logger);

impl Deref for Guard {
    type Target = Logger;
    fn deref(&self) -> &Logger {
        self.0
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Logs at [`Level::Trace`]; see the [crate] documentation for the syntax.
#[macro_export]
macro_rules! trace { ($($t:tt)+) => { $crate::__log!(Trace, $($t)+) } }
/// Logs at [`Level::Debug`]; see the [crate] documentation for the syntax.
#[macro_export]
macro_rules! debug { ($($t:tt)+) => { $crate::__log!(Debug, $($t)+) } }
/// Logs at [`Level::Info`]; see the [crate] documentation for the syntax.
#[macro_export]
macro_rules! info { ($($t:tt)+) => { $crate::__log!(Info, $($t)+) } }
/// Logs at [`Level::Warn`]; see the [crate] documentation for the syntax.
#[macro_export]
macro_rules! warn { ($($t:tt)+) => { $crate::__log!(Warn, $($t)+) } }
/// Logs at [`Level::Error`]; see the [crate] documentation for the syntax.
#[macro_export]
macro_rules! error { ($($t:tt)+) => { $crate::__log!(Error, $($t)+) } }

#[doc(hidden)]
#[macro_export]
macro_rules! __log {
    // Fields, one at a time.
    (@ $l:ident $lvl:ident [$($f:tt)*] $k:tt = % $v:expr, $($rest:tt)+) => {
        $crate::__log!(@ $l $lvl [$($f)* ($crate::__key!($k), $crate::Value::display(&$v)),] $($rest)+)
    };
    (@ $l:ident $lvl:ident [$($f:tt)*] $k:tt = $v:expr, $($rest:tt)+) => {
        $crate::__log!(@ $l $lvl [$($f)* ($crate::__key!($k), $crate::Value::from($v)),] $($rest)+)
    };
    // The message.
    (@ $l:ident $lvl:ident [$($f:tt)*] $($message:tt)+) => {
        if $l.enabled($crate::Level::$lvl) {
            $l.log($crate::Level::$lvl, ::std::format_args!($($message)+), &[$($f)*]);
        }
    };
    ($lvl:ident, logger: $logger:expr, $($t:tt)+) => {{
        let logger: &$crate::Logger = $logger;
        $crate::__log!(@ logger $lvl [] $($t)+)
    }};
    ($lvl:ident, $($t:tt)+) => {
        if let ::std::option::Option::Some(logger) = $crate::logger() {
            $crate::__log!(@ logger $lvl [] $($t)+)
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __key {
    ($k:ident) => {
        ::std::stringify!($k)
    };
    ($k:literal) => {
        $k
    };
}

/// Compiles the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
