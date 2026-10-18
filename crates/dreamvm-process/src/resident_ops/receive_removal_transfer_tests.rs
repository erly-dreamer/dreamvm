use super::*;

#[test]
fn receive_removal_transfer_retains_original_fresh_storage_on_target_refusal() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let rare = PreparedReceiveRareState::try_new(domain.clone()).expect("fresh cold storage");
    let original = &*rare.original as *const crate::process::ProcessRareState;
    let generation = core::num::NonZeroU64::new(7).expect("nonzero generation");
    let timer = domain.mint_ref([31, 0, 0]).expect("valid timer identity");
    let removal = PreparedResidentFiberReceiveRemoval {
        removal: PreparedResidentReceiveRemoval {
            generation,
            prepared_rare: Some(rare),
            live_token: true,
        },
        fiber_wake_timer: Some(timer.clone()),
    };
    let (flight, inverse) = removal.into_owner_transfer();
    let flight = std::thread::spawn(move || flight)
        .join()
        .expect("inert removal crosses thread");
    crate::process::ProcessRareStateBox::reject_next_allocation_for_test();
    assert!(flight.prepare_owner_restore().is_err());
    let restored = flight.restore(inverse);
    assert_eq!(restored.removal.generation, generation);
    assert!(restored.removal.live_token);
    assert_eq!(restored.fiber_wake_timer, Some(timer));
    let restored = restored
        .removal
        .prepared_rare
        .expect("same fresh preparation");
    assert_eq!(
        &*restored.original as *const crate::process::ProcessRareState,
        original
    );
}
