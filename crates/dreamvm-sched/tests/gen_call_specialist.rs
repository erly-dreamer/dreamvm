//! v0.8 C2: the in-scheduler gen_call specialist proof -- call-over-A5-await
//! end-to-end (`docs/reference/rust-sdk/messaging.md`; the increment's gate, and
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
//!   (`ReplyTo::into_reply_message`, the shared core of
//!   `ReplyTo::reply_in_env`);
//! - the client resumes off the A5 await and the reply decodes to `Pong`.
//!
//! This test drives the wire operations directly against the real
//! `ProcessTable`. The `Env` forwarding methods themselves are covered in
//! `dreamvm-messaging`; here the useful proof is the classify + ReplyTo + A5
//! await + typed-decode loop, including monitor cleanup.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use std::sync::atomic::{AtomicU32, Ordering};

use dreamvm_error::{Exception, MailboxAwait, MailboxAwaitEvent, NativeOutcome};
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, PortableModuleAtomImage};
use dreamvm_messaging::{Delivery, KernelMask, classify};
use dreamvm_nif::{Decode, Encode, OwnedTerm, TermBuilder, TermRef as NifTermRef};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid as TermPid, Ref as TermRef, ReprView, Term};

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

static RESUMED_SEQUENCE: AtomicU32 = AtomicU32::new(0);

/// `test_await:await/3(Ref1, Ref2, Deadline)` -> `NativeOutcome::AwaitMailbox`.
/// The client parks watching the gen_call correlation ref. Its native
/// continuation decodes the reply before bytecode resumes.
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
    NativeOutcome::AwaitMailbox(MailboxAwait::resume(
        refs,
        deadline_ms,
        |event| match event {
            MailboxAwaitEvent::Message(message) => {
                let ReprView::Tuple(reply) = message.view() else {
                    return Err(Exception::badarg_no_interner());
                };
                if reply.len() != 2 {
                    return Err(Exception::badarg_no_interner());
                }
                let pong = Pong::decode(NifTermRef::new(&reply[1]))
                    .map_err(|_| Exception::badarg_no_interner())?;
                RESUMED_SEQUENCE.store(pong.seq, Ordering::SeqCst);
                Ok(Term::int(pong.seq as i64))
            }
            MailboxAwaitEvent::TimedOut => Ok(atom(b"native_timeout")),
            MailboxAwaitEvent::Interrupted => Ok(atom(b"native_interrupted")),
        },
    ))
}

fn bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend_entries(std::iter::once(dreamvm_error::BifRegistration::manual(
        "test_await",
        "await",
        3u32,
        1u32,
        await_bif as BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )));
    table
}

/// A client process that calls `test_await:await/3(X0, X1, X2)` and returns its
/// result -- so the EXIT VALUE is the await's resolution (the gen_call reply).
fn await_module(
    scheduler: &mut Scheduler,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let canonical = ["gen_call_client", "run", "test_await", "await"]
        .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [
        module_atom,
        function_atom,
        callee_module_atom,
        callee_function_atom,
    ] = &canonical;
    let name_idx = atom_image.locus_of(module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(function_atom).expect("function locus");
    let callee_mod = atom_image
        .locus_of(callee_module_atom)
        .expect("callee module locus");
    let callee_fun = atom_image
        .locus_of(callee_function_atom)
        .expect("callee function locus");
    let fun_idx = scheduler.atom_table().intern("run").unwrap();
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
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: function_locus,
            arity: 3,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact await owner");
    (module, fun_idx)
}

// --- helpers ----------------------------------------------------------------

fn atom(s: &[u8]) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s).expect("atom"))
}
fn ref_term(r: &TermRef) -> Term {
    Term::reference(r.clone())
}
fn encode_term(v: &impl Encode) -> Term {
    let mut b = TermBuilder::new();
    v.encode(&mut b);
    b.finish()
}

/// Spawn the client watching `mref` (`infinity` deadline) and drive it to the
/// `TrapWaiting` park. Returns the scheduler and the parked client pid.
fn spawn_client(serial: u32, deadline: Term) -> (Scheduler, TermPid, TermRef) {
    let mut sched = Scheduler::new(AtomTable::default(), bif_table());
    let mref = sched
        .vm_identity_domain()
        .mint_ref([serial, 0, 0])
        .expect("valid client monitor ref");
    let (module, fun) = await_module(&mut sched);
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: fun,
            args: vec![ref_term(&mref), atom(b"nil"), deadline],
        },
        SpawnOpts::default(),
    );
    for _ in 0..10 {
        if sched.test_with_resident(&pid, |p| p.status.clone()) == Some(ProcessStatus::TrapWaiting)
        {
            break;
        }
        sched.run_one();
    }
    assert_eq!(
        sched.test_with_resident(&pid, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "the client must park TrapWaiting on the gen_call await before we reply"
    );
    (sched, pid, mref)
}

fn drive_until_exit(
    sched: &mut Scheduler,
    pid: &TermPid,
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
    RESUMED_SEQUENCE.store(0, Ordering::SeqCst);
    // The gen_call correlation ref (what gen_call_send mints via Env::monitor;
    // in local-infinity it is BOTH the reply tag and the monitor ref).
    let (mut sched, client, mref) = spawn_client(1, atom(b"infinity"));

    // A server process to receive the request (a real process with a mailbox).
    let server = sched.test_admit_resident(SpawnOpts::default());
    assert!(
        sched.test_with_resident_ops(|residents| {
            residents.monitor(&client, &server, mref.clone()).is_some()
        }),
        "the call monitor must be installed before sending"
    );
    sched
        .test_with_resident_mut_preserving_membership(&client, |process| {
            let await_state = process
                .mailbox_await
                .as_mut()
                .expect("the client has an installed mailbox await");
            let spec = std::mem::replace(&mut await_state.spec, MailboxAwait::new([], None));
            await_state.spec = spec.with_monitor_cleanup(mref.clone(), server.clone(), None);
        })
        .expect("client remains resident");

    // 1) The client's outbound request: the OTP local-infinity envelope
    //    `{'$gen_call', {client, Mref}, encode(Ping)}` that gen_call_send emits.
    let request = Term::tuple3(
        atom(b"$gen_call"),
        Term::tuple2(Term::pid(client.clone()), ref_term(&mref)),
        encode_term(&Ping { seq: 7 }),
    );
    assert!(
        sched.test_with_resident_ops(|residents| residents.deliver_routed(&server, request)),
        "the request must reach the server mailbox"
    );

    // 2) The server unwraps its inbound request with the REAL classify.
    let inbound = sched
        .test_with_resident(&server, |p| p.inbox.peek_all().first().cloned())
        .flatten()
        .expect("server received the request");
    let from = match classify::<Ping>(OwnedTerm::from_raw(&inbound), KernelMask::EMPTY) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 7 }, "classify decodes the typed request");
            from
        }
        _ => panic!("the inbound $gen_call must classify as Delivery::Call"),
    };

    // 3) The server answers through the REAL ReplyTo wire: `{Mref, encode(Pong)}`
    //    to the caller (plain form -> the client pid).
    let (target, reply_msg) = from
        .into_unscoped_reply_message(&Pong { seq: 7 })
        .expect("the raw test envelope produces an unbound reply");
    assert_eq!(
        target.as_pid().map(|p| p.to_erly()),
        Some(client.to_erly()),
        "the plain-form reply targets the caller pid"
    );
    assert!(
        sched.test_with_resident_ops(|residents| residents.deliver_routed(&client, reply_msg)),
        "the reply must reach the parked client"
    );

    // 4) The native continuation resumes off the await, decodes `Pong`, updates
    //    Rust state, and returns only its sequence to bytecode.
    let (reason, val) = drive_until_exit(&mut sched, &client, 200)
        .expect("the client must resume when its watched reply arrives");
    assert_eq!(reason, ExitReason::Normal);
    assert_eq!(val, Term::int(7), "bytecode sees the decoded native result");
    assert_eq!(
        RESUMED_SEQUENCE.load(Ordering::SeqCst),
        7,
        "the native continuation ran and updated Rust state"
    );
    assert!(
        sched.test_with_resident(&server, |process| {
            process
                .rare
                .as_deref()
                .is_none_or(|rare| rare.monitors_in.is_empty())
        }) == Some(true),
        "resuming the call must remove its target-side monitor"
    );
}

#[test]
fn resumed_native_await_observes_its_deadline() {
    let (mut sched, client, _mref) = spawn_client(2, Term::int(10));

    let (reason, value) = drive_until_exit(&mut sched, &client, 500)
        .expect("the await deadline must resume the native continuation");
    assert_eq!(reason, ExitReason::Normal);
    assert_eq!(value, atom(b"native_timeout"));
}

#[test]
fn resumed_native_await_observes_a_trapped_link_exit() {
    let (mut sched, client, _mref) = spawn_client(3, atom(b"infinity"));
    sched
        .test_with_resident_mut_preserving_membership(&client, |process| {
            process.flags.trap_exit = true;
        })
        .expect("client exists");

    let peer = sched.test_admit_resident(SpawnOpts::default());
    assert!(sched.test_with_resident_ops(|residents| residents.link(&client, &peer)));
    sched.terminate_process(&peer, ExitReason::Abnormal(atom(b"boom")));

    let (reason, value) = drive_until_exit(&mut sched, &client, 200)
        .expect("a trapped linked exit must resume the native continuation");
    assert_eq!(reason, ExitReason::Normal);
    assert_eq!(value, atom(b"native_interrupted"));
}

#[test]
fn resumed_native_await_can_raise_after_decoding_the_reply() {
    let (mut sched, client, mref) = spawn_client(4, atom(b"infinity"));
    let malformed = Term::tuple2(ref_term(&mref), atom(b"not_a_pong"));
    assert!(sched.test_with_resident_ops(|residents| residents.deliver_routed(&client, malformed)));

    let raised = (0..200).any(|_| match sched.run_one() {
        RunResult::Exception(pid, _) if pid == client => true,
        RunResult::Drained => {
            std::thread::sleep(std::time::Duration::from_millis(2));
            false
        }
        _ => false,
    });
    assert!(raised, "the native decode failure must raise in the caller");
}
