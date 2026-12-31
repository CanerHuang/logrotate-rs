use std::cell::Cell;
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::SystemTime;

use crate::file::RotatingFile;
use crate::format::{Level, Line, Value};
use crate::queue::{Batch, Queue};
use crate::time::{LineClock, Zone, unix};

/// Settings of a [`Logger`]. Start from [`Config::new`] and change fields.
pub struct Config {
    /// The log file, e.g. `cache/event.log`. This name is a symlink to the
    /// current file, which is called `cache/event.<time>.log`.
    pub path: PathBuf,
    /// Size in bytes a file does not exceed; `0` means no limit. Default 1 MiB.
    pub max_size: u64,
    /// Old files to keep besides the current one. Default 7.
    pub max_backups: usize,
    /// Lines below this level are skipped. Default [`Level::Info`].
    pub level: Level,
    /// Create the directory of `path` if it is missing. Default true.
    pub create_dir: bool,
    /// Time zone of the lines. Default [`Zone::Local`].
    pub line_zone: Zone,
    /// Time zone of the file names. Default [`Zone::Utc`].
    pub file_zone: Zone,
    /// Lines waiting to be forwarded; more are dropped, see
    /// [`Logger::dropped`]. Default 16384.
    pub forward_queue: usize,
    /// Called on a background thread for every write or send that failed.
    pub on_error: Option<OnError>,
}

pub type OnError = Box<dyn Fn(&Error) + Send + Sync>;

impl Config {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Config {
            path: path.into(),
            max_size: 1 << 20,
            max_backups: 7,
            level: Level::Info,
            create_dir: true,
            line_zone: Zone::Local,
            file_zone: Zone::Utc,
            forward_queue: 16_384,
            on_error: None,
        }
    }
}

/// A failure on a background thread, passed to [`Config::on_error`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Writing or rotating the log file.
    File(io::Error),
    /// Sending to one forward target. The other targets are not affected.
    Forward(SocketAddr, io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::File(e) => write!(f, "log file: {e}"),
            Error::Forward(addr, e) => write!(f, "forward to {addr}: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Output format of a forward target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// The same line as in the file.
    Text,
    Json,
}

/// A UDP receiver; every line is one datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub addr: SocketAddr,
    pub format: Format,
}

impl Target {
    pub fn text(addr: impl Into<SocketAddr>) -> Self {
        Target { addr: addr.into(), format: Format::Text }
    }

    pub fn json(addr: impl Into<SocketAddr>) -> Self {
        Target { addr: addr.into(), format: Format::Json }
    }
}

/// The current targets and the sockets they share, one per address family.
#[derive(Clone, Default)]
struct Forwarding {
    targets: Arc<[Target]>,
    v4: Option<Arc<UdpSocket>>,
    v6: Option<Arc<UdpSocket>>,
}

struct Shared {
    level: Level,
    line_zone: Zone,
    file: Queue,
    forward: Queue,
    forward_queue: usize,
    forwarding: Mutex<Forwarding>,
    wants_text: AtomicBool,
    wants_json: AtomicBool,
    dropped: AtomicU64,
    on_error: Option<OnError>,
}

/// Writes lines to a rotated file and forwards them to UDP targets.
///
/// Logging only formats the line and queues it; background threads do the
/// I/O. Dropping the logger writes what is still queued.
pub struct Logger {
    shared: Arc<Shared>,
    workers: Mutex<Workers>,
}

#[derive(Default)]
struct Workers {
    closed: bool,
    file: Option<JoinHandle<()>>,
    forward: Option<JoinHandle<()>>,
}

/// Per-thread buffers, reused from line to line.
#[derive(Default)]
struct Scratch {
    clock: LineClock,
    text: Vec<u8>,
    json: Vec<u8>,
}

thread_local! {
    static SCRATCH: Cell<Option<Box<Scratch>>> = const { Cell::new(None) };
    /// The logger this thread is a worker of.
    static WORKER_OF: Cell<*const Shared> = const { Cell::new(ptr::null()) };
}

impl Logger {
    /// Opens the log file and starts the writer thread.
    pub fn new(config: Config) -> io::Result<Logger> {
        // Failures of the first rotation steps are reported like later ones.
        let mut early = Vec::new();
        let file = {
            let early = std::cell::RefCell::new(&mut early);
            RotatingFile::open(&config, &|e| early.borrow_mut().push(e))?
        };
        let shared = Arc::new(Shared {
            level: config.level,
            line_zone: config.line_zone,
            file: Queue::default(),
            forward: Queue::default(),
            forward_queue: config.forward_queue,
            forwarding: Mutex::default(),
            wants_text: AtomicBool::new(false),
            wants_json: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            on_error: config.on_error,
        });
        for e in early {
            shared.report(Error::File(e));
        }
        let worker = spawn("log-file", &shared, move |s| s.write_files(file))?;
        let workers = Workers { file: Some(worker), ..Workers::default() };
        Ok(Logger { shared, workers: Mutex::new(workers) })
    }

    /// Whether lines of this level are written.
    #[inline]
    pub fn enabled(&self, level: Level) -> bool {
        level >= self.shared.level
    }

    /// Writes a line. The macros ([`info!`](crate::info) …) are the convenient
    /// way to call this.
    pub fn log(&self, level: Level, message: fmt::Arguments<'_>, fields: &[(&str, Value<'_>)]) {
        // A line logged from `on_error` could wait for the very thread it is on.
        if !self.enabled(level) || self.on_own_worker() {
            return;
        }
        let shared = &*self.shared;
        let (sec, nanos) = unix(SystemTime::now());

        // Taken, not borrowed: a Display impl in `fields` may log as well.
        let mut scratch = SCRATCH.try_with(Cell::take).ok().flatten().unwrap_or_default();
        let Scratch { clock, text, json } = &mut *scratch;
        let stamp = clock.stamp(shared.line_zone, sec, nanos);
        let line = Line { stamp, zone: shared.line_zone, level, message, fields };

        text.clear();
        line.text(text);
        shared.file.push(text);

        let mut lines: [(&[u8], u8); 2] = [(&[], 0); 2];
        let mut n = 0;
        if shared.wants_text.load(Relaxed) {
            lines[n] = (text, Format::Text as u8);
            n += 1;
        }
        if shared.wants_json.load(Relaxed) {
            json.clear();
            line.json(json);
            lines[n] = (json, Format::Json as u8);
            n += 1;
        }
        if n > 0 && !shared.forward.offer(&lines[..n], shared.forward_queue) {
            shared.dropped.fetch_add(1, Relaxed);
        }

        const KEEP: usize = 64 << 10;
        if text.capacity() <= KEEP && json.capacity() <= KEEP {
            let _ = SCRATCH.try_with(|s| s.set(Some(scratch)));
        }
    }

    /// Replaces the forward targets; an empty slice stops forwarding. On an
    /// error the previous targets stay.
    pub fn set_forward(&self, targets: &[Target]) -> io::Result<()> {
        let mut workers = lock(&self.workers);
        if workers.closed {
            return Err(io::Error::other("logger is closed"));
        }
        let mut next = lock(&self.shared.forwarding).clone();
        next.targets = targets.into();
        if next.v4.is_none() && targets.iter().any(|t| t.addr.is_ipv4()) {
            next.v4 = Some(socket((Ipv4Addr::UNSPECIFIED, 0).into())?);
        }
        if next.v6.is_none() && targets.iter().any(|t| t.addr.is_ipv6()) {
            next.v6 = Some(socket((Ipv6Addr::UNSPECIFIED, 0).into())?);
        }
        if workers.forward.is_none() && !targets.is_empty() {
            workers.forward = Some(spawn("log-forward", &self.shared, |s| s.send_datagrams())?);
        }
        *lock(&self.shared.forwarding) = next;
        let wants = |f| targets.iter().any(|t| t.format == f);
        self.shared.wants_text.store(wants(Format::Text), Relaxed);
        self.shared.wants_json.store(wants(Format::Json), Relaxed);
        Ok(())
    }

    /// The current forward targets.
    pub fn forward(&self) -> Vec<Target> {
        lock(&self.shared.forwarding).targets.to_vec()
    }

    /// Lines not forwarded because the queue was full. They are in the file.
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Relaxed)
    }

    /// Waits until every line logged so far is written and sent.
    pub fn flush(&self) {
        if !self.on_own_worker() {
            self.shared.file.flush();
            self.shared.forward.flush();
        }
    }

    /// Writes and sends what is queued and stops. Later lines are ignored.
    pub fn close(&self) {
        if self.on_own_worker() {
            return;
        }
        let mut workers = lock(&self.workers);
        workers.closed = true;
        self.shared.file.close();
        self.shared.forward.close();
        for worker in [workers.file.take(), workers.forward.take()].into_iter().flatten() {
            let _ = worker.join();
        }
    }

    fn on_own_worker(&self) -> bool {
        WORKER_OF.try_with(Cell::get).is_ok_and(|w| ptr::eq(w, &*self.shared))
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        self.close();
    }
}

impl Shared {
    fn report(&self, e: Error) {
        if let Some(f) = &self.on_error {
            // A panic must not end the worker: loggers would wait for it forever.
            let _ = catch_unwind(AssertUnwindSafe(|| f(&e)));
        }
    }

    fn write_files(&self, mut file: RotatingFile) {
        let mut batch = Batch::default();
        while self.file.take(&mut batch) {
            file.write(&batch.bytes, &|e| self.report(Error::File(e)));
        }
    }

    fn send_datagrams(&self) {
        let mut batch = Batch::default();
        while self.forward.take(&mut batch) {
            let Forwarding { targets, v4, v6 } = lock(&self.forwarding).clone();
            let mut start = 0;
            for &(end, format) in &batch.ends {
                let line = &batch.bytes[start..end];
                start = end;
                for t in targets.iter().filter(|t| t.format as u8 == format) {
                    let socket = if t.addr.is_ipv4() { &v4 } else { &v6 };
                    if let Some(Err(e)) = socket.as_ref().map(|s| s.send_to(line, t.addr)) {
                        self.report(Error::Forward(t.addr, e));
                    }
                }
            }
        }
    }
}

fn spawn(
    name: &str,
    shared: &Arc<Shared>,
    work: impl FnOnce(&Shared) + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    let shared = Arc::clone(shared);
    thread::Builder::new().name(name.into()).spawn(move || {
        WORKER_OF.set(&*shared);
        work(&shared);
    })
}

fn socket(local: SocketAddr) -> io::Result<Arc<UdpSocket>> {
    let s = UdpSocket::bind(local)?;
    if local.is_ipv4() {
        s.set_broadcast(true)?;
    }
    Ok(Arc::new(s))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
