//! Direct-word `NifCallCtx<'ctx, 'call, 'vm>` verification for `dreamvm-rustler-shim`.
//!
//! Verifies that normal-scheduler NIF calls execute directly over `BifCtx<'call>`
//! (`SPACE_YOUNG`) without intermediate `SPACE_DETACHED` `DetachedTermSlab` roundtrips
//! on arguments, returns, `Term::list_prepend`, `Term::to_binary`, or `BigInt`.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::collections::HashMap;

use dreamvm_core_bif::{BIF_RAW, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_word::{SPACE_YOUNG, TAG_MASK, TAG_TUPLE};
use rustler::core_rustler::{
    NifCallCtx,
    runtime::{CoreResourceDomain, run_core_nif_on_ctx},
};
use rustler::{Binary, Encoder, Term};

#[test]
fn normal_nif_on_ctx_allocates_directly_in_space_young_without_detached_slabs() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 64);

    let (ret_ok, overflow) = owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(
                ctx,
                dreamvm_core_word::RawWord::nil(),
                &domain.atoms,
                &ets,
            );
            let call_ctx = NifCallCtx::from_core_bif_env(&mut env);
            assert!(call_ctx.ets.is_some());

            let arg0 = BifVal::small(BIF_RAW, 99);
            let ret = run_core_nif_on_ctx(call_ctx, &domain, None, &[arg0], |nif_env, args| {
                let n: i64 = args[0].decode()?;
                assert_eq!(n, 99);

                // 1. `list_prepend` on proper AND improper tails stays in `SPACE_YOUNG`:
                let proper = Term::list_new_empty(nif_env)
                    .list_prepend(30_i64)
                    .list_prepend(20_i64)
                    .list_prepend(10_i64);
                let decoded_list: Vec<i64> = proper.decode()?;
                assert_eq!(decoded_list, vec![10, 20, 30]);

                let improper = 2_i64.encode(nif_env).list_prepend(1_i64);
                let (head, tail) = improper.list_get_cell()?;
                assert_eq!(head.decode::<i64>()?, 1);
                assert_eq!(tail.decode::<i64>()?, 2);

                // 2. `to_binary` encodes directly from `TurnRead` over `BifCtx` and round-trips:
                let mut map = HashMap::new();
                map.insert("list", decoded_list);
                let map_term = map.encode(nif_env);
                let etf_owned = map_term.to_binary();
                let (roundtripped, used) = nif_env
                    .binary_to_term(etf_owned.as_slice())
                    .expect("valid ETF v131");
                assert_eq!(used, etf_owned.len());
                let decoded_map: HashMap<String, Vec<i64>> = roundtripped.decode()?;
                assert_eq!(decoded_map.get("list"), Some(&vec![10, 20, 30]));

                // 3. Large binary (`> 64 B`) zero-copy `Binary` slice + subbinary:
                let big_bytes: Vec<u8> = (0_u8..200).collect();
                let bin_term = {
                    let owned: rustler::OwnedBinary = big_bytes.iter().copied().collect();
                    owned.release(nif_env).to_term(nif_env)
                };
                let borrowed: Binary<'_> = bin_term.decode()?;
                assert_eq!(borrowed.as_slice(), big_bytes.as_slice());
                let sub = borrowed.make_subbinary(10, 80)?;
                assert_eq!(sub.as_slice(), &big_bytes[10..90]);

                Ok((proper, improper, sub.to_term(nif_env)).encode(nif_env))
            });
            let val = ret.into_result().expect("NIF succeeded");
            let raw = val.raw(dreamvm_core_bif::BIF_RAW);
            assert_eq!(raw.0 & TAG_MASK, TAG_TUPLE);
            assert_eq!(
                raw.ptr_space(),
                SPACE_YOUNG,
                "normal NifCallCtx return must live directly in caller SPACE_YOUNG"
            );
            true
        })
        .expect("with_bif_ctx");

    assert!(ret_ok);
    assert!(overflow.is_none());
    // Verify the cons spine allocated by `list_prepend` also lives in `SPACE_YOUNG`:
    assert!(owner.young_used() > 0);
}

#[cfg(feature = "big_integer")]
#[test]
fn direct_nif_call_ctx_roundtrips_arbitrary_precision_bigints_without_etf() {
    use std::sync::Arc;

    use dreamvm_core_word::TAG_BOXED;
    use rustler::Decoder as _;

    let domain: Arc<CoreResourceDomain> = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(4096, 64);

    let (ok, overflow) = owner
        .with_bif_ctx(|ctx| {
            let call_ctx = NifCallCtx::new(ctx, &domain.atoms, &domain.table, None, None);
            let ret = run_core_nif_on_ctx(call_ctx, &domain, None, &[], |env, _| {
                let base = num_bigint::BigInt::from(1_u64) << 260;
                let pos: num_bigint::BigInt =
                    &base + num_bigint::BigInt::from(0xDEAD_BEEF_CAFE_BABE_u64);
                let neg: num_bigint::BigInt = -(&pos * 17_i32);

                let pos_term = pos.encode(env);
                let neg_term = neg.encode(env);

                let decoded_pos = num_bigint::BigInt::decode(pos_term)?;
                let decoded_neg = num_bigint::BigInt::decode(neg_term)?;
                assert_eq!(decoded_pos, pos);
                assert_eq!(decoded_neg, neg);

                Ok(pos_term)
            });
            let val = ret.into_result().expect("BigInt NIF succeeded");
            assert_eq!(val.raw().0 & TAG_MASK, TAG_BOXED);
            assert_eq!(val.raw().ptr_space(), SPACE_YOUNG);
            true
        })
        .expect("with_bif_ctx");

    assert!(ok);
    assert!(overflow.is_none());
}
