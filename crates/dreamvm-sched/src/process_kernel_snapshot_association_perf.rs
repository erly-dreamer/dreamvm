//! Fixed work through the real persistent-term lookup and native send consumer.
use super::*;
use erly_etf::Term;

fn integer(value: usize) -> Term {
    u8::try_from(value).map_or_else(
        |_| Term::Integer(i32::try_from(value).expect("bounded consumer integer")),
        Term::SmallInteger,
    )
}

fn atom(value: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(value.as_bytes()).unwrap())
}

fn completion(scheduler: &mut crate::Scheduler, pid: &DreamPid, deadline: Instant) -> Term {
    loop {
        assert!(Instant::now() < deadline, "snapshot consumer completes");
        match scheduler.run_one() {
            crate::RunResult::Exited(done, crate::SchedulerExitReason::Normal, value)
                if &done == pid =>
            {
                assert!(!scheduler.kernel.state().live_set_handle().contains(pid));
                assert!(scheduler.kernel.resident_pid(pid).is_none());
                return dreamvm_etf::owned_to_etf(value).unwrap();
            }
            crate::RunResult::Exception(..)
            | crate::RunResult::Exited(..)
            | crate::RunResult::NodeTerminated(_)
            | crate::RunResult::HaltRequested(_) => panic!("snapshot consumer terminal"),
            _ => {}
        }
    }
}

pub(crate) fn run_from_env(observation: dreamvm_alloc::GlobalObservation) {
    let size: usize = std::env::var("DREAM_SNAPSHOT_SIZE")
        .unwrap()
        .parse()
        .unwrap();
    let rounds: usize = std::env::var("DREAM_SNAPSHOT_ROUNDS")
        .unwrap()
        .parse()
        .unwrap();
    let retained: usize = std::env::var("DREAM_SNAPSHOT_RETAINED")
        .unwrap()
        .parse()
        .unwrap();
    let operation = std::env::var("DREAM_SNAPSHOT_OPERATION").unwrap();
    let kind = std::env::var("DREAM_SNAPSHOT_KIND").unwrap();
    let source = std::env::var("DREAM_SNAPSHOT_SOURCE").unwrap();
    assert!([3, 32, 33, 256, 1024, 4096].contains(&size));
    assert!((1..=16_384).contains(&rounds));
    assert!([0, 4096].contains(&retained));
    assert!(["to_list", "next", "merge", "keys_values", "ordered"].contains(&operation.as_str()));
    assert!(["inline", "compound", "collision"].contains(&kind.as_str()));
    assert!(["native", "native_updated", "ordinary", "bulk"].contains(&source.as_str()));

    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
            let accounting = &scheduler.env.vm_registries.memory_accounting;
            accounting.certify_complete_contexts(observation);
            let _accounting = accounting.context(dreamvm_alloc::AllocationCategory::Other).enter();
            let mut fixture = None;
            for (name, bytes) in [
                ("erlang", include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice()),
                ("lists", include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/lists.beam").as_slice()),
                ("maps", include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/maps.beam").as_slice()),
                ("map_snapshot_perf", include_bytes!("../../dreamvm-test-fixtures/fixtures/map_snapshot_perf.beam").as_slice()),
            ] {
                let parsed = dreamvm_loader::parse_beam(bytes).unwrap();
                let portable = dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
                let module = scheduler.activate_portable_module(Arc::new(portable)).unwrap();
                if name == "map_snapshot_perf" { fixture = Some(module); }
            }
            let fixture = fixture.unwrap();
            let deadline = Instant::now() + Duration::from_secs(120);
            let native = matches!(source.as_str(), "native" | "native_updated");
            let native_value = if native {
                let entry = scheduler.prepare_selected_direct_entry(
                    scheduler.atom_table().intern("host_publish").unwrap(),
                    &[atom(&kind), integer(size)],
                ).unwrap();
                let publisher = scheduler.spawn_activated_module(Arc::clone(&fixture), entry, SpawnOpts::default());
                assert_eq!(completion(&mut scheduler, &publisher, deadline), atom("ok"));
                Some(scheduler.persistent_term_table().lookup(
                    dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("snapshot_host_source")),
                ).unwrap().unwrap())
            } else { None };
            let operation_argument = Term::Tuple(vec![atom(&operation), integer(retained)]);
            let arguments = if native {
                vec![if source == "native_updated" {
                    Term::Tuple(vec![atom(&kind), atom("updated")])
                } else { atom(&kind) }, integer(size), operation_argument, integer(rounds)]
            } else {
                let builder = if source == "bulk" || size <= 32 { "bulk" } else { "mutated" };
                vec![atom(builder), atom(&kind), integer(size), operation_argument, integer(rounds)]
            };
            let entry = scheduler.prepare_selected_direct_entry(
                scheduler.atom_table().intern(if native { "host_run" } else { "run" }).unwrap(),
                &arguments,
            ).unwrap();
            let receiver = scheduler.spawn_activated_module(fixture, entry, SpawnOpts::default());
            if let Some(value) = native_value {
                scheduler.eval_handle().try_send(
                    dreamvm_node_substrate::SendDest::LocalPid(receiver.clone()),
                    dreamvm_node_substrate::SelectedHostSendSource::from_typed(value),
                ).unwrap();
            }
            let Term::Tuple(ref result) = completion(&mut scheduler, &receiver, deadline) else {
                panic!("fixture returns its validated size, rounds and complete associations");
            };
            assert_eq!(result.len(), 3);
            assert_eq!(result[0], integer(size));
            assert_eq!(result[1], integer(rounds));
            let Term::List { elements, tail } = &result[2] else { panic!("nonempty associations"); };
            assert_eq!(elements.len(), size);
            assert_eq!(**tail, Term::Nil);
            // run_map checks all exact associations, every repeated order and
            // the retained heap before returning this complete result.
            let builder = if native {
                "native_ingress"
            } else if source == "bulk" || size <= 32 {
                "bulk"
            } else {
                "mutated"
            };
            println!("source={source} builder={builder} kind={kind} size={size} operation={operation} rounds={rounds} retained={retained}");
            println!("work_digest={}", size * rounds);
        }).unwrap().join().unwrap();
}
