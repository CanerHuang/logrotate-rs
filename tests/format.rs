//! Expected lines are the output of the Go version for the same entries.

mod common;

use std::fmt;
use std::time::{Duration, UNIX_EPOCH};

use common::*;
use logrotate::{Level, Logger, Target, debug, error, info, trace, warn};

/// What `write` logs, as (file, JSON datagrams), without timestamps.
fn output(write: impl Fn(&Logger)) -> (String, String) {
    let dir = Dir::new();
    let (json, text) = (receiver(), receiver());
    let log = Logger::new(dir.config()).unwrap();
    log.set_forward(&[Target::json(json.local_addr().unwrap()), Target::text(text.local_addr().unwrap())])
        .unwrap();
    write(&log);
    log.close();
    let file = dir.text();
    let lines: Vec<&str> = file.split_inclusive('\n').collect();
    let mut objects = String::new();
    for line in &lines {
        assert_eq!(receive(&text), *line, "text datagrams equal the file");
        objects += &without_time(&receive(&json));
    }
    (lines.iter().map(|l| without_time(l)).collect(), objects)
}

#[test]
fn common_fields() {
    let (text, json) = output(|log| {
        let user = String::new();
        info!(logger: log, src = "web", method = "GET", status = 200, latency = Duration::from_nanos(1_234_567),
              ok = true, f = 1.5, user = &user, "http");
    });
    assert_eq!(text, " INFO http src=web method=GET status=200 latency=1.234567 ok=true f=1.5 user=\n");
    assert_eq!(
        json,
        "{\"time\":\"\",\"level\":\"info\",\"src\":\"web\",\"method\":\"GET\",\"status\":200,\
         \"latency\":1.234567,\"ok\":true,\"f\":1.5,\"user\":\"\",\"message\":\"http\"}\n"
    );
}

#[test]
fn escaping() {
    let (text, json) = output(|log| {
        warn!(logger: log, s = "q\"b\\ nl\n tab\t ctl\u{1} é <&>'", none = None::<&str>, "line1\nline2");
    });
    // Unlike the Go version, a line break never splits an entry.
    assert_eq!(text, " WARN line1\\nline2 s=q\"b\\ nl\\n tab\t ctl\u{1} é <&>' none=null\n");
    assert_eq!(
        json,
        "{\"time\":\"\",\"level\":\"warn\",\"s\":\"q\\\"b\\\\ nl\\n tab\\t ctl\\u0001 é \\u003c&>\\u0027\",\
         \"none\":null,\"message\":\"line1\\nline2\"}\n"
    );
}

#[test]
fn numbers() {
    let (text, _) = output(|log| {
        info!(logger: log, a = i64::MIN, b = u64::MAX, c = 0.1, d = 1e21, e = 1.5e-7, f = 3.0, g = -0.0,
              h = f64::NAN, i = f64::NEG_INFINITY, "n");
        info!(logger: log, a = Duration::from_secs(90), b = Duration::from_nanos(1),
              t = UNIX_EPOCH, u = UNIX_EPOCH + Duration::from_millis(1500), "t");
    });
    assert_eq!(
        text,
        " INFO n a=-9223372036854775808 b=18446744073709551615 c=0.1 d=1e+21 e=1.5e-7 f=3 g=-0 h=NaN i=-Inf\n \
         INFO t a=90000 b=0.000001 t=1970-01-01T00:00:00Z u=1970-01-01T00:00:01.5Z\n"
    );
    let (_, json) = output(|log| info!(logger: log, h = f64::NAN, t = UNIX_EPOCH, ""));
    // An empty message is left out of the JSON.
    assert_eq!(json, "{\"time\":\"\",\"level\":\"info\",\"h\":\"NaN\",\"t\":\"1970-01-01T00:00:00Z\"}\n");
}

#[test]
fn macro_syntax_and_levels() {
    let (text, _) = output(|log| {
        let (n, e) = (5, std::io::Error::other("boom\nx"));
        error!(logger: log, error = %e, "client.ip" = "10.0.0.1", "n={n} {}", "arg");
        info!(logger: log, "plain {n}");
        info!(logger: log, a = 1, "last",);
        debug!(logger: log, "hidden");
        trace!(logger: log, "hidden");
        assert!(!log.enabled(Level::Debug));
    });
    assert_eq!(text, " ERROR n=5 arg error=boom\\nx client.ip=10.0.0.1\n INFO plain 5\n INFO last a=1\n");
}

#[test]
fn values_may_log_themselves() {
    struct Nested<'a>(&'a Logger);
    impl fmt::Display for Nested<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            info!(logger: self.0, "inner");
            f.write_str("outer value")
        }
    }
    let dir = Dir::new();
    let log = Logger::new(dir.config()).unwrap();
    info!(logger: &log, v = %Nested(&log), "outer");
    log.close();
    let text: String = dir.text().split_inclusive('\n').map(without_time).collect();
    assert_eq!(text, " INFO inner\n INFO outer v=outer value\n");
}
