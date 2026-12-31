//! `cargo bench` — cost of a typical access-log line, 6 fields.
//!
//! "caller" is the time spent in the logging threads, "total" also includes
//! the background threads writing (and sending) everything.

use std::net::UdpSocket;
use std::thread;
use std::time::Instant;

use logrotate::{Config, Logger, Target, info};

const LINES: usize = 1_600_000;

fn run(name: &str, threads: usize, forward: Option<fn(std::net::SocketAddr) -> Target>) {
    let dir = std::env::temp_dir().join(format!("logrotate-bench-{}", std::process::id()));
    let log = Logger::new(Config { max_size: 1 << 30, ..Config::new(dir.join("event.log")) }).unwrap();
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    if let Some(target) = forward {
        log.set_forward(&[target(receiver.local_addr().unwrap())]).unwrap();
    }
    let start = Instant::now();
    thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                for _ in 0..LINES / threads {
                    info!(logger: &log, src = "web", method = "GET", path = "/api/v1/x", status = 200,
                          client_ip = "10.0.0.1", user = "admin", "http");
                }
            });
        }
    });
    let caller = start.elapsed();
    log.close();
    let total = start.elapsed();
    let per_line = |d: std::time::Duration| d.as_nanos() as usize / LINES;
    println!(
        "{name:<18} {threads} threads: caller {:>5} ns/line, total {:>5} ns/line, not forwarded {:>4.1}%",
        per_line(caller),
        per_line(total),
        log.dropped() as f64 / LINES as f64 * 100.0
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

fn main() {
    for threads in [1, 8] {
        run("file", threads, None);
        run("file + text UDP", threads, Some(Target::text));
        run("file + JSON UDP", threads, Some(Target::json));
    }
}
