use core::num::NonZeroUsize;

use dreamvm_term::{OwnedTerm, atom_registry};

use super::*;

fn reason() -> OwnedTerm {
    OwnedTerm::portable_atom(atom_registry::intern("rust_panic").atom().clone())
}

#[test]
fn every_storage_fault_returns_the_intact_replacement_reason() {
    for point in [
        ReplacementOwnerExitFanoutStorageFault::Destinations,
        ReplacementOwnerExitFanoutStorageFault::DestinationRole,
        ReplacementOwnerExitFanoutStorageFault::Cohorts,
    ] {
        REPLACEMENT_OWNER_EXIT_FANOUT_STORAGE_FAULT.with(|armed| armed.set(Some(point)));
        let failure = match fanout_replacement_owner_exit_reason(
            reason(),
            &[NonZeroUsize::new(1).unwrap(), NonZeroUsize::new(1).unwrap()],
        ) {
            Ok(_) => panic!("the armed exact-storage fault must reject"),
            Err(failure) => failure,
        };
        let (reason, rejection) = failure.into_parts();
        assert_eq!(
            reason.as_portable_atom().map(|atom| atom.as_str()),
            Some("rust_panic")
        );
        assert_eq!(rejection, ReplacementOwnerExitFanoutRejection::Storage);

        let retry = fanout_replacement_owner_exit_reason(reason, &[NonZeroUsize::new(1).unwrap()])
            .expect("the intact reason retries after the fault clears");
        assert_eq!(retry.into_cohorts().len(), 1);
    }
}
