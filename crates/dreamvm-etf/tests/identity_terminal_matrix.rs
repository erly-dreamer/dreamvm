//! Terminal-domain operation matrix across identity, ETF, and transfer boundaries.

use dreamvm_etf::{
    EtfError, binary_to_term_in_domain, dream_to_etf, etf_to_dream_in_domain, term_to_binary,
};
use dreamvm_term::{
    IdentityClassificationError, LocalTextRefError, NodeIdentityReservation, NodeName, OffHeapTerm,
    Term, TermTransferError, VmActiveIdentityError, VmIdentityDomain, VmIdentityError,
    VmIdentityLifecycleError, VmIdentityRuntimeOwner, transfer_off_heap_term_to_vm,
};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

fn hash<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn distributed_terminal_domain_preserves_values_but_rejects_runtime_authority() {
    let domain = VmIdentityDomain::new();
    let owner = VmIdentityRuntimeOwner::new(domain.clone());
    let token = domain.begin_distribution_incarnation().unwrap();
    let node = NodeName::parse("terminal-matrix@identity.test").unwrap();
    let mut reservation = NodeIdentityReservation::exact(node, 77).unwrap();
    domain
        .activate_distribution(&token, &mut reservation)
        .unwrap();
    drop(reservation);

    let pid = domain.mint_pid(7, 2).unwrap();
    let port = domain.mint_port(11).unwrap();
    let ordinary = domain.mint_ref([13, 0, 0]).unwrap();
    let magic = domain.mint_magic_ref([17, 1 << 17, 0]).unwrap();
    let pid_ref = domain.mint_pid_ref([19, 1 << 16, 0, 0x43, 0]).unwrap();
    let canonical_pid = pid.to_erly();
    let canonical_port = port.to_erly();
    let canonical_ordinary = ordinary.to_erly();
    let canonical_magic = magic.to_erly();
    let canonical_pid_ref = pid_ref.to_erly();
    let displays = [
        pid.to_string(),
        port.to_string(),
        ordinary.to_string(),
        magic.to_string(),
        pid_ref.to_string(),
    ];
    let hashes = [
        hash(&pid),
        hash(&port),
        hash(&ordinary),
        hash(&magic),
        hash(&pid_ref),
    ];
    let term = Term::tuple(vec![
        Term::pid(pid.clone()),
        Term::port(port.clone()),
        Term::reference(ordinary.clone()),
        Term::reference(magic.clone()),
        Term::reference(pid_ref.clone()),
    ]);
    let bytes = term_to_binary(&term).unwrap();
    let generic = dream_to_etf(&term).unwrap();
    let wire = domain.wire_identity();

    drop(owner);

    assert_eq!(domain.wire_identity(), wire);
    assert_eq!(
        domain.active_wire_identity(),
        Err(VmActiveIdentityError::Terminal)
    );
    let (portable, lease) = domain
        .portable_identity()
        .expect("the final distributed identity remains portable");
    assert_eq!(portable, wire);

    assert!(pid.is_internal());
    assert!(port.is_internal());
    assert!(ordinary.is_internal());
    assert!(magic.is_internal());
    assert!(pid_ref.is_internal());
    assert_eq!(pid.local_parts(&domain), None);
    assert_eq!(port.local_parts(&domain), None);
    assert_eq!(ordinary.local_parts(&domain), None);
    assert_eq!(magic.local_parts(&domain), None);
    assert_eq!(pid_ref.local_parts(&domain), None);
    assert_eq!(pid.to_erly(), canonical_pid);
    assert_eq!(port.to_erly(), canonical_port);
    assert_eq!(ordinary.to_erly(), canonical_ordinary);
    assert_eq!(magic.to_erly(), canonical_magic);
    assert_eq!(pid_ref.to_erly(), canonical_pid_ref);
    assert_eq!(
        [
            pid.to_string(),
            port.to_string(),
            ordinary.to_string(),
            magic.to_string(),
            pid_ref.to_string(),
        ],
        displays
    );
    assert_eq!(
        [
            hash(&pid),
            hash(&port),
            hash(&ordinary),
            hash(&magic),
            hash(&pid_ref),
        ],
        hashes
    );
    assert_eq!(term_to_binary(&term).unwrap(), bytes);
    assert_eq!(dream_to_etf(&term).unwrap(), generic);

    assert_eq!(domain.mint_pid(1, 0), Err(VmIdentityError::Terminal));
    assert_eq!(domain.mint_port(1), Err(VmIdentityError::Terminal));
    assert_eq!(domain.mint_ref([1, 0, 0]), Err(VmIdentityError::Terminal));
    assert_eq!(domain.mint_ref_words(&[1]), Err(VmIdentityError::Terminal));
    assert_eq!(
        domain.mint_magic_ref([1, 1 << 17, 0]),
        Err(VmIdentityError::Terminal)
    );
    assert_eq!(
        domain.mint_pid_ref([1, 1 << 16, 0, 0x43, 0]),
        Err(VmIdentityError::Terminal)
    );
    assert_eq!(
        domain.classify_pid(canonical_pid, Some(&lease)),
        Err(IdentityClassificationError::Terminal)
    );
    assert_eq!(
        domain.classify_port(canonical_port, Some(&lease)),
        Err(IdentityClassificationError::Terminal)
    );
    for reference in [canonical_ordinary, canonical_magic, canonical_pid_ref] {
        assert_eq!(
            domain.classify_ref(reference, Some(&lease)),
            Err(IdentityClassificationError::Terminal)
        );
    }
    assert_eq!(
        domain.classify_local_text_ref(&[1, 0, 0], 1),
        Err(LocalTextRefError::Terminal)
    );
    assert!(matches!(
        domain.begin_distribution_incarnation(),
        Err(VmIdentityLifecycleError::Terminal)
    ));
    assert_eq!(
        domain.finish_distribution_stop(token),
        Err(VmIdentityLifecycleError::Terminal)
    );

    assert!(matches!(
        binary_to_term_in_domain(&bytes, &domain, Some(&lease)),
        Err(EtfError::IdentityClassification(
            IdentityClassificationError::Terminal
        ))
    ));
    let atoms = dreamvm_atom_table::AtomTable::new(1_024);
    assert!(matches!(
        etf_to_dream_in_domain(&generic, &atoms, &domain, Some(&lease)),
        Err(EtfError::IdentityClassification(
            IdentityClassificationError::Terminal
        ))
    ));

    let destination = VmIdentityDomain::new();
    let _destination_owner = VmIdentityRuntimeOwner::new(destination.clone());
    let moved = transfer_off_heap_term_to_vm(OffHeapTerm::detach(&term), &destination).unwrap();
    assert_eq!(term_to_binary(moved.as_term()).unwrap(), bytes);

    let terminal_destination = VmIdentityDomain::new();
    let terminal_owner = VmIdentityRuntimeOwner::new(terminal_destination.clone());
    drop(terminal_owner);
    assert_eq!(
        transfer_off_heap_term_to_vm(OffHeapTerm::detach(&term), &terminal_destination),
        Err(TermTransferError::DestinationTerminal)
    );
}

#[test]
fn non_distributed_terminal_values_encode_but_cannot_cross_vm_domains() {
    let source = VmIdentityDomain::new();
    let owner = VmIdentityRuntimeOwner::new(source.clone());
    let term = Term::pid(source.mint_pid(3, 1).unwrap());
    let bytes = term_to_binary(&term).unwrap();

    drop(owner);

    assert!(source.portable_identity().is_none());
    assert_eq!(term_to_binary(&term).unwrap(), bytes);

    let destination = VmIdentityDomain::new();
    let _destination_owner = VmIdentityRuntimeOwner::new(destination.clone());
    assert_eq!(
        transfer_off_heap_term_to_vm(OffHeapTerm::detach(&term), &destination),
        Err(TermTransferError::NonPortableSource)
    );
}
