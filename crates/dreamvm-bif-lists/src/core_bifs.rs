//! Direct zero-alloc Micro-Core `CoreBifRegistration` entries for `lists:keymember/3`,
//! `lists:keysearch/3`, `lists:subtract/2`, and `lists:seq/2,3`.

use dreamvm_core_bif::compat_v1_shim::decline_call;
use dreamvm_core_bif::registry::{
    CoreBifEnv, CoreBifRegistration, charge_reductions, lists_key_search,
};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_heap::ets_full::hash_term_exact;
use dreamvm_core_heap::term_cmp::term_eq_exact;
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, RawWord, SMALL_MAX, SMALL_MIN, SPACE_YOUNG, TAG_CONS, TAG_TUPLE,
};
use std::collections::HashMap;

/// Maximum `lists:seq/2,3` length handled by the zero-`Vec` native fast path.
/// Larger ranges (and invalid arguments) decline to `lists.beam` so huge
/// sequences stay preemptible and `erl_stdlib_errors` `error_info` matches OTP.
const SEQ_MAX_INLINE_LEN: usize = 65_536;

fn cbif_lists_keymember<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key, pos, list] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match lists_key_search(env, key.raw(), pos.raw(), list.raw()) {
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
    match lists_key_search(env, key.raw(), pos.raw(), list.raw()) {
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

/// Builds `[from, from + step, ...]` of length `count` directly into `young`
/// (or a single pre-reserved `overflow` span) with zero intermediate `Vec`s.
#[inline]
fn build_seq_inline<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    from: i64,
    step: i64,
    count: usize,
) -> BifRet<'call> {
    if count == 0 {
        return BifRet::ok(BifVal::nil());
    }
    let extra = u32::try_from(count >> 6).unwrap_or(u32::MAX);
    if extra > 0 {
        charge_reductions(1u32.saturating_add(extra));
    }
    let need = count * 2;
    let top = env.ctx.heap.young_top;
    if let Some(end) = top.checked_add(need)
        && let Some(dst) = env.ctx.heap.young.get_mut(top..end)
    {
        let mut val = from;
        for (i, cell) in dst.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            cell[0] = RawWord::small(val);
            cell[1] = if i + 1 < count {
                RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
            } else {
                RawWord::nil()
            };
            val = val.wrapping_add(step);
        }
        env.ctx.heap.young_top = end;
        return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
            TAG_CONS,
            SPACE_YOUNG,
            top,
        )));
    }

    let ov = env.ctx.heap.overflow_mut();
    let start = ov.words.len();
    ov.words.reserve(need);
    let mut val = from;
    for i in 0..count {
        ov.words.push(RawWord::small(val));
        ov.words.push(if i + 1 < count {
            RawWord::overflow_ref(TAG_CONS, start + (i + 1) * 2)
        } else {
            RawWord::nil()
        });
        val = val.wrapping_add(step);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::overflow_ref(
        TAG_CONS, start,
    )))
}

/// Native zero-`Vec` `lists:seq/2` fast path (`First - 1 =< Last`, small-int
/// range `<= 65_536`). Declines to `lists.beam` on invalid arguments, bignums,
/// or larger ranges so `erl_stdlib_errors` `error_info` matches OTP 29.
fn cbif_lists_seq_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [first_v, last_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(first), Some(last)) = (first_v.as_small(), last_v.as_small()) else {
        return decline_call();
    };
    let first128 = i128::from(first);
    let last128 = i128::from(last);
    if last128 < first128 - 1 {
        return decline_call();
    }
    let Ok(count) = usize::try_from(last128 - first128 + 1) else {
        return decline_call();
    };
    if count > SEQ_MAX_INLINE_LEN {
        return decline_call();
    }
    build_seq_inline(env, first, 1, count)
}

/// Native zero-`Vec` `lists:seq/3` fast path (OTP 29 `lists.erl` rules,
/// including `seq(Same, Same, 0) -> [Same]`). Declines to `lists.beam` on
/// invalid arguments, bignums, or ranges `> 65_536`.
fn cbif_lists_seq_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [first_v, last_v, inc_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(first), Some(last), Some(inc)) =
        (first_v.as_small(), last_v.as_small(), inc_v.as_small())
    else {
        return decline_call();
    };
    if inc == 0 {
        return if first == last {
            build_seq_inline(env, first, 0, 1)
        } else {
            decline_call()
        };
    }
    let first128 = i128::from(first);
    let last128 = i128::from(last);
    let inc128 = i128::from(inc);
    let valid = if inc128 > 0 {
        first128 - inc128 <= last128
    } else {
        first128 - inc128 >= last128
    };
    if !valid {
        return decline_call();
    }
    let n128 = (last128 - first128 + inc128) / inc128;
    let Ok(count) = usize::try_from(n128) else {
        return decline_call();
    };
    if count > SEQ_MAX_INLINE_LEN {
        return decline_call();
    }
    if count > 0 {
        let last_elem = first128 + (n128 - 1) * inc128;
        if !(i128::from(SMALL_MIN)..=i128::from(SMALL_MAX)).contains(&last_elem) {
            return decline_call();
        }
    }
    build_seq_inline(env, first, inc, count)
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

inventory::submit! {
    CoreBifRegistration {
        module: "lists",
        function: "seq",
        arity: 2,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_lists_seq_2,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_seq_2"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "lists",
        function: "seq",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_lists_seq_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_seq_3"),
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
        cbif_lists_seq_2 as *const (),
        cbif_lists_seq_3 as *const (),
    ];
    core::hint::black_box(fns).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::compat_v1_shim::{BifColdOutcome, take_pending_cold_outcome};
    use dreamvm_core_bif::{CoreBifRegistry, RegionOwnerBifExt};
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_word::AtomTable;

    fn run_seq(
        args: &[RawWord],
        young_words: usize,
    ) -> Result<Vec<i64>, Option<Box<BifColdOutcome>>> {
        let mut owner = RegionOwner::with_capacity(young_words, 64);
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let func = if args.len() == 2 {
            cbif_lists_seq_2
        } else {
            cbif_lists_seq_3
        };
        let (res, overflow) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let branded: Vec<BifVal<'_>> = args
                    .iter()
                    .map(|&w| BifVal::from_raw_unchecked_call(w))
                    .collect();
                func(&mut env, &branded).into_result().map(|v| v.raw())
            })
            .expect("bif ctx");
        match res {
            Ok(mut root) => {
                if let Some(ov) = overflow {
                    let mut roots = [root];
                    owner.absorb_overflow(ov, 0, &mut roots);
                    root = roots[0];
                }
                let out = owner
                    .with_turn_read(root, |read, mut cur| {
                        let mut vals = Vec::new();
                        while !cur.raw().is_nil() {
                            let (h, t) = read.as_cons(cur).expect("cons");
                            vals.push(h.raw().as_small().expect("small"));
                            cur = t;
                        }
                        vals
                    })
                    .expect("turn read");
                Ok(out)
            }
            Err(_) => Err(take_pending_cold_outcome()),
        }
    }

    #[test]
    fn seq_2_and_3_match_otp_edge_cases() {
        assert!(CoreBifRegistry::declines_to_erlang("lists", "seq", 2));
        assert!(CoreBifRegistry::declines_to_erlang("lists", "seq", 3));

        assert_eq!(
            run_seq(&[RawWord::small(1), RawWord::small(5)], 64).unwrap(),
            vec![1, 2, 3, 4, 5]
        );
        assert_eq!(
            run_seq(&[RawWord::small(1), RawWord::small(0)], 64).unwrap(),
            Vec::<i64>::new()
        );
        assert_eq!(
            run_seq(
                &[RawWord::small(1), RawWord::small(20), RawWord::small(3)],
                64
            )
            .unwrap(),
            vec![1, 4, 7, 10, 13, 16, 19]
        );
        assert_eq!(
            run_seq(
                &[RawWord::small(10), RawWord::small(6), RawWord::small(4)],
                64
            )
            .unwrap(),
            Vec::<i64>::new()
        );
        assert_eq!(
            run_seq(
                &[RawWord::small(5), RawWord::small(1), RawWord::small(-2)],
                64
            )
            .unwrap(),
            vec![5, 3, 1]
        );
        assert_eq!(
            run_seq(
                &[RawWord::small(1), RawWord::small(1), RawWord::small(0)],
                64
            )
            .unwrap(),
            vec![1]
        );
        // Overflow path when young nursery is smaller than 2 * count.
        assert_eq!(
            run_seq(&[RawWord::small(1), RawWord::small(200)], 16).unwrap(),
            (1..=200).collect::<Vec<i64>>()
        );
        // Invalid ranges decline cleanly to lists.beam for erl_stdlib_errors.
        assert!(matches!(
            run_seq(&[RawWord::small(5), RawWord::small(1)], 64)
                .err()
                .flatten()
                .as_deref(),
            Some(BifColdOutcome::NotHandled)
        ));
        assert!(matches!(
            run_seq(
                &[RawWord::small(1), RawWord::small(2), RawWord::small(0)],
                64
            )
            .err()
            .flatten()
            .as_deref(),
            Some(BifColdOutcome::NotHandled)
        ));
        assert!(matches!(
            run_seq(&[RawWord::small(1), RawWord::small(100_000)], 64)
                .err()
                .flatten()
                .as_deref(),
            Some(BifColdOutcome::NotHandled)
        ));
    }
}
