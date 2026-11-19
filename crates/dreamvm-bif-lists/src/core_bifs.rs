//! Direct zero-alloc Micro-Core `CoreBifRegistration` entries for `lists:keymember/3`,
//! `lists:keysearch/3`, and `lists:subtract/2`.

use dreamvm_bif_traits::core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_bif_traits::core_bif::{BifErr, BifRet, BifVal};
use dreamvm_bif_traits::core_heap::bigint::{is_integer_in_heap, read_bigint_limbs};
use dreamvm_bif_traits::core_heap::ets_full::hash_term_exact;
use dreamvm_bif_traits::core_heap::term_cmp::{term_eq_arith, term_eq_exact};
use dreamvm_bif_traits::core_word::{
    ATOM_FALSE, ATOM_TRUE, RawWord, SPACE_YOUNG, TAG_CONS, TAG_TUPLE,
};
use std::collections::HashMap;

enum PosKind {
    Valid(usize),
    HugePositive,
    Invalid,
}

fn parse_pos_arg(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> PosKind {
    if let Some(s) = w.as_small() {
        if s >= 1 {
            PosKind::Valid(s as usize)
        } else {
            PosKind::Invalid
        }
    } else if is_integer_in_heap(&env.ctx.heap, w) {
        let read = env.turn_read();
        if let Some((neg, _)) = read_bigint_limbs(&read, read.brand(w))
            && !neg
        {
            PosKind::HugePositive
        } else {
            PosKind::Invalid
        }
    } else {
        PosKind::Invalid
    }
}

fn search_tuple_list(
    env: &CoreBifEnv<'_, '_, '_>,
    key: RawWord,
    pos_w: RawWord,
    list_w: RawWord,
) -> Result<Option<RawWord>, BifErr> {
    let pos_kind = parse_pos_arg(env, pos_w);
    if matches!(pos_kind, PosKind::Invalid) {
        return Err(BifErr::BadArg);
    }
    let read = env.turn_read();
    let mut cur = list_w;
    while cur.tag() == TAG_CONS {
        let Some((h, t)) = read.as_cons(read.brand(cur)) else {
            return Err(BifErr::BadArg);
        };
        let item = h.raw();
        if let PosKind::Valid(pos_1based) = pos_kind
            && item.tag() == TAG_TUPLE
            && let Some(elem) = read.tuple_element_1based(h, pos_1based)
            && term_eq_arith(&read, elem.raw(), key)
        {
            return Ok(Some(item));
        }
        cur = t.raw();
    }
    if !cur.is_nil() {
        return Err(BifErr::BadArg);
    }
    Ok(None)
}

fn cbif_lists_keymember<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key, pos, list] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match search_tuple_list(env, key.raw(), pos.raw(), list.raw()) {
        Ok(Some(_)) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_TRUE))),
        Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE))),
        Err(e) => BifRet::err(e),
    }
}

fn cbif_lists_keysearch<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key, pos, list] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match search_tuple_list(env, key.raw(), pos.raw(), list.raw()) {
        Ok(Some(found)) => {
            let value_atom = RawWord::atom(env.atoms.intern("value"));
            let top = env.ctx.heap.young_top;
            let tup = if let Some(dst) = env.ctx.heap.young.get_mut(top..top + 3) {
                dst[0] = RawWord::tuple_header(2);
                dst[1] = value_atom;
                dst[2] = found;
                env.ctx.heap.young_top = top + 3;
                RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
            } else {
                env.ctx
                    .heap
                    .overflow_mut()
                    .alloc_tuple(&[value_atom, found])
            };
            BifRet::ok(BifVal::from_raw_unchecked_call(tup))
        }
        Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE))),
        Err(e) => BifRet::err(e),
    }
}

fn unpack_proper(env: &CoreBifEnv<'_, '_, '_>, mut cur: RawWord) -> Option<Vec<RawWord>> {
    let read = env.turn_read();
    let mut out = Vec::new();
    while cur.tag() == TAG_CONS {
        let (h, t) = read.as_cons(read.brand(cur))?;
        out.push(h.raw());
        cur = t.raw();
    }
    cur.is_nil().then_some(out)
}

fn cbif_lists_subtract<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lhs_v, rhs_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lhs) = unpack_proper(env, lhs_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(rhs) = unpack_proper(env, rhs_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if lhs.is_empty() || rhs.is_empty() {
        return BifRet::ok(*lhs_v);
    }

    let kept: Vec<RawWord> = {
        let read = env.turn_read();
        let mut counts: HashMap<u64, Vec<(RawWord, usize)>> = HashMap::new();
        for &r in &rhs {
            let h = hash_term_exact(&read, r);
            let bucket = counts.entry(h).or_default();
            if let Some(entry) = bucket.iter_mut().find(|(w, _)| term_eq_exact(&read, *w, r)) {
                entry.1 += 1;
            } else {
                bucket.push((r, 1));
            }
        }
        let mut out = Vec::with_capacity(lhs.len());
        for l in lhs {
            let h = hash_term_exact(&read, l);
            let mut removed = false;
            if let Some(bucket) = counts.get_mut(&h)
                && let Some(entry) = bucket
                    .iter_mut()
                    .find(|(w, rem)| *rem > 0 && term_eq_exact(&read, *w, l))
            {
                entry.1 -= 1;
                removed = true;
            }
            if !removed {
                out.push(l);
            }
        }
        out
    };

    let mut acc = RawWord::nil();
    for item in kept.into_iter().rev() {
        let top = env.ctx.heap.young_top;
        acc = if let Some(dst) = env.ctx.heap.young.get_mut(top..top + 2) {
            dst[0] = item;
            dst[1] = acc;
            env.ctx.heap.young_top = top + 2;
            RawWord::direct(TAG_CONS, SPACE_YOUNG, top)
        } else {
            env.ctx.heap.overflow_mut().alloc_cons(item, acc)
        };
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

inventory::submit! {
    CoreBifRegistration {
        module: "lists",
        function: "keymember",
        arity: 3,
        base_cost: 2,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_lists_keymember,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_keymember"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "lists",
        function: "keysearch",
        arity: 3,
        base_cost: 2,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_lists_keysearch,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_keysearch"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "lists",
        function: "subtract",
        arity: 2,
        base_cost: 4,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_lists_subtract,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_subtract"),
    }
}

/// Link anchor retaining `lists:*` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_lists_keymember as *const (),
        cbif_lists_keysearch as *const (),
        cbif_lists_subtract as *const (),
    ];
    core::hint::black_box(fns).len()
}
