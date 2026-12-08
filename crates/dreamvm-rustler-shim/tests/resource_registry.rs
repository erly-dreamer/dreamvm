//! Resource type registry, reload generations, down accounting and monitor
//! short-circuits of the Rustler shim.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dreamvm_core_bif::{BIF_RAW, BifVal, RegionOwnerBifExt};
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
            .raw(dreamvm_core_bif::BIF_RAW)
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
            let arg = BifVal::from_raw_unchecked_call(BIF_RAW, resource);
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
                let arg = BifVal::from_raw_unchecked_call(BIF_RAW, resource);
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

/// Run `body` as one NIF call with a live `target` pid to monitor, and return whether
/// the call succeeded.
fn in_nif(body: impl for<'a> FnOnce(Env<'a>, &LocalPid)) {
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
                body(env, &target);
                Ok(0_i64.encode(env))
            });
            assert!(
                !ret.is_err(),
                "no context assertion for a resource without down"
            );
        })
        .expect("with_bif_ctx");
}

#[test]
fn monitoring_a_resource_without_down_returns_before_the_context_check() {
    in_nif(|_, target| {
        let plain = ResourceArc::new(Plain);
        // On a scheduler thread outside a resource callback, `None` is a context
        // error for a `down` resource, but a plain one has no callback to guard.
        assert!(plain.monitor(None, target).is_none());
    });
}

#[test]
fn demonitoring_through_a_resource_without_down_returns_before_the_context_check() {
    in_nif(|env, target| {
        // A monitor minted by a resource that has a `down` callback.
        let watching = ResourceArc::new(Watching);
        let monitor = env.monitor(&watching, target).expect("monitor");

        let plain = ResourceArc::new(Plain);
        assert!(!plain.demonitor(None, &monitor));
    });
}

// ----------------------------------------------------------------------------
// Resource types are named within their module
// ----------------------------------------------------------------------------

/// Load `module` at reload generation `gen` with the types `stage` opens.
fn load(
    domain: &Arc<CoreResourceDomain>,
    host: &mut SimpleCoreProcessHost,
    module: &str,
    dylib_gen: u32,
    stage: impl FnOnce(CoreModuleNifLoader) -> CoreModuleNifLoader,
) {
    stage(CoreModuleNifLoader::new(module).with_dev_reload(true, dylib_gen))
        .run_on_load(domain, host, |env| 0_i64.encode(env), |_, _| true)
        .expect("the load commits");
}

/// Whether `resource` still decodes as a `T` handle.
fn handle_is_live<T: Resource>(
    domain: &Arc<CoreResourceDomain>,
    host: &mut SimpleCoreProcessHost,
    owner: &mut RegionOwner,
    resource: RawWord,
) -> bool {
    owner
        .with_bif_ctx(|ctx| {
            let arg = BifVal::from_raw_unchecked_call(BIF_RAW, resource);
            let mut live = false;
            let ret = run_core_nif(ctx, domain, Some(host), &[arg], |env, args| {
                live = args[0].decode::<ResourceArc<T>>().is_ok();
                Ok(0_i64.encode(env))
            });
            assert!(!ret.is_err());
            live
        })
        .expect("with_bif_ctx")
        .0
}

fn make_probe_twin(
    domain: &Arc<CoreResourceDomain>,
    host: &mut SimpleCoreProcessHost,
    owner: &mut RegionOwner,
) -> RawWord {
    owner
        .with_bif_ctx(|ctx| {
            run_core_nif(ctx, domain, Some(host), &[], |env, _| {
                Ok(ResourceArc::new(ProbeTwin {}).encode(env))
            })
            .into_result()
            .expect("resource made")
            .raw(dreamvm_core_bif::BIF_RAW)
        })
        .expect("with_bif_ctx")
        .0
}

#[test]
fn a_reload_retires_only_its_own_modules_resource_types() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);
    // Two modules open resource types of one logical name.
    load(&domain, &mut host, "Elixir.OwnerA", 1, |l| {
        l.with_resource_type::<ProbeA>()
    });
    load(&domain, &mut host, "Elixir.OwnerB", 1, |l| {
        l.with_resource_type::<ProbeTwin>()
    });
    let from_a = make_probe_a(&domain, &mut host, &mut owner);
    let from_b = make_probe_twin(&domain, &mut host, &mut owner);

    // Module B reloads. Module A's handle stays live, and A still makes new ones.
    load(&domain, &mut host, "Elixir.OwnerB", 2, |l| {
        l.with_resource_type::<ProbeTwin>()
    });
    assert!(handle_is_live::<ProbeA>(
        &domain, &mut host, &mut owner, from_a
    ));
    assert!(domain.is_resource_type_registered::<ProbeA>());
    let _ = make_probe_a(&domain, &mut host, &mut owner);

    // Module A reloads with a changed layout: its own old handle is retired, and
    // module B's is not.
    load(&domain, &mut host, "Elixir.OwnerA", 2, |l| {
        l.with_resource_type::<ProbeB>()
    });
    assert!(!handle_is_live::<ProbeA>(
        &domain, &mut host, &mut owner, from_a
    ));
    assert!(handle_is_live::<ProbeTwin>(
        &domain, &mut host, &mut owner, from_b
    ));
}

/// OTP commits every type a load creates, and stock Rustler keeps a handle per Rust
/// type, so two Rust types opened under one name in one load are both committed.
#[test]
fn distinct_rust_types_opened_under_one_name_in_one_load_are_both_committed() {
    for reversed in [false, true] {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let mut host = new_host(&domain);
        let mut owner = RegionOwner::with_capacity(512, 64);
        load(&domain, &mut host, "Elixir.OpensTwice", 1, |l| {
            if reversed {
                l.with_resource_type::<ProbeB>()
                    .with_resource_type::<ProbeA>()
            } else {
                l.with_resource_type::<ProbeA>()
                    .with_resource_type::<ProbeB>()
            }
        });
        assert!(domain.is_resource_type_registered::<ProbeA>());
        assert!(domain.is_resource_type_registered::<ProbeB>());
        let from_a = make_probe_a(&domain, &mut host, &mut owner);
        assert!(handle_is_live::<ProbeA>(
            &domain, &mut host, &mut owner, from_a
        ));
    }
}

/// Two modules that register one shared Rust type each keep a registration: a
/// reload retires only the reloading module's handles.
#[test]
fn two_modules_sharing_a_rust_type_stay_isolated_across_a_reload() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);
    load(&domain, &mut host, "Elixir.SharesA", 1, |l| {
        l.with_resource_type::<ProbeA>()
    });
    let from_a = make_probe_a(&domain, &mut host, &mut owner);
    // The second module's load does not take over the first module's registration.
    load(&domain, &mut host, "Elixir.SharesB", 1, |l| {
        l.with_resource_type::<ProbeA>()
    });
    assert!(handle_is_live::<ProbeA>(
        &domain, &mut host, &mut owner, from_a
    ));
    // An allocation names only its Rust type, so it is made under the later module.
    let from_b = make_probe_a(&domain, &mut host, &mut owner);
    assert!(handle_is_live::<ProbeA>(
        &domain, &mut host, &mut owner, from_b
    ));

    // The later module reloads with a changed layout: its handle is retired, the
    // first module's is not, and the type stays registered for it.
    load(&domain, &mut host, "Elixir.SharesB", 2, |l| {
        l.with_resource_type::<ProbeB>()
    });
    assert!(!handle_is_live::<ProbeA>(
        &domain, &mut host, &mut owner, from_b
    ));
    assert!(handle_is_live::<ProbeA>(
        &domain, &mut host, &mut owner, from_a
    ));
    assert!(domain.is_resource_type_registered::<ProbeA>());
    let _ = make_probe_a(&domain, &mut host, &mut owner);
}

/// A module that reloads to a layout-compatible replacement type keeps its live
/// handles, even while another module still registers the original Rust type.
#[test]
fn a_compatible_reload_keeps_handles_while_another_module_holds_the_original_type() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);
    load(&domain, &mut host, "Elixir.HoldsOriginal", 1, |l| {
        l.with_resource_type::<ProbeA>()
    });
    load(&domain, &mut host, "Elixir.Reloads", 1, |l| {
        l.with_resource_type::<ProbeA>()
    });
    // Made under the later module, `Elixir.Reloads`.
    let from_reloading = make_probe_a(&domain, &mut host, &mut owner);

    load(&domain, &mut host, "Elixir.Reloads", 2, |l| {
        l.with_resource_type::<ProbeTwin>()
    });
    // Read as the type the other module still holds.
    assert!(handle_is_live::<ProbeA>(
        &domain,
        &mut host,
        &mut owner,
        from_reloading
    ));
}

/// Two prior rows of one name and generation: a reload carries over from the one
/// its type is layout-compatible with, whatever order the registry holds them in.
#[test]
fn a_reload_carries_over_from_the_compatible_one_of_two_same_named_rows() {
    for _ in 0..32 {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let mut host = new_host(&domain);
        let mut owner = RegionOwner::with_capacity(512, 64);
        load(&domain, &mut host, "Elixir.OpensTwice", 1, |l| {
            l.with_resource_type::<ProbeA>()
                .with_resource_type::<ProbeB>()
        });
        let from_a = make_probe_a(&domain, &mut host, &mut owner);

        load(&domain, &mut host, "Elixir.OpensTwice", 2, |l| {
            l.with_resource_type::<ProbeTwin>()
        });
        assert!(handle_is_live::<ProbeA>(
            &domain, &mut host, &mut owner, from_a
        ));
    }
}

// ----------------------------------------------------------------------------
// One selected registration serves an allocation
// ----------------------------------------------------------------------------

/// Two types of one name and hash with the same size and different alignment.
struct Packed {
    _bytes: [u8; 16],
}
#[repr(align(16))]
struct Aligned {
    _bytes: [u8; 16],
}

impl Resource for Packed {
    const TYPE_NAME: &'static str = "registry.shape";
    const LAYOUT_HASH: u64 = 7;
}
impl Resource for Aligned {
    const TYPE_NAME: &'static str = "registry.shape";
    const LAYOUT_HASH: u64 = 7;
}

#[test]
fn a_symbolic_type_lookup_needs_the_registered_alignment_not_only_the_size() {
    assert_eq!(size_of::<Packed>(), size_of::<Aligned>());
    assert_ne!(align_of::<Packed>(), align_of::<Aligned>());

    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.reload_dev_resource_type::<Packed>(1);
    assert!(!domain.is_resource_type_registered::<Aligned>());

    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);
    let mut raised = None;
    owner
        .with_bif_ctx(|ctx| {
            let aligned = run_core_nif_with_exception(
                ctx,
                &domain,
                Some(&mut host),
                &[],
                &mut raised,
                |env, _| Ok(ResourceArc::new(Aligned { _bytes: [0; 16] }).encode(env)),
            );
            assert!(
                aligned.is_err(),
                "a type of another alignment is not the registered one"
            );
        })
        .expect("with_bif_ctx");
}

/// Two types of one name, with no layout hash.
struct ZeroHashA;
struct ZeroHashB;
impl Resource for ZeroHashA {
    const TYPE_NAME: &'static str = "registry.zero";
}
impl Resource for ZeroHashB {
    const TYPE_NAME: &'static str = "registry.zero";
}

#[test]
fn a_resource_records_the_generation_of_the_row_it_was_allocated_under_whatever_its_hash() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.reload_dev_resource_type::<ZeroHashA>(2);
    let mut host = new_host(&domain);
    let mut owner = RegionOwner::with_capacity(512, 64);
    let resource = owner
        .with_bif_ctx(|ctx| {
            run_core_nif(ctx, &domain, Some(&mut host), &[], |env, _| {
                Ok(ResourceArc::new(ZeroHashA).encode(env))
            })
            .into_result()
            .expect("resource made")
            .raw(dreamvm_core_bif::BIF_RAW)
        })
        .expect("with_bif_ctx")
        .0;

    // Read as the other type of its name, the handle reports the generation it was
    // stamped with: the committed one, not zero for lack of a layout hash.
    let (stored, _) =
        owner
            .with_bif_ctx(|ctx| {
                let arg = BifVal::from_raw_unchecked_call(BIF_RAW, resource);
                let mut stored = u32::MAX;
                let ret =
                    run_core_nif(ctx, &domain, Some(&mut host), &[arg], |env, args| {
                        match args[0].decode::<ResourceArc<ZeroHashB>>() {
                            Err(Error::RaiseTerm(error)) => {
                                let (_, _, old, _): (Atom, Atom, u32, u32) =
                                    error.encode(env).decode()?;
                                stored = old;
                                Ok(0_i64.encode(env))
                            }
                            _ => panic!("a handle of another generation's type must be stale"),
                        }
                    });
                assert!(!ret.is_err());
                stored
            })
            .expect("with_bif_ctx");
    assert_eq!(stored, 2);
}
