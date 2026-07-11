//! v0.8 C2: the in-scheduler gen_call specialist proof -- call-over-A5-await
//! end-to-end (`docs/rust-interop/04-messaging.md`; the increment's gate, and
//! A5's v0.8-gating consumer).
//!
//! A native client parks on the A5 `NativeOutcome::AwaitMailbox` seam watching
//! the gen_call correlation ref, a server answers the typed request, and the
//! parked client resumes with the reply -- decoded through the codec into the
//! typed `Reply`. This drives the C2 messaging vocabulary over the REAL
//! scheduler:
//!
//! - the request is the OTP local-infinity plain-ref envelope
//!   `{'$gen_call', {self, Mref}, encode(Ping)}` that `gen_call_send` emits;
//! - the SERVER unwraps its inbound request with `dreamvm_messaging::classify`
//!   -> `Delivery::Call { msg: Ping, from }` (the real service-side classify);
//! - the reply wire `{Mref, encode(Pong)}` is built by the real `ReplyTo`
//!   (`ReplyTo::into_reply_message`, the shared core of `ReplyTo::reply`);
//! - the client resumes off the A5 await and the reply decodes to `Pong`.
//!
//! The two verbs a scheduler test cannot drive in-process are `gen_call_send`'s
//! `Env::monitor`/`Env::send` and `ReplyTo::reply`'s `Env::send` -- trivial
//! `Env` forwards proven against a real `Env` in `dreamvm-messaging`'s own unit
//! tests (`gen_call_send_emits_the_plain_ref_envelope_and_returns_the_ref`,
//! `reply_plain_form_sends_ref_reply_tuple_to_the_caller_pid`). Here the wire
//! those verbs would send is driven directly against the real `ProcessTable`,
//! so the classify + ReplyTo + A5 await + typed-decode loop is exercised
//! end-to-end.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::{MailboxAwait, NativeOutcome};
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label};
use dreamvm_messaging::{Delivery, classify};
use dreamvm_nif::{Decode, Encode, TermBuilder, TermRef as NifTermRef};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as TermPid, Ref as TermRef, ReprView, Term};

// --- the protocol -----------------------------------------------------------

#[derive(Encode, Decode, PartialEq, Debug)]
#[term(tuple)]
struct Ping {
    seq: u32,
}

#[derive(Encode, Decode, PartialEq, Debug)]
#[term(tuple)]
struct Pong {
    seq: u32,
}

// --- the client await BIF (the A5 seam, mirroring dreamvm-sched's A5 test) ---

/// `test_await:await/3(Ref1, Ref2, Deadline)` -> `NativeOutcome::AwaitMailbox`.
/// The client parks watching the gen_call correlation ref; the matched reply
/// lands in `X[0]` and becomes the process's return value.
fn await_bif(args: &[Term]) -> NativeOutcome {
    let refs: Vec<dreamvm_term::Ref> = args
        .iter()
        .take(2)
        .filter_map(|a| match a.view() {
            ReprView::Ref(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let deadline_ms = match args.get(2).map(|t| t.view()) {
        Some(ReprView::Int(ms)) if ms >= 0 => Some(ms as u64),
        _ => None,
    };
    NativeOutcome::AwaitMailbox(MailboxAwait::new(refs, deadline_ms))
}

fn bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend(std::iter::once((
        "test_await",
        "await",
        3u32,
        1u32,
        await_bif as BifFn,
    )));
    table
}

/// A client process that calls `test_await:await/3(X0, X1, X2)` and returns its
/// result -- so the EXIT VALUE is the await's resolution (the gen_call reply).
fn await_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let name_idx = atom_table.intern("gen_call_client").unwrap();
    let fun_idx = atom_table.intern("run").unwrap();
    let callee_mod = atom_table.intern("test_await").unwrap();
    let callee_fun = atom_table.intern("await").unwrap();
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 3,
            dest: ExtFunc {
                module: callee_mod,
                function: callee_fun,
                arity: 3,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        name_idx,
        vec![FunctionIr {
            name: fun_idx.clone(),
            arity: 3,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, fun_idx)
}

// --- helpers ----------------------------------------------------------------

fn atom(s: &[u8]) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s).expect("atom"))
}
fn ref_n(n: u32) -> erly_symbols::Ref {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
    erly_symbols::Ref::new(node, 0, &[n]).expect("valid ref")
}
fn ref_term(r: &erly_symbols::Ref) -> Term {
    Term::reference(TermRef::new(r.clone()))
}
fn encode_term(v: &impl Encode) -> Term {
    let mut b = TermBuilder::new();
    v.encode(&mut b);
    b.finish()
}

/// Spawn the client watching `mref` (`infinity` deadline) and drive it to the
/// `TrapWaiting` park. Returns the scheduler and the parked client pid.
fn spawn_client(mref: &erly_symbols::Ref) -> (Scheduler, erly_symbols::Pid) {
    let mut sched = Scheduler::new(AtomTable::default(), bif_table());
    let atoms = AtomTable::default();
    let (module, fun) = await_module(&atoms);
    let pid = sched.spawn(
        module,
        EntryPoint {
            function: fun,
            args: vec![ref_term(mref), atom(b"nil"), atom(b"infinity")],
        },
        SpawnOpts::default(),
    );
    for _ in 0..10 {
        if sched.process_table().get(&pid).map(|p| p.status.clone())
            == Some(ProcessStatus::TrapWaiting)
        {
            break;
        }
        sched.run_one();
    }
    assert_eq!(
        sched.process_table().get(&pid).map(|p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "the client must park TrapWaiting on the gen_call await before we reply"
    );
    (sched, pid)
}

fn drive_until_exit(
    sched: &mut Scheduler,
    pid: &erly_symbols::Pid,
    slots: usize,
) -> Option<(ExitReason, Term)> {
    for _ in 0..slots {
        match sched.run_one() {
            RunResult::Exited(p, reason, val) if &p == pid => return Some((reason, val)),
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(2)),
            _ => {}
        }
    }
    None
}

// --- the proof --------------------------------------------------------------

#[test]
fn gen_call_over_await_delivers_a_typed_reply_end_to_end() {
    // The gen_call correlation ref (what gen_call_send mints via Env::monitor;
    // in local-infinity it is BOTH the reply tag and the monitor ref).
    let mref = ref_n(1);
    let (mut sched, client) = spawn_client(&mref);

    // A server process to receive the request (a real process with a mailbox).
    let server = sched.process_table_mut().spawn(SpawnOpts::default());

    // 1) The client's outbound request: the OTP local-infinity envelope
    //    `{'$gen_call', {client, Mref}, encode(Ping)}` that gen_call_send emits.
    let request = Term::tuple3(
        atom(b"$gen_call"),
        Term::tuple2(Term::pid(TermPid::new(client.clone())), ref_term(&mref)),
        encode_term(&Ping { seq: 7 }),
    );
    assert!(
        sched.process_table_mut().deliver_routed(&server, request),
        "the request must reach the server mailbox"
    );

    // 2) The server unwraps its inbound request with the REAL classify.
    let inbound = sched
        .process_table()
        .get(&server)
        .and_then(|p| p.inbox.peek_all().first().cloned())
        .expect("server received the request");
    let from = match classify::<Ping>(OffHeapTerm::detach(&inbound)) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 7 }, "classify decodes the typed request");
            from
        }
        _ => panic!("the inbound $gen_call must classify as Delivery::Call"),
    };

    // 3) The server answers through the REAL ReplyTo wire: `{Mref, encode(Pong)}`
    //    to the caller (plain form -> the client pid).
    let (target, reply_msg) = from.into_reply_message(&Pong { seq: 7 });
    assert_eq!(
        target.as_pid().map(|p| p.inner()),
        Some(&client),
        "the plain-form reply targets the caller pid"
    );
    assert!(
        sched.process_table_mut().deliver_routed(&client, reply_msg),
        "the reply must reach the parked client"
    );

    // 4) The client resumes off the A5 await; the resolution is `{ok, Msg}`
    //    where `Msg` is the matched reply `{Mref, Reply}`, whose payload decodes
    //    to the typed Pong -- call-over-await, end to end.
    let (reason, val) = drive_until_exit(&mut sched, &client, 200)
        .expect("the client must resume when its watched reply arrives");
    assert_eq!(reason, ExitReason::Normal);
    let ReprView::Tuple(ok) = val.view() else {
        panic!("the A5 resolution is `{{ok, Msg}}`, got {val:?}");
    };
    assert!(
        matches!(ok[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "the await resolves `{{ok, Msg}}`: {val:?}"
    );
    let ReprView::Tuple(reply) = ok[1].view() else {
        panic!("Msg is the `{{Mref, Reply}}` reply tuple, got {val:?}");
    };
    assert!(
        matches!(reply[0].view(), ReprView::Ref(r) if r.inner() == &mref),
        "the reply carries the watched correlation ref: {val:?}"
    );
    assert_eq!(
        Pong::decode(NifTermRef::new(&reply[1])).expect("reply payload decodes"),
        Pong { seq: 7 },
        "the typed reply flows through the A5 await"
    );
}
