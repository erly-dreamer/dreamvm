//! Node-wide process enumeration from a scheduler with a sibling-owned resident.
//!
//! The command-line boot driver currently admits BEAM children on its own
//! scheduler. It therefore cannot create the ownership split needed to prove
//! that `processes/0`, the iterator batch, and `system_info(process_count)` read
//! the VM-wide live set rather than one scheduler's resident table.
//!
//! This test uses two real schedulers with explicit physical ownership. The
//! known process exists only in scheduler 1's table, while each probe executes
//! on scheduler 0 through the ordinary interpreter and process-BIF dispatch.
//! OTP owns one node-wide process table: `processes_0` uses `erts_ptab_list`
//! and `system_info(process_count)` uses `erts_ptab_count` over `erts_proc`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid, ReprView, Term, VmIdentityDomain};

type Placement = Arc<Mutex<HashMap<(u32, u32), usize>>>;

fn local_pid_key(pid: &Pid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement contains only pids from this VM")
}

fn two_schedulers() -> (Vec<Scheduler>, Placement) {
    let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid| {
            *resolver_placement
                .lock()
                .expect("placement lock poisoned")
                .get(&local_pid_key(pid, &domain))
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

fn call_module(
    atoms: &AtomTable,
    suffix: &str,
    module: &str,
    function: &str,
    arity: u32,
) -> (DreamModule, AtomIndex) {
    let canonical = [
        format!("cross_sched_enumeration_{suffix}"),
        "run".into(),
        module.into(),
        function.into(),
    ]
    .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image =
        PortableModuleAtomImage::deduplicated(canonical.clone()).expect("portable atom image");
    let [
        module_atom,
        entry_atom,
        target_module_atom,
        target_function_atom,
    ] = &canonical;
    let module_name = atom_image.locus_of(module_atom).expect("module locus");
    let entry_locus = atom_image.locus_of(entry_atom).expect("entry locus");
    let target_module = atom_image
        .locus_of(target_module_atom)
        .expect("target module locus");
    let target_function = atom_image
        .locus_of(target_function_atom)
        .expect("target function locus");
    let entry_name = atoms.intern("run").expect("intern entry name");
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![FunctionIr {
            name: entry_locus,
            arity,
            entry: Label(1),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::CallExtOnly {
                arity,
                dest: ExtFunc {
                    module: target_module,
                    function: target_function,
                    arity,
                    bif_slot: None,
                },
            },
        ],
        label_offsets,
    );
    (module, entry_name)
}

fn run_call(
    scheduler: &mut Scheduler,
    placement: &Placement,
    suffix: &str,
    module: &str,
    function: &str,
    args: Vec<Term>,
) -> Term {
    let arity = u32::try_from(args.len()).expect("test arity fits u32");
    let (module_ir, entry) = call_module(scheduler.atom_table(), suffix, module, function, arity);
    let module_ir = scheduler
        .activate_portable_module(Arc::new(module_ir))
        .expect("activate exact caller owner");
    let caller = scheduler.spawn_activated_module(
        module_ir,
        EntryPoint {
            function: entry,
            args,
        },
        SpawnOpts::default(),
    );
    placement
        .lock()
        .expect("placement lock poisoned")
        .insert(local_pid_key(&caller, scheduler.vm_identity_domain()), 0);
    for _ in 0..32 {
        if let RunResult::Exited(pid, _, value) = scheduler.run_one()
            && pid == caller
        {
            return value;
        }
    }
    panic!("{module}:{function} caller did not exit")
}

fn list_contains_pid(list: &Term, expected: &Pid) -> bool {
    let mut cursor = list;
    loop {
        match cursor.view() {
            ReprView::Nil => return false,
            ReprView::Cons(head, tail) => {
                if matches!(head.view(), ReprView::Pid(pid) if pid == expected) {
                    return true;
                }
                cursor = tail;
            }
            other => panic!("process list must be proper, got {other:?}"),
        }
    }
}

#[test]
fn enumeration_bifs_include_a_sibling_owned_resident() {
    let (mut schedulers, placement) = two_schedulers();

    let sibling_pid = schedulers[1].test_admit_resident(SpawnOpts::default());
    placement.lock().expect("placement lock poisoned").insert(
        local_pid_key(&sibling_pid, schedulers[1].vm_identity_domain()),
        1,
    );
    assert!(schedulers[1].test_contains_resident(&sibling_pid));
    assert!(!schedulers[0].test_contains_resident(&sibling_pid));

    let listed = run_call(
        &mut schedulers[0],
        &placement,
        "list",
        "erlang",
        "processes",
        vec![],
    );
    assert!(
        list_contains_pid(&listed, &sibling_pid),
        "processes/0 must include the resident owned only by scheduler 1"
    );

    let batch = run_call(
        &mut schedulers[0],
        &placement,
        "iterator",
        "erts_internal",
        "processes_next",
        vec![Term::int(0)],
    );
    let ReprView::Tuple(parts) = batch.view() else {
        panic!("processes_next/1 must return a batch tuple, got {batch:?}");
    };
    assert_eq!(parts.len(), 2);
    assert!(matches!(parts[0].view(), ReprView::Int(1)));
    assert!(
        list_contains_pid(&parts[1], &sibling_pid),
        "the iterator batch must include the sibling-owned resident"
    );

    let count = run_call(
        &mut schedulers[0],
        &placement,
        "count",
        "erlang",
        "system_info",
        vec![Term::atom(erly_symbols::Atom::known("process_count"))],
    );
    let ReprView::Int(count) = count.view() else {
        panic!("system_info(process_count) must be an integer, got {count:?}");
    };
    assert!(
        count >= 2,
        "the VM-wide count must include the sibling resident and probe caller"
    );
}
