//! One test only: the global logger exists once per process.

mod common;

use common::*;
use logrotate::{info, warn};

#[test]
fn global_logger() {
    let dir = Dir::new();
    info!("before init: ignored");
    let log = logrotate::init(dir.config()).unwrap();
    assert!(logrotate::init(dir.config()).is_err());
    info!("started");
    std::thread::spawn(|| warn!(n = 1, "from a thread")).join().unwrap();
    drop(log);
    info!("after close: ignored");
    let text: String = dir.text().split_inclusive('\n').map(without_time).collect();
    assert_eq!(text, " INFO started\n WARN from a thread n=1\n");
}
