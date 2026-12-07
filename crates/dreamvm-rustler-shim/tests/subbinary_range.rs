//! `Binary::make_subbinary` checks its range against the bytes the binary already
//! holds, on the attached scheduler path and on the detached dirty-worker path, and
//! returns the slice of the original bytes it names.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_core_bif::{BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::RegionOwner;
use rustler::core_rustler::runtime::{
    CoreResourceDomain, DirtyCallOpts, DirtyResumeStatus, run_core_nif, run_dirty_core_nif,
};
use rustler::core_rustler::{Encoder, Env, NifResult, OwnedBinary, SchedulerFlags, Term};

const LEN: usize = 200;

/// Ranges that must be refused. The last three overflow only once multiplied by
/// eight, the width of a bit offset, and so pass a plain `offset + length` check.
const REFUSED: [(usize, usize); 6] = [
    (150, 100),
    (usize::MAX, 2),
    (1, usize::MAX),
    (usize::MAX / 8 + 1, 0),
    (0, usize::MAX / 8 + 1),
    (usize::MAX / 8 + 1, usize::MAX / 8 + 1),
];

fn pattern() -> Vec<u8> {
    (0..LEN).map(|i| (i * 7 % 251) as u8).collect()
}

/// Make the patterned binary and report what each range did.
fn probe(env: Env<'_>) -> NifResult<(Vec<bool>, Vec<u8>)> {
    let mut owned = OwnedBinary::new(LEN).expect("200 bytes");
    owned.as_mut_slice().copy_from_slice(&pattern());
    let binary = owned.release(env);

    let refused = REFUSED
        .iter()
        .map(|&(offset, length)| binary.make_subbinary(offset, length).is_err())
        .collect();
    let sub = binary.make_subbinary(10, 20)?;
    Ok((refused, sub.as_slice().to_vec()))
}

fn assert_probe((refused, sub): (Vec<bool>, Vec<u8>)) {
    assert_eq!(refused, [true; REFUSED.len()], "every bad range is refused");
    assert_eq!(
        sub,
        &pattern()[10..30],
        "the slice is the named bytes, not a copy of the start"
    );
}

#[test]
fn an_attached_call_checks_the_range_and_slices_the_named_bytes() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(4096, 64);
    let mut seen = None;
    owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                seen = Some(probe(env)?);
                Ok(0_i64.encode(env))
            });
            assert!(!ret.is_err());
        })
        .expect("with_bif_ctx");
    assert_probe(seen.expect("the NIF ran"));
}

#[test]
fn a_dirty_call_checks_the_range_and_slices_the_named_bytes() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(4096, 64);
    let (tx, rx) = mpsc::channel();
    owner
        .with_bif_ctx(|ctx| {
            let mut raised = None;
            let status = run_dirty_core_nif(
                DirtyCallOpts {
                    flags: SchedulerFlags::DirtyCpu,
                    caller_pid: None,
                    caller_alive_on_resume: true,
                },
                ctx,
                &domain,
                &[] as &[BifVal<'_>],
                &mut raised,
                move |env: Env<'_>, _: &[Term<'_>]| {
                    tx.send(probe(env)?).expect("receiver alive");
                    Ok(0_i64.encode(env))
                },
            );
            assert!(matches!(status, DirtyResumeStatus::Delivered(r) if !r.is_err()));
        })
        .expect("with_bif_ctx");
    assert_probe(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the NIF ran"),
    );
}
