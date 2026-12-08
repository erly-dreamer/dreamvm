//! Tests for `dreamvm dev` `ResourceArc<T>` `LAYOUT_HASH` survival vs
//! `{stale_dev_resource, TypeName, OldGen, NewGen}` quarantine (`ADR 0066`).

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::{Arc, Mutex};

use dreamvm_core_bif::{BIF_RAW, BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::RawWord;
use rustler::core_rustler::runtime::{
    CoreModuleNifLoader, CoreResourceDomain, SimpleCoreProcessHost, run_core_nif,
    run_core_nif_with_exception,
};
use rustler::core_rustler::{Atom, Encoder, Resource, ResourceArc};

pub struct DevBucketRes {
    pub count: Mutex<i64>,
}

#[rustler::resource_impl(register = false)]
impl Resource for DevBucketRes {}

#[test]
fn resource_arc_survives_unchanged_layout_hash_and_raises_stale_dev_resource_on_layout_change() {
    assert_ne!(
        DevBucketRes::LAYOUT_HASH,
        0,
        "#[rustler::resource_impl] must compute a non-zero compile-time LAYOUT_HASH"
    );

    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let caller_raw = RawWord::pid(40, 0);
    let mut host = SimpleCoreProcessHost::new(Arc::clone(&domain), Some(caller_raw), 4_000);

    // 1. Load Generation 1 (`dylib_gen = 1`).
    let gen1 = CoreModuleNifLoader::new("Elixir.DevBucketNif")
        .with_dev_reload(true, 1)
        .with_resource_type::<DevBucketRes>()
        .run_on_load(&domain, &mut host, |env| 0i64.encode(env), |_, _| true)
        .expect("commit gen 1");
    assert_eq!(gen1, 1);

    let mut owner = RegionOwner::with_capacity(512, 64);
    let (res_term_raw, _) = owner
        .with_bif_ctx(|ctx| {
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[], |env, _| {
                let arc = ResourceArc::new(DevBucketRes {
                    count: Mutex::new(10),
                });
                Ok(arc.encode(env))
            });
            ret.into_result()
                .expect("encode gen 1 resource")
                .raw(dreamvm_core_bif::BIF_RAW)
        })
        .expect("alloc gen 1 resource");

    // 2. Reload Generation 2 (`dylib_gen = 2`) with UNCHANGED `LAYOUT_HASH`!
    let gen2 = CoreModuleNifLoader::new("Elixir.DevBucketNif")
        .with_dev_reload(true, 2)
        .with_resource_type::<DevBucketRes>()
        .run_on_load(&domain, &mut host, |env| 0i64.encode(env), |_, _| true)
        .expect("commit gen 2");
    assert_eq!(gen2, 2);

    let (gen2_sum, _) = owner
        .with_bif_ctx(|ctx| {
            let arg = BifVal::from_raw_unchecked_call(BIF_RAW, res_term_raw);
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[arg], |env, args| {
                let arc: ResourceArc<DevBucketRes> = args[0].decode()?;
                let mut g = arc.count.lock().unwrap();
                *g += 32;
                Ok((*g).encode(env))
            });
            ret.into_result()
                .expect("ResourceArc survives unchanged LAYOUT_HASH")
                .raw(dreamvm_core_bif::BIF_RAW)
                .as_small()
                .unwrap()
        })
        .expect("call gen 2");
    assert_eq!(gen2_sum, 42);

    // 3. Reload Generation 3 (`dylib_gen = 3`) with a CHANGED `LAYOUT_HASH`!
    domain.rebind_dev_resource_layout::<DevBucketRes>(DevBucketRes::LAYOUT_HASH ^ 0xDEAD_BEEF, 3);

    let mut raised = None;
    let (was_err, _) = owner
        .with_bif_ctx(|ctx| {
            let arg = BifVal::from_raw_unchecked_call(BIF_RAW, res_term_raw);
            let ret = run_core_nif_with_exception(
                ctx,
                &domain,
                Some(&mut host),
                &[arg],
                &mut raised,
                |env, args| {
                    let arc: ResourceArc<DevBucketRes> = args[0].decode()?;
                    let val = *arc.count.lock().unwrap();
                    Ok(val.encode(env))
                },
            );
            ret.is_err()
        })
        .expect("call gen 3 with stale handle");
    assert!(
        was_err,
        "changed LAYOUT_HASH must reject decoding old ResourceArc"
    );
    let raised_raw =
        raised.expect("must raise structured {stale_dev_resource, Type, OldGen, NewGen}");

    // Decode the raised 4-tuple `{stale_dev_resource, TypeNameAtom, 1, 3}`!
    let (decoded_tuple, _) = owner
        .with_bif_ctx(|ctx| {
            let arg = BifVal::from_raw_unchecked_call(BIF_RAW, raised_raw);
            let ret = run_core_nif(ctx, &domain, Some(&mut host), &[arg], |env, args| {
                let (tag, ty_name, old_g, new_g): (Atom, Atom, u32, u32) = args[0].decode()?;
                assert_eq!(tag, Atom::from_str(env, "stale_dev_resource")?);
                assert_eq!(ty_name, Atom::from_str(env, DevBucketRes::TYPE_NAME)?);
                Ok((old_g, new_g).encode(env))
            });
            let ok_raw = ret
                .into_result()
                .expect("decode raised tuple")
                .raw(dreamvm_core_bif::BIF_RAW);
            let arg2 = BifVal::from_raw_unchecked_call(BIF_RAW, ok_raw);
            let mut pair = (0u32, 0u32);
            let _ = run_core_nif(ctx, &domain, None, &[arg2], |env, args| {
                pair = args[0].decode()?;
                Ok(0i64.encode(env))
            });
            pair
        })
        .expect("inspect raised tuple");
    assert_eq!(decoded_tuple, (1, 3));
}
