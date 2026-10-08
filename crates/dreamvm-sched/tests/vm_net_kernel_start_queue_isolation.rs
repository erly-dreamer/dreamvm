//! Per-VM routing of trapped `net_kernel:start/1` requests and replies.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, PortableModuleAtomImage};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler, SchedulerId, SchedulerSet};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn start_arg(name: &str) -> EtfTerm {
    EtfTerm::List {
        elements: vec![
            EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("atom")),
            EtfTerm::Atom(Atom::known("shortnames")),
        ],
        tail: Box::new(EtfTerm::Nil),
    }
}

fn spawn_start_caller(scheduler: &mut Scheduler, name: &str) -> DreamPid {
    let module_atom: Atom = format!("start_{name}").parse().expect("module atom");
    let function_atom: Atom = "run".parse().expect("function atom");
    let net_kernel_atom: Atom = "net_kernel".parse().expect("net_kernel atom");
    let start_atom: Atom = "start".parse().expect("start atom");
    let atom_image = PortableModuleAtomImage::new(vec![
        module_atom.clone(),
        function_atom.clone(),
        net_kernel_atom.clone(),
        start_atom.clone(),
    ])
    .expect("portable atom image");
    let module_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let net_kernel = atom_image
        .locus_of(&net_kernel_atom)
        .expect("net_kernel locus");
    let start = atom_image.locus_of(&start_atom).expect("start locus");
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![FunctionIr {
            name: function_locus,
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
    let function = scheduler.atom_table().intern("run").expect("function");
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate net-kernel start caller");
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[start_arg(name)])
        .expect("prepare start arguments in the exact VM");
    scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
}

fn scheduler_with_start(name: &str) -> (Scheduler, DreamPid) {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let pid = spawn_start_caller(&mut scheduler, name);
    (scheduler, pid)
}

fn drive_until_trapped(scheduler: &mut Scheduler, pid: &DreamPid) {
    for _ in 0..10 {
        if scheduler.test_with_resident(pid, |process| process.status.clone())
            == Some(ProcessStatus::TrapWaiting)
        {
            return;
        }
        let _ = scheduler.run_one();
    }
    panic!("net_kernel:start caller did not trap");
}

fn drive_until_exit(scheduler: &mut Scheduler, pid: &DreamPid) -> OwnedTerm {
    for _ in 0..20 {
        if let RunResult::Exited(exited, _, value) = scheduler.run_one()
            && &exited == pid
        {
            return value;
        }
    }
    panic!("net_kernel:start caller did not resume");
}

fn assert_ok_pid(result: &OwnedTerm, expected: &DreamPid) {
    struct OkPid<'a> {
        expected: &'a DreamPid,
        next: usize,
    }
    impl OwnedTermVisitor for OkPid<'_> {
        type Error = ();
        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), ()> {
            let valid = match (self.next, event) {
                (0, OwnedTermVisitEvent::BeginTuple { arity: 2 }) => true,
                (1, OwnedTermVisitEvent::Atom(atom)) => atom.as_str() == "ok",
                (2, OwnedTermVisitEvent::Pid(pid)) => &pid == self.expected,
                (3, OwnedTermVisitEvent::End) => true,
                _ => false,
            };
            if !valid {
                return Err(());
            }
            self.next += 1;
            Ok(())
        }
    }
    let mut visitor = OkPid { expected, next: 0 };
    result
        .clone()
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("expected exact {{ok, Pid}} result"));
    assert_eq!(visitor.next, 4);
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
        b.test_with_resident(&pid_b, |process| process.status.clone()),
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

/// A caller physically resident on a sibling scheduler uses the same VM queue
/// and resumes from the primary-side reply.
///
/// The command-line boot path cannot yet admit an Erlang child directly on a
/// selected sibling. This direct owner-aware test therefore pins the part of
/// on-demand distribution start that is genuinely cross-scheduler: the BIF
/// request enters the shared queue from scheduler 1, a composition owner drains
/// that queue through scheduler 0's handle, and the reply wakes the exact
/// trapped caller on scheduler 1.
#[test]
fn sibling_resident_start_traps_and_resumes_through_the_shared_queue() {
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 1));
    let mut schedulers = set.into_schedulers();
    let caller = spawn_start_caller(&mut schedulers[1], "sibling_owner");

    assert!(schedulers[1].test_contains_resident(&caller));
    assert!(!schedulers[0].test_contains_resident(&caller));
    drive_until_trapped(&mut schedulers[1], &caller);

    let primary_queue = schedulers[0].net_kernel_start_queue();
    let sibling_queue = schedulers[1].net_kernel_start_queue();
    assert!(Arc::ptr_eq(&primary_queue, &sibling_queue));
    let request = dreamvm_bif_erlang::drain_net_kernel_start_requests(&primary_queue)
        .pop()
        .expect("the sibling caller publishes one shared start request");
    assert_eq!(request.name, "sibling_owner");

    let net_kernel_pid = schedulers[1]
        .vm_identity_domain()
        .mint_pid(303, 0)
        .expect("reply pid belongs to the shared VM");
    request
        .reply
        .send(Ok(net_kernel_pid.clone()))
        .expect("composition owner returns the start result");
    assert_ok_pid(
        &drive_until_exit(&mut schedulers[1], &caller),
        &net_kernel_pid,
    );
}
