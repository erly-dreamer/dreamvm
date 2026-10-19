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
fn snapshot_memory_and_total_heap_size_include_mbuf_fragment_words() {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let pid = domain.mint_pid(1, 0).unwrap();
    let mut admission =
        Process::new_in_term_domain(domain, pid, SpawnOpts::default(), &lease).unwrap();
    let mut heap = admission.heap.observation();
    // Simulate installed message fragments outside the contiguous young heap:
    // contiguous young = 100 words, total young = 160 words => mbuf_words = 60 words.
    heap.young_limit = 300;
    heap.old_limit = 200;
    heap.young_contiguous_len = 100;
    heap.young_len = 160;

    let process = admission.process_mut();
    assert!(!process.flags.message_queue_data_off_heap);

    // On-heap mailbox:
    // - total_heap_size includes mbuf_words: 300 + 200 + 60 = 560
    // - memory_bytes includes mbuf_words: (300 + 200 + 60) * 8 = 4480
    // - heap_size remains young_limit: 300
    let on_heap_snap = process.selected_process_info_snapshot(heap);
    assert_eq!(on_heap_snap.heap_size, 300);
    assert_eq!(on_heap_snap.total_heap_size, 560);
    assert_eq!(
        on_heap_snap.memory_bytes,
        560 * core::mem::size_of::<usize>()
    );

    // Off-heap mailbox:
    // - total_heap_size excludes mbuf_words: 300 + 200 = 500
    // - memory_bytes still includes mbuf_words: (300 + 200 + 60) * 8 = 4480
    // - heap_size remains young_limit: 300
    process.flags.message_queue_data_off_heap = true;
    let off_heap_snap = process.selected_process_info_snapshot(heap);
    assert_eq!(off_heap_snap.heap_size, 300);
    assert_eq!(off_heap_snap.total_heap_size, 500);
    assert_eq!(
        off_heap_snap.memory_bytes,
        560 * core::mem::size_of::<usize>()
    );
}
