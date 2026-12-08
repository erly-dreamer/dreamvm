//! How a dirty NIF call is admitted to the shared worker pools: an argument the
//! call cannot carry fails on the calling thread, without a worker turn.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_core_bif::{BIF_RAW, BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{RawWord, SPACE_YOUNG, TAG_BOXED};
use rustler::core_rustler::runtime::{
    CoreResourceDomain, DirtyCoreNifOutcome, spawn_dirty_core_nif,
};
use rustler::core_rustler::{Error, SchedulerFlags};

#[test]
fn an_argument_that_cannot_be_detached_fails_without_a_worker_turn() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(512, 64);
    let (tx, rx) = mpsc::channel();
    let caller = std::thread::current().id();
    owner
        .with_bif_ctx(|ctx| {
            // A boxed word pointing far past the heap names no object.
            let dangling = BifVal::from_raw_unchecked_call(
                BIF_RAW,
                RawWord::direct(TAG_BOXED, SPACE_YOUNG, 1 << 40),
            );
            spawn_dirty_core_nif(
                SchedulerFlags::DirtyCpu,
                ctx,
                &domain,
                None,
                &[dangling],
                |_, _| -> Result<_, Error> { panic!("the NIF must not run") },
                move |outcome| {
                    let _ = tx.send((
                        matches!(outcome, DirtyCoreNifOutcome::BadArg),
                        std::thread::current().id(),
                    ));
                },
            )
            .expect("an unusable argument is a completed call, not a refused one");
        })
        .expect("with_bif_ctx");
    // The completion has run by the time the call returns.
    let (bad_arg, completed_on) = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the call completed");
    assert!(bad_arg, "the outcome is badarg");
    assert_eq!(completed_on, caller, "no worker turn carried the failure");
}
