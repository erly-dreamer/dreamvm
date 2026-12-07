//! A NIF whose result needs an atom or binary the VM refuses to admit fails as
//! `system_limit`, the reason OTP gives for a full atom table, not as `badarg`.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;

use dreamvm_core_bif::nif_rustler_bridge::MAX_NIF_BINARY_BYTES;
use dreamvm_core_bif::{BifErr, BifVal};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{AtomLimit, AtomTable, RawWord};
use rustler::core_rustler::runtime::{
    CoreResourceDomain, DirtyCallOpts, DirtyResumeStatus, run_core_nif_with_exception,
    run_dirty_core_nif,
};
use rustler::core_rustler::{Atom, Encoder, Env, Error, NifResult, SchedulerFlags, Term};

use dreamvm_core_bif::RegionOwnerBifExt;

/// A domain whose atom table admits no further new atom.
fn full_atom_domain() -> Arc<CoreResourceDomain> {
    let atoms = AtomTable::with_limit(AtomLimit::from_exact_cap(8_192));
    atoms
        .try_intern("system_limit")
        .expect("room for the reason");
    let mut n = 0_u32;
    while atoms.try_intern(&format!("filler_{n}")).is_ok() {
        n += 1;
    }
    assert!(atoms.try_intern("one_more_new_atom").is_err());
    CoreResourceDomain::new(Arc::new(atoms), Arc::new(SharedColdResourceTable::new()))
}

/// Run `nif` on a normal call and return its outcome and raised reason.
fn run_normal(
    domain: &Arc<CoreResourceDomain>,
    nif: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> (Result<(), BifErr>, Option<RawWord>) {
    let mut owner = RegionOwner::with_capacity(512, 64);
    let mut raised = None;
    let (outcome, _) = owner
        .with_bif_ctx(|ctx| {
            run_core_nif_with_exception(ctx, domain, None, &[], &mut raised, nif)
                .into_result()
                .map(|_| ())
        })
        .expect("with_bif_ctx");
    (outcome, raised)
}

fn assert_system_limit(
    domain: &CoreResourceDomain,
    (outcome, raised): (Result<(), BifErr>, Option<RawWord>),
) {
    assert_eq!(outcome, Err(BifErr::SystemLimit));
    assert_eq!(
        raised,
        Some(RawWord::atom(
            domain.atoms.try_intern("system_limit").unwrap()
        ))
    );
}

#[test]
fn a_returned_atom_the_full_table_refuses_raises_system_limit() {
    let domain = full_atom_domain();
    let result = run_normal(&domain, |_, _| Err(Error::Atom("brand_new_returned_atom")));
    assert_system_limit(&domain, result);
}

#[test]
fn a_raised_atom_the_full_table_refuses_raises_system_limit() {
    let domain = full_atom_domain();
    let result = run_normal(&domain, |_, _| {
        Err(Error::RaiseAtom("brand_new_raised_atom"))
    });
    assert_system_limit(&domain, result);
}

#[test]
fn an_over_long_atom_is_still_badarg() {
    let domain = full_atom_domain();
    let long: &'static str = Box::leak("a".repeat(256).into_boxed_str());
    let (outcome, _) = run_normal(&domain, |_, _| Err(Error::Atom(long)));
    assert_eq!(outcome, Err(BifErr::BadArg));
}

#[test]
fn encoding_an_atom_the_full_table_refuses_raises_system_limit() {
    // An `Atom` made where the table has room, encoded where it has none.
    let roomy = CoreResourceDomain::with_bootstrap_atoms();
    let mut made = None;
    let (outcome, _) = run_normal(&roomy, |env, _| {
        let atom = Atom::from_str(env, "atom_made_elsewhere")?;
        made = Some(atom.clone());
        Ok(atom.encode(env))
    });
    assert_eq!(outcome, Ok(()));
    let atom = made.expect("atom made");

    let domain = full_atom_domain();
    let result = run_normal(&domain, |env, _| Ok(atom.encode(env)));
    assert_system_limit(&domain, result);
}

#[test]
fn encoding_a_string_over_the_binary_ceiling_raises_system_limit() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let too_big = "a".repeat(MAX_NIF_BINARY_BYTES + 1);
    let (outcome, raised) = run_normal(&domain, |env, _| Ok(too_big.encode(env)));
    assert_eq!(outcome, Err(BifErr::SystemLimit));
    assert_eq!(
        raised,
        Some(RawWord::atom(
            domain.atoms.try_intern("system_limit").unwrap()
        ))
    );
}

#[test]
fn a_dirty_atom_the_full_table_refuses_raises_system_limit() {
    let domain = full_atom_domain();
    let mut owner = RegionOwner::with_capacity(512, 64);
    let mut raised = None;
    let (status, _) = owner
        .with_bif_ctx(|ctx| {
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
                |_, _| Err(Error::Atom("brand_new_dirty_atom")),
            );
            match status {
                DirtyResumeStatus::Delivered(ret) => ret.into_result().map(|_| ()),
                DirtyResumeStatus::CallerDeadDiscarded => panic!("caller was alive"),
            }
        })
        .expect("with_bif_ctx");
    assert_eq!(status, Err(BifErr::SystemLimit));
    assert_eq!(
        raised,
        Some(RawWord::atom(
            domain.atoms.try_intern("system_limit").unwrap()
        ))
    );
}
