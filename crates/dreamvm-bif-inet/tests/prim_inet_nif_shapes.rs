//! NIF-surface shape tests for the `prim_inet:*` BIFs (v0.6 fabrication sweep).
//!
//! DREAM does not drive sockets through the C `inet_drv` port driver -- it
//! creates sockets via native `gen_tcp:*` / `gen_udp:*` BIFs. The `prim_inet`
//! entry points that the kernel `on_load` / `peer` paths call are therefore
//! registered as permanent stubs. This file pins their EXACT return shapes
//! against the OTP contract so a future edit cannot silently fabricate a
//! shape a real caller would choke on.
//!
//! Every test drives the *registered BIF* through the real `BifTable` using
//! the argument shapes the OTP `prim_inet.erl` wrappers actually pass.
//!
//! OTP sources:
//! - `erts/preloaded/src/prim_inet.erl` (`open/3`, `open/4`, `async_accept/2`)
//! - `erts/emulator/drivers/common/inet_drv.c` (the C driver these wrap)
//!
//! ## Shape contract pinned here
//!
//! | BIF                       | OTP return union                          | DREAM stub |
//! |---------------------------|-------------------------------------------|------------|
//! | `prim_inet:open/3`        | `{ok, Socket} \| {error, Reason}`         | `{error, eafnosupport}` |
//! | `prim_inet:open/4`        | `{ok, Socket} \| {error, Reason}`         | `{error, eafnosupport}` |
//! | `prim_inet:async_accept/2`| `{ok, Ref} \| {error, Reason}`            | depends on runtime |
//!
//! `{error, eafnosupport}` is one arm of the OTP `open/3,4` return union (a
//! valid POSIX errno atom the C driver itself can return), so a caller that
//! pattern-matches `{ok, S} | {error, R}` takes the error arm cleanly. The
//! bug class this sweep guards against would be returning a BARE atom or a
//! mis-shaped tuple that misses both arms.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_inet::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

/// Dispatch `prim_inet:Fn/arity` through the real inet `BifTable`.
fn call(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("prim_inet", func, args.len() as u32)
        .unwrap_or_else(|| panic!("prim_inet:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args).map(|br| match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => unreachable!("Except is surfaced via the outer Err, not Ok"),
        NativeOutcome::Trap(_) => unreachable!("prim_inet open stubs do not trap"),
        NativeOutcome::Yielding(_) => unreachable!("prim_inet open stubs do not yield CPU work"),
        NativeOutcome::ApplyFunCall { .. } => unreachable!("unexpected ApplyFunCall"),
        NativeOutcome::AwaitMailbox(_) => unreachable!("prim_inet open stubs do not await"),
    })
}

/// Assert a term is the 2-tuple `{error, Reason}` and return the reason atom name.
fn expect_error_tuple(t: &Term) -> String {
    match t.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match (elems[0].view(), elems[1].view()) {
            (ReprView::Atom(tag), ReprView::Atom(reason)) if tag.atom().as_str() == "error" => {
                reason.atom().as_str().to_string()
            }
            _ => panic!("expected {{error, Atom}}, got {t:?}"),
        },
        _ => panic!("expected a 2-tuple {{error, Reason}}, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// prim_inet:open/3
//
// OTP wrapper: `prim_inet.erl` `open(Protocol, Family, Type)` ->
//   `open(Protocol, Family, Type, [], ?INET_REQ_OPEN, [enc_family, enc_type])`.
// OTP return union: `{ok, Socket} | {error, Reason}`.
// DREAM stub: `{error, eafnosupport}` -- a valid error-arm shape.
// ---------------------------------------------------------------------------

/// `prim_inet:open(tcp, inet, stream)` -- the kernel boot call shape.
///
/// Must return a 2-tuple `{error, Reason}` (the error arm of the OTP union),
/// never a bare atom and never a tuple of the wrong arity.
#[test]
fn open_3_returns_error_tuple_with_wrapper_shape() {
    let t = BifTable::new();
    let result = call(
        &t,
        "open",
        &[atom_term("tcp"), atom_term("inet"), atom_term("stream")],
    )
    .expect("prim_inet:open/3 must not raise");
    let reason = expect_error_tuple(&result);
    assert_eq!(
        reason, "eafnosupport",
        "prim_inet:open/3 stub must return {{error, eafnosupport}}; \
         OTP union is {{ok, Socket}} | {{error, Reason}} (prim_inet.erl open/3)"
    );
}

// ---------------------------------------------------------------------------
// prim_inet:open/4
//
// OTP wrapper: `prim_inet.erl` `open(Protocol, Family, Type, Opts)`.
// Same return union as open/3.
// ---------------------------------------------------------------------------

/// `prim_inet:open(tcp, inet, stream, [])` -- the 4-arg wrapper call shape.
#[test]
fn open_4_returns_error_tuple_with_wrapper_shape() {
    let t = BifTable::new();
    let result = call(
        &t,
        "open",
        &[
            atom_term("tcp"),
            atom_term("inet"),
            atom_term("stream"),
            Term::nil(),
        ],
    )
    .expect("prim_inet:open/4 must not raise");
    let reason = expect_error_tuple(&result);
    assert_eq!(
        reason, "eafnosupport",
        "prim_inet:open/4 stub must return {{error, eafnosupport}}"
    );
}

// ---------------------------------------------------------------------------
// Registration coverage
// ---------------------------------------------------------------------------

/// All three `prim_inet:*` entry points the kernel/peer paths call are
/// registered. `async_accept/2` requires a tokio runtime + live scheduler
/// for its full delivery path, so its behaviour is exercised by the inet
/// integration suites; here we only assert it is wired.
#[test]
fn prim_inet_entry_points_are_registered() {
    let t = BifTable::new();
    for (func, arity) in [("open", 3u32), ("open", 4), ("async_accept", 2)] {
        assert!(
            t.lookup("prim_inet", func, arity).is_some(),
            "prim_inet:{func}/{arity} must be registered"
        );
    }
}

/// The modern `socket` API is native (v0.7, ADR 0025) but the intercept lives
/// on the `prim_socket` *public* functions, NOT the `socket` module: `socket.erl`
/// is real Erlang bytecode that DREAM loads and runs, and it calls
/// `prim_socket:open/4` etc. cross-module (which the BIF table dispatches). So
/// `socket:open/2,3`, `socket:bind/2`, ... must NOT be BIFs -- registering them
/// would shadow the `socket.erl` driver logic (timeouts, the `?socket(_)` handle
/// wrapping, argument validation). This test pins that the intercept boundary
/// stays at `prim_socket` and never creeps up to the `socket` module.
///
/// OTP: `lib/kernel/src/socket.erl` (Erlang) over
/// `erts/preloaded/src/prim_socket.erl` (the intercepted public API).
#[test]
fn socket_module_functions_are_not_registered_intercept_is_prim_socket() {
    let t = BifTable::new();
    assert!(
        t.lookup("socket", "open", 2).is_none(),
        "socket:open/2 must NOT be a BIF -- the native intercept is on prim_socket, \
         socket.erl stays real bytecode"
    );
    assert!(
        t.lookup("socket", "open", 3).is_none(),
        "socket:open/3 must NOT be a BIF -- the native intercept is on prim_socket"
    );
    assert!(
        t.lookup("socket", "bind", 2).is_none(),
        "socket:bind/2 must NOT be a BIF"
    );
    assert!(
        t.lookup("socket", "close", 1).is_none(),
        "socket:close/1 must NOT be a BIF"
    );
    assert!(
        t.lookup("socket", "info", 0).is_none(),
        "socket:info/0 must NOT be a BIF"
    );
    // The native host DOES register the prim_socket public API (cross-module
    // call targets from socket.erl).
    assert!(
        t.lookup("prim_socket", "open", 4).is_some(),
        "prim_socket:open/4 must be registered -- the native socket host entry point"
    );
    assert!(
        t.lookup("prim_socket", "recv", 4).is_some(),
        "prim_socket:recv/4 must be registered"
    );
    assert!(
        t.lookup("prim_socket", "recvmmsg", 6).is_some(),
        "prim_socket:recvmmsg/6 must be registered -- the multi-message datagram receive"
    );
    assert!(
        t.lookup("prim_socket", "info", 0).is_some(),
        "prim_socket:info/0 must be registered"
    );
    assert!(
        t.lookup("prim_socket", "info", 1).is_some(),
        "prim_socket:info/1 must be registered"
    );
    for (func, arity) in [
        ("supports", 0u32),
        ("supports", 1),
        ("supports", 2),
        ("is_supported", 1),
        ("is_supported", 2),
    ] {
        assert!(
            t.lookup("prim_socket", func, arity).is_some(),
            "prim_socket:{func}/{arity} must be registered"
        );
    }
}

/// The native `prim_net` host registers the public `prim_net` API that
/// `net.erl` calls cross-module, and does NOT creep up to the `net` module
/// (which stays real bytecode). Mirrors the `prim_socket` boundary test above.
///
/// OTP: `lib/kernel/src/net.erl` (Erlang) over `erts/preloaded/src/prim_net.erl`
/// (the intercepted public API).
#[test]
fn prim_net_public_api_registered_intercept_is_prim_net() {
    let t = BifTable::new();
    for (func, arity) in [
        ("gethostname", 0u32),
        ("getaddrinfo", 2),
        ("getifaddrs", 1),
        ("getservbyname", 2),
        ("getservbyport", 2),
        ("if_name2index", 1),
        ("if_index2name", 1),
        ("if_names", 0),
    ] {
        assert!(
            t.lookup("prim_net", func, arity).is_some(),
            "prim_net:{func}/{arity} must be registered -- the native net host entry point"
        );
    }
    // The `net` veneer stays real bytecode; the intercept is on prim_net.
    assert!(
        t.lookup("net", "getaddrinfo", 1).is_none(),
        "net:getaddrinfo/1 must NOT be a BIF -- the native intercept is on prim_net"
    );
    assert!(
        t.lookup("net", "gethostname", 0).is_none(),
        "net:gethostname/0 must NOT be a BIF -- the native intercept is on prim_net"
    );
}
