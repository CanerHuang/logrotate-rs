mod common;

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use common::*;
use logrotate::{Config, Logger, Target, info};

#[test]
fn targets_change_while_running() {
    let dir = Dir::new();
    let (a, b) = (receiver(), receiver());
    let (to_a, to_b) = (Target::json(a.local_addr().unwrap()), Target::text(b.local_addr().unwrap()));
    let log = Logger::new(dir.config()).unwrap();

    info!(logger: &log, "file only");
    log.set_forward(&[to_a]).unwrap();
    info!(logger: &log, "a");
    log.flush();
    log.set_forward(&[to_a, to_b]).unwrap();
    assert_eq!(log.forward(), [to_a, to_b]);
    info!(logger: &log, "a and b");
    log.flush();
    log.set_forward(&[to_b]).unwrap();
    info!(logger: &log, "b");
    log.flush();
    log.set_forward(&[]).unwrap();
    info!(logger: &log, "file only");
    log.close();

    assert!(receive(&a).ends_with("\"message\":\"a\"}\n"));
    assert!(receive(&a).ends_with("\"message\":\"a and b\"}\n"));
    assert!(receive(&b).ends_with(" INFO a and b\n"));
    assert!(receive(&b).ends_with(" INFO b\n"));
    for s in [&a, &b] {
        s.set_nonblocking(true).unwrap();
        assert_eq!(s.recv(&mut [0; 100]).unwrap_err().kind(), ErrorKind::WouldBlock);
    }
    assert_eq!(dir.text().lines().count(), 5);
    assert!(log.set_forward(&[to_a]).is_err(), "closed");
}

#[test]
fn ipv6_next_to_ipv4() {
    let Ok(six) = UdpSocket::bind("[::1]:0") else { return };
    six.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let four = receiver();
    let dir = Dir::new();
    let log = Logger::new(dir.config()).unwrap();
    log.set_forward(&[Target::text(six.local_addr().unwrap()), Target::text(four.local_addr().unwrap())])
        .unwrap();
    info!(logger: &log, "both");
    log.close();
    assert_eq!(receive(&six), receive(&four));
}

#[test]
fn one_failing_target_does_not_affect_the_others() {
    let dir = Dir::new();
    let good = receiver();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&errors);
    // The callback logs into the logger it belongs to: ignored, not a deadlock.
    let own: Arc<OnceLock<Logger>> = Arc::default();
    let inner = Arc::clone(&own);
    let log = own.get_or_init(|| {
        Logger::new(Config {
            on_error: Some(Box::new(move |e| {
                seen.lock().unwrap().push(e.to_string());
                if let Some(log) = inner.get() {
                    info!(logger: log, "from the callback");
                    log.flush();
                    log.close();
                }
            })),
            ..dir.config()
        })
        .unwrap()
    });
    // Port 0 cannot be sent to.
    let bad: SocketAddr = "127.0.0.1:0".parse().unwrap();
    log.set_forward(&[Target::text(bad), Target::text(good.local_addr().unwrap())]).unwrap();
    info!(logger: log, "one");
    info!(logger: log, "two");
    log.close();
    assert!(receive(&good).ends_with(" one\n"));
    assert!(receive(&good).ends_with(" two\n"));
    let errors = errors.lock().unwrap();
    assert_eq!(errors.len(), 2);
    assert!(errors[0].starts_with("forward to 127.0.0.1:0: "), "{errors:?}");
    assert_eq!(dir.text().lines().count(), 2);
}

#[test]
fn a_full_queue_drops_and_counts_but_the_file_has_all() {
    let dir = Dir::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let sent = Arc::clone(&calls);
    let log = Logger::new(Config {
        forward_queue: 10,
        // Every send fails slowly, which holds up the forward thread.
        on_error: Some(Box::new(move |_| {
            sent.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(5));
        })),
        ..dir.config()
    })
    .unwrap();
    log.set_forward(&[Target::json("127.0.0.1:0".parse::<SocketAddr>().unwrap())]).unwrap();
    for i in 0..1000 {
        info!(logger: &log, i = i, "x");
    }
    log.close();
    let dropped = log.dropped() as usize;
    assert!(dropped > 900, "{dropped}");
    assert_eq!(dropped + calls.load(Ordering::Relaxed), 1000);
    assert_eq!(dir.text().lines().count(), 1000);
}
