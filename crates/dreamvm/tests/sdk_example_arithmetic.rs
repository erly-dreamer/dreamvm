//! The crate-level `sum_pair` BIF example answers operands whose sum leaves
//! the `i64` range with a typed BIF error instead of overflowing.
#![cfg(feature = "beam-core")]

use dreamvm::__private::core_bif::{
    CoreBifEnv, RegionOwnerBifExt as _, SandboxSurface, TRUSTED_BIF_VISIBILITY_MASK,
};
use dreamvm::__private::core_heap::cold_resources::SharedColdResourceTable;
use dreamvm::__private::core_heap::ets::EtsRegistry;
use dreamvm::__private::core_heap::region::RegionOwner;
use dreamvm::__private::core_word::{AtomTable, RawWord};
use dreamvm::bif::{BifEnv, BifEnvDecode, BifErr, BifRet, BifVal, bif};

/// Mirrors the example in the `dreamvm::bif` module documentation.
#[bif(module = "native_example_arithmetic", arity = 1)]
fn sum_pair<'ctx, 'call, 'vm>(
    env: &mut BifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Ok((_label, (a, b))) = env.decode::<(String, (i64, i64))>(args[0]) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(sum) = a.checked_add(b) else {
        return BifRet::err(BifErr::BadArith);
    };
    match env.encode(&sum) {
        Ok(sum) => BifRet::ok(sum),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

/// Runs `sum_pair({"sum", {a, b}})`; `Ok` carries whether the reply is the small integer `want`.
fn call_sum_pair(a: i64, b: i64, want: i64) -> Result<bool, u8> {
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let resources = SharedColdResourceTable::new();
    let mut owner = RegionOwner::with_capacity(1 << 12, 64);
    let (outcome, _overflow) = owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv {
                ctx,
                self_pid: RawWord::nil(),
                atoms: &atoms,
                ets: &ets,
                resources: &resources,
                persistent_terms: None,
                regex_cache: None,
                schedulers: 1,
                sandbox_surface: SandboxSurface::TrustedNode,
                bif_visibility: &TRUSTED_BIF_VISIBILITY_MASK,
                bad_culprit: RawWord::nil(),
            };
            let arg = env
                .encode(&("sum".to_owned(), (a, b)))
                .expect("encode operands");
            let ret = sum_pair(&mut env, &[arg]);
            match ret.err_code() {
                Some(code) => Err(code),
                None => {
                    Ok(ret == BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::small(want))))
                }
            }
        })
        .expect("with_bif_ctx");
    outcome
}

#[test]
fn sum_pair_adds_in_range_operands() {
    assert_eq!(call_sum_pair(20, 22, 42), Ok(true));
    assert_eq!(call_sum_pair(-5, 2, -3), Ok(true));
}

#[test]
fn sum_pair_reports_overflow_as_badarith() {
    let badarith = BifErr::BadArith as u8;
    assert_eq!(call_sum_pair(i64::MAX, 1, 0), Err(badarith));
    assert_eq!(call_sum_pair(i64::MIN, -1, 0), Err(badarith));
}
