//! Physical-kind witnesses for the exact committed map traversal builder.
use super::*;
use dreamvm_term::PreparedMapUpdateSourceKind as Kind;
use std::time::{Duration, Instant};

fn snapshot_dictionary_words(
    heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    dictionary: &dreamvm_term::ResidentProcessDictionary,
) -> (ExecutionWord, ExecutionWord) {
    let source_key = heap
        .atom(&dreamvm_term::atom_registry::intern_atom(
            &erly_symbols::Atom::known("snapshot_source"),
        ))
        .unwrap();
    let stage_key = heap
        .atom(&dreamvm_term::atom_registry::intern_atom(
            &erly_symbols::Atom::known("snapshot_stage"),
        ))
        .unwrap();
    let mut source = None;
    let mut stage = None;
    heap.visit_process_dictionary_pairs(dictionary, |_, key, value| {
        if key == source_key {
            assert!(source.replace(value).is_none());
        } else if key == stage_key {
            assert!(stage.replace(value).is_none());
        } else {
            panic!("the proof fixture retains only its source and stage keys");
        }
        Ok::<_, core::convert::Infallible>(())
    })
    .unwrap();
    (source.unwrap(), stage.unwrap())
}

fn classify(kernel: &mut ProcessKernel, pid: &DreamPid) -> Option<(Kind, i64)> {
    let (state, residents, _absence) = kernel.split_resident_gc_owner(pid).unwrap();
    let mut lease = residents.lease_pid(pid).unwrap().unwrap();
    let observation = lease
        .with_active_beam(|scope| {
            let (task, mut heap, _store, _resident) = scope.into_parts();
            let dictionary = task.interp.process_dictionary_for_home();
            if dictionary.is_empty() {
                return None;
            }
            // The fixture's keys identify these values independently of the
            // dictionary's hash-bucket presentation order.
            assert_eq!(dictionary.len(), 2);
            let (source, stage) = snapshot_dictionary_words(&mut heap, dictionary);
            let terms = dreamvm_process::ProcessTermContext::new(&mut heap);
            let kind = terms
                .map_update_source_kind(state.term_domain_lease(), source)
                .unwrap();
            let stage = terms
                .owner_lexical_small(stage)
                .unwrap()
                .expect("the real fixture stage is a small integer");
            Some((kind, stage))
        })
        .unwrap();
    lease.restore_origin().unwrap();
    observation
}

fn send(scheduler: &mut crate::Scheduler, pid: &DreamPid, name: &str) {
    send_term(
        scheduler,
        pid,
        erly_etf::Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap()),
    );
}

fn send_term(scheduler: &mut crate::Scheduler, pid: &DreamPid, value: erly_etf::Term) {
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &value,
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
    )
    .unwrap();
    let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
        recipe,
        dreamvm_resources::StagedToken::Reset,
        false,
        dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
    );
    assert!(
        scheduler
            .kernel
            .publish_selected_message_envelope(pid, envelope, true)
            .unwrap()
            .is_some()
    );
}

fn wait_stage(
    scheduler: &mut crate::Scheduler,
    pid: &DreamPid,
    stage: i64,
    kind: Kind,
    deadline: Instant,
) {
    loop {
        assert!(
            Instant::now() < deadline,
            "exact BEAM map proof stage {stage}"
        );
        let result = scheduler.run_one();
        assert!(!matches!(
            result,
            crate::RunResult::Exception(..)
                | crate::RunResult::Exited(..)
                | crate::RunResult::NodeTerminated(_)
                | crate::RunResult::HaltRequested(_)
        ));
        let waiting = scheduler
            .kernel
            .with_resident(pid, |process| {
                process.status == dreamvm_process::ProcessStatus::Waiting
            })
            .unwrap_or(false);
        if waiting && let Some((actual_kind, actual_stage)) = classify(&mut scheduler.kernel, pid) {
            assert_eq!(actual_kind, kind, "original live map source kind");
            if actual_stage == stage {
                return;
            }
        }
    }
}

#[cfg(feature = "test-observability")]
fn check_partition_and_appends(
    scheduler: &mut crate::Scheduler,
    pid: &DreamPid,
    size: usize,
    stage: i64,
    operation: &str,
    source: (&str, Option<(usize, usize)>),
    previous_appends: &mut u64,
) {
    let (keys, expected) = source;
    let (state, residents, _absence) = scheduler.kernel.split_resident_gc_owner(pid).unwrap();
    let mut lease = residents.lease_pid(pid).unwrap().unwrap();
    let partition = lease
        .with_active_beam(|scope| {
            let (task, mut heap, _store, _resident) = scope.into_parts();
            let dictionary = task.interp.process_dictionary_for_home();
            assert_eq!(dictionary.len(), 2);
            let (source, _) = snapshot_dictionary_words(&mut heap, dictionary);
            let terms = dreamvm_process::ProcessTermContext::new(&mut heap);
            let mut partition = None;
            terms
                .with_term_ref(source, &mut |map| {
                    partition = map.snapshot_store_partition().unwrap();
                    let dreamvm_term::RegionSetBoundedMapProjection::Pairs(pairs) =
                        map.bounded_map_pairs(size, 0).unwrap()
                    else {
                        panic!(
                            "the original map must project its complete Store/overlay population"
                        );
                    };
                    assert_eq!(pairs.len(), size);
                    if keys == "inline" {
                        assert!(pairs.iter().all(|(key, value)| matches!(
                            (key, value),
                            (
                                dreamvm_term::LexicalBoundedMapField::Small(_),
                                dreamvm_term::LexicalBoundedMapField::Small(_)
                            )
                        )));
                    }
                    if keys == "collision" {
                        let a = [0_u8; 32];
                        let mut b = [0_u8; 32];
                        b[..8].copy_from_slice(&1_u64.to_le_bytes());
                        b[16..24].copy_from_slice(&0xa382_696e_96ea_7ebf_u64.to_le_bytes());
                        b[24..].copy_from_slice(&0x613e_85a9_e8da_4a3d_u64.to_le_bytes());
                        assert!(matches!(
                            map.snapshot_binary_map_key_pair(&a, &b, 0),
                            Err(dreamvm_term::RegionSetMapLookupRejection::Limit { .. })
                        ));
                        let (stored, recomputed, equal) = map
                            .snapshot_binary_map_key_pair(&a, &b, size)
                            .unwrap()
                            .expect("both actual collision keys remain in the receiver map");
                        assert!(!equal, "the actual retained collision keys are unequal");
                        assert_eq!(
                            recomputed[0], recomputed[1],
                            "actual retained root keys share exact_hash"
                        );
                        for (stored, recomputed) in stored.into_iter().zip(recomputed) {
                            if let Some(stored) = stored {
                                assert_eq!(
                                    stored, recomputed,
                                    "the stored route hash matches the actual retained key"
                                );
                            } else {
                                assert!(
                                    partition.is_none(),
                                    "a missing stored hash is only valid without a Store partition"
                                );
                            }
                        }
                    }
                })
                .unwrap();
            let appends = state
                .term_domain_lease()
                .fragment_lifecycle_snapshot()
                .snapshot_inline_association_appends;
            (partition, appends)
        })
        .unwrap();
    lease.restore_origin().unwrap();
    let successful = partition.1.checked_sub(*previous_appends).unwrap();
    let populations = if operation == "ordered" {
        // The loaded maps:iterator/2 traverses keys once and map_next selects
        // each requested value through the original rooted map. Count both
        // producer paths on this receiver, not a rebuilt equivalent map.
        let (snapshots, selections) = yielding_slice_tests::take_receiver_map_snapshot_count(pid);
        assert_eq!(
            selections, size,
            "each ordered key selects its source value"
        );
        // Full keys enumeration contributes its population through the
        // snapshot counter, including large HAMT sources.
        snapshots
    } else if operation == "merge" || (operation == "keys_values" && size > 32) {
        2
    } else {
        1
    };
    let population = size.checked_mul(populations).unwrap();
    eprintln!(
        "snapshot_source stage={stage} operation={operation} size={size} partition={:?} successful_store_inline_association_appends={successful}/{population}",
        partition.0
    );
    assert_eq!(
        partition.0, expected,
        "the original root retains its exact Store/overlay partition"
    );
    if keys != "inline" {
        *previous_appends = partition.1;
        return;
    }
    assert!(
        successful <= population as u64,
        "one traversal cannot append more than its input populations"
    );
    assert_eq!(
        successful > 0,
        operation != "receive"
            && (operation != "keys_values" || size > 32)
            && expected.is_some_and(|(base, _)| base > 0)
    );
    *previous_appends = partition.1;
}

fn proof(builder: &'static str, keys: &'static str, size: usize, kind: Kind) {
    proof_with_partition(builder, keys, size, kind, None);
}

fn proof_with_partition(
    builder: &'static str,
    keys: &'static str,
    size: usize,
    kind: Kind,
    expected_partition: Option<(usize, usize)>,
) {
    proof_with_partition_and_retained(builder, keys, size, kind, expected_partition, 0);
}

fn proof_with_partition_and_retained(
    builder: &'static str,
    keys: &'static str,
    size: usize,
    kind: Kind,
    _expected_partition: Option<(usize, usize)>,
    retained_cells: usize,
) {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler =
                crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
            let mut fixture = None;
            for name in ["otp/erlang", "otp/lists", "otp/maps", "map_snapshot_perf"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let module =
                    dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                        .unwrap();
                let module = scheduler
                    .activate_portable_module(Arc::new(module))
                    .unwrap();
                if name == "map_snapshot_perf" {
                    fixture = Some(module);
                }
            }
            let args = [
                erly_etf::Term::Atom(erly_symbols::Atom::from_utf8(builder.as_bytes()).unwrap()),
                erly_etf::Term::Atom(erly_symbols::Atom::from_utf8(keys.as_bytes()).unwrap()),
                erly_etf::Term::Integer(size as i32),
            ];
            let fixture = fixture.unwrap();
            let is_host = matches!(builder, "host_persistent" | "host_updated");
            let host_value = if is_host {
                let entry = scheduler
                    .prepare_selected_direct_entry(
                        scheduler.atom_table().intern("host_publish").unwrap(),
                        &[args[1].clone(), args[2].clone()],
                    )
                    .unwrap();
                let publisher = scheduler.spawn_activated_module(
                    Arc::clone(&fixture),
                    entry,
                    SpawnOpts::default(),
                );
                loop {
                    assert!(Instant::now() < deadline, "runtime persistent publication");
                    match scheduler.run_one() {
                        crate::RunResult::Exited(done, crate::SchedulerExitReason::Normal, _)
                            if done == publisher =>
                        {
                            break;
                        }
                        crate::RunResult::Exception(..)
                        | crate::RunResult::Exited(..)
                        | crate::RunResult::NodeTerminated(_)
                        | crate::RunResult::HaltRequested(_) => {
                            panic!("persistent publisher terminal")
                        }
                        _ => {}
                    }
                }
                Some(
                    scheduler
                        .persistent_term_table()
                        .lookup(dreamvm_term::OwnedTerm::portable_atom(
                            erly_symbols::Atom::known("snapshot_host_source"),
                        ))
                        .unwrap()
                        .unwrap(),
                )
            } else {
                None
            };
            let host_args = [
                args[1].clone(),
                erly_etf::Term::Integer(size as i32),
                erly_etf::Term::Integer(retained_cells as i32),
                erly_etf::Term::Atom(erly_symbols::Atom::known(if builder == "host_updated" {
                    "updated"
                } else {
                    "original"
                })),
            ];
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler
                        .atom_table()
                        .intern(if host_value.is_some() {
                            "host_receive"
                        } else {
                            "proof"
                        })
                        .unwrap(),
                    if host_value.is_some() {
                        &host_args[..]
                    } else {
                        &args[..]
                    },
                )
                .unwrap();
            let pid = scheduler.spawn_activated_module(fixture, entry, SpawnOpts::default());
            #[cfg(feature = "test-observability")]
            let observe_geometry = keys == "inline"
                || (matches!(keys, "compound" | "collision")
                    && (matches!(kind, Kind::Flat | Kind::DirectHamt)
                        || _expected_partition.is_some()));
            #[cfg(feature = "test-observability")]
            let mut previous_appends = scheduler
                .kernel
                .state()
                .term_domain_lease()
                .fragment_lifecycle_snapshot()
                .snapshot_inline_association_appends;
            if let Some(value) = host_value {
                scheduler
                    .eval_handle()
                    .try_send(
                        dreamvm_node_substrate::SendDest::LocalPid(pid.clone()),
                        dreamvm_node_substrate::SelectedHostSendSource::from_typed(value),
                    )
                    .unwrap();
            }
            eprintln!(
                "snapshot_receiver builder={builder} keys={keys} size={size} retained_cells={retained_cells}"
            );
            wait_stage(&mut scheduler, &pid, 0, kind, deadline);
            #[cfg(feature = "test-observability")]
            if observe_geometry {
                check_partition_and_appends(
                    &mut scheduler,
                    &pid,
                    size,
                    0,
                    if is_host { "receive" } else { "to_list" },
                    (keys, _expected_partition),
                    &mut previous_appends,
                );
            }
            if is_host {
                send(&mut scheduler, &pid, "inspect_done");
            }
            let collections = scheduler.vm_registries().gc_accounting.totals().0;
            send(&mut scheduler, &pid, "collect");
            wait_stage(&mut scheduler, &pid, 1, kind, deadline);
            #[cfg(feature = "test-observability")]
            if observe_geometry {
                check_partition_and_appends(
                    &mut scheduler,
                    &pid,
                    size,
                    1,
                    "to_list",
                    (keys, _expected_partition),
                    &mut previous_appends,
                );
            }
            // totals().0 counts all completed collections. The fixture's explicit
            // major request and returned stage establish the collection kind.
            assert!(scheduler.vm_registries().gc_accounting.totals().0 > collections);
            // Reacquire the rewritten dictionary word after collection. Neither
            // the old word nor an exported/reimported equivalent is a witness.
            assert_eq!(classify(&mut scheduler.kernel, &pid), Some((kind, 1)));
            send(&mut scheduler, &pid, "traverse");
            wait_stage(&mut scheduler, &pid, 2, kind, deadline);
            #[cfg(feature = "test-observability")]
            if observe_geometry {
                check_partition_and_appends(
                    &mut scheduler,
                    &pid,
                    size,
                    2,
                    "to_list",
                    (keys, _expected_partition),
                    &mut previous_appends,
                );
            }
            #[cfg(feature = "test-observability")]
            if observe_geometry {
                for (operation, stage) in [
                    ("next", 3),
                    ("keys_values", 4),
                    ("merge", 5),
                    ("ordered", 6),
                ] {
                    if operation == "ordered" {
                        yielding_slice_tests::begin_receiver_map_snapshot_count(&pid);
                    }
                    send_term(
                        &mut scheduler,
                        &pid,
                        erly_etf::Term::Tuple(vec![
                            erly_etf::Term::Atom(erly_symbols::Atom::known("traverse")),
                            erly_etf::Term::Atom(
                                erly_symbols::Atom::from_utf8(operation.as_bytes()).unwrap(),
                            ),
                        ]),
                    );
                    wait_stage(&mut scheduler, &pid, stage, kind, deadline);
                    check_partition_and_appends(
                        &mut scheduler,
                        &pid,
                        size,
                        stage,
                        operation,
                        (keys, _expected_partition),
                        &mut previous_appends,
                    );
                }
            }
            send(&mut scheduler, &pid, "stop");
            loop {
                assert!(
                    Instant::now() < deadline,
                    "proof process physical retirement"
                );
                match scheduler.run_one() {
                    crate::RunResult::Exited(done, crate::SchedulerExitReason::Normal, value)
                        if done == pid =>
                    {
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(value).unwrap(),
                            erly_etf::Term::Atom(erly_symbols::Atom::known("ok"))
                        );
                        break;
                    }
                    crate::RunResult::Exception(..)
                    | crate::RunResult::Exited(..)
                    | crate::RunResult::NodeTerminated(_)
                    | crate::RunResult::HaltRequested(_) => panic!("map proof terminal"),
                    _ => {}
                }
            }
            assert!(!scheduler.kernel.state().live_set_handle().contains(&pid));
            assert!(scheduler.kernel.resident_pid(&pid).is_none());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn exact_builder_bulk_empty_stays_flat() {
    proof("bulk", "scalar", 0, Kind::Flat);
}
#[test]
fn exact_builder_bulk32_stays_flat() {
    proof("bulk", "scalar", 32, Kind::Flat);
}
#[test]
fn exact_builder_bulk1024_uses_direct_hamt() {
    proof("bulk", "scalar", 1024, Kind::DirectHamt);
}
#[test]
fn exact_builder_bulk_compound1024_uses_direct_hamt() {
    proof("bulk", "compound", 1024, Kind::DirectHamt);
}
#[test]
fn exact_builder_mutated33_stays_direct_hamt() {
    proof("mutated", "scalar", 33, Kind::DirectHamt);
}
#[test]
fn exact_builder_mutated1024_stays_direct_hamt() {
    proof("mutated", "scalar", 1024, Kind::DirectHamt);
}
#[test]
fn exact_builder_mutated10000_stays_direct_hamt() {
    proof("mutated", "scalar", 10000, Kind::DirectHamt);
}
#[test]
fn exact_builder_mutated_compound1024_stays_direct_hamt() {
    proof("mutated", "compound", 1024, Kind::DirectHamt);
}

#[cfg(feature = "test-observability")]
#[test]
fn snapshot_association_exact_live_source_partition_and_major_gc() {
    for keys in ["inline", "compound", "collision"] {
        for size in [3, 32, 33, 256, 1024, 4096] {
            let bulk_kind = if size <= 32 {
                Kind::Flat
            } else {
                Kind::DirectHamt
            };
            proof_with_partition("bulk", keys, size, bulk_kind, None);
            if size > 32 {
                proof_with_partition("mutated", keys, size, Kind::DirectHamt, None);
            }
        }
    }
    for size in [33, 256, 1024, 4096] {
        proof_with_partition("persistent", "inline", size, Kind::DirectHamt, None);
        proof_with_partition("persistent_updated", "inline", size, Kind::DirectHamt, None);
    }
}

#[cfg(feature = "test-observability")]
fn proof_runtime_persistent_native_send_key_family(keys: &'static str) {
    for size in [33, 256, 1024, 4096] {
        for retained_cells in [0, 4096] {
            for builder in ["host_persistent", "host_updated"] {
                proof_with_partition_and_retained(
                    builder,
                    keys,
                    size,
                    Kind::DirectHamt,
                    None,
                    retained_cells,
                );
            }
        }
    }
}

#[cfg(feature = "test-observability")]
#[test]
fn snapshot_association_runtime_persistent_value_native_send_materializes_direct_hamt_inline() {
    proof_runtime_persistent_native_send_key_family("inline");
}

#[cfg(feature = "test-observability")]
#[test]
fn snapshot_association_runtime_persistent_value_native_send_materializes_direct_hamt_compound() {
    proof_runtime_persistent_native_send_key_family("compound");
}

#[cfg(feature = "test-observability")]
#[test]
fn snapshot_association_runtime_persistent_value_native_send_materializes_direct_hamt_collision() {
    proof_runtime_persistent_native_send_key_family("collision");
}
