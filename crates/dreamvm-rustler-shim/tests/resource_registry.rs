//! Resource type registry, reload generations, down accounting and monitor
//! short-circuits of the Rustler shim.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dreamvm_core_bif::{BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::cold_resources::ResourceLayoutMeta;
use dreamvm_core_word::RawWord;
use rustler::core_rustler::runtime::{
    CoreModuleNifLoader, CoreResourceDomain, SimpleCoreProcessHost, run_core_nif,
    run_core_nif_with_exception,
};
use rustler::core_rustler::{Atom, Encoder, Env, Error, LocalPid, Monitor, Resource, ResourceArc};

/// Two resource types that share a logical name and layout hash.
macro_rules! probe {
    ($ty:ident, $hash:expr $(, $field:ident : $fty:ty)*) => {
        pub struct $ty {
            $(pub $field: $fty,)*
        }
        impl Resource for $ty {
            const TYPE_NAME: &'static str = "registry.probe";
            const LAYOUT_HASH: u64 = $hash;
        }
    };
}

probe!(ProbeA, 1);
probe!(ProbeB, 2);
// Same name and hash as `ProbeA`, a different size.
probe!(ProbeWide, 1, extra: [u64; 4]);
// Same name, hash and shape as `ProbeA`.
probe!(ProbeTwin, 1);

fn new_host(domain: &Arc<CoreResourceDomain>) -> SimpleCoreProcessHost {
    SimpleCoreProcessHost::new(Arc::clone(domain), Some(RawWord::pid(50, 0)), 4_000)
}

/// Make a `ProbeA` resource and return its term.
fn make_probe_a(
    domain: &Arc<CoreResourceDomain>,
    host: &mut SimpleCoreProcessHost,
    owner: &mut RegionOwner,
) -> RawWord {
    owner
        .with_bif_ctx(|ctx| {
            run_core_nif(ctx, domain, Some(host), &[], |env, _| {
                Ok(ResourceArc::new(ProbeA {}).encode(env))
            })
            .into_result()
            .expect("resource made")
            .raw()
        })
        .expect("with_bif_ctx")
        .0
}

/// Decode `resource` as a `ProbeB` and return the `(old, new)` generations of the
/// `{stale_dev_resource, Name, Old, New}` error.
fn stale_generations(
    domain: &Arc<CoreResourceDomain>,
    host: &mut SimpleCoreProcessHost,
    owner: &mut RegionOwner,
    resource: RawWord,
) -> (u32, u32) {
    owner
        .with_bif_ctx(|ctx| {
            let arg = BifVal::from_raw_unchecked_call(resource);
            let mut gens = (u32::MAX, u32::MAX);
            let ret = run_core_nif(ctx, domain, Some(host), &[arg], |env, args| {
                match args[0].decode::<ResourceArc<ProbeB>>() {
                    Err(Error::RaiseTerm(error)) => {
                        let (tag, _name, old, new): (Atom, Atom, u32, u32) =
                            error.encode(env).decode()?;
                        assert_eq!(tag, Atom::from_str(env, "stale_dev_resource")?);
                        gens = (old, new);
                        Ok(0_i64.encode(env))
                    }
                    _ => panic!("decoding as the changed layout must be stale"),
                }
            });
            assert!(!ret.is_err());
            gens
        })
        .expect("with_bif_ctx")
        .0
}

#[test]
fn the_stale_error_reports_no_generation_when_the_registry_has_no_row() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<ProbeA>();
    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);
    let resource = make_probe_a(&domain, &mut host, &mut owner);

    // `ProbeB` has no row, and a static row carries no reload generation.
    assert_eq!(
        stale_generations(&domain, &mut host, &mut owner, resource),
        (0, 0)
    );
}

#[test]
fn the_stale_error_reports_the_generation_the_registry_holds() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.reload_dev_resource_type::<ProbeA>(1);
    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);
    let resource = make_probe_a(&domain, &mut host, &mut owner);

    // The row the stale handle meets is generation 1, not a successor invented from it.
    assert_eq!(
        stale_generations(&domain, &mut host, &mut owner, resource),
        (1, 1)
    );
}

#[test]
fn a_symbolic_type_lookup_needs_the_registered_size_and_alignment() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.reload_dev_resource_type::<ProbeA>(1);

    assert!(domain.is_resource_type_registered::<ProbeTwin>());
    assert!(!domain.is_resource_type_registered::<ProbeWide>());

    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);
    let mut raised = None;
    owner
        .with_bif_ctx(|ctx| {
            let twin = run_core_nif_with_exception(
                ctx,
                &domain,
                Some(&mut host),
                &[],
                &mut raised,
                |env, _| Ok(ResourceArc::new(ProbeTwin {}).encode(env)),
            );
            assert!(
                !twin.is_err(),
                "a same-shape twin finds the registered instance"
            );

            let wide = run_core_nif_with_exception(
                ctx,
                &domain,
                Some(&mut host),
                &[],
                &mut raised,
                |env, _| Ok(ResourceArc::new(ProbeWide { extra: [0; 4] }).encode(env)),
            );
            assert!(
                wide.is_err(),
                "a type of another size is not the registered one"
            );
        })
        .expect("with_bif_ctx");
}

#[test]
fn the_loader_stamps_the_final_generation_whatever_the_builder_order() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut host = new_host(&domain);
    CoreModuleNifLoader::new("Elixir.RegistryProbe")
        .with_dev_reload(true, 1)
        .with_resource_type::<ProbeA>()
        .with_dev_reload(true, 2)
        .run_on_load(&domain, &mut host, |env| 0_i64.encode(env), |_, _| true)
        .expect("commit");

    let mut owner = RegionOwner::with_capacity(512, 64);
    let resource = make_probe_a(&domain, &mut host, &mut owner);
    domain.rebind_dev_resource_layout::<ProbeA>(ProbeA::LAYOUT_HASH ^ 0xFF, 3);

    // The resource records the generation the registry committed: the last one set.
    let (old, _) =
        owner
            .with_bif_ctx(|ctx| {
                let arg = BifVal::from_raw_unchecked_call(resource);
                let mut old = 0;
                let ret =
                    run_core_nif(ctx, &domain, Some(&mut host), &[arg], |env, args| {
                        match args[0].decode::<ResourceArc<ProbeA>>() {
                            Err(Error::RaiseTerm(error)) => {
                                let (_, _, stored, _): (Atom, Atom, u32, u32) =
                                    error.encode(env).decode()?;
                                old = stored;
                                Ok(0_i64.encode(env))
                            }
                            _ => panic!("a rebound layout must quarantine the old handle"),
                        }
                    });
                assert!(!ret.is_err());
                old
            })
            .expect("with_bif_ctx");
    assert_eq!(old, 2);
}

/// Refuses to reborrow once `REFUSE_REBORROW` is set.
static REFUSE_REBORROW: AtomicBool = AtomicBool::new(false);

struct Refusing;

impl Resource for Refusing {
    const IMPLEMENTS_DOWN: bool = true;

    fn down<'a>(&'a self, _env: Env<'a>, _pid: LocalPid, _monitor: Monitor) {}

    fn dev_reborrow_verified<'a>(
        any: &'a (dyn Any + Send + Sync),
        _stored: &ResourceLayoutMeta,
    ) -> Option<&'a Self> {
        if REFUSE_REBORROW.load(Ordering::SeqCst) {
            None
        } else {
            any.downcast_ref::<Self>()
        }
    }
}

#[test]
fn a_down_callback_the_typed_adapter_refuses_is_reported_skipped_not_run() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<Refusing>();
    let target_raw = RawWord::pid(51, 0);
    let target = domain.register_live_pid(target_raw);
    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);

    let mut keep = None;
    owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[], |env, _| {
                let arc = ResourceArc::new(Refusing);
                env.monitor(&arc, &target).expect("monitor");
                keep = Some(arc);
                Ok(0_i64.encode(env))
            });
            assert!(!ret.is_err());
        })
        .expect("with_bif_ctx");

    REFUSE_REBORROW.store(true, Ordering::SeqCst);
    domain.notify_process_exit(target_raw);
    let report = domain.drain_callbacks();
    REFUSE_REBORROW.store(false, Ordering::SeqCst);

    assert_eq!(report.down_callbacks_ran, 0);
    assert_eq!(report.down_callbacks_skipped, 1);
    assert_eq!(report.panicked_callbacks, 0);
    drop(keep);
}

/// A resource that takes no `down` callback.
struct Plain;
impl Resource for Plain {}

/// A resource that takes one, to mint a monitor for the plain one to refuse.
struct Watching;
impl Resource for Watching {
    const IMPLEMENTS_DOWN: bool = true;
}

#[test]
fn monitoring_a_resource_without_down_returns_before_the_context_check() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<Plain>();
    domain.register_resource_type::<Watching>();
    let target_raw = RawWord::pid(52, 0);
    let target = domain.register_live_pid(target_raw);
    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);

    owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[], |env, _| {
                let plain = ResourceArc::new(Plain);
                let watching = ResourceArc::new(Watching);
                let monitor = env.monitor(&watching, &target).expect("monitor");

                // On a scheduler thread outside a resource callback, `None` is a
                // context error for a `down` resource, but a plain one has no
                // callback to guard.
                assert!(plain.monitor(None, &target).is_none());
                assert!(!plain.demonitor(None, &monitor));
                Ok(0_i64.encode(env))
            });
            assert!(
                !ret.is_err(),
                "no context assertion for a resource without down"
            );
        })
        .expect("with_bif_ctx");
}
