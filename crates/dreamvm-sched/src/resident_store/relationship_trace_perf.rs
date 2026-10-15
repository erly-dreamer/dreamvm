// Owning-crate structural query controls over real admitted BEAM residents.
// Retained empty headers qualify ownership, not tracer callback throughput.
use super::*;
use std::hint::black_box;

pub(crate) fn run_from_env() {
    let read = |name: &str| std::env::var(name).unwrap();
    let mode = read("DREAM_RELATIONSHIP_MODE");
    let population: usize = read("DREAM_RELATIONSHIP_POPULATION").parse().unwrap();
    let total: usize = read("DREAM_RELATIONSHIP_TOTAL").parse().unwrap();
    let retained = match read("DREAM_RELATIONSHIP_RETAINED").as_str() {
        "0" => false,
        "1" => true,
        _ => panic!("invalid retained flag"),
    };
    assert!(matches!(population, 1 | 129));
    assert!(total > 0 && total <= 16_777_216);
    assert!(matches!(
        mode.as_str(),
        "parked" | "queued" | "absent" | "exhausted" | "recovery" | "compute"
    ));
    assert!(!retained || matches!(mode.as_str(), "parked" | "queued"));
    let mut scheduler = crate::Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .unwrap();
    scheduler.kernel.claim_resident_home().unwrap();
    let repr = dreamvm_loader::parse_beam(include_bytes!(
        "../../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam"
    ))
    .unwrap();
    let module = dreamvm_ir::lower(&repr, scheduler.env.bifs.bif_table.as_ref()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let name = scheduler.atom_table().intern("jit_tailchain").unwrap();
    let activated = scheduler
        .env
        .modules
        .acquire_current_dispatch(&name)
        .unwrap();
    let function = scheduler.atom_table().intern("run").unwrap();
    if mode == "compute" {
        let pid = scheduler.spawn_activated_module(
            activated,
            crate::EntryPoint {
                function,
                args: vec![dreamvm_term::OwnedTerm::portable_small(total as i64).unwrap()],
            },
            SpawnOpts::default(),
        );
        let result = dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap();
        assert!(
            matches!(result, erly_etf::Term::Integer(n) if i64::from(n) == total as i64)
                || matches!(result, erly_etf::Term::SmallInteger(n) if usize::from(n) == total)
        );
        println!("work_digest=compute:{total}");
        return;
    }
    let mut pids = Vec::new();
    for _ in 0..population {
        pids.push(scheduler.spawn_activated_module(
            Arc::clone(&activated),
            crate::EntryPoint {
                function: function.clone(),
                args: vec![dreamvm_term::OwnedTerm::portable_small(0).unwrap()],
            },
            SpawnOpts::default(),
        ));
    }
    let store = &mut scheduler.kernel.residents;
    let targets = [0, population / 2, population - 1];
    if mode != "queued" {
        for pid in &pids {
            store.lease_pid(pid).unwrap().unwrap().finish_parked();
        }
    }
    if retained {
        for &index in &targets {
            let pid = &pids[index];
            if !store.resident_has_pending_relationship_trace(pid).unwrap() {
                let mut trace = Some(
                    crate::process_kernel::PreparedSelectedRelationshipTrace::qualification_empty(),
                );
                store
                    .retain_pending_relationship_trace(pid, &mut trace)
                    .unwrap();
                assert!(trace.is_none());
            }
        }
    }
    let lanes = store.lanes;
    let memberships: Vec<_> = store.arena.iter().map(|slot| slot.membership).collect();
    let depth = store.queued_depth.load(Ordering::Acquire);
    let generation = store.next_lease_generation;
    let missing = if mode == "absent" {
        let key = store.pid_key(&pids[0]).unwrap();
        Some((key, store.index.remove(&key).unwrap()))
    } else {
        None
    };
    if mode == "exhausted" {
        store.next_lease_generation = LeaseGeneration(u64::MAX);
    }
    if mode == "recovery" {
        drop(store.lease_pid(&pids[0]).unwrap().unwrap());
    }
    let mut accepted = 0_u64;
    let mut rejected = 0_u64;
    for ordinal in 0..total {
        let index = if matches!(mode.as_str(), "absent" | "recovery") {
            0
        } else {
            targets[ordinal % targets.len()]
        };
        let observed = store.resident_has_pending_relationship_trace(black_box(&pids[index]));
        match mode.as_str() {
            "exhausted" => {
                assert!(matches!(
                    observed,
                    Err(ResidentSeatError::LeaseGenerationExhausted)
                ));
                rejected += 1;
            }
            "recovery" => {
                assert!(matches!(observed, Err(ResidentSeatError::RecoveryPending)));
                rejected += 1;
            }
            _ => {
                let observed = observed.unwrap();
                assert_eq!(observed, retained);
                accepted += u64::from(black_box(observed));
            }
        }
    }
    if let Some((key, slot)) = missing {
        assert!(store.index.insert(key, slot).is_none());
    }
    if mode == "exhausted" {
        store.next_lease_generation = generation;
    }
    if mode == "recovery" {
        assert!(store.restore_one_recovery().unwrap());
    }
    assert_eq!(store.lanes, lanes);
    assert_eq!(
        store
            .arena
            .iter()
            .map(|slot| slot.membership)
            .collect::<Vec<_>>(),
        memberships
    );
    assert_eq!(store.queued_depth.load(Ordering::Acquire), depth);
    if mode == "queued" {
        for pid in &pids {
            let lease = store.dequeue().unwrap().unwrap();
            assert_eq!(&lease.process().pid, pid);
            lease.finish_parked();
        }
        assert!(store.dequeue().unwrap().is_none());
    }
    if retained {
        for &index in &targets {
            if let Some(trace) = store
                .take_pending_relationship_trace(&pids[index])
                .unwrap_or_else(|_| panic!("original retained source"))
            {
                trace.retire().unwrap();
            }
        }
    }
    println!("work_digest={mode}:{population}:{total}:{accepted}:{rejected}:{depth}");
}
