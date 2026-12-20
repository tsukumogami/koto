//! The test support that stands in for an endpoint keeps tests apart when
//! the system gives one test a port another has let go.
//!
//! `support/refused_addr.rs` keeps the port of an address meant to refuse
//! connections, so no other test's endpoint can start there (koto#1125), and
//! a fake bucket from `support/fake_s3.rs` ignores a request that was sent to
//! another one (koto#1109).

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/refused_addr.rs"]
mod refused_addr;
#[path = "support/test_home.rs"]
mod test_home;

use fake_s3::FakeS3;
use refused_addr::refused_addr;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// One bucket name for every fake bucket here, as the tests in one file
/// share theirs: the name doesn't tell two fake buckets apart.
const BUCKET: &str = "koto-loopback";

/// The address a fake bucket listens on and the path its endpoint carries.
fn parts(s3: &FakeS3) -> (SocketAddr, String) {
    let url = url::Url::parse(&s3.endpoint()).unwrap();
    let addr = url.socket_addrs(|| None).unwrap()[0];
    (addr, url.path().trim_end_matches('/').to_string())
}

/// Send `GET <target>` to `addr` and return everything that comes back.
fn get(addr: SocketAddr, target: &str) -> String {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

#[test]
fn a_refused_address_refuses_every_connection() {
    let addr = refused_addr();
    for _ in 0..20 {
        // The timeout only matters where the address doesn't refuse: there
        // the error is `TimedOut`.
        let e = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionRefused, "{e}");
    }
}

/// Nobody who asks the system for a free port gets a refused address's. The
/// listeners here are made as every fake endpoint in the suite makes its own:
/// std's `TcpListener` on port 0.
///
/// Linux picks ports over its whole range, so with 64 addresses kept and
/// 8,000 listeners started, a helper that let its ports go would be caught
/// nearly every time: each listener has at least 64 chances in 28,000, some
/// 18 hits in all. macOS hands ports out in order and wouldn't come round to
/// these again, so there the test shows nothing and doesn't run.
///
/// A listener on one of these ports by number isn't covered. Linux and macOS
/// can both allow that, and no test here asks for a port by number.
#[cfg(target_os = "linux")]
#[test]
fn no_listener_is_given_a_refused_address() {
    let kept: std::collections::HashSet<SocketAddr> = (0..64).map(|_| refused_addr()).collect();
    for _ in 0..8_000 {
        let given = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        assert!(!kept.contains(&given), "{given} was given out again");
    }
}

/// A request reaches a fake bucket that has taken over the port it was meant
/// for. With another fake bucket's id in its path, or none, it is neither
/// answered nor recorded, though it names the same bucket.
#[test]
fn a_fake_bucket_ignores_a_request_meant_for_another() {
    let here = FakeS3::start(BUCKET);
    let elsewhere = FakeS3::start(BUCKET);
    here.put("a", b"value");
    let (addr, own) = parts(&here);
    let (_, foreign) = parts(&elsewhere);
    let listing = format!("/{BUCKET}/?list-type=2&prefix=a");

    for base in [foreign.as_str(), ""] {
        for target in [format!("/{BUCKET}/a"), listing.clone()] {
            let reply = get(addr, &format!("{base}{target}"));
            assert_eq!(reply, "", "GET {base}{target} was answered");
        }
    }
    assert_eq!(here.requests(), vec![]);

    // The same two requests with its own id are answered and counted.
    let reply = get(addr, &format!("{own}/{BUCKET}/a"));
    assert!(reply.ends_with("value"), "{reply}");
    let reply = get(addr, &format!("{own}{listing}"));
    assert!(reply.contains("<Key>a</Key>"), "{reply}");
    assert_eq!(here.requests().len(), 2, "{:#?}", here.requests());
    assert_eq!(elsewhere.requests(), vec![]);
}
