//! Per-VM routing of trapped `net_kernel:start/1` requests and replies.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerId};
use dreamvm_term::{Pid as DreamPid, ReprView, Term};
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("atom"))
}

fn start_arg(name: &str) -> Term {
    Term::cons(atom(name), Term::cons(atom("shortnames"), Term::nil()))
}

fn scheduler_with_start(name: &str) -> (Scheduler, DreamPid) {
    let atoms = AtomTable::default();
    let module_name = atoms.intern(&format!("start_{name}")).expect("module");
    let function = atoms.intern("run").expect("function");
    let net_kernel = atoms.intern("net_kernel").expect("net_kernel");
    let start = atoms.intern("start").expect("start");
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        module_name,
        vec![FunctionIr {
            name: function.clone(),
            arity: 1,
            entry: Label(1),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::CallExt {
                arity: 1,
                dest: ExtFunc {
                    module: net_kernel,
                    function: start,
                    arity: 1,
                    bif_slot: None,
                },
            },
            Instruction::Return,
        ],
        labels,
    );
    let mut scheduler = Scheduler::new(atoms, BifTable::new());
    let pid = scheduler.spawn(
        module,
        EntryPoint {
            function,
            args: vec![start_arg(name)],
        },
        SpawnOpts::default(),
    );
    (scheduler, pid)
}

fn drive_until_trapped(scheduler: &mut Scheduler, pid: &DreamPid) {
    for _ in 0..10 {
        if scheduler
            .process_table()
            .get(pid)
            .map(|process| process.status.clone())
            == Some(ProcessStatus::TrapWaiting)
        {
            return;
        }
        let _ = scheduler.run_one();
    }
    panic!("net_kernel:start caller did not trap");
}

fn drive_until_exit(scheduler: &mut Scheduler, pid: &DreamPid) -> Term {
    for _ in 0..20 {
        if let RunResult::Exited(exited, _, value) = scheduler.run_one()
            && &exited == pid
        {
            return value;
        }
    }
    panic!("net_kernel:start caller did not resume");
}

fn assert_ok_pid(result: &Term, expected: &DreamPid) {
    let ReprView::Tuple(parts) = result.view() else {
        panic!("expected {{ok, Pid}}, got {result:?}");
    };
    assert_eq!(parts.len(), 2);
    assert!(matches!(parts[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"));
    assert!(matches!(parts[1].view(), ReprView::Pid(pid) if pid == expected));
}

#[test]
fn trapped_starts_and_replies_stay_with_their_exact_vm() {
    let (mut a, pid_a) = scheduler_with_start("a");
    let (mut b, pid_b) = scheduler_with_start("b");
    assert_eq!(
        pid_a.to_erly(),
        pid_b.to_erly(),
        "independent nonode raw pid spaces overlap"
    );
    assert!(
        pid_a.local_parts(a.vm_identity_domain()).is_some(),
        "VM A recognizes its own pid provenance"
    );
    assert!(
        pid_a.local_parts(b.vm_identity_domain()).is_none(),
        "VM B rejects VM A's colliding pid provenance"
    );
    assert!(
        pid_b.local_parts(b.vm_identity_domain()).is_some(),
        "VM B recognizes its own pid provenance"
    );
    assert!(
        pid_b.local_parts(a.vm_identity_domain()).is_none(),
        "VM A rejects VM B's colliding pid provenance"
    );

    let queue_a = a.net_kernel_start_queue();
    let queue_b = b.net_kernel_start_queue();
    assert!(!Arc::ptr_eq(&queue_a, &queue_b));

    drive_until_trapped(&mut a, &pid_a);
    drive_until_trapped(&mut b, &pid_b);
    assert!(dreamvm_bif_erlang::vm_registries::current_vm().is_none());
    assert_eq!(queue_a.len(), 1);
    assert_eq!(queue_b.len(), 1);

    let request_a = dreamvm_bif_erlang::drain_net_kernel_start_requests(&queue_a)
        .pop()
        .expect("VM A request");
    assert_eq!(request_a.name, "a");
    assert!(queue_a.is_empty());
    assert_eq!(queue_b.len(), 1, "draining A must not consume B");

    let reply_a = a
        .vm_identity_domain()
        .mint_pid(101, 0)
        .expect("VM A reply pid");
    request_a.reply.send(Ok(reply_a.clone())).expect("A reply");
    assert_ok_pid(&drive_until_exit(&mut a, &pid_a), &reply_a);
    assert_eq!(
        b.process_table().get(&pid_b).map(|p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "A reply must not wake B's colliding pid"
    );

    let request_b = dreamvm_bif_erlang::drain_net_kernel_start_requests(&queue_b)
        .pop()
        .expect("VM B request");
    assert_eq!(request_b.name, "b");
    let reply_b = b
        .vm_identity_domain()
        .mint_pid(202, 0)
        .expect("VM B reply pid");
    request_b.reply.send(Ok(reply_b.clone())).expect("B reply");
    assert_ok_pid(&drive_until_exit(&mut b, &pid_b), &reply_b);
}

#[test]
fn siblings_share_the_queue_and_recreated_vms_do_not() {
    let (a, _pid) = scheduler_with_start("a");
    let queue_a = a.net_kernel_start_queue();
    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&queue_a, &sibling.net_kernel_start_queue()));
    drop(sibling);
    drop(a);

    let (recreated, _pid) = scheduler_with_start("new_a");
    assert!(!Arc::ptr_eq(&queue_a, &recreated.net_kernel_start_queue()));
}
