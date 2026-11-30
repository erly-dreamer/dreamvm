//! Direct `CoreBifRegistration` entries for `persistent_term:*` backed by
//! `CoreBifEnv::persistent_terms` (`CorePersistentTermTable`). Lookups return the
//! stored literal itself; a caller whose literal snapshot does not yet resolve it
//! adopts a covering one when the BIF's heap scope ends. Without a VM table the
//! functions decline to their `persistent_term.beam` definitions.

use dreamvm_core_heap::persistent_term::PersistentPutNewResult;
use dreamvm_core_word::{ATOM_FALSE, ATOM_OK, ATOM_TRUE, RawWord};

use crate::registry::{CoreBifEnv, CoreBifRegistration};
use crate::yielding::decline_call;
use crate::{BifErr, BifRet, BifVal};

fn cbif_pt_get_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let Some(table) = env.persistent_terms else {
        return decline_call();
    };
    match table.get_all(&mut env.ctx.heap) {
        Ok(list) => BifRet::ok(BifVal::from_raw_unchecked_call(list)),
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
    let Some(table) = env.persistent_terms else {
        return decline_call();
    };
    match table.get(&mut env.ctx.heap, env.atoms, key.raw()) {
        Some(v) => BifRet::ok(BifVal::from_raw_unchecked_call(v)),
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
    let Some(table) = env.persistent_terms else {
        return decline_call();
    };
    match table.get(&mut env.ctx.heap, env.atoms, key.raw()) {
        Some(v) => BifRet::ok(BifVal::from_raw_unchecked_call(v)),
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
    let Some(table) = env.persistent_terms else {
        return decline_call();
    };
    match table.put(&mut env.ctx.heap, env.atoms, key.raw(), val.raw()) {
        Ok(ok_w) => BifRet::ok(BifVal::from_raw_unchecked_call(ok_w)),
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
    let Some(table) = env.persistent_terms else {
        return decline_call();
    };
    match table.put_new(&mut env.ctx.heap, env.atoms, key.raw(), val.raw()) {
        Ok(PersistentPutNewResult::Ok) => {
            BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK)))
        }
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
    let Some(table) = env.persistent_terms else {
        return decline_call();
    };
    let erased = table.erase(&mut env.ctx.heap, env.atoms, key.raw());
    let atom = if erased { ATOM_TRUE } else { ATOM_FALSE };
    BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(atom)))
}

fn cbif_pt_info_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let Some(table) = env.persistent_terms else {
        return decline_call();
    };
    match table.info_map(&mut env.ctx.heap, env.atoms) {
        Ok(map_w) => BifRet::ok(BifVal::from_raw_unchecked_call(map_w)),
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
    fn without_a_vm_table_lookups_decline_to_the_beam_definition() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let key = env.ctx.brand_raw(RawWord::atom(ATOM_OK));
                assert!(cbif_pt_get_1(&mut env, &[key]).is_cold_outcome());
                assert!(matches!(
                    take_pending_cold_outcome().as_deref(),
                    Some(BifColdOutcome::NotHandled)
                ));
            })
            .unwrap();
    }
}
