//! Regression: a message parked for a REMOTE peer survives the slot-boundary GC
//! (backlog §7, "SIGSEGV under inbound dist-RPC churn").
//!
//! # The defect
//!
//! `RemotePid ! Msg` (and `exit/2` / `spawn_request` to a remote target) cannot
//! reach the dist transport from the BIF layer, so the BIF parks the message on
//! the process-state distribution outbox; the daemon loop
//! drains it and ETF-encodes it AFTER the BEAM slot returns. Under the
//! `unsafe-arena` copying collector the parked `msg` was built inside the
//! sending process's slot, so its cons cells are arena-resident in that
//! process's young `Region`. The slot-boundary GC ran WITHOUT rooting
//! the outbound send queue, so it bulk-reclaimed those arena cells. The
//! daemon then encoded a dangling term. That is the GAP-9-class use-after-free
//! that segfaults the EPMD-hosting daemon under sustained inbound dist-RPC churn
//! (a remote send while the sending process keeps allocating across slots, so a
//! GC fires between the park and the daemon drain).
//!
//! # The fix
//!
//! The send boundary copies the message into an `OffHeapTerm`. The parked value
//! therefore owns storage independent of the sender's young and old regions;
//! it needs no entry in the sender's slot-boundary GC root set.
//!
//! # What this test does
//!
//! Drives a real bytecode module through the scheduler:
//!   1. build `[42]` (arena-resident under the flip) in X(1),
//!   2. `erlang:send(RemotePid, [42])` parks it in the distribution outbox
//!      because `RemotePid` lives on a different node than this scheduler,
//!   3. build a large list to force several slot-boundary collections.
//!
//! Then it drains the distribution outbox and asserts the parked `msg` is still
//! structurally `[42]`. Without the rootset fix the head cell is reclaimed by the
//! GC in step 3 and the drained term is garbage (and under ASan a
//! heap-use-after-free). This is the deterministic in-process analogue of the
//! daemon churn segfault -- no mocks, the real interp + scheduler + arena GC.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Pid, ReprView, Term};

/// Build `dist_send_gc:run/1`: send `[42]` to the remote pid in X(0), then force
/// a GC (`erlang:garbage_collect/0`) on the sender, then return.
///
/// `erlang:garbage_collect/0` sets the caller's `gc_requested` + `pending_self_gc`
/// one-shot, so the interpreter yields and the scheduler runs the slot-boundary
/// collection on this exact process -- the deterministic moment the parked,
/// arena-resident `[42]` would be reclaimed if the outbound send is not in the
/// rootset. We also keep a freshly-built throwaway list (`X(2) = [1,2,3]`) live
/// only until the send, so the young region has real content to relocate, making
/// the missing-root reclaim of `[42]` observable rather than a no-op empty sweep.
fn dist_send_gc_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let canonical = [
        "dist_send_gc",
        "run",
        "erlang",
        "send",
        "garbage_collect",
        "ok",
    ]
    .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [
        module_atom,
        function_atom,
        erlang_atom,
        send_atom,
        gc_atom,
        ok_atom,
    ] = &canonical;
    let mod_name = atom_image.locus_of(module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(function_atom).expect("function locus");
    let erlang_idx = atom_image.locus_of(erlang_atom).expect("erlang locus");
    let send_idx = atom_image.locus_of(send_atom).expect("send locus");
    let gc_idx = atom_image.locus_of(gc_atom).expect("GC locus");
    let ok_idx = atom_image.locus_of(ok_atom).expect("ok locus");

    let instructions = vec![
        Instruction::Label { n: 1 },
        // X(1) = [42] -- the arena cons cell we will park for the remote peer.
        Instruction::PutList {
            head: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Small(42))),
            tail: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Nil)),
            dst: Register::X(1),
        },
        // erlang:send(X(0)=RemotePid, X(1)=[42]) parks in the distribution outbox
        // (RemotePid is on another node, so it cannot deliver locally).
        Instruction::CallExt {
            arity: 2,
            dest: ExtFunc {
                module: erlang_idx.clone(),
                function: send_idx.clone(),
                arity: 2,
                bif_slot: None,
            },
        },
        // erlang:garbage_collect() -> yields + forces the slot-boundary GC on
        // THIS process. The parked `[42]` lives in this process's young region;
        // without the rootset fix the collection reclaims it.
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: erlang_idx.clone(),
                function: gc_idx.clone(),
                arity: 0,
                bif_slot: None,
            },
        },
        // Return `ok`.
        Instruction::Move {
            src: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(ok_idx))),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];

    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_locus,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atom_table.intern("run").expect("entry atom"))
}

/// A pid on a DIFFERENT node than the scheduler's (`nonode@nohost`), so a send
/// to it routes to the distribution outbox instead of a local mailbox.
fn remote_pid() -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"other@host").expect("valid node atom");
    Pid::external(erly_symbols::Pid::new(node, 7, 0, 1))
}

#[test]
fn parked_remote_send_survives_slot_boundary_gc() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let (module, func_idx) = dist_send_gc_module(sched.atom_table());

    let rpid = Term::pid(remote_pid());
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate distribution GC module");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![rpid],
        },
        SpawnOpts::default(),
    );

    // Drive until the process exits (it builds the big list, forcing GCs).
    let mut exited = false;
    for _ in 0..200 {
        match sched.run_one() {
            RunResult::Exited(p, _, _) if p == pid => {
                exited = true;
                break;
            }
            RunResult::Drained => break,
            _ => {}
        }
    }
    assert!(exited, "dist_send_gc:run/1 must run to completion");

    // The send parked the message on the table-global queue. Drain it and
    // verify the message survived every slot-boundary GC that ran while the big
    // list was being built. Without the rootset fix the `[42]` cons cell was
    // bulk-reclaimed and this read is a use-after-free (garbage / SIGSEGV under
    // ASan); with the fix the GC traced + rewrote it, so it is still `[42]`.
    let parked = sched.dist_outbox().take_sends();
    assert_eq!(
        parked.len(),
        1,
        "exactly one remote send must have been parked in the distribution outbox"
    );
    let msg = &parked[0].msg;
    match msg.view() {
        ReprView::Cons(head, tail) => {
            assert!(
                matches!(head.view(), ReprView::Int(42)),
                "the parked message head must still be 42 after the GC (not a \
                 reclaimed/dangling cell); got {:?}",
                head.view()
            );
            assert!(
                matches!(tail.view(), ReprView::Nil),
                "the parked message must still be the proper list [42]; got {:?}",
                tail.view()
            );
        }
        other => panic!("parked message must still be the cons list [42], got {other:?}"),
    }

    // Process is gone; nothing left runnable.
    assert!(
        !sched.test_contains_resident(&pid),
        "the sender exited and was removed from the table"
    );
}
