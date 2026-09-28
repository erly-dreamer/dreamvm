//! Unit tests for the messaging vocabulary. They tell the story of the OTP
//! wire protocol the crate speaks: a `$gen_call` envelope in, a typed
//! `Delivery::Call` out, a `{Ref, Reply}` back on the wire.
//!
//! `ReplyTo::reply_in_env` and `gen_call_send` need an `Env`, so they run against a
//! recording [`MockProc`] (a `BifProcess` that captures every `send` and mints
//! a fixed monitor ref) -- the same harness pattern `dreamvm-bif-traits`'s own
//! `Env` tests use. The typed service wire is exercised by
//! `dreamvm-host-runtime/tests/typed_gen_server_roundtrip.rs`; the selected
//! mailbox-await terminal is exercised by the real-BEAM
//! `dreamvm-sched/tests/dreamvm_native_get_state_mailbox_oracle.rs`.

use dreamvm_bif_traits::{BifProcess, Env};
use dreamvm_error::Exception;
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_term::{Pid as TermPid, Ref as TermRef, ReprView, Term};
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

use crate::{
    Delivery, Dest, DestError, DownObject, GenCallError, IntoDest, KernelMask, NodeDownReason,
    NodeType, Request, Sig, classify, classify_scoped, gen_call_send,
};

// ---------------------------------------------------------------------------
// Test protocol types.
// ---------------------------------------------------------------------------

#[derive(Encode, Decode, Request, PartialEq, Debug, Clone)]
#[term(tuple)]
#[reply(Pong)]
struct Ping {
    seq: u32,
}

#[derive(Encode, Decode, PartialEq, Debug, Clone)]
#[term(tuple)]
struct Pong {
    seq: u32,
}

// ---------------------------------------------------------------------------
// A recording BifProcess: captures every `send`, mints a fixed monitor ref,
// and resolves a configured registered name.
// ---------------------------------------------------------------------------

struct MockProc {
    sends: Vec<(Term, Term)>,
    monitor_ref: Option<TermRef>,
    monitor_calls: usize,
    whereis: Option<TermPid>,
}

impl MockProc {
    fn new() -> Self {
        Self {
            sends: Vec::new(),
            monitor_ref: Some(dream_ref(999)),
            monitor_calls: 0,
            whereis: None,
        }
    }
}

impl BifProcess for MockProc {
    type Ctx<'a> = ();

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn set_exception(&mut self, _exc: Exception) {}
    fn charge_reductions(&mut self, _cost: u32) {}
    fn apply_fun(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut ()>,
    ) -> Result<Term, Exception> {
        Ok(Term::nil())
    }

    fn send(&mut self, _ctx: &mut (), to: &Term, msg: Term) -> Result<(), Exception> {
        self.sends.push((to.clone(), msg));
        Ok(())
    }

    fn monitor(&mut self, _ctx: &mut (), _target: &TermPid) -> Option<TermRef> {
        self.monitor_calls += 1;
        self.monitor_ref.clone()
    }

    fn whereis_name(&mut self, _ctx: &mut (), _name: &Atom) -> Option<TermPid> {
        self.whereis.clone()
    }
}

// ---------------------------------------------------------------------------
// Term-construction helpers.
// ---------------------------------------------------------------------------

fn node() -> Atom {
    "nonode@nohost".parse().expect("node atom")
}
fn erl_pid(id: u32) -> ErlPid {
    ErlPid::new(node(), id, 0, 0)
}
fn erl_ref(n: u32) -> ErlRef {
    ErlRef::new(node(), 0, &[n]).expect("ref")
}
fn dream_pid(id: u32) -> TermPid {
    TermPid::external(erl_pid(id))
}
fn dream_ref(n: u32) -> TermRef {
    TermRef::external(erl_ref(n))
}
fn pid_term(id: u32) -> Term {
    Term::pid(dream_pid(id))
}
fn ref_term(n: u32) -> Term {
    Term::reference(dream_ref(n))
}
fn atom_term(s: &str) -> Term {
    Term::atom(Atom::known(s))
}

/// `{'$gen_call', {FromPid, Tag}, Msg}` for a request `Ping{seq}`, with `Tag`
/// the plain-ref (`alias = false`) or `[alias|Ref]` (`alias = true`) form.
fn gen_call_term(from_id: u32, tag_ref: u32, seq: u32, alias: bool) -> Term {
    let tag = if alias {
        Term::cons(atom_term("alias"), ref_term(tag_ref))
    } else {
        ref_term(tag_ref)
    };
    let from = Term::tuple2(pid_term(from_id), tag);
    let mut b = dreamvm_nif::TermBuilder::new();
    Ping { seq }.encode(&mut b);
    Term::tuple3(atom_term("$gen_call"), from, b.finish())
}

fn detach(t: &Term) -> OwnedTerm {
    OwnedTerm::from_raw(t)
}

// ---------------------------------------------------------------------------
// classify
// ---------------------------------------------------------------------------

#[test]
fn classify_plain_ref_gen_call_is_a_call() {
    let term = gen_call_term(5, 7, 42, false);
    match classify::<Ping>(detach(&term), KernelMask::EMPTY) {
        Delivery::Call { msg, from: _ } => assert_eq!(msg, Ping { seq: 42 }),
        _ => panic!("plain-ref $gen_call must classify as Call"),
    }
}

#[test]
fn classify_alias_ref_gen_call_is_a_call() {
    // The OTP-24+ `[alias|Ref]` From shape (what modern GenServer.call emits).
    let term = gen_call_term(5, 7, 99, true);
    match classify::<Ping>(detach(&term), KernelMask::EMPTY) {
        Delivery::Call { msg, from: _ } => assert_eq!(msg, Ping { seq: 99 }),
        _ => panic!("alias-form $gen_call must classify as Call"),
    }
}

#[test]
fn classify_multi_call_alias_tag_is_a_call() {
    // `gen_server:multi_call/4` carries both the alias and its monitor ref in
    // `[[alias | Alias] | MonitorRef]`.
    let alias = Term::cons(atom_term("alias"), ref_term(7));
    let tag = Term::cons(alias, ref_term(8));
    let from = Term::tuple2(pid_term(5), tag);
    let mut builder = dreamvm_nif::TermBuilder::new();
    Ping { seq: 99 }.encode(&mut builder);
    let term = Term::tuple3(atom_term("$gen_call"), from, builder.finish());

    match classify::<Ping>(detach(&term), KernelMask::EMPTY) {
        Delivery::Call { msg, .. } => assert_eq!(msg, Ping { seq: 99 }),
        _ => panic!("multi-call alias tag must classify as Call"),
    }
}

#[test]
fn classify_gen_cast_is_a_cast() {
    let mut b = dreamvm_nif::TermBuilder::new();
    Ping { seq: 1 }.encode(&mut b);
    let term = Term::tuple2(atom_term("$gen_cast"), b.finish());
    match classify::<Ping>(detach(&term), KernelMask::EMPTY) {
        Delivery::Cast(msg) => assert_eq!(msg, Ping { seq: 1 }),
        _ => panic!("$gen_cast must classify as Cast"),
    }
}

#[test]
fn classify_down_carries_ref_pid_object_and_reason() {
    // {'DOWN', Ref, process, Pid, Reason}
    let term = Term::tuple(vec![
        atom_term("DOWN"),
        ref_term(11),
        atom_term("process"),
        pid_term(9),
        atom_term("boom"),
    ]);
    match classify::<Ping>(detach(&term), KernelMask::EMPTY) {
        Delivery::Down {
            mref,
            object: DownObject::Pid(pid),
            reason,
        } => {
            assert_eq!(mref, dream_ref(11));
            assert_eq!(pid, dream_pid(9));
            assert!(
                matches!(reason.borrow().raw().view(), ReprView::Atom(a) if a.atom().as_str() == "boom")
            );
        }
        _ => panic!("a process DOWN must classify as Down"),
    }
}

#[test]
fn classify_down_preserves_a_registered_name_and_node_object() {
    // {'DOWN', Ref, process, {Name, Node}, Reason}
    let object = Term::tuple2(atom_term("worker"), atom_term("remote@host"));
    let term = Term::tuple(vec![
        atom_term("DOWN"),
        ref_term(12),
        atom_term("process"),
        object,
        atom_term("noconnection"),
    ]);
    match classify::<Ping>(detach(&term), KernelMask::EMPTY) {
        Delivery::Down {
            mref,
            object: DownObject::NameOnNode { name, node },
            reason,
        } => {
            assert_eq!(mref, dream_ref(12));
            assert_eq!(name.as_str(), "worker");
            assert_eq!(node.as_str(), "remote@host");
            assert!(
                matches!(reason.borrow().raw().view(), ReprView::Atom(a) if a.atom().as_str() == "noconnection")
            );
        }
        other => panic!("a named process DOWN must retain its object, got {other:?}"),
    }
}

#[test]
fn classify_exit_carries_pid_reason() {
    // {'EXIT', Pid, Reason}
    let term = Term::tuple3(atom_term("EXIT"), pid_term(3), atom_term("shutdown"));
    match classify::<Ping>(detach(&term), KernelMask::EMPTY) {
        Delivery::Exit { pid, reason } => {
            assert_eq!(pid, dream_pid(3));
            assert!(
                matches!(reason.borrow().raw().view(), ReprView::Atom(a) if a.atom().as_str() == "shutdown")
            );
        }
        _ => panic!("an EXIT must classify as Exit"),
    }
}

#[test]
fn classify_plain_message_that_decodes_is_info() {
    // A bare `{ping, Seq}` (no envelope) that decodes as the protocol.
    let mut b = dreamvm_nif::TermBuilder::new();
    Ping { seq: 8 }.encode(&mut b);
    match classify::<Ping>(detach(&b.finish()), KernelMask::EMPTY) {
        Delivery::Info(msg) => assert_eq!(msg, Ping { seq: 8 }),
        _ => panic!("a decodable non-envelope message must classify as Info"),
    }
}

#[test]
fn classify_undecodable_message_preserves_the_foreign_term() {
    // An atom cannot decode as Ping (a tuple): preserve the open-world value.
    let term = atom_term("surprise");
    match classify::<Ping>(detach(&term), KernelMask::EMPTY) {
        Delivery::Foreign(raw) => {
            assert!(
                matches!(raw.borrow().raw().view(), ReprView::Atom(a) if a.atom().as_str() == "surprise")
            );
        }
        _ => panic!("a non-protocol term must classify as Foreign"),
    }
}

#[test]
fn classify_gen_call_with_undecodable_inner_is_foreign_reply_not_extracted() {
    // A $gen_call whose inner Msg is not a Ping stays whole and does not expose
    // a ReplyTo. The caller follows its ordinary timeout path.
    let from = Term::tuple2(pid_term(5), ref_term(7));
    let term = Term::tuple3(atom_term("$gen_call"), from, atom_term("not_a_ping"));
    assert!(
        matches!(
            classify::<Ping>(detach(&term), KernelMask::EMPTY),
            Delivery::Foreign(_)
        ),
        "a $gen_call with an undecodable inner Msg must be Foreign"
    );
}

// ---------------------------------------------------------------------------
// Delivery::as_foreign_term
// ---------------------------------------------------------------------------

#[test]
fn as_foreign_term_is_some_only_for_foreign() {
    let foreign = classify::<Ping>(detach(&atom_term("x")), KernelMask::EMPTY);
    assert!(
        foreign.as_foreign_term().is_some(),
        "Foreign carries a raw backing"
    );

    let call = classify::<Ping>(detach(&gen_call_term(5, 7, 1, false)), KernelMask::EMPTY);
    assert!(
        call.as_foreign_term().is_none(),
        "a decoded Call carries no raw backing"
    );
}

// ---------------------------------------------------------------------------
// ReplyTo::reply_in_env  (pole-generic: runs against a NoSuspend BifEnv)
// ---------------------------------------------------------------------------

/// Extract the `from` ReplyTo out of a classified plain/alias `$gen_call`.
fn reply_to(alias: bool) -> crate::ReplyTo {
    match classify::<Ping>(detach(&gen_call_term(5, 7, 1, alias)), KernelMask::EMPTY) {
        Delivery::Call { from, .. } => from,
        _ => unreachable!("gen_call classifies as Call"),
    }
}

#[test]
fn reply_plain_form_sends_ref_reply_tuple_to_the_caller_pid() {
    let mut mock = MockProc::new();
    let mut ctx = ();
    let from = reply_to(false);
    {
        let mut env = Env::new_bif(&mut mock, &mut ctx, dream_pid(1));
        from.reply_in_env(&mut env, &Pong { seq: 1 })
            .expect("reply sends");
    }
    assert_eq!(mock.sends.len(), 1, "exactly one reply send");
    let (to, msg) = &mock.sends[0];
    // Plain form: send to the caller pid.
    assert_eq!(to.as_pid(), Some(&dream_pid(5)));
    // Message is `{Ref, Reply}` -- ref at element 0.
    let ReprView::Tuple(elems) = msg.view() else {
        panic!("reply msg is a 2-tuple");
    };
    assert!(matches!(elems[0].view(), ReprView::Ref(r) if r == &dream_ref(7)));
    assert_eq!(
        Pong::decode(dreamvm_nif::TermRef::new(&elems[1])).unwrap(),
        Pong { seq: 1 }
    );
}

#[test]
fn reply_alias_form_sends_alias_tagged_tuple_to_the_alias_ref() {
    let mut mock = MockProc::new();
    let mut ctx = ();
    let from = reply_to(true);
    {
        let mut env = Env::new_bif(&mut mock, &mut ctx, dream_pid(1));
        from.reply_in_env(&mut env, &Pong { seq: 2 })
            .expect("reply sends");
    }
    let (to, msg) = &mock.sends[0];
    // Alias form: send to the alias ref, which routes to its owner.
    assert!(matches!(to.view(), ReprView::Ref(r) if r == &dream_ref(7)));
    // Message is `{[alias|Ref], Reply}`.
    let ReprView::Tuple(elems) = msg.view() else {
        panic!("reply msg is a 2-tuple");
    };
    let ReprView::Cons(head, tail) = elems[0].view() else {
        panic!("alias tag is an improper list");
    };
    assert!(matches!(head.view(), ReprView::Atom(a) if a.atom().as_str() == "alias"));
    assert!(matches!(tail.view(), ReprView::Ref(r) if r == &dream_ref(7)));
}

#[test]
fn reply_multi_call_form_preserves_the_complete_tag() {
    let alias_tag = Term::cons(atom_term("alias"), ref_term(7));
    let original_tag = Term::cons(alias_tag, ref_term(8));
    let from_term = Term::tuple2(pid_term(5), original_tag.clone());
    let mut builder = dreamvm_nif::TermBuilder::new();
    Ping { seq: 1 }.encode(&mut builder);
    let call = Term::tuple3(atom_term("$gen_call"), from_term, builder.finish());
    let Delivery::Call { from, .. } = classify::<Ping>(detach(&call), KernelMask::EMPTY) else {
        panic!("multi-call alias tag must classify as Call");
    };

    let mut mock = MockProc::new();
    let mut ctx = ();
    {
        let mut env = Env::new_bif(&mut mock, &mut ctx, dream_pid(1));
        from.reply_in_env(&mut env, &Pong { seq: 2 })
            .expect("reply sends");
    }
    let (to, msg) = &mock.sends[0];
    assert!(matches!(to.view(), ReprView::Ref(r) if r == &dream_ref(7)));
    let ReprView::Tuple(elems) = msg.view() else {
        panic!("reply msg is a 2-tuple");
    };
    assert_eq!(elems[0], original_tag, "gen:reply/2 returns the whole tag");
}

#[test]
fn process_home_reply_scope_rejects_unbound_and_foreign_capabilities() {
    let own = crate::ReplyScope::from_domain(dreamvm_term::VmIdentityDomain::new());
    let foreign = crate::ReplyScope::from_domain(dreamvm_term::VmIdentityDomain::new());

    assert_eq!(
        reply_to(false).check_scope(&own),
        Err(crate::ReplyScopeError::Unbound)
    );
    let bound = reply_to(false).bind_scope(&own);
    assert_eq!(
        bound.check_scope(&foreign),
        Err(crate::ReplyScopeError::ForeignVm)
    );
    assert!(
        reply_to(false)
            .bind_scope(&own)
            .into_reply_message_for(&own, Pong { seq: 3 })
            .is_ok()
    );
    assert_eq!(
        reply_to(false)
            .bind_scope(&own)
            .into_unscoped_reply_message(Pong { seq: 3 }),
        Err(crate::ReplyError::ProcessHomeCapability),
        "the raw builder must not bypass VM ownership"
    );
}

#[test]
fn scoped_classifier_binds_calls_without_exposing_runtime_storage() {
    let scope = crate::ReplyScope::from_domain(dreamvm_term::VmIdentityDomain::new());
    let call = gen_call_term(5, 7, 1, false);
    let Delivery::Call { from, .. } =
        classify_scoped::<Ping>(OwnedTerm::from_raw(&call), KernelMask::EMPTY, &scope)
    else {
        panic!("well-formed gen_call must classify as a call");
    };
    assert_eq!(from.check_scope(&scope), Ok(()));
}

#[test]
fn runtime_reply_target_seam_has_only_pid_and_alias_forms() {
    let scope = crate::ReplyScope::from_domain(dreamvm_term::VmIdentityDomain::new());
    let (plain, _) = crate::runtime::into_scoped_reply_parts(
        reply_to(false).bind_scope(&scope),
        &scope,
        Pong { seq: 1 },
    )
    .expect("plain reply target");
    assert!(matches!(plain, crate::runtime::ReplyTarget::Pid(pid) if pid == dream_pid(5)));

    let (alias, _) = crate::runtime::into_scoped_reply_parts(
        reply_to(true).bind_scope(&scope),
        &scope,
        Pong { seq: 2 },
    )
    .expect("alias reply target");
    assert!(
        matches!(alias, crate::runtime::ReplyTarget::Alias(reference) if reference == dream_ref(7))
    );
}

// ---------------------------------------------------------------------------
// gen_call_send
// ---------------------------------------------------------------------------

#[test]
fn gen_call_send_emits_the_plain_ref_envelope_and_returns_the_ref() {
    let mut mock = MockProc::new();
    let mut ctx = ();
    let server = dream_pid(20);
    let call_ref = {
        let mut env = Env::new_bif(&mut mock, &mut ctx, dream_pid(1));
        gen_call_send(&mut env, &server, Ping { seq: 77 }).expect("call issued")
    };
    // Local-infinity: one minted ref identifies both reply and monitor DOWN.
    assert_eq!(call_ref.reference(), &dream_ref(999));
    assert_eq!(call_ref.watch(), vec![dream_ref(999)]);

    // The envelope: {'$gen_call', {self, Ref}, {ping, 77}} sent to the server.
    let (to, msg) = &mock.sends[0];
    assert_eq!(to.as_pid(), Some(&dream_pid(20)));
    let ReprView::Tuple(elems) = msg.view() else {
        panic!("envelope is a 3-tuple");
    };
    assert!(matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "$gen_call"));
    let ReprView::Tuple(from) = elems[1].view() else {
        panic!("From is a 2-tuple");
    };
    assert_eq!(from[0].as_pid(), Some(&dream_pid(1)), "From pid is self");
    assert!(matches!(from[1].view(), ReprView::Ref(r) if r == &dream_ref(999)));
    assert_eq!(
        Ping::decode(dreamvm_nif::TermRef::new(&elems[2])).unwrap(),
        Ping { seq: 77 }
    );
}

#[test]
fn gen_call_send_reports_no_proc_when_the_server_cannot_be_monitored() {
    let mut mock = MockProc::new();
    mock.monitor_ref = None; // a dead / non-local server
    let mut ctx = ();
    let mut env = Env::new_bif(&mut mock, &mut ctx, dream_pid(1));
    assert!(matches!(
        gen_call_send(&mut env, &dream_pid(20), Ping { seq: 1 }),
        Err(GenCallError::NoProc),
    ));
}

#[test]
fn gen_call_send_rejects_self_before_monitoring_or_sending() {
    let mut mock = MockProc::new();
    let mut ctx = ();
    let self_pid = dream_pid(1);
    let mut env = Env::new_bif(&mut mock, &mut ctx, self_pid.clone());
    assert!(matches!(
        gen_call_send(&mut env, &self_pid, Ping { seq: 1 }),
        Err(GenCallError::CallingSelf),
    ));
    assert_eq!(mock.monitor_calls, 0);
    assert!(mock.sends.is_empty());
}

// ---------------------------------------------------------------------------
// Dest / IntoDest
// ---------------------------------------------------------------------------

#[test]
fn into_dest_covers_the_unambiguous_shapes() {
    assert!(matches!(dream_pid(1).into_dest(), Dest::Pid(_)));
    assert!(matches!((&dream_pid(1)).into_dest(), Dest::Pid(_)));
    assert!(matches!(Atom::known("srv").into_dest(), Dest::Name(_)));
    let name = Atom::known("borrowed_srv");
    assert!(matches!((&name).into_dest(), Dest::Name(_)));
    let existing = Dest::Name(name.clone());
    assert_eq!((&existing).into_dest(), existing);
    assert!(matches!(
        (
            Atom::known("srv"),
            NodeName::parse("n@h").expect("valid node name"),
        )
            .into_dest(),
        Dest::NameOnNode(..)
    ));
    let node = NodeName::parse("n@h").expect("valid node name");
    assert!(matches!((&name, &node).into_dest(), Dest::NameOnNode(..)));
}

#[test]
fn resolve_pid_is_itself_and_name_goes_through_whereis() {
    let mut mock = MockProc::new();
    mock.whereis = Some(dream_pid(42));
    let mut ctx = ();
    let mut env = Env::new_bif(&mut mock, &mut ctx, dream_pid(1));

    let by_pid = Dest::Pid(dream_pid(7)).resolve(&mut env).unwrap();
    assert_eq!(by_pid, dream_pid(7));

    let by_name = Dest::Name(Atom::known("srv")).resolve(&mut env).unwrap();
    assert_eq!(by_name, dream_pid(42), "Name resolves via whereis");

    // `{Name, Node}` where Node is this node is a local send in OTP: `do_send`
    // takes `erts_whereis_name_to_id` when the dist entry is this node's.
    let here = NodeName::from_atom(node()).expect("valid node name");
    let by_local_tuple = Dest::NameOnNode(Atom::known("srv"), here)
        .resolve(&mut env)
        .unwrap();
    assert_eq!(
        by_local_tuple,
        dream_pid(42),
        "{{Name, node()}} resolves via whereis"
    );
}

#[test]
fn resolve_unregistered_name_and_resolver_backed_dests_report_typed_errors() {
    let mut mock = MockProc::new(); // whereis = None
    let mut ctx = ();
    let mut env = Env::new_bif(&mut mock, &mut ctx, dream_pid(1));

    assert_eq!(
        Dest::Name(Atom::known("gone")).resolve(&mut env),
        Err(DestError::NotRegistered),
    );
    // Resolver-backed destinations need the runtime path rather than Env alone.
    assert_eq!(
        Dest::NameOnNode(
            Atom::known("s"),
            NodeName::parse("n@h").expect("valid node name"),
        )
        .resolve(&mut env),
        Err(DestError::NeedsResolver),
    );
    assert_eq!(
        Dest::global(Atom::known("g")).resolve(&mut env),
        Err(DestError::NeedsResolver),
    );
    assert_eq!(
        Dest::via(Atom::known("m"), Atom::known("n")).resolve(&mut env),
        Err(DestError::NeedsResolver),
    );
}

#[test]
fn resolver_backed_destinations_encode_arbitrary_names_as_owned_terms() {
    let name = (Atom::known("service"), 7_u64);
    let Dest::Global(global) = Dest::global(name.clone()) else {
        panic!("global constructor must produce a global destination");
    };
    assert_eq!(global.decode::<(Atom, u64)>(), Ok(name.clone()));

    let Dest::Via(module, via) = Dest::via(Atom::known("registry"), name.clone()) else {
        panic!("via constructor must produce a via destination");
    };
    assert_eq!(module.as_str(), "registry");
    assert_eq!(via.decode::<(Atom, u64)>(), Ok(name));
}

// Silence "unused Request bound" -- Ping's derived impl is exercised by
// gen_call_send (R: Request), and this pins the associated type shape.
#[allow(dead_code)]
fn _request_assoc_type_is_pong(p: <Ping as Request>::Reply) -> Pong {
    p
}

// ---------------------------------------------------------------------------
// classify -- kernel events as Delivery. Each source is recognised
// only when its KernelMask bit is set; an unsubscribed process sees
// the same shape as ordinary Info/Foreign ("nothing arrives unrequested").
// ---------------------------------------------------------------------------

/// A proplist `[{K, V}, ..]` from `(key_atom, value)` pairs.
fn proplist(pairs: Vec<(&str, Term)>) -> Term {
    let mut list = Term::nil();
    for (k, v) in pairs.into_iter().rev() {
        list = Term::cons(Term::tuple2(atom_term(k), v), list);
    }
    list
}

#[test]
fn signal_notify_classifies_as_signal_when_armed() {
    let term = Term::tuple2(atom_term("notify"), atom_term("sigterm"));
    match classify::<Ping>(detach(&term), KernelMask::SIGNALS) {
        Delivery::Signal(sig) => assert_eq!(sig, Sig::Term),
        _ => panic!("expected Signal(Term)"),
    }
}

#[test]
fn signal_shape_is_foreign_when_not_armed() {
    // The exact `{notify, sigterm}` shape, with no SIGNALS bit, falls through
    // to the ordinary open-world path. It is not a
    // Signal, because the process never opted in.
    let term = Term::tuple2(atom_term("notify"), atom_term("sigterm"));
    assert!(matches!(
        classify::<Ping>(detach(&term), KernelMask::EMPTY),
        Delivery::Foreign(_)
    ));
    // classify() is exactly the empty-mask form.
    assert!(matches!(
        classify::<Ping>(detach(&term), KernelMask::EMPTY),
        Delivery::Foreign(_)
    ));
}

#[test]
fn unknown_signal_atom_falls_through() {
    // `{notify, sigfoo}` under SIGNALS is not a recognised signal -> Foreign.
    let term = Term::tuple2(atom_term("notify"), atom_term("sigfoo"));
    assert!(matches!(
        classify::<Ping>(detach(&term), KernelMask::SIGNALS),
        Delivery::Foreign(_)
    ));
}

#[test]
fn nodeup_with_info_decodes_connection_id_and_type() {
    let info = proplist(vec![
        ("connection_id", Term::from(7_i64)),
        ("node_type", atom_term("visible")),
    ]);
    let term = Term::tuple(vec![atom_term("nodeup"), atom_term("worker@h"), info]);
    match classify::<Ping>(detach(&term), KernelMask::NODES) {
        Delivery::NodeUp { node, info } => {
            assert_eq!(node.as_str(), "worker@h");
            assert_eq!(info.connection_id, Some(7));
            assert!(matches!(info.node_type, Some(NodeType::Visible)));
            assert!(info.reason.is_none());
        }
        _ => panic!("expected NodeUp"),
    }
}

#[test]
fn malformed_node_info_falls_through_to_the_open_world() {
    for info in [
        atom_term("not_info"),
        Term::cons(
            Term::tuple2(atom_term("node_type"), atom_term("visible")),
            atom_term("tail"),
        ),
        Term::cons(atom_term("not_a_pair"), Term::nil()),
    ] {
        let term = Term::tuple(vec![atom_term("nodeup"), atom_term("worker@h"), info]);
        assert!(matches!(
            classify::<Ping>(detach(&term), KernelMask::NODES),
            Delivery::Foreign(_)
        ));
    }
}

#[test]
fn malformed_node_name_atom_falls_through_to_the_open_world() {
    for node in ["missing-host", "@host", "name@", "two@ats@host"] {
        let term = Term::tuple2(atom_term("nodeup"), atom_term(node));
        assert!(matches!(
            classify::<Ping>(detach(&term), KernelMask::NODES),
            Delivery::Foreign(_)
        ));
    }
}

#[test]
fn negative_connection_id_is_not_reinterpreted_as_u64() {
    let info = proplist(vec![("connection_id", Term::from(-1_i64))]);
    let term = Term::tuple(vec![atom_term("nodeup"), atom_term("worker@h"), info]);
    match classify::<Ping>(detach(&term), KernelMask::NODES) {
        Delivery::NodeUp { info, .. } => assert_eq!(info.connection_id, None),
        _ => panic!("a structurally valid info list remains a NodeUp"),
    }
}

#[test]
fn bare_nodeup_decodes_to_default_info() {
    let term = Term::tuple2(atom_term("nodeup"), atom_term("worker@h"));
    match classify::<Ping>(detach(&term), KernelMask::NODES) {
        Delivery::NodeUp { node, info } => {
            assert_eq!(node.as_str(), "worker@h");
            assert!(info.connection_id.is_none());
            assert!(info.node_type.is_none());
        }
        _ => panic!("expected NodeUp"),
    }
}

#[test]
fn nodedown_carries_typed_reason() {
    let info = proplist(vec![
        ("node_type", atom_term("hidden")),
        ("nodedown_reason", atom_term("connection_closed")),
    ]);
    let term = Term::tuple(vec![atom_term("nodedown"), atom_term("worker@h"), info]);
    match classify::<Ping>(detach(&term), KernelMask::NODES) {
        Delivery::NodeDown { node, info } => {
            assert_eq!(node.as_str(), "worker@h");
            assert!(matches!(info.node_type, Some(NodeType::Hidden)));
            assert!(matches!(
                info.reason,
                Some(NodeDownReason::ConnectionClosed)
            ));
        }
        _ => panic!("expected NodeDown"),
    }
}

#[test]
fn unknown_nodedown_reason_is_foreign_reason() {
    let info = proplist(vec![("nodedown_reason", atom_term("something_new"))]);
    let term = Term::tuple(vec![atom_term("nodedown"), atom_term("worker@h"), info]);
    match classify::<Ping>(detach(&term), KernelMask::NODES) {
        Delivery::NodeDown { info, .. } => {
            let Some(NodeDownReason::Foreign(reason)) = info.reason else {
                panic!("unknown reason must retain its original term");
            };
            assert_eq!(reason.decode::<Atom>(), Ok(Atom::known("something_new")));
        }
        _ => panic!("expected NodeDown"),
    }
}

#[test]
fn nodeup_shape_is_foreign_when_not_armed() {
    // A hand-sent `{nodeup, x}` with no NODES bit is ordinary Info/Foreign,
    // not a NodeUp.
    let term = Term::tuple2(atom_term("nodeup"), atom_term("worker@h"));
    assert!(matches!(
        classify::<Ping>(detach(&term), KernelMask::EMPTY),
        Delivery::Foreign(_)
    ));
}

#[test]
fn pg_join_and_leave_classify_when_armed() {
    let pids = Term::cons(pid_term(1), Term::cons(pid_term(2), Term::nil()));
    let join = Term::tuple(vec![
        ref_term(5),
        atom_term("join"),
        atom_term("workers"),
        pids.clone(),
    ]);
    match classify::<Ping>(detach(&join), KernelMask::PG) {
        Delivery::PgJoin {
            subscription,
            group,
            pids,
        } => {
            assert_eq!(subscription, dream_ref(5));
            assert_eq!(
                group.borrow().raw().as_atom().unwrap().atom().as_str(),
                "workers"
            );
            assert_eq!(pids.len(), 2);
        }
        _ => panic!("expected PgJoin"),
    }

    let leave = Term::tuple(vec![
        ref_term(5),
        atom_term("leave"),
        atom_term("workers"),
        Term::cons(pid_term(1), Term::nil()),
    ]);
    match classify::<Ping>(detach(&leave), KernelMask::PG) {
        Delivery::PgLeave {
            subscription, pids, ..
        } => {
            assert_eq!(subscription, dream_ref(5));
            assert_eq!(pids.len(), 1);
        }
        _ => panic!("expected PgLeave"),
    }
}

#[test]
fn pg_shape_is_foreign_when_not_armed() {
    let join = Term::tuple(vec![
        ref_term(5),
        atom_term("join"),
        atom_term("workers"),
        Term::cons(pid_term(1), Term::nil()),
    ]);
    assert!(matches!(
        classify::<Ping>(detach(&join), KernelMask::EMPTY),
        Delivery::Foreign(_)
    ));
}

#[test]
fn gen_call_still_classifies_under_a_kernel_mask() {
    // A kernel mask does not shadow the ordinary envelopes: an armed process
    // still sees its $gen_call as a Call.
    let mask = KernelMask::SIGNALS | KernelMask::NODES | KernelMask::PG;
    match classify::<Ping>(detach(&gen_call_term(1, 2, 42, false)), mask) {
        Delivery::Call { msg, .. } => assert_eq!(msg, Ping { seq: 42 }),
        _ => panic!("expected Call"),
    }
}
