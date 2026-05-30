//! Node-agnostic unit tests for [`CodeHost`] dispatch.
//!
//! All tests drive the host through [`StubSubstrate`] -- the DREAM-shaped
//! foreign-scheduler stub -- so the core crate has no concrete-Node dependency
//! even in its tests.
//!
//! Coverage:
//! - `with_substrate` allocates a pid and registers `code_server`.
//! - `with_substrate` returns `Substrate` error when `code_server` is already
//!   registered (the stub surfaces a name collision).
//! - `get_object_code` returns `{Module, Binary, Filename}` for a known module.
//! - `get_object_code` returns `error` for an unknown module.
//! - `is_loaded` returns `{file, Filename}` for a known module.
//! - `is_loaded` returns `false` for an unknown module.
//! - `handle_event(Message({code_call, ...}))` dispatches `get_object_code`
//!   and records a `Send` op on the stub.
//! - `handle_event(Message({code_call, ...}))` sends no reply for `is_loaded`
//!   (no-reply faithfulness).
//! - `handle_event(Message({code_call, ...}))` sends no reply for unrecognised
//!   requests.
//! - `handle_event(GenCall {...})` dispatches `get_object_code` and records a
//!   `GenCallReply` op on the stub.
//! - `handle_event(GenCall {...})` sends no reply for `is_loaded` (no-reply
//!   faithfulness).
//! - `handle_event(Message(...))` silently ignores unrecognised message shapes.
//! - Empty module table returns `error` / `false` for any query.

use std::path::PathBuf;

use erly_etf::Term;
use erly_node_substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, Pid, Ref};

use erly_code_host_core::{CodeHost, CodeHostError, ModuleEntry};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn beam_bytes() -> Vec<u8> {
    // Minimal bytes -- the host does not parse them.
    b"FOR1\x00\x00\x00\x00BEAM".to_vec()
}

fn test_module() -> ModuleEntry {
    ModuleEntry {
        module: atom("mymod"),
        object_code: beam_bytes(),
        source_path: PathBuf::from("/usr/lib/erlang/mymod.beam"),
    }
}

fn test_stub() -> StubSubstrate {
    StubSubstrate::new("codehost_core_test@127.0.0.1")
}

/// Build a `{code_call, CallerPid, {Op, Module}}` term.
fn code_call_term(caller_pid: Pid, op: &str, module: Atom) -> Term {
    let request = Term::Tuple(vec![Term::Atom(atom(op)), Term::Atom(module)]);
    Term::Tuple(vec![
        Term::Atom(atom("code_call")),
        Term::Pid(caller_pid),
        request,
    ])
}

/// Build a synthetic [`GenCallEnvelope`] for testing.
///
/// The `from_pid` must be a valid pid (from the stub or constructed
/// appropriately). The request is `{Op, Module}` in the code-server shape.
fn gen_call_envelope(from_pid: Pid, tag_ref: Ref, op: &str, module: Atom) -> GenCallEnvelope {
    let request = Term::Tuple(vec![Term::Atom(atom(op)), Term::Atom(module)]);
    GenCallEnvelope {
        from_pid,
        tag: GenCallTag::Mref(tag_ref),
        request,
    }
}

// ---------------------------------------------------------------------------
// Tests: construction
// ---------------------------------------------------------------------------

#[test]
fn with_substrate_registers_code_server_name() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");
    // The stub records the name in its internal table; whereis should resolve.
    assert!(
        stub.whereis(&atom("code_server")).is_some(),
        "expected code_server to be registered"
    );
    // The returned pid is the allocated one.
    assert_eq!(
        stub.whereis(&atom("code_server")).as_ref(),
        Some(host.pid())
    );
}

#[test]
fn with_substrate_error_on_duplicate_name() {
    let mut stub = test_stub();
    let _host1 = CodeHost::with_substrate(&mut stub, vec![]).expect("first ok");
    let result = CodeHost::with_substrate(&mut stub, vec![]);
    // The stub surfaces NameAlreadyRegistered; the core wraps it in Substrate.
    assert!(
        matches!(result, Err(CodeHostError::Substrate(_))),
        "expected Substrate error for duplicate name; got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: get_object_code
// ---------------------------------------------------------------------------

#[test]
fn get_object_code_known_module_returns_tuple() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let result = host.get_object_code(&atom("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 3 => {
            assert_eq!(fields[0], Term::Atom(atom("mymod")));
            assert!(matches!(fields[1], Term::Binary(_)));
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[test]
fn get_object_code_unknown_module_returns_error_atom() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let result = host.get_object_code(&atom("unknown_mod"));
    assert_eq!(result, Term::Atom(atom("error")));
}

// ---------------------------------------------------------------------------
// Tests: is_loaded
// ---------------------------------------------------------------------------

#[test]
fn is_loaded_known_module_returns_file_tuple() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let result = host.is_loaded(&atom("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 2 => {
            assert_eq!(fields[0], Term::Atom(atom("file")));
        }
        other => panic!("expected 2-tuple {{file, Filename}}, got {other:?}"),
    }
}

#[test]
fn is_loaded_unknown_module_returns_false_atom() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let result = host.is_loaded(&atom("not_loaded"));
    assert_eq!(result, Term::Atom(atom("false")));
}

#[test]
fn empty_module_table_returns_error_and_false() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![]).expect("creates ok");

    assert_eq!(
        host.get_object_code(&atom("erlang")),
        Term::Atom(atom("error"))
    );
    assert_eq!(host.is_loaded(&atom("kernel")), Term::Atom(atom("false")));
}

// ---------------------------------------------------------------------------
// Tests: handle_event -- code_call Message path
// ---------------------------------------------------------------------------

#[test]
fn handle_event_code_call_get_object_code_records_send() {
    let mut stub = test_stub();
    let mut host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    // Allocate a caller pid in the stub's process table.
    let caller_pid = stub.local_pid();
    let event =
        SubstrateEvent::Message(code_call_term(caller_pid, "get_object_code", atom("mymod")));
    let result = host.handle_event(&mut stub, event);
    assert!(result.is_ok(), "dispatch should not error: {result:?}");

    // The stub should have recorded a Send op (the {code_server, Reply}).
    let ops = stub.ops();
    let sends: Vec<_> = ops
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::Send { .. }))
        .collect();
    assert_eq!(sends.len(), 1, "expected one Send; got {ops:?}");

    // The sent message should be {code_server, {mymod, Binary, Filename}}.
    if let StubSubstrateOp::Send { message, .. } = &sends[0] {
        match message {
            Term::Tuple(fields) if fields.len() == 2 => {
                assert_eq!(fields[0], Term::Atom(atom("code_server")));
                assert!(
                    matches!(&fields[1], Term::Tuple(inner) if inner.len() == 3),
                    "expected {{Module, Binary, Filename}}; got {:?}",
                    fields[1]
                );
            }
            other => panic!("expected {{code_server, Reply}} tuple; got {other:?}"),
        }
    }
}

/// `{code_call, Pid, {is_loaded, Mod}}` produces no outbound send.
///
/// OTP's `code_server` never serves `is_loaded` over the `{code_call, ...}`
/// protocol: `code:is_loaded/1` is a direct ETS lookup
/// (`code.erl:755` -> `code_server:is_loaded/1` at `code_server.erl:75-79`),
/// and `{is_loaded, Mod}` has no `handle_call/3` clause, so it falls to the
/// catch-all that logs and returns `{noreply, S}` (`code_server.erl:383-385`).
/// The host stays faithful: `is_loaded` over code_call falls through to the
/// no-reply path. The direct `CodeHost::is_loaded` API remains the way to
/// query loaded status.
#[test]
fn handle_event_code_call_is_loaded_sends_no_reply() {
    let mut stub = test_stub();
    let mut host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let caller_pid = stub.local_pid();
    let event = SubstrateEvent::Message(code_call_term(caller_pid, "is_loaded", atom("mymod")));
    host.handle_event(&mut stub, event)
        .expect("dispatch should not error");

    let ops = stub.ops();
    let sends: Vec<_> = ops
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::Send { .. }))
        .collect();
    assert!(
        sends.is_empty(),
        "OTP code_server does not reply to is_loaded over code_call; got {sends:?}"
    );
}

/// Unrecognised `{code_call, Pid, Req}` messages produce no outbound send.
///
/// OTP's `code_server` returns `{noreply, S}` for unrecognised calls
/// (`code_server.erl:383-385`). The host must not reply to the caller.
#[test]
fn handle_event_code_call_unrecognised_request_sends_no_reply() {
    let mut stub = test_stub();
    let mut host = CodeHost::with_substrate(&mut stub, vec![]).expect("creates ok");

    let caller_pid = stub.local_pid();
    let event = SubstrateEvent::Message(code_call_term(caller_pid, "unknown_op", atom("mymod")));
    host.handle_event(&mut stub, event)
        .expect("dispatch should not error");

    let ops = stub.ops();
    let sends: Vec<_> = ops
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::Send { .. }))
        .collect();
    assert!(
        sends.is_empty(),
        "expected no reply for unrecognised request; got {sends:?}"
    );
}

#[test]
fn handle_event_ignores_unrecognised_message_shapes() {
    let mut stub = test_stub();
    let mut host = CodeHost::with_substrate(&mut stub, vec![]).expect("creates ok");

    let event = SubstrateEvent::Message(Term::Atom(atom("some_other_message")));
    let result = host.handle_event(&mut stub, event);
    assert!(result.is_ok(), "unrecognised message should not error");
    // No ops recorded (other than spawn from construction).
    let send_ops: Vec<_> = stub
        .ops()
        .into_iter()
        .filter(|op| matches!(op, StubSubstrateOp::Send { .. }))
        .collect();
    assert!(send_ops.is_empty(), "no send expected; got {send_ops:?}");
}

// ---------------------------------------------------------------------------
// Tests: handle_event -- GenCall path
// ---------------------------------------------------------------------------

#[test]
fn handle_event_gen_call_get_object_code_records_gen_call_reply() {
    let mut stub = test_stub();
    let mut host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let caller_pid = stub.local_pid();
    let tag_ref = stub.local_ref();
    let envelope = gen_call_envelope(
        caller_pid.clone(),
        tag_ref,
        "get_object_code",
        atom("mymod"),
    );
    let event = SubstrateEvent::GenCall { envelope };
    host.handle_event(&mut stub, event)
        .expect("dispatch should not error");

    let ops = stub.ops();
    let replies: Vec<_> = ops
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { .. }))
        .collect();
    assert_eq!(replies.len(), 1, "expected one GenCallReply; got {ops:?}");

    if let StubSubstrateOp::GenCallReply { to, reply } = &replies[0] {
        assert_eq!(to, &caller_pid);
        assert!(
            matches!(reply, Term::Tuple(inner) if inner.len() == 3),
            "expected {{Module, Binary, Filename}}; got {reply:?}"
        );
    }
}

/// `gen_call` for `is_loaded` produces no reply (no-reply faithfulness).
///
/// Same OTP faithfulness rationale as the code_call case above: `is_loaded`
/// hits the `code_server:handle_call/3` catch-all and returns `{noreply, S}`.
#[test]
fn handle_event_gen_call_is_loaded_sends_no_reply() {
    let mut stub = test_stub();
    let mut host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let caller_pid = stub.local_pid();
    let tag_ref = stub.local_ref();
    let envelope = gen_call_envelope(caller_pid, tag_ref, "is_loaded", atom("mymod"));
    let event = SubstrateEvent::GenCall { envelope };
    host.handle_event(&mut stub, event)
        .expect("dispatch should not error");

    let ops = stub.ops();
    let replies: Vec<_> = ops
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { .. }))
        .collect();
    assert!(
        replies.is_empty(),
        "OTP code_server does not reply to is_loaded over gen_call; got {replies:?}"
    );
}
