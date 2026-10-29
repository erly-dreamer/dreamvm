#![cfg(feature = "beam")]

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
use dreamvm_ir::lower;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{Pid, VmIdentityDomain};
use erly_etf::Term;

type Placement = Arc<Mutex<HashMap<(u32, u32), usize>>>;

fn local_pid_key(pid: &Pid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement contains only pids from this VM")
}

fn two_schedulers() -> (Vec<Scheduler>, Placement) {
    let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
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

fn run_call(
    scheduler: &mut Scheduler,
    placement: &Placement,
    module_ir: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    module: &str,
    function: &str,
    args: Vec<Term>,
) -> Term {
    let entry = scheduler
        .atom_table()
        .intern("dynamic_apply")
        .expect("dynamic apply entry");
    let args = [
        Term::Atom(erly_symbols::Atom::from_utf8(module.as_bytes()).unwrap()),
        Term::Atom(erly_symbols::Atom::from_utf8(function.as_bytes()).unwrap()),
        Term::List {
            elements: args,
            tail: Box::new(Term::Nil),
        },
    ];
    let prepared = scheduler
        .prepare_selected_direct_entry(entry, &args)
        .expect("prepare selected dynamic call arguments");
    let caller =
        scheduler.spawn_activated_module(Arc::clone(module_ir), prepared, SpawnOpts::default());
    placement
        .lock()
        .expect("placement lock poisoned")
        .insert(local_pid_key(&caller, scheduler.vm_identity_domain()), 0);
    for _ in 0..32 {
        if let RunResult::Exited(pid, _, value) = scheduler.run_one()
            && pid == caller
        {
            return dreamvm_etf::owned_to_etf(value).expect("project actual enumeration result");
        }
    }
    panic!("{module}:{function} caller did not exit")
}

fn list_contains_pid(list: &Term, expected: &Pid) -> bool {
    match list {
        Term::Nil => false,
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements
            .iter()
            .any(|value| matches!(value, Term::Pid(pid) if *pid == expected.to_erly())),
        other => panic!("process list must be proper, got {other:?}"),
    }
}

#[test]
fn enumeration_bifs_include_a_sibling_owned_resident() {
    let (mut schedulers, placement) = two_schedulers();

    let bytes = dreamvm_test_fixtures::fixture_bytes("apply_intercept_dispatch_test");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse actual dynamic apply fixture");
    let module_ir = lower(
        &repr,
        schedulers[0].arc_environment().bifs.bif_table.as_ref(),
    )
    .expect("lower actual dynamic apply fixture");
    let module_ir = schedulers[0]
        .activate_portable_module(Arc::new(module_ir))
        .expect("activate exact caller owner");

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
        &module_ir,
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
        &module_ir,
        "erts_internal",
        "processes_next",
        vec![Term::SmallInteger(0)],
    );
    let Term::Tuple(parts) = &batch else {
        panic!("processes_next/1 must return a batch tuple, got {batch:?}");
    };
    assert_eq!(parts.len(), 2);
    let terminal = run_call(
        &mut schedulers[0],
        &placement,
        &module_ir,
        "erlang",
        "system_info",
        vec![Term::Atom(erly_symbols::Atom::known("process_limit"))],
    );
    assert_eq!(
        parts[0], terminal,
        "the opaque cursor ends at the canonical VM limit"
    );
    assert!(
        list_contains_pid(&parts[1], &sibling_pid),
        "the iterator batch must include the sibling-owned resident"
    );

    let end = run_call(
        &mut schedulers[0],
        &placement,
        &module_ir,
        "erts_internal",
        "processes_next",
        vec![terminal],
    );
    assert_eq!(end, Term::Atom(erly_symbols::Atom::known("none")));

    let count = run_call(
        &mut schedulers[0],
        &placement,
        &module_ir,
        "erlang",
        "system_info",
        vec![Term::Atom(erly_symbols::Atom::known("process_count"))],
    );
    let count = match &count {
        Term::SmallInteger(count) => i64::from(*count),
        Term::Integer(count) => i64::from(*count),
        other => panic!("system_info(process_count) must be an integer, got {other:?}"),
    };
    assert!(
        count >= 2,
        "the VM-wide count must include the sibling resident and probe caller"
    );
}
