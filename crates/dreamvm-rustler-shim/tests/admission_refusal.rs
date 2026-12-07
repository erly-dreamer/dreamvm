//! A NIF whose result needs an atom or binary the VM refuses to admit fails as
//! `system_limit`, not as `badarg`. That is DREAM policy: OTP's atom table exits
//! the emulator when it is full, and its binary allocator reports an allocation
//! failure. The typed error carries the reason, so it does not depend on
//! `system_limit` being an atom the refusing table can still intern.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;

use dreamvm_core_bif::nif_rustler_bridge::MAX_NIF_BINARY_BYTES;
use dreamvm_core_bif::{BifErr, BifVal};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{AtomLimit, AtomTable, RawWord};
use rustler::core_rustler::runtime::{
    CoreModuleNifLoader, CoreOnLoadRejection, CoreProcessHost, CoreResourceDomain, DirtyCallOpts,
    DirtyResumeStatus, SimpleCoreProcessHost, run_core_nif_with_exception, run_dirty_core_nif,
};
use rustler::core_rustler::{Atom, Encoder, Env, Error, NifResult, SchedulerFlags, Term};

use dreamvm_core_bif::RegionOwnerBifExt;

/// A domain whose atom table admits no further new atom. `system_limit` is not in
/// it, and cannot be added: the refusal must not need that atom.
fn full_atom_domain() -> Arc<CoreResourceDomain> {
    let atoms = AtomTable::with_limit(AtomLimit::from_exact_cap(8_192));
    let mut n = 0_u32;
    while atoms.try_intern(&format!("filler_{n}")).is_ok() {
        n += 1;
    }
    assert!(atoms.try_intern("one_more_new_atom").is_err());
    assert!(
        atoms.try_intern("system_limit").is_err(),
        "the full table cannot name the reason"
    );
    CoreResourceDomain::new(Arc::new(atoms), Arc::new(SharedColdResourceTable::new()))
}

/// An atom made where the table has room, to be encoded where it has none.
fn atom_made_elsewhere() -> Atom {
    let roomy = CoreResourceDomain::with_bootstrap_atoms();
    let mut made = None;
    let (outcome, _) = run_normal(&roomy, |env, _| {
        let atom = Atom::from_str(env, "atom_made_elsewhere")?;
        made = Some(atom.clone());
        Ok(atom.encode(env))
    });
    assert_eq!(outcome, Ok(()));
    made.expect("atom made")
}

/// Run `nif` on a normal call and return its outcome and raised reason.
fn run_normal(
    domain: &Arc<CoreResourceDomain>,
    nif: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> (Result<(), BifErr>, Option<RawWord>) {
    run_normal_with_host(domain, None, nif)
}

fn run_normal_with_host(
    domain: &Arc<CoreResourceDomain>,
    host: Option<&mut dyn CoreProcessHost>,
    nif: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> (Result<(), BifErr>, Option<RawWord>) {
    let mut owner = RegionOwner::with_capacity(512, 64);
    let mut raised = None;
    let (outcome, _) = owner
        .with_bif_ctx(|ctx| {
            run_core_nif_with_exception(ctx, domain, host, &[], &mut raised, nif)
                .into_result()
                .map(|_| ())
        })
        .expect("with_bif_ctx");
    (outcome, raised)
}

/// Run `nif` on a dirty worker and return its outcome and raised reason.
fn run_dirty(
    domain: &Arc<CoreResourceDomain>,
    nif: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
) -> (Result<(), BifErr>, Option<RawWord>) {
    let mut owner = RegionOwner::with_capacity(512, 64);
    let mut raised = None;
    let (outcome, _) = owner
        .with_bif_ctx(|ctx| {
            let status = run_dirty_core_nif(
                DirtyCallOpts {
                    flags: SchedulerFlags::DirtyCpu,
                    caller_pid: None,
                    caller_alive_on_resume: true,
                },
                ctx,
                domain,
                &[] as &[BifVal<'_>],
                &mut raised,
                nif,
            );
            match status {
                DirtyResumeStatus::Delivered(ret) => ret.into_result().map(|_| ()),
                DirtyResumeStatus::CallerDeadDiscarded => panic!("caller was alive"),
            }
        })
        .expect("with_bif_ctx");
    (outcome, raised)
}

/// The call fails as `system_limit`, whose reason is the typed error alone.
fn assert_system_limit((outcome, raised): (Result<(), BifErr>, Option<RawWord>)) {
    assert_eq!(outcome, Err(BifErr::SystemLimit));
    assert_eq!(raised, None);
}

#[test]
fn a_returned_atom_the_full_table_refuses_raises_system_limit() {
    let domain = full_atom_domain();
    assert_system_limit(run_normal(&domain, |_, _| {
        Err(Error::Atom("brand_new_returned_atom"))
    }));
    assert_system_limit(run_dirty(&domain, |_, _| {
        Err(Error::Atom("brand_new_dirty_atom"))
    }));
}

#[test]
fn a_raised_atom_the_full_table_refuses_raises_system_limit() {
    let domain = full_atom_domain();
    assert_system_limit(run_normal(&domain, |_, _| {
        Err(Error::RaiseAtom("brand_new_raised_atom"))
    }));
    assert_system_limit(run_dirty(&domain, |_, _| {
        Err(Error::RaiseAtom("brand_new_dirty_raised_atom"))
    }));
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
    let atom = atom_made_elsewhere();
    let domain = full_atom_domain();
    let for_dirty = atom.clone();
    assert_system_limit(run_normal(&domain, |env, _| Ok(atom.encode(env))));
    assert_system_limit(run_dirty(&domain, move |env, _| Ok(for_dirty.encode(env))));
}

#[test]
fn a_raised_payload_the_full_table_refuses_raises_system_limit() {
    let atom = atom_made_elsewhere();
    let domain = full_atom_domain();
    let for_dirty = atom.clone();
    assert_system_limit(run_normal(&domain, |_, _| {
        Err(Error::RaiseTerm(Box::new(atom)))
    }));
    assert_system_limit(run_dirty(&domain, move |_, _| {
        Err(Error::RaiseTerm(Box::new(for_dirty)))
    }));
}

#[test]
fn encoding_a_string_over_the_binary_ceiling_raises_system_limit() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let too_big = "a".repeat(MAX_NIF_BINARY_BYTES + 1);
    assert_system_limit(run_normal(&domain, |env, _| Ok(too_big.encode(env))));
}

#[test]
fn sending_a_message_the_binary_ceiling_refuses_sends_nothing() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let target = domain.register_live_pid(RawWord::pid(60, 0));
    let mut host =
        SimpleCoreProcessHost::new(Arc::clone(&domain), Some(RawWord::pid(50, 0)), 4_000);
    let too_big = "a".repeat(MAX_NIF_BINARY_BYTES + 1);
    let mut send = None;
    let result = run_normal_with_host(&domain, Some(&mut host), |env, _| {
        send = Some(env.send(&target, too_big.as_str()));
        Ok(0_i64.encode(env))
    });
    assert!(
        send.expect("the NIF ran").is_err(),
        "a refused message is not sent"
    );
    assert_system_limit(result);
    assert!(
        host.take_delivered().is_empty(),
        "no term reached the mailbox"
    );
}

#[test]
fn a_load_that_used_a_refused_value_does_not_commit() {
    let atom = atom_made_elsewhere();
    let mut refusals = Vec::new();
    for case in ["atom", "binary"] {
        let domain = if case == "atom" {
            full_atom_domain()
        } else {
            CoreResourceDomain::with_bootstrap_atoms()
        };
        let mut host = SimpleCoreProcessHost::new(Arc::clone(&domain), None, 4_000);
        let atom = atom.clone();
        let outcome = CoreModuleNifLoader::new("admission_refusal_probe").run_on_load(
            &domain,
            &mut host,
            |env| 0_i64.encode(env),
            |env, _| {
                // The callback consumes a refused value, then reports success.
                if case == "atom" {
                    let _ = atom.encode(env);
                } else {
                    let _ = "a".repeat(MAX_NIF_BINARY_BYTES + 1).encode(env);
                }
                true
            },
        );
        assert_eq!(
            domain.committed_module_generation("admission_refusal_probe"),
            None,
            "the {case} refusal leaves the module uncommitted"
        );
        refusals.push(outcome);
    }
    assert_eq!(
        refusals,
        vec![Err(CoreOnLoadRejection::AdmissionRefused); 2]
    );
}

#[test]
fn sending_a_compound_message_with_a_refused_element_sends_nothing() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let target = domain.register_live_pid(RawWord::pid(60, 0));
    let mut host =
        SimpleCoreProcessHost::new(Arc::clone(&domain), Some(RawWord::pid(50, 0)), 4_000);
    let too_big = "a".repeat(MAX_NIF_BINARY_BYTES + 1);
    let mut send = None;
    let result = run_normal_with_host(&domain, Some(&mut host), |env, _| {
        // The tuple's own word is valid; only its second element was refused.
        send = Some(env.send(&target, ("ok", too_big.as_str())));
        Ok(0_i64.encode(env))
    });
    assert!(
        send.expect("the NIF ran").is_err(),
        "a message with a refused element is not sent"
    );
    assert_system_limit(result);
    assert!(
        host.take_delivered().is_empty(),
        "no nested sentinel reached the mailbox"
    );
}

/// Two distinct Rust keys, each refused by the binary ceiling, so both encode to
/// the refusal sentinel and look like one duplicate key.
#[derive(PartialEq, Eq, Hash)]
struct OversizeKey(u8);

impl Encoder for OversizeKey {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        "a".repeat(MAX_NIF_BINARY_BYTES + 1).encode(env)
    }
}

#[test]
fn a_map_of_two_refused_keys_raises_system_limit_not_a_panic() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let map: std::collections::HashMap<OversizeKey, i64> =
        [(OversizeKey(0), 0), (OversizeKey(1), 1)].into();
    assert_system_limit(run_normal(&domain, |env, _| Ok(map.encode(env))));
}

#[cfg(feature = "serde")]
#[test]
fn serde_encoding_a_binary_the_ceiling_refuses_raises_system_limit() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let make = || rustler::SerdeTerm("a".repeat(MAX_NIF_BINARY_BYTES + 1));
    let normal = make();
    assert_system_limit(run_normal(&domain, |env, _| Ok(normal.encode(env))));
    let dirty = make();
    assert_system_limit(run_dirty(&domain, move |env, _| Ok(dirty.encode(env))));
}

#[test]
fn encoding_none_where_the_table_refuses_nil_raises_system_limit() {
    let domain = full_atom_domain();
    assert_system_limit(run_normal(&domain, |env, _| Ok(None::<i32>.encode(env))));
    assert_system_limit(run_dirty(&domain, |env, _| Ok(None::<i32>.encode(env))));
}
