//! `Term::to_binary` names the atoms a term holds, whichever table numbers them:
//! a dirty worker and a load callback hold the term in a detached copy whose atom
//! ids differ from the VM table's.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_core_bif::{BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::RegionOwner;
use rustler::core_rustler::runtime::{
    CoreModuleNifLoader, CoreResourceDomain, DirtyCallOpts, DirtyResumeStatus,
    SimpleCoreProcessHost, run_core_nif, run_dirty_core_nif,
};
use rustler::core_rustler::{Atom, Encoder, Env, NifResult, SchedulerFlags, Term};

/// A VM whose table already holds many atoms, so an atom the NIF makes gets a
/// higher id there than in any table a detached copy starts from.
fn crowded_domain() -> Arc<CoreResourceDomain> {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    for n in 0..64 {
        domain.atoms.intern(&format!("crowd_{n}"));
    }
    domain
}

/// `{Alpha, Beta}` as ETF: version, `SMALL_TUPLE_EXT`, two `SMALL_ATOM_UTF8_EXT`.
fn expected() -> Vec<u8> {
    let mut etf = vec![131, 104, 2];
    for name in ["dyn_alpha_atom", "dyn_beta_atom"] {
        etf.extend([119, name.len() as u8]);
        etf.extend(name.as_bytes());
    }
    etf
}

/// Build `{Alpha, Beta}` from atoms new to every table and serialize it.
fn serialize_dynamic_atoms(env: Env<'_>) -> NifResult<Vec<u8>> {
    let alpha = Atom::from_str(env, "dyn_alpha_atom")?;
    let beta = Atom::from_str(env, "dyn_beta_atom")?;
    let term: Term<'_> = (alpha, beta).encode(env);
    Ok(term.to_binary().as_slice().to_vec())
}

#[test]
fn an_attached_call_serializes_its_atoms() {
    let domain = crowded_domain();
    let mut owner = RegionOwner::with_capacity(4096, 64);
    let mut bytes = None;
    owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                bytes = Some(serialize_dynamic_atoms(env)?);
                Ok(0_i64.encode(env))
            });
            assert!(!ret.is_err());
        })
        .expect("with_bif_ctx");
    assert_eq!(bytes.expect("the NIF ran"), expected());
}

#[test]
fn a_dirty_call_serializes_its_atoms() {
    let domain = crowded_domain();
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
                    tx.send(serialize_dynamic_atoms(env)?)
                        .expect("receiver alive");
                    Ok(0_i64.encode(env))
                },
            );
            assert!(matches!(status, DirtyResumeStatus::Delivered(r) if !r.is_err()));
        })
        .expect("with_bif_ctx");
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the NIF ran"),
        expected()
    );
}

#[test]
fn a_load_callback_serializes_its_atoms() {
    let domain = crowded_domain();
    let mut host = SimpleCoreProcessHost::new(Arc::clone(&domain), None, 4_000);
    let mut bytes = None;
    CoreModuleNifLoader::new("to_binary_atoms_probe")
        .run_on_load(
            &domain,
            &mut host,
            |env| 0_i64.encode(env),
            |env, _| {
                bytes = serialize_dynamic_atoms(env).ok();
                true
            },
        )
        .expect("the load commits");
    assert_eq!(bytes.expect("the callback ran"), expected());
}
