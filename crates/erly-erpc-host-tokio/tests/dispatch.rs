//! Unit tests for `ErpcHost` (tokio) event-driven dispatch (ADR 0034/0035).
//!
//! The host reacts to `SubstrateEvent::SpawnRequest` events: a non-erpc MFA
//! (or malformed args) is refused; an `erpc:execute_call/4` request is
//! accepted, dispatched via `tokio::spawn`, and its result drained via
//! `drain_results`. Most tests drive the generic `handle_event` over the
//! foreign `StubSubstrate` (which records each `reply_spawn_request`).
//!
//! Coverage:
//! - non-erpc MFA / wrong arity / wrong module -> Refused.
//! - `erpc:execute_call/4` -> Accepted + task dispatch + drained result.
//! - a panicking handler still drains an error result rather than hanging.
//! - `handle_node_events` bridges a `NodeEvent::SpawnRequest` to the host.
//! - `drain_results` is a no-op when nothing has completed.

use std::panic;
use std::time::Duration;

use erly_etf::Term;
use erly_node_substrate::{SpawnMfa, SpawnOpts, SpawnRequest, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_node_tokio::NodeEvent;
use erly_symbols::{Atom, Pid, Ref};

use erly_erpc_host_tokio::{ErpcCall, ErpcHost};

type PanicHook = Box<dyn Fn(&panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

/// Silences the default panic hook for the duration of a test that deliberately
/// panics inside a tokio task, then restores it.
struct SilentPanicHook {
    previous: Option<PanicHook>,
}

impl SilentPanicHook {
    fn install() -> Self {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(|_| {}));
        Self {
            previous: Some(previous),
        }
    }
}

impl Drop for SilentPanicHook {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            panic::set_hook(previous);
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The SPAWN_REQUEST's own ref (the `ReqId`) -- the key the host replies by.
fn test_ref() -> Ref {
    Ref::new(Atom::known("test@127.0.0.1"), 1, &[1, 0, 0]).expect("valid ref")
}

/// The erpc correlation ref (`Res`), embedded in the spawn args as element 0.
/// OTP generates this with a *separate* `make_ref()` from the spawn ReqId
/// (`erpc.erl` lines 304-305), so it is deliberately distinct from [`test_ref`].
fn test_correlation_ref() -> Ref {
    Ref::new(Atom::known("test@127.0.0.1"), 1, &[2, 0, 0]).expect("valid ref")
}

fn test_pid() -> Pid {
    Pid::new(Atom::known("peer@127.0.0.1"), 1, 0, 1)
}

fn erpc_spawn_request() -> SpawnRequest {
    // Args: [Res, Module, Function, ArgList].
    let args = Term::List {
        elements: vec![
            Term::Reference(test_correlation_ref()),
            Term::Atom(Atom::known("mymod")),
            Term::Atom(Atom::known("my_func")),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    SpawnRequest {
        from: test_pid(),
        ref_: test_ref(),
        group_leader: test_pid(),
        mfa: SpawnMfa {
            module: Atom::known("erpc"),
            function: Atom::known("execute_call"),
            arity: 4,
        },
        args,
        opts: SpawnOpts {
            link: false,
            monitor: true,
            ..SpawnOpts::default()
        },
        trace_token: None,
    }
}

fn non_erpc_spawn_request() -> SpawnRequest {
    SpawnRequest {
        from: test_pid(),
        ref_: test_ref(),
        group_leader: test_pid(),
        mfa: SpawnMfa {
            module: Atom::known("some_module"),
            function: Atom::known("some_func"),
            arity: 0,
        },
        args: Term::Nil,
        opts: SpawnOpts {
            link: false,
            monitor: false,
            ..SpawnOpts::default()
        },
        trace_token: None,
    }
}

fn find_reply(stub: &StubSubstrate) -> Option<bool> {
    stub.ops().into_iter().find_map(|op| match op {
        StubSubstrateOp::SpawnReply {
            request_ref,
            accepted,
            ..
        } if request_ref == test_ref() => Some(accepted),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Tests: accept / refuse decision
// ---------------------------------------------------------------------------

#[tokio::test]
async fn non_erpc_mfa_is_refused() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| async { Term::Nil });
    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(non_erpc_spawn_request()),
        },
    )
    .expect("handle_event");
    assert_eq!(
        find_reply(&stub),
        Some(false),
        "non-erpc MFA must be refused"
    );
}

#[tokio::test]
async fn erpc_execute_call_is_accepted() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| async { Term::Nil });
    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(erpc_spawn_request()),
        },
    )
    .expect("handle_event");
    assert_eq!(
        find_reply(&stub),
        Some(true),
        "erpc:execute_call/4 must be accepted"
    );
}

#[tokio::test]
async fn wrong_arity_is_refused() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| async { Term::Nil });
    let mut req = erpc_spawn_request();
    req.mfa.arity = 3;
    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(req),
        },
    )
    .expect("handle_event");
    assert_eq!(
        find_reply(&stub),
        Some(false),
        "wrong arity must be refused"
    );
}

#[tokio::test]
async fn wrong_module_is_refused() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| async { Term::Nil });
    let mut req = erpc_spawn_request();
    req.mfa.module = Atom::known("rpc");
    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(req),
        },
    )
    .expect("handle_event");
    assert_eq!(
        find_reply(&stub),
        Some(false),
        "wrong module must be refused"
    );
}

// ---------------------------------------------------------------------------
// Tests: end-to-end dispatch + drain
// ---------------------------------------------------------------------------

/// An accepted erpc request dispatches via tokio::spawn and `drain_results`
/// delivers exactly one exit term, over the foreign substrate.
#[tokio::test]
async fn erpc_request_dispatches_and_drains() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host =
        ErpcHost::build(|_call: ErpcCall| async { Term::Atom(Atom::known("handler_ran")) });

    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(erpc_spawn_request()),
        },
    )
    .expect("handle_event");
    assert_eq!(
        find_reply(&stub),
        Some(true),
        "the request must be accepted"
    );

    // The handler runs in a tokio task; poll drain_results until it completes.
    for _ in 0..50 {
        let count = host.drain_results(&mut stub).expect("drain");
        if count == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("erpc result was never drained -- dispatch chain did not complete");
}

/// A handler that panics must still produce a drained error result.
#[tokio::test]
async fn panicking_handler_still_drains_error_result() {
    let _hook = SilentPanicHook::install();
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| async move { panic!("handler panic") });

    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(erpc_spawn_request()),
        },
    )
    .expect("handle_event");

    for _ in 0..50 {
        let count = host.drain_results(&mut stub).expect("drain");
        if count == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("panic result was never drained");
}

/// `handle_node_events` bridges a `NodeEvent::SpawnRequest` into the host
/// over a foreign substrate.
#[tokio::test]
async fn handle_node_events_bridges_node_event() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| async { Term::Atom(Atom::known("ok")) });

    host.handle_node_events(
        &[NodeEvent::SpawnRequest {
            request: Box::new(erpc_spawn_request()),
        }],
        &mut stub,
    )
    .expect("handle_node_events");

    for _ in 0..50 {
        let count = host.drain_results(&mut stub).expect("drain");
        if count == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("erpc result was never drained via the NodeEvent bridge");
}

/// `drain_results` is a no-op when nothing has completed.
#[tokio::test]
async fn drain_results_is_noop_when_empty() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_: ErpcCall| async { Term::Nil });
    assert_eq!(host.drain_results(&mut stub).expect("drain"), 0);
}

/// A host built with a custom reply-channel capacity accepts and drains a
/// request identically to the default constructor. The capacity parameter
/// wires through without narrowing the happy path.
#[tokio::test]
async fn custom_reply_channel_capacity_accepts_and_drains() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build_with_reply_channel_capacity(
        |_call: ErpcCall| async { Term::Atom(Atom::known("ok")) },
        4,
    );

    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(erpc_spawn_request()),
        },
    )
    .expect("handle_event");
    assert_eq!(
        find_reply(&stub),
        Some(true),
        "custom-capacity host must accept the erpc request"
    );

    for _ in 0..50 {
        let count = host.drain_results(&mut stub).expect("drain");
        if count == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("custom-capacity host: result was never drained");
}
