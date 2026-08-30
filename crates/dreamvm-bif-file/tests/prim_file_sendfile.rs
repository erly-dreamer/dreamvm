//! Tests for `prim_file:sendfile/8`.
//!
//! ## Test strategy
//!
//! The sendfile BIF returns `NativeOutcome::Trap` in-scheduler and falls back to
//! `NativeOutcome::Return` (via `block_on`) off-slot.  Tests run off-slot with a
//! tokio multi-thread runtime in scope (`rt().enter()`), which means the BIF
//! body can reach `Handle::current()` and drives the async future synchronously.
//!
//! Each test:
//!   1. Builds a connected socket pair using `std::net` directly (bypassing
//!      the gen_tcp BIF layer) via `dreamvm_bif_inet::extract_socket_fd`'s
//!      inverse: we register a `SocketState` wrapping a `TcpStream` the same
//!      way `bif_accept_1` does.  This avoids the gen_tcp BIF trap path and
//!      keeps test setup synchronous.
//!   2. Opens a real file via `prim_file:open/2` BIF shim.
//!   3. Calls the `sendfile/8` shim.
//!   4. Reads back what the peer received and asserts correctness.
//!
//! ## OTP reference
//!
//! `erts/preloaded/src/prim_file.erl:420` `sendfile/8`.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::io::Write;
use std::sync::OnceLock;

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Tokio runtime (shared across all tests in this binary)
// ---------------------------------------------------------------------------

/// A single multi-threaded tokio runtime so `trap_io_sendfile`'s off-slot
/// `block_on` can drive the spawned task.  Tests call `rt().enter()` before
/// invoking BIF shims that need `Handle::current()`.
fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
}

// ---------------------------------------------------------------------------
// BIF lookup helpers
// ---------------------------------------------------------------------------

fn lookup_file_bif(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF {module}:{function}/{arity} not registered"))
}

fn lookup_inet_bif(
    module: &str,
    function: &str,
    arity: u32,
) -> &'static dreamvm_bif_inet::BifEntry {
    dreamvm_bif_inet::BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("inet BIF {module}:{function}/{arity} not registered"))
}

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn int_term(n: i64) -> Term {
    Term::from(n)
}

fn nil() -> Term {
    Term::nil()
}

fn binary_term(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn list1(a: Term) -> Term {
    Term::cons(a, Term::nil())
}

/// Extract the `Term` from a `NativeOutcome`, panicking on `Trap`.
fn expect_bif_term(br: NativeOutcome) -> Term {
    match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(exc) => panic!("unexpected NativeOutcome::Except: {exc:?}"),
        NativeOutcome::Trap(_) => panic!("unexpected Trap off-slot"),
        NativeOutcome::Yielding(_) => panic!("unexpected Yielding off-slot"),
        NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
        NativeOutcome::AwaitMailbox(_) => panic!("unexpected AwaitMailbox"),
    }
}

/// Unwrap `{ok, V}` from a reply term.
fn expect_ok(reply: Term) -> Term {
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems.len(), 2, "expected 2-tuple, got {reply:?}");
        assert_eq!(elems[0], atom_term("ok"), "expected ok, got {reply:?}");
        elems[1].clone()
    } else {
        panic!("expected ok tuple, got {reply:?}");
    }
}

// ---------------------------------------------------------------------------
// Socket pair via gen_tcp BIF shims
// ---------------------------------------------------------------------------

/// Build a connected socket pair using the gen_tcp BIF shims.
///
/// Returns `(server_socket_term, client_std)` where `server_socket_term` is a
/// registered DREAM socket resource (suitable as the `Socket` arg in
/// `prim_file:sendfile/8`) and `client_std` is the peer `std::net::TcpStream`
/// for reading back the sent bytes.
///
/// Internally: listen on a random port, spawn a connecting std-client thread,
/// then call `gen_tcp:accept/1` (off-slot -> `block_on`). The accepted DREAM
/// socket is what sendfile writes to; the std client reads it.
fn make_socket_pair() -> (Term, std::net::TcpStream) {
    let listen_bif = lookup_inet_bif("gen_tcp", "listen", 2);
    let accept_bif = lookup_inet_bif("gen_tcp", "accept", 1);
    let port_bif = lookup_inet_bif("inet", "port", 1);

    // Listen on port 0.
    let listen_reply = expect_bif_term((listen_bif.func)(&[int_term(0), nil()]));
    let listener_term = expect_ok(listen_reply);

    // Get the bound port.
    let port_reply = expect_bif_term((port_bif.func)(std::slice::from_ref(&listener_term)));
    let port = if let ReprView::Int(n) = expect_ok(port_reply).view() {
        n as u16
    } else {
        panic!("expected port integer");
    };

    let addr = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), port);

    // Spawn the std client before blocking on accept.
    let (client_tx, client_rx) = std::sync::mpsc::channel::<std::net::TcpStream>();
    std::thread::spawn(move || {
        let s = std::net::TcpStream::connect(addr).expect("client connect");
        client_tx.send(s).unwrap();
    });

    // Accept (drives via block_on off-slot).
    let accept_reply = expect_bif_term((accept_bif.func)(&[listener_term]));
    let server_socket_term = expect_ok(accept_reply);

    let client = client_rx.recv().expect("client stream");
    (server_socket_term, client)
}

// ---------------------------------------------------------------------------
// File fixture helpers
// ---------------------------------------------------------------------------

fn open_fixture(dir: &TempDir, name: &str, content: &[u8]) -> Term {
    let path = dir.path().join(name);
    let mut f = std::fs::File::create(&path).expect("create fixture");
    f.write_all(content).expect("write fixture");
    drop(f);

    let open_bif = lookup_file_bif("prim_file", "open", 2);
    let path_term = binary_term(path.to_str().unwrap().as_bytes());
    let modes = list1(atom_term("read"));
    let reply = (open_bif.func)(&[path_term, modes]);
    expect_ok(expect_bif_term(reply))
}

fn close_fd(fd: &Term) {
    let close_bif = lookup_file_bif("prim_file", "close", 1);
    let _ = (close_bif.func)(std::slice::from_ref(fd));
}

// ---------------------------------------------------------------------------
// sendfile BIF helper
// ---------------------------------------------------------------------------

fn call_sendfile(fd: &Term, socket: &Term, offset: i64, bytes: i64) -> NativeOutcome {
    let sendfile_bif = lookup_file_bif("prim_file", "sendfile", 8);
    (sendfile_bif.func)(&[
        fd.clone(),
        socket.clone(),
        int_term(offset),
        int_term(bytes),
        int_term(0), // chunk_size: 0 = default
        nil(),       // headers: []
        nil(),       // trailers: []
        nil(),       // flags: []
    ])
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Full-file sendfile: send a small file entirely, verify bytes received equal
/// the file content and the returned byte count is correct.
///
/// OTP reference: `prim_file.erl:420` with Bytes=0 (whole file from offset).
#[test]
fn sendfile_whole_file_matches_content() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    let content = b"hello from sendfile test";

    let fd = open_fixture(&dir, "whole.txt", content);
    let (server_sock, mut client) = make_socket_pair();

    // sendfile with offset=0, bytes=0 (whole file).
    let reply = expect_bif_term(call_sendfile(&fd, &server_sock, 0, 0));

    // Expect {ok, BytesSent}.
    let sent = expect_ok(reply);
    let sent_n = if let ReprView::Int(n) = sent.view() {
        n as usize
    } else {
        panic!("expected integer bytes-sent, got {sent:?}");
    };
    assert_eq!(sent_n, content.len(), "bytes-sent count mismatch");

    // Read back from the client side.
    let mut received = vec![0u8; content.len() + 64];
    let n = std::io::Read::read(&mut client, &mut received).expect("client read");
    assert_eq!(
        &received[..n],
        content,
        "received bytes must match file content"
    );

    close_fd(&fd);
}

/// Partial sendfile with explicit Offset and Bytes: send a slice of the file.
///
/// OTP reference: `prim_file.erl:420` with non-zero Offset and Bytes.
#[test]
fn sendfile_partial_offset_and_bytes() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    // 26 bytes: 'a'..'z'
    let content: Vec<u8> = (b'a'..=b'z').collect();

    let fd = open_fixture(&dir, "partial.txt", &content);
    let (server_sock, mut client) = make_socket_pair();

    // Send bytes 5..15 (offset=5, count=10).
    let reply = expect_bif_term(call_sendfile(&fd, &server_sock, 5, 10));
    let sent = expect_ok(reply);
    let sent_n = if let ReprView::Int(n) = sent.view() {
        n as usize
    } else {
        panic!("expected integer, got {sent:?}");
    };
    assert_eq!(sent_n, 10, "should send exactly 10 bytes");

    let mut received = vec![0u8; 20];
    let n = std::io::Read::read(&mut client, &mut received).expect("client read");
    assert_eq!(&received[..n], &content[5..15], "partial slice mismatch");

    close_fd(&fd);
}

/// `sendfile/8` with non-empty Headers returns `{error, enotsup}`.
///
/// OTP reference: `prim_file.erl:438` -- the fallback clause for
/// non-`[], [], _` Headers/Trailers/Flags.
#[test]
fn sendfile_nonempty_headers_returns_enotsup() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    let fd = open_fixture(&dir, "hdr.txt", b"dummy");
    let (server_sock, _client) = make_socket_pair();

    let sendfile_bif = lookup_file_bif("prim_file", "sendfile", 8);
    let non_empty_headers = list1(binary_term(b"X-Header: val\r\n"));
    let reply = expect_bif_term((sendfile_bif.func)(&[
        fd.clone(),
        server_sock,
        int_term(0),
        int_term(0),
        int_term(0),
        non_empty_headers, // non-nil headers -> enotsup
        nil(),
        nil(),
    ]));

    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems[0], atom_term("error"), "expected error tuple");
        assert_eq!(elems[1], atom_term("enotsup"), "expected enotsup");
    } else {
        panic!("expected error tuple, got {reply:?}");
    }

    close_fd(&fd);
}

/// A non-integer `Bytes` argument returns `{error, badarg}`.
///
/// OTP's `prim_inet:sendfile/4` guards `not is_integer(Length) -> {error,
/// badarg}` (`erts/preloaded/src/prim_inet.erl:729-735`), and
/// `prim_file:sendfile/8` wraps the call in `catch error:badarg -> {error,
/// badarg}` (`erts/preloaded/src/prim_file.erl:432-437`). The atom `infinity`
/// is NOT a whole-file shorthand -- only the integer `0` is.
#[test]
fn sendfile_atom_bytes_is_badarg() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    let fd = open_fixture(&dir, "atombytes.txt", b"data");
    let (server_sock, _client) = make_socket_pair();

    let sendfile_bif = lookup_file_bif("prim_file", "sendfile", 8);
    let reply = expect_bif_term((sendfile_bif.func)(&[
        fd.clone(),
        server_sock,
        int_term(0),
        atom_term("infinity"), // non-integer Bytes -> badarg, NOT whole-file
        int_term(0),
        nil(),
        nil(),
        nil(),
    ]));
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems[0], atom_term("error"), "expected error tuple");
        assert_eq!(elems[1], atom_term("badarg"), "expected badarg");
    } else {
        panic!("expected error tuple, got {reply:?}");
    }

    close_fd(&fd);
}

/// Calling `sendfile/8` on an already-closed file handle returns `{error, ebadf}`.
#[test]
fn sendfile_closed_fd_returns_ebadf() {
    let _guard = rt().enter();
    let dir = TempDir::new().unwrap();
    let fd = open_fixture(&dir, "closed.txt", b"data");
    let (server_sock, _client) = make_socket_pair();

    // Close the fd first.
    close_fd(&fd);

    let reply = expect_bif_term(call_sendfile(&fd, &server_sock, 0, 0));
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems[0], atom_term("error"), "expected error tuple");
        assert_eq!(elems[1], atom_term("ebadf"), "expected ebadf");
    } else {
        panic!("expected error tuple, got {reply:?}");
    }
}
