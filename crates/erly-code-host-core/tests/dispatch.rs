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
//! - `with_substrate` spawns with `trap_exit: true` (OTP `code_server` sets
//!   `process_flag(trap_exit, true)` at init; `code_server.erl:92-93`).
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
//! - `handle_event(GenCall {all_loaded})` returns `[{Module, Filename}]` for
//!   every snapshot module; empty table returns `[]` (nil).
//! - `handle_event(GenCall {...})` sends no reply for `is_loaded` (no-reply
//!   faithfulness).
//! - `handle_event(Message(...))` silently ignores unrecognised message shapes.
//! - Empty module table returns `error` / `false` for any query.

use std::cell::Cell;
use std::path::PathBuf;

use erly_etf::Term;
use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions,
    SpawnResponse, SubstrateEvent,
};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use erly_code_host_core::{CodeHost, CodeHostError, ModuleEntry};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn beam_bytes() -> Vec<u8> {
    // Minimal bytes -- the host does not parse them.
    b"FOR1\x00\x00\x00\x00BEAM".to_vec()
}

fn test_module() -> ModuleEntry {
    ModuleEntry {
        module: Atom::known("mymod"),
        object_code: beam_bytes(),
        source_path: PathBuf::from("/usr/lib/erlang/mymod.beam"),
    }
}

fn test_stub() -> StubSubstrate {
    StubSubstrate::new("codehost_core_test@127.0.0.1")
}

/// Build a `{code_call, CallerPid, {Op, Module}}` term.
fn code_call_term(caller_pid: Pid, op: &str, module: Atom) -> Term {
    let request = Term::Tuple(vec![Term::Atom(Atom::known(op)), Term::Atom(module)]);
    Term::Tuple(vec![
        Term::Atom(Atom::known("code_call")),
        Term::Pid(caller_pid),
        request,
    ])
}

/// Build a synthetic [`GenCallEnvelope`] for testing.
///
/// The `from_pid` must be a valid pid (from the stub or constructed
/// appropriately). The request is `{Op, Module}` in the code-server shape.
fn gen_call_envelope(from_pid: Pid, tag_ref: Ref, op: &str, module: Atom) -> GenCallEnvelope {
    let request = Term::Tuple(vec![Term::Atom(Atom::known(op)), Term::Atom(module)]);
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
        stub.whereis(&Atom::known("code_server")).is_some(),
        "expected code_server to be registered"
    );
    // The returned pid is the allocated one.
    assert_eq!(
        stub.whereis(&Atom::known("code_server")).as_ref(),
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

    let result = host.get_object_code(&Atom::known("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 3 => {
            assert_eq!(fields[0], Term::Atom(Atom::known("mymod")));
            assert!(matches!(fields[1], Term::Binary(_)));
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[test]
fn get_object_code_unknown_module_returns_error_atom() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let result = host.get_object_code(&Atom::known("unknown_mod"));
    assert_eq!(result, Term::Atom(Atom::known("error")));
}

// ---------------------------------------------------------------------------
// Tests: is_loaded
// ---------------------------------------------------------------------------

#[test]
fn is_loaded_known_module_returns_file_tuple() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let result = host.is_loaded(&Atom::known("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 2 => {
            assert_eq!(fields[0], Term::Atom(Atom::known("file")));
        }
        other => panic!("expected 2-tuple {{file, Filename}}, got {other:?}"),
    }
}

#[test]
fn is_loaded_unknown_module_returns_false_atom() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let result = host.is_loaded(&Atom::known("not_loaded"));
    assert_eq!(result, Term::Atom(Atom::known("false")));
}

#[test]
fn empty_module_table_returns_error_and_false() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![]).expect("creates ok");

    assert_eq!(
        host.get_object_code(&Atom::known("erlang")),
        Term::Atom(Atom::known("error"))
    );
    assert_eq!(
        host.is_loaded(&Atom::known("kernel")),
        Term::Atom(Atom::known("false"))
    );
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
    let event = SubstrateEvent::Message(code_call_term(
        caller_pid,
        "get_object_code",
        Atom::known("mymod"),
    ));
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
                assert_eq!(fields[0], Term::Atom(Atom::known("code_server")));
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
/// catch-all that logs and returns `{noreply, S}` (`code_server.erl:373-375`).
/// The host stays faithful: `is_loaded` over code_call falls through to the
/// no-reply path. The direct `CodeHost::is_loaded` API remains the way to
/// query loaded status.
#[test]
fn handle_event_code_call_is_loaded_sends_no_reply() {
    let mut stub = test_stub();
    let mut host = CodeHost::with_substrate(&mut stub, vec![test_module()]).expect("creates ok");

    let caller_pid = stub.local_pid();
    let event = SubstrateEvent::Message(code_call_term(
        caller_pid,
        "is_loaded",
        Atom::known("mymod"),
    ));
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
/// (`code_server.erl:373-375`). The host must not reply to the caller.
#[test]
fn handle_event_code_call_unrecognised_request_sends_no_reply() {
    let mut stub = test_stub();
    let mut host = CodeHost::with_substrate(&mut stub, vec![]).expect("creates ok");

    let caller_pid = stub.local_pid();
    let event = SubstrateEvent::Message(code_call_term(
        caller_pid,
        "unknown_op",
        Atom::known("mymod"),
    ));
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

    let event = SubstrateEvent::Message(Term::Atom(Atom::known("some_other_message")));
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
        Atom::known("mymod"),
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

/// `code:all_loaded/0` over gen_call returns `[{Module, Filename}]` for every
/// module in the host's snapshot table.
///
/// `all_loaded` is a bare atom request (`code_server:call(all_loaded)`,
/// `code_server.erl:354`), not a `{Op, Module}` tuple, so the envelope carries
/// `Term::Atom(all_loaded)` directly rather than going through the tuple helper.
#[test]
fn handle_event_gen_call_all_loaded_returns_module_filename_list() {
    let mut stub = test_stub();
    let modules = vec![
        ModuleEntry {
            module: Atom::known("mod_a"),
            object_code: beam_bytes(),
            source_path: PathBuf::from("/usr/lib/erlang/mod_a.beam"),
        },
        ModuleEntry {
            module: Atom::known("mod_b"),
            object_code: beam_bytes(),
            source_path: PathBuf::from("/usr/lib/erlang/mod_b.beam"),
        },
    ];
    let mut host = CodeHost::with_substrate(&mut stub, modules).expect("creates ok");

    let caller_pid = stub.local_pid();
    let tag_ref = stub.local_ref();
    let envelope = GenCallEnvelope {
        from_pid: caller_pid.clone(),
        tag: GenCallTag::Mref(tag_ref),
        request: Term::Atom(Atom::known("all_loaded")),
    };
    let event = SubstrateEvent::GenCall { envelope };
    host.handle_event(&mut stub, event)
        .expect("dispatch should not error");

    let ops = stub.ops();
    let replies: Vec<_> = ops
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { .. }))
        .collect();
    assert_eq!(replies.len(), 1, "expected one GenCallReply; got {ops:?}");

    let StubSubstrateOp::GenCallReply { to, reply } = &replies[0] else {
        unreachable!("filtered to GenCallReply");
    };
    assert_eq!(to, &caller_pid);

    // The reply is a proper list of {Module, Filename} 2-tuples.
    let Term::List { elements, tail } = reply else {
        panic!("expected a list reply; got {reply:?}");
    };
    assert!(matches!(tail.as_ref(), Term::Nil), "expected proper list");
    assert_eq!(elements.len(), 2, "one entry per snapshot module");

    let mut seen: Vec<Atom> = Vec::new();
    for elem in elements {
        let Term::Tuple(fields) = elem else {
            panic!("expected a 2-tuple; got {elem:?}");
        };
        assert_eq!(fields.len(), 2, "{{Module, Filename}}");
        let Term::Atom(module) = &fields[0] else {
            panic!("first field must be the module atom; got {:?}", fields[0]);
        };
        // The filename is the same charlist is_loaded emits inside {file, F}.
        let loaded_term = host.is_loaded(module);
        let Term::Tuple(loaded) = &loaded_term else {
            panic!("is_loaded should return {{file, Filename}} for a known module");
        };
        assert_eq!(
            fields[1], loaded[1],
            "all_loaded filename matches is_loaded"
        );
        seen.push(module.clone());
    }
    seen.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    assert_eq!(
        seen,
        vec![Atom::known("mod_a"), Atom::known("mod_b")],
        "every snapshot module appears exactly once"
    );
}

/// `code:all_loaded/0` against an empty snapshot table returns `[]` (nil).
#[test]
fn all_loaded_empty_table_returns_nil() {
    let mut stub = test_stub();
    let host = CodeHost::with_substrate(&mut stub, vec![]).expect("creates ok");
    assert_eq!(host.all_loaded(), Term::Nil);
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
    let envelope = gen_call_envelope(caller_pid, tag_ref, "is_loaded", Atom::known("mymod"));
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

// ---------------------------------------------------------------------------
// Tests: spawn options
// ---------------------------------------------------------------------------

/// A thin substrate wrapper that captures the `SpawnOptions` passed to
/// `spawn_local_named` and delegates everything else to the inner
/// `StubSubstrate`.
///
/// Only `spawn_local_named` is wired; the remaining trait methods are
/// reachable but unused by `CodeHost::with_substrate`, so `unimplemented!()`
/// is the right posture -- a call to them is a test-design error that should
/// surface loudly, not silently succeed.
struct CapturingSubstrate {
    inner: StubSubstrate,
    captured_spawn_options: Cell<Option<SpawnOptions>>,
}

impl CapturingSubstrate {
    fn new(node: &str) -> Self {
        Self {
            inner: StubSubstrate::new(node),
            captured_spawn_options: Cell::new(None),
        }
    }

    fn captured_spawn_options(&self) -> Option<SpawnOptions> {
        self.captured_spawn_options.take()
    }
}

impl NodeSubstrate for CapturingSubstrate {
    type Mailbox = <StubSubstrate as NodeSubstrate>::Mailbox;
    type Error = <StubSubstrate as NodeSubstrate>::Error;

    fn local_pid(&mut self) -> Pid {
        self.inner.local_pid()
    }

    fn local_ref(&mut self) -> Ref {
        self.inner.local_ref()
    }

    fn spawn_local(&mut self, options: SpawnOptions) -> Result<(Pid, Self::Mailbox), Self::Error> {
        self.inner.spawn_local(options)
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(Pid, Self::Mailbox), Self::Error> {
        self.captured_spawn_options.set(Some(options.clone()));
        self.inner.spawn_local_named(name, options)
    }

    fn terminate_local(&mut self, pid: &Pid) {
        self.inner.terminate_local(pid)
    }

    fn send(&mut self, target: SendTarget, message: Term) -> Result<(), Self::Error> {
        self.inner.send(target, message)
    }

    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, Self::Error> {
        self.inner.monitor(from, target)
    }

    fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), Self::Error> {
        self.inner.demonitor(from, ref_)
    }

    fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        self.inner.link(from, to)
    }

    fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        self.inner.unlink(from, to)
    }

    fn exit(&mut self, to: Pid, reason: Term) -> Result<(), Self::Error> {
        self.inner.exit(to, reason)
    }

    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error> {
        self.inner.register(name, pid)
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.inner.unregister(name)
    }

    fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.inner.whereis(name)
    }

    fn is_process_alive(&self, pid: &Pid) -> bool {
        self.inner.is_process_alive(pid)
    }

    fn is_local_pid(&self, pid: &Pid) -> bool {
        self.inner.is_local_pid(pid)
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), Self::Error> {
        self.inner.reply_gen_call(envelope, reply)
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        requester: &Pid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        self.inner
            .reply_spawn_request(request_ref, requester, response)
    }

    fn request_apply(
        &mut self,
        device: erly_symbols::Pid,
        token: u64,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
    ) -> Result<(), Self::Error> {
        // Not exercised by the code-host dispatch tests; delegate to the inner
        // recording stub for completeness.
        self.inner
            .request_apply(device, token, module, function, args)
    }
}

/// `with_substrate` spawns the `code_server` process with `trap_exit: true`.
///
/// OTP's `code_server` calls `process_flag(trap_exit, true)` during `init/1`
/// (`code_server.erl:92-93`) so that supervisor EXIT signals arrive as messages
/// rather than killing the process unconditionally. Our host must set the same
/// flag to stay OTP-faithful.
#[test]
fn with_substrate_spawns_with_trap_exit_true() {
    let mut substrate = CapturingSubstrate::new("codehost_core_test@127.0.0.1");
    let _host = CodeHost::with_substrate(&mut substrate, vec![]).expect("creates ok");
    let opts = substrate
        .captured_spawn_options()
        .expect("spawn_local_named was called exactly once during with_substrate");
    assert!(
        opts.trap_exit,
        "expected trap_exit: true (OTP code_server.erl:92-93); got trap_exit: false"
    );
}
