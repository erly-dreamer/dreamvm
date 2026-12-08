//! Direct `CoreBifRegistration` entries for `persistent_term:*` backed by
//! `CoreBifMeta::persistent_terms` (`CorePersistentTermTable`). Lookups return the
//! stored literal itself; a caller whose literal snapshot does not yet resolve it
//! adopts a covering one when the BIF's heap scope ends. An environment without a
//! table, which only a test harness builds, raises `error(notsup)`.

use dreamvm_core_heap::persistent_term::PersistentPutNewResult;
use dreamvm_core_word::{ATOM_FALSE, ATOM_OK, ATOM_TRUE, RawWord};

use crate::registry::{CoreBifEnv, CoreBifRegistration};
use crate::yielding::{ExcClass, raise_cold_raw};
use crate::{BIF_RAW, BifErr, BifRet, BifVal};

/// `error(notsup)`: the environment has no `persistent_term` table.
fn notsup<'call>(env: &CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
    raise_cold_raw(
        ExcClass::Error,
        RawWord::atom(env.meta.atoms.intern("notsup")),
    )
}

fn cbif_pt_get_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let Some(table) = env.meta.persistent_terms else {
        return notsup(env);
    };
    match table.get_all(&mut env.ctx.heap) {
        Ok(list) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list)),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

fn cbif_pt_get_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(table) = env.meta.persistent_terms else {
        return notsup(env);
    };
    match table.get(&mut env.ctx.heap, env.meta.atoms, key.raw(BIF_RAW)) {
        Some(v) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, v)),
        None => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_pt_get_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key, default] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(table) = env.meta.persistent_terms else {
        return notsup(env);
    };
    match table.get(&mut env.ctx.heap, env.meta.atoms, key.raw(BIF_RAW)) {
        Some(v) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, v)),
        None => BifRet::ok(*default),
    }
}

fn cbif_pt_put_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key, val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(table) = env.meta.persistent_terms else {
        return notsup(env);
    };
    match table.put(
        &mut env.ctx.heap,
        env.meta.atoms,
        key.raw(BIF_RAW),
        val.raw(BIF_RAW),
    ) {
        Ok(ok_w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, ok_w)),
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_pt_put_new_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key, val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(table) = env.meta.persistent_terms else {
        return notsup(env);
    };
    match table.put_new(
        &mut env.ctx.heap,
        env.meta.atoms,
        key.raw(BIF_RAW),
        val.raw(BIF_RAW),
    ) {
        Ok(PersistentPutNewResult::Ok) => BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord::atom(ATOM_OK),
        )),
        Ok(PersistentPutNewResult::Conflict) | Err(_) => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_pt_erase_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(table) = env.meta.persistent_terms else {
        return notsup(env);
    };
    let erased = table.erase(&mut env.ctx.heap, env.meta.atoms, key.raw(BIF_RAW));
    let atom = if erased { ATOM_TRUE } else { ATOM_FALSE };
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        RawWord::atom(atom),
    ))
}

fn cbif_pt_info_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let Some(table) = env.meta.persistent_terms else {
        return notsup(env);
    };
    match table.info_map(&mut env.ctx.heap, env.meta.atoms) {
        Ok(map_w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, map_w)),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

macro_rules! submit_core_pt {
    ($name:literal, $arity:literal, $cost:literal, $fn_ident:ident) => {
        inventory::submit! {
            CoreBifRegistration {
                module: "persistent_term",
                function: $name,
                arity: $arity,
                base_cost: $cost,
                capability: None,
                is_public: true,
                wants_process: false,
                func: $fn_ident,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($fn_ident)),
                reentrant: None,
            }
        }
    };
}

submit_core_pt!("get", 0, 2, cbif_pt_get_0);
submit_core_pt!("get", 1, 1, cbif_pt_get_1);
submit_core_pt!("get", 2, 1, cbif_pt_get_2);
submit_core_pt!("put", 2, 2, cbif_pt_put_2);
submit_core_pt!("put_new", 2, 2, cbif_pt_put_new_2);
submit_core_pt!("erase", 1, 2, cbif_pt_erase_1);
submit_core_pt!("info", 0, 1, cbif_pt_info_0);

/// Link anchor retaining all `persistent_term` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_pt_get_0 as *const (),
        cbif_pt_get_1 as *const (),
        cbif_pt_get_2 as *const (),
        cbif_pt_put_2 as *const (),
        cbif_pt_put_new_2 as *const (),
        cbif_pt_erase_1 as *const (),
        cbif_pt_info_0 as *const (),
    ];
    core::hint::black_box(fns).len()
}

#[cfg(test)]
mod tests {
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::AtomTable;

    use super::*;
    use crate::RegionOwnerBifExt as _;
    use crate::yielding::{BifColdOutcome, take_pending_cold_outcome};

    #[test]
    fn without_a_vm_table_lookups_raise_notsup() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let key = env.ctx.brand_raw(RawWord::atom(ATOM_OK));
                assert!(cbif_pt_get_1(&mut env, &[key]).is_cold_outcome());
                let notsup = RawWord::atom(atoms.intern("notsup"));
                assert!(matches!(
                    take_pending_cold_outcome().as_deref(),
                    Some(BifColdOutcome::Exception {
                        class: ExcClass::Error,
                        reason_raw,
                        is_nif_error: false,
                    }) if *reason_raw == notsup
                ));
            })
            .unwrap();
    }
}
