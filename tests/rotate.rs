mod common;

use std::fs;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use common::*;
use logrotate::{Config, Logger, info};

#[test]
fn files_stay_within_the_limit_and_nothing_is_lost() {
    let dir = Dir::new();
    let log = Logger::new(Config { max_size: 10_000, max_backups: 1000, ..dir.config() }).unwrap();
    // All within a second, which the Go version puts into a single file.
    for i in 0..5000 {
        info!(logger: &log, i = i, "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
    }
    log.close();

    let files = dir.files();
    assert!(files.len() > 30, "{}", files.len());
    for f in &files {
        let len = fs::metadata(dir.0.join(f)).unwrap().len();
        assert!(len <= 10_000, "{f}: {len}");
        assert!(read(&dir.0.join(f)).ends_with('\n'), "{f} ends in the middle of a line");
    }
    // Name order is age order: that is how readers find the newest lines.
    for (i, line) in dir.text().lines().enumerate() {
        assert!(line.ends_with(&format!(" i={i}")), "line {i}: {line}");
    }
    assert_eq!(dir.text().lines().count(), 5000);
}

#[test]
fn old_files_are_deleted_and_the_link_is_current() {
    let dir = Dir::new();
    let unrelated = ["event.error.log", "event.2026.log", "other.2026-01-01T00-00-00.log"];
    for name in unrelated {
        fs::write(dir.0.join(name), "keep").unwrap();
    }
    let log = Logger::new(Config { max_size: 500, max_backups: 3, ..dir.config() }).unwrap();
    for i in 0..200 {
        info!(logger: &log, i = i, "message");
    }
    log.close();

    let stamped: Vec<_> = dir.files().into_iter().filter(|f| f != "event.2026.log").collect();
    assert_eq!(stamped.len(), 4);
    assert_eq!(fs::read_link(dir.log()).unwrap().to_str(), stamped.last().map(String::as_str));
    assert!(read(&dir.log()).ends_with(" i=199\n"));
    for name in unrelated {
        assert_eq!(read(&dir.0.join(name)), "keep");
    }
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 4 + 1 + unrelated.len(), "no temporary files stay");
}

#[test]
fn a_restart_continues_the_newest_file() {
    let dir = Dir::new();
    for boot in 0..6 {
        let log = Logger::new(Config { max_backups: 3, ..dir.config() }).unwrap();
        info!(logger: &log, boot = boot, "started");
    } // dropping closes
    assert_eq!(dir.files().len(), 1);
    assert_eq!(dir.text().lines().count(), 6);

    // Full: the next start opens a new file.
    let log = Logger::new(Config { max_size: 10, ..dir.config() }).unwrap();
    info!(logger: &log, "next");
    log.close();
    assert_eq!(dir.files().len(), 2);
}

#[test]
fn a_cut_off_line_does_not_swallow_the_next_one() {
    let dir = Dir::new();
    fs::write(dir.0.join("event.2020-01-01T00-00-00.log"), "whole\ncut o").unwrap();
    let log = Logger::new(dir.config()).unwrap();
    info!(logger: &log, "next");
    log.close();
    let text = dir.text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[..2], ["whole", "cut o"]);
    assert_eq!(without_time(lines[2]), " INFO next");
}

#[test]
fn names_keep_their_order_when_the_clock_was_ahead() {
    let dir = Dir::new();
    fs::write(dir.0.join("event.2999-12-31T00-00-00.999.log"), "a line from the future\n").unwrap();
    let log = Logger::new(Config { max_size: 30, ..dir.config() }).unwrap();
    info!(logger: &log, "one");
    log.flush();
    info!(logger: &log, "two");
    log.close();
    let text = dir.text();
    let last: Vec<&str> = text.lines().map(|l| l.rsplit(' ').next().unwrap()).collect();
    assert_eq!(last, ["future", "one", "two"]);
}

#[test]
fn a_line_larger_than_the_limit_is_written_whole() {
    let dir = Dir::new();
    let log = Logger::new(Config { max_size: 100, ..dir.config() }).unwrap();
    let big = "x".repeat(3 << 20);
    info!(logger: &log, "small");
    info!(logger: &log, "{big}");
    info!(logger: &log, "small");
    log.close();
    let sizes: Vec<u64> = dir.files().iter().map(|f| fs::metadata(dir.0.join(f)).unwrap().len()).collect();
    assert_eq!(sizes, [36, 31 + (3 << 20), 36]);
}

#[test]
fn a_plain_file_in_place_of_the_link_is_kept() {
    let dir = Dir::new();
    fs::write(dir.log(), "from another logger\n").unwrap();
    let log = Logger::new(dir.config()).unwrap();
    info!(logger: &log, "new");
    log.close();
    assert!(fs::symlink_metadata(dir.log()).unwrap().is_symlink());
    assert!(dir.text().starts_with("from another logger\n"));
}

#[test]
fn opening_reports_errors() {
    let dir = Dir::new();
    let missing = dir.0.join("a/b/event.log");
    let c = Config { create_dir: false, ..Config::new(&missing) };
    assert_eq!(Logger::new(c).err().unwrap().kind(), ErrorKind::NotFound);
    Logger::new(Config::new(&missing)).unwrap();
    assert!(missing.exists());
    assert_eq!(Logger::new(Config::new("/")).err().unwrap().kind(), ErrorKind::InvalidInput);
}

#[test]
fn rotation_failures_are_reported_and_keep_the_lines() {
    let dir = Dir::new();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&errors);
    let sub = dir.0.join("logs");
    fs::create_dir(&sub).unwrap();
    let log = Logger::new(Config {
        max_size: 40,
        create_dir: false,
        on_error: Some(Box::new(move |e| {
            seen.lock().unwrap().push(e.to_string());
            panic!("a panic in the callback must not stop the writer");
        })),
        ..Config::new(sub.join("event.log"))
    })
    .unwrap();
    info!(logger: &log, "one");
    log.flush();
    let moved = dir.0.join("moved");
    fs::rename(&sub, &moved).unwrap();
    info!(logger: &log, "two");
    log.flush();
    assert!(errors.lock().unwrap()[0].starts_with("log file: "), "{:?}", errors.lock().unwrap());
    // The directory is back: rotation works again.
    fs::rename(&moved, &sub).unwrap();
    info!(logger: &log, "three");
    log.close();
    let files = fs::read_dir(&sub).unwrap().count();
    assert_eq!(files, 3, "two files and the link");
}

#[test]
fn concurrent_writers_with_flush_and_close() {
    let dir = Dir::new();
    let log = Logger::new(Config { max_size: 100_000, max_backups: 1000, ..dir.config() }).unwrap();
    thread::scope(|s| {
        for t in 0..8 {
            let log = &log;
            s.spawn(move || {
                for i in 0..5000 {
                    info!(logger: log, t = t, i = i, "x");
                    if i % 1000 == 0 {
                        log.flush();
                    }
                }
            });
        }
    });
    log.close();
    log.close();
    info!(logger: &log, "ignored");
    log.flush();

    let mut next = [0; 8];
    for line in dir.text().lines() {
        let mut v = line.rsplit(' ').map(|f| f.split_once('=').unwrap().1.parse::<usize>().unwrap());
        let (i, t) = (v.next().unwrap(), v.next().unwrap());
        assert_eq!(i, next[t], "thread {t}: lines are in order");
        next[t] += 1;
    }
    assert_eq!(next, [5000; 8]);
}

#[test]
fn closing_while_others_write() {
    let dir = Dir::new();
    let log = Logger::new(dir.config()).unwrap();
    thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| (0..20_000).for_each(|i| info!(logger: &log, i = i, "spam")));
            s.spawn(|| {
                thread::sleep(Duration::from_millis(1));
                log.close();
            });
        }
    });
    assert!(dir.text().ends_with('\n'));
}
