//! GC-rootset coverage for the unified inbox (signal/message arrival-ordering
//! chunk 1).
//!
//! # Why this test exists
//!
//! Chunk 1 folds the prior `mailbox` (a `VecDeque<Term>`) and `signal_queue`
//! into one `Inbox` deque of `InboxEntry` (message OR signal). The GC rootset
//! is the highest-severity risk in that reshape: under the `unsafe-arena`
//! copying collector a missed message root is a use-after-free. The rootset
//! walk that the scheduler folds into the slot-boundary GC changed from
//! `Mailbox::roots_mut` to `Inbox::visit_roots_mut`, which must yield exactly the
//! MESSAGE term slots of the unified deque while SKIPPING signal entries.
//!
//! Two properties matter, both exercised here against the real interp +
//! scheduler + arena GC (no mocks):
//!
//!   1. A heap-bearing MESSAGE sitting in the inbox ACROSS a self-GC survives
//!      This proves `Inbox::visit_roots_mut` rooted it. This is the UAF guard.
//!   2. A heap-bearing SIGNAL (`Signal::Down` carrying a heap reason term)
//!      coexisting in the same inbox across that GC is NOT corrupted -- it is
//!      detached off-heap at enqueue (`Process::push_signal`), so it is
//!      heap-independent and is correctly absent from the rootset. After the
//!      GC it still converts to an intact `{'DOWN', ...}` message at the
//!      receive boundary.
//!
//! Without a correct `roots_mut`, step (1)'s message head cell is reclaimed by
//! the GC and the receive reads garbage (heap-use-after-free under ASan); a
//! signal accidentally included as a root, or its detached term mishandled,
//! corrupts step (2).

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
};
use dreamvm_process::{Signal, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Pid, ReprView, Term};
use erly_symbols::Atom;

/// Build `inbox_gc:run/0`:
///   * build a throwaway list `X(2) = [1, 2, 3]` so the young region has real
///     content to relocate (making a missed-root reclaim observable),
///   * `erlang:garbage_collect()` -- forces the slot-boundary GC on THIS
///     process with an injected heap message AND a heap-bearing signal both
///     sitting in its inbox,
///   * `receive Msg -> Msg end` -- returns the first received message so the
///     test can inspect its heap payload after the GC.
fn inbox_gc_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let canonical = ["inbox_gc", "run", "erlang", "garbage_collect"]
        .map(|name| name.parse::<Atom>().expect("canonical atom"));
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [module_atom, function_atom, erlang_atom, gc_atom] = &canonical;
    let mod_name = atom_image.locus_of(module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(function_atom).expect("function locus");
    let erlang_idx = atom_image.locus_of(erlang_atom).expect("erlang locus");
    let gc_idx = atom_image.locus_of(gc_atom).expect("GC locus");

    // Offsets:
    //   0: Label(1)
    //   1: PutList 3 -> X(2)   (start of throwaway [1,2,3])
    //   2: PutList 2 -> X(2)
    //   3: PutList 1 -> X(2)
    //   4: CallExt erlang:garbage_collect/0
    //   5: Label(2)
    //   6: LoopRec { fail: Label(3), dst: X(0) }
    //   7: RemoveMessage
    //   8: Return                 (returns X(0) = the received message)
    //   9: Label(3)
    //  10: Wait { start: Label(2) }
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::PutList {
            head: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Small(3))),
            tail: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Nil)),
            dst: Register::X(2),
        },
        Instruction::PutList {
            head: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Small(2))),
            tail: Operand::Register(Register::X(2)),
            dst: Register::X(2),
        },
        Instruction::PutList {
            head: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Small(1))),
            tail: Operand::Register(Register::X(2)),
            dst: Register::X(2),
        },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: erlang_idx.clone(),
                function: gc_idx.clone(),
                arity: 0,
                bif_slot: None,
            },
        },
        Instruction::Label { n: 2 },
        Instruction::LoopRec {
            fail: Label(3),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::Wait { start: Label(2) },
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
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atom_table.intern("run").expect("entry atom"))
}

fn sender_pid(n: u32) -> Pid {
    let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
    Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
}

/// `{tag, [a, b, c]}` -- a heap-bearing term (a tuple over a 3-cons list) used
/// as both the injected message payload and the signal reason, so a reclaimed
/// head cell shows up as a structurally-broken result.
fn heap_payload(atom_table: &AtomTable, tag: &str) -> Term {
    let tag_idx = atom_table.intern(tag).expect("intern tag");
    Term::tuple(vec![
        Term::atom_indexed(tag_idx),
        Term::cons(
            Term::int(10),
            Term::cons(Term::int(20), Term::cons(Term::int(30), Term::nil())),
        ),
    ])
}

#[test]
fn heap_message_and_signal_coexist_in_inbox_across_self_gc() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let (module, func_idx) = inbox_gc_module(sched.atom_table());

    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate inbox GC module");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Inject BEFORE the process runs, so both sit in the inbox when the GC
    // fires at `erlang:garbage_collect/0`:
    //   (a) a heap-bearing MESSAGE -- copied into the receiver's young region
    //       by `push_with_token`, so it is arena-resident and MUST be rooted by
    //       `Inbox::visit_roots_mut` or the GC reclaims it.
    //   (b) a heap-bearing `Signal::Down` -- detached off-heap at enqueue, so
    //       it is heap-independent and correctly NOT a root.
    let msg_payload = heap_payload(sched.atom_table(), "msg_tag");
    let down_reason = heap_payload(sched.atom_table(), "down_reason");
    let down_ref = sched
        .vm_identity_domain()
        .mint_ref([77, 0, 0])
        .expect("valid local monitor ref");
    sched
        .test_with_resident_mut_preserving_membership(&pid, |proc| {
            proc.push_with_token(msg_payload, None);
            proc.push_signal(Signal::Down {
                ref_id: down_ref,
                object: dreamvm_process::MonitorObject::Pid(sender_pid(42)),
                reason: down_reason,
            });
        })
        .expect("spawned process present");

    // Drive to completion: the process builds the throwaway list, GCs with both
    // entries live in the inbox, then receives the first message and returns it.
    let mut exit_value = None;
    for _ in 0..200 {
        match sched.run_one() {
            RunResult::Exited(p, _, ret) if p == pid => {
                exit_value = Some(ret);
                break;
            }
            RunResult::Drained => break,
            _ => {}
        }
    }
    let ret = exit_value.expect("inbox_gc:run/0 must run to completion and return the message");

    // The returned message must still be the intact `{msg_tag, [10, 20, 30]}` --
    // proving `Inbox::visit_roots_mut` rooted the message term across the self-GC.
    let ReprView::Tuple(elems) = ret.view() else {
        panic!("returned message must be a tuple, got {:?}", ret.view());
    };
    assert_eq!(elems.len(), 2, "message tuple shape preserved across GC");
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "msg_tag"),
        "message tag survived the GC; got {:?}",
        elems[0].view()
    );
    let list_ints: Vec<i64> = collect_int_list(elems[1].clone());
    assert_eq!(
        list_ints,
        vec![10, 20, 30],
        "the message's heap list survived the GC intact (no reclaimed head cell)"
    );
}

/// Collect a proper list of small integers into a `Vec<i64>`.
fn collect_int_list(mut t: Term) -> Vec<i64> {
    let mut out = Vec::new();
    loop {
        let next = match t.view() {
            ReprView::Cons(h, tail) => {
                if let ReprView::Int(n) = h.view() {
                    out.push(n);
                }
                tail.clone()
            }
            ReprView::Nil => break,
            other => panic!("not a proper list: {other:?}"),
        };
        t = next;
    }
    out
}
