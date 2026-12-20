//! A loopback address that refuses connections for as long as the test
//! process runs, for a test that needs an endpoint nothing answers.
//!
//! Include it from a test file with
//!
//! ```ignore
//! #[path = "support/refused_addr.rs"]
//! mod refused_addr;
//! ```
//!
//! Binding `127.0.0.1:0`, dropping the listener and using its address isn't
//! enough: the system can give the port to the next program that asks for
//! one, such as another test's fake bucket, which then answers
//! (koto#1125). [`refused_addr`] keeps the port instead. It accepts one
//! connection, closes the listener and leaves the accepted end open. Nothing
//! listens on the port, so a connection to it is refused, and the port is
//! still in use, so nobody who asks the system for a free port is given it.
//!
//! The two simpler ways to keep the port don't do this. macOS doesn't refuse
//! a connection to a socket that is bound and never listens: it drops it, and
//! the client waits for its own timeout. A listener that closes whatever it
//! accepts gives the client a connection that breaks, not a refused one.

#![allow(dead_code)]

use std::net::{SocketAddr, TcpListener, TcpStream};

/// A `127.0.0.1` address that refuses connections. Its port isn't given to
/// anyone else before this process exits, so the caller has nothing to keep
/// alive.
pub fn refused_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let _client = TcpStream::connect(addr).expect("connect to the listener");
    let (accepted, _) = listener.accept().expect("accept");
    // Never closed: this socket is what keeps the port.
    std::mem::forget(accepted);
    addr
}

/// `http://127.0.0.1:<port>` for a [`refused_addr`].
pub fn refused_endpoint() -> String {
    format!("http://{}", refused_addr())
}
