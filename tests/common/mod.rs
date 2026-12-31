#![allow(dead_code)]

use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use logrotate::{Config, Zone};

/// A directory of its own for each test, removed at the end.
pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new() -> Dir {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("logrotate-test-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    pub fn log(&self) -> PathBuf {
        self.0.join("event.log")
    }

    pub fn config(&self) -> Config {
        Config { line_zone: Zone::Utc, ..Config::new(self.log()) }
    }

    /// Names of the stamped files, sorted, which has to mean oldest first.
    pub fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("event.2") && n.ends_with(".log"))
            .collect();
        names.sort();
        names
    }

    /// All stamped files, joined in name order.
    pub fn text(&self) -> String {
        self.files().iter().map(|n| fs::read_to_string(self.0.join(n)).unwrap()).collect()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn receiver() -> UdpSocket {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    s
}

pub fn receive(s: &UdpSocket) -> String {
    let mut buf = [0; 65536];
    let n = s.recv(&mut buf).expect("no datagram");
    String::from_utf8(buf[..n].to_vec()).unwrap()
}

/// Cuts the 24-byte UTC timestamp out of a line.
pub fn without_time(line: &str) -> String {
    let at = line.find("20").unwrap();
    assert!(line.as_bytes()[at + 23] == b'Z', "{line}");
    format!("{}{}", &line[..at], &line[at + 24..])
}

pub fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}
