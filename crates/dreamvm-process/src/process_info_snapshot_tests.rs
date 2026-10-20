//! Collection selection under the original immutable Process observation.
use super::*;

#[test]
fn requested_snapshot_collections_preserve_order_status_and_live_relationships() {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let pid = domain.mint_pid(1, 0).unwrap();
    let mut admission =
        Process::new_in_term_domain(domain.clone(), pid.clone(), SpawnOpts::default(), &lease)
            .unwrap();
    let heap = admission.heap.observation();
    let process = admission.process_mut();
    assert!(
        !process
            .selected_process_info_snapshot(heap)
            .priority_messages
    );
    assert!(
        !process
            .selected_process_info_snapshot_fields_at(
                heap,
                &process.status,
                SelectedProcessInfoFields::default(),
            )
            .priority_messages
    );
    process.status = ProcessStatus::Running;
    process.reductions = 137;
    process.flags.save_calls_depth = Some(8);
    let earlier = domain.mint_pid(3, 0).unwrap();
    let later = domain.mint_pid(2, 1).unwrap();
    let port = domain.mint_port(7).unwrap();
    let name = AtomIndex::pack(erly_symbols::Atom::known("snapshot_name"), 0, 0);
    let module = AtomIndex::pack(erly_symbols::Atom::known("snapshot_module"), 0, 0);
    let function = AtomIndex::pack(erly_symbols::Atom::known("snapshot_function"), 0, 0);
    let rare = process.rare_mut();
    rare.links.insert(later.clone());
    rare.links.insert(earlier.clone());
    rare.priority_links.insert(earlier.clone());
    rare.links_unlinking.insert(later.clone(), 7);
    rare.monitors_out.insert(
        domain.mint_ref([11, 0, 0]).unwrap(),
        OutgoingMonitorTarget::Name {
            name: name.clone(),
            node: name.clone(),
            resolved_local_pid: Some(earlier.clone()),
        },
    );
    rare.monitors_out.insert(
        domain.mint_ref([12, 0, 0]).unwrap(),
        OutgoingMonitorTarget::TimeOffset,
    );
    rare.port_monitors_out.insert(
        domain.mint_ref([13, 0, 0]).unwrap(),
        PortMonitorOut {
            home: 2,
            port: port.clone(),
            name: Some(name.clone()),
        },
    );
    rare.monitors_in
        .insert(domain.mint_ref([14, 0, 0]).unwrap(), later.clone());
    rare.suspending.insert(earlier.clone(), 2);
    rare.suspending.insert(later.clone(), 3);
    rare.active_suspends.insert(earlier.clone());
    rare.last_calls.push_back(SavedCallEvent::Mfa(
        module.atom().clone(),
        function.atom().clone(),
        1,
    ));
    rare.last_calls.push_back(SavedCallEvent::Mfa(
        module.atom().clone(),
        function.atom().clone(),
        2,
    ));
    let observed = ProcessStatus::Waiting;
    let full = process.selected_process_info_snapshot_at(heap, &observed);
    assert_eq!(full.status, SelectedProcessInfoStatus::Waiting);
    assert!(full.priority_messages);
    assert_eq!(full.monitors.len(), 2);
    assert_eq!(full.port_monitors.len(), 1);
    assert_eq!(full.monitored_by.as_slice(), std::slice::from_ref(&later));
    let linked = full
        .links
        .iter()
        .map(|link| match link {
            SelectedProcessInfoLink::Pid(pid) => pid.clone(),
            SelectedProcessInfoLink::Port(_) => {
                panic!("Port links are appended by their scheduler owner")
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(linked.as_slice(), std::slice::from_ref(&earlier));
    assert!(full.suspending.contains(&(earlier, 2, 0)));
    assert!(full.suspending.contains(&(later.clone(), 0, 3)));
    assert_eq!(
        full.last_calls
            .iter()
            .map(|call| match call {
                SavedCallEvent::Mfa(_, _, arity) => *arity,
                _ => panic!("the original snapshot inputs are MFA markers"),
            })
            .collect::<Vec<_>>(),
        [1, 2]
    );

    for fields in [
        SelectedProcessInfoFields::default(),
        SelectedProcessInfoFields {
            links: true,
            ..Default::default()
        },
        SelectedProcessInfoFields {
            monitors: true,
            ..Default::default()
        },
        SelectedProcessInfoFields {
            monitored_by: true,
            ..Default::default()
        },
        SelectedProcessInfoFields {
            suspending: true,
            ..Default::default()
        },
        SelectedProcessInfoFields {
            last_calls: true,
            ..Default::default()
        },
        SelectedProcessInfoFields {
            links: true,
            monitors: true,
            monitored_by: true,
            suspending: true,
            last_calls: true,
            binary: true,
        },
    ] {
        let selected = process.selected_process_info_snapshot_fields_at(heap, &observed, fields);
        assert_eq!(selected.pid, pid);
        assert_eq!(
            selected.status, full.status,
            "saved request-position status wins over current Running"
        );
        assert_eq!(selected.reductions, 137);
        assert_eq!(selected.priority_messages, full.priority_messages);
        assert_eq!(selected.heap_size, full.heap_size);
        assert_eq!(selected.total_heap_size, full.total_heap_size);
        assert_eq!(selected.memory_bytes, full.memory_bytes);
        let links = selected
            .links
            .iter()
            .map(|link| match link {
                SelectedProcessInfoLink::Pid(pid) => pid.clone(),
                SelectedProcessInfoLink::Port(_) => panic!("no Port owner consulted"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            links.as_slice(),
            if fields.links { linked.as_slice() } else { &[] }
        );
        assert_eq!(
            selected.monitors.as_slice(),
            if fields.monitors {
                full.monitors.as_slice()
            } else {
                &[]
            }
        );
        assert_eq!(
            selected.port_monitors.as_slice(),
            if fields.monitors {
                full.port_monitors.as_slice()
            } else {
                &[]
            }
        );
        assert_eq!(
            selected.monitored_by.as_slice(),
            if fields.monitored_by {
                full.monitored_by.as_slice()
            } else {
                &[]
            }
        );
        assert_eq!(
            selected.suspending.as_slice(),
            if fields.suspending {
                full.suspending.as_slice()
            } else {
                &[]
            }
        );
        assert_eq!(
            selected.last_calls.as_slice(),
            if fields.last_calls {
                full.last_calls.as_slice()
            } else {
                &[]
            }
        );
        assert!(matches!(process.status, ProcessStatus::Running));
        assert_eq!(
            process.rare_opt().unwrap().links_unlinking.get(&later),
            Some(&7)
        );
        assert_eq!(
            process.rare_opt().unwrap().links.len(),
            2,
            "immutable observation leaves the real relationships intact"
        );
    }
}

#[test]
fn snapshot_total_heap_size_counts_the_received_fragments_in_both_queue_modes() {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let pid = domain.mint_pid(1, 0).unwrap();
    let mut admission =
        Process::new_in_term_domain(domain, pid, SpawnOpts::default(), &lease).unwrap();
    let mut heap = admission.heap.observation();
    // Contiguous young = 100 words and total young = 160 words, so 60 words
    // sit in fragments; the process has taken messages holding 40 of them.
    heap.max_heap_young_limit = 300;
    heap.max_heap_old_limit = 200;
    heap.young_limit = 300;
    heap.old_limit = 200;
    heap.young_contiguous_len = 100;
    heap.young_len = 160;

    let process = admission.process_mut();
    process.inbox.set_received_fragment_words_for_test(40);
    for off_heap in [false, true] {
        process.flags.message_queue_data_off_heap = off_heap;
        let snapshot = process.selected_process_info_snapshot(heap);
        assert_eq!(snapshot.heap_size, 300);
        assert_eq!(
            snapshot.total_heap_size,
            300 + 200 + 40,
            "off_heap={off_heap}"
        );
        assert_eq!(
            snapshot.memory_bytes,
            (300 + 200 + 60) * core::mem::size_of::<usize>(),
            "memory still counts every fragment"
        );
    }
}

#[test]
fn is_gc_desired_evaluates_exact_otp_conditions() {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let pid = domain.mint_pid(1, 0).unwrap();
    let mut admission =
        Process::new_in_term_domain(domain, pid, SpawnOpts::default(), &lease).unwrap();
    let mut heap = admission.heap.observation();
    heap.young_limit = 300;
    heap.young_contiguous_len = 100;
    heap.bin_vheap = 100;
    heap.bin_vheap_size = 200;

    let process = admission.process_mut();
    // free_young = young_limit (300) - (young_contiguous (100) + stack (50)) = 150
    let stack_words = 50;

    // 1. received_fragment_words (100) <= free_young (150) -> false
    process.inbox.set_received_fragment_words_for_test(100);
    assert!(!process.is_gc_desired(&heap, stack_words));

    // 2. received_fragment_words (160) > free_young (150) -> true
    process.inbox.set_received_fragment_words_for_test(160);
    assert!(process.is_gc_desired(&heap, stack_words));
    process.inbox.set_received_fragment_words_for_test(100);

    // 3. binary_vheap_full -> true
    heap.bin_vheap = 250;
    assert!(process.is_gc_desired(&heap, stack_words));
    heap.bin_vheap = 100;

    // 4. gc_request.is_some() -> true
    process.flags.gc_request = Some(crate::GcRequest::Major);
    assert!(process.is_gc_desired(&heap, stack_words));
}
