//! Direct zero-alloc `CoreBifRegistration` entries for `lists:keymember/3`,
//! `lists:keysearch/3`, `lists:subtract/2`, `lists:reverse/1`, and `lists:seq/2,3`.

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration, lists_key_search};
use dreamvm_core_bif::yielding::decline_call;
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, RawWord, SMALL_MAX, SMALL_MIN, SPACE_YOUNG, TAG_CONS, TAG_TUPLE,
};

/// Maximum `lists:seq/2,3` length handled by the zero-`Vec` native fast path.
/// Larger ranges (and invalid arguments) decline to `lists.beam` so huge
/// sequences stay preemptible and `erl_stdlib_errors` `error_info` matches OTP.
const SEQ_MAX_INLINE_LEN: usize = 65_536;

/// Maximum `lists:reverse/1` length handled inline before declining to `lists.beam`
/// (which delegates to yielding `lists:reverse/2`, preserving cooperative preemption
/// and OTP `erl_stdlib_errors` `error_info` on improper lists).
const REVERSE_MAX_INLINE_LEN: usize = 16_384;

fn cbif_lists_keymember<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key, pos, list] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match lists_key_search(env, key.raw(BIF_RAW), pos.raw(BIF_RAW), list.raw(BIF_RAW)) {
        Ok(Some(_)) => BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord::atom(ATOM_TRUE),
        )),
        Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord::atom(ATOM_FALSE),
        )),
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
    match lists_key_search(env, key.raw(BIF_RAW), pos.raw(BIF_RAW), list.raw(BIF_RAW)) {
        Ok(Some(found)) => {
            let value_atom = RawWord::atom(env.meta.atoms.intern("value"));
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
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
        }
        Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord::atom(ATOM_FALSE),
        )),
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
        env.ctx.charge_work(extra);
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
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord::direct(TAG_CONS, SPACE_YOUNG, top),
        ));
    }

    if dreamvm_core_heap::quota::has_active_isolate_quota() {
        let need_bytes = need.saturating_mul(core::mem::size_of::<RawWord>());
        let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
            acct.check_total_bytes(need_bytes)
        })
        .unwrap_or(true);
        if !ok {
            return BifRet::err(BifErr::SystemLimit);
        }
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
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        RawWord::overflow_ref(TAG_CONS, start),
    ))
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

#[inline(always)]
fn is_cons_word(w: RawWord) -> bool {
    w.tag() == TAG_CONS || w.as_overflow_ref().is_some_and(|(t, _)| t == TAG_CONS)
}

/// Slice-batched `lists:reverse/1` fast path: reverses proper lists up to `16_384`
/// cells in 256-cell stack chunks, reserving `2 * N` words once on `young` per chunk
/// and writing contiguous `[elem, next_cons]` pairs in reverse slice order (`0` `Vec`s).
/// Declines to `lists.beam` on improper lists or `> 16_384` elements so `erl_stdlib_errors`
/// `error_info` and cooperative yielding match OTP 29.
fn cbif_lists_reverse_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [list_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let head_root = list_v.raw(BIF_RAW);
    if head_root.is_nil() {
        return BifRet::ok(BifVal::nil());
    }
    if !is_cons_word(head_root) {
        return decline_call();
    }

    const BATCH: usize = 256;
    let mut first_batch = [RawWord::nil(); BATCH];
    let mut first_len = 0usize;
    let mut total_len = 0usize;
    {
        let heap = &env.ctx.heap;
        let mut cur = head_root;
        while is_cons_word(cur) {
            if total_len >= REVERSE_MAX_INLINE_LEN {
                return decline_call();
            }
            let Some(&[h, t]) = heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                return decline_call();
            };
            if first_len < BATCH {
                first_batch[first_len] = h;
                first_len += 1;
            }
            total_len += 1;
            cur = t;
        }
        if !cur.is_nil() {
            return decline_call();
        }
    }

    if total_len == 1 {
        return BifRet::ok(*list_v);
    }

    let extra = u32::try_from(total_len >> 6).unwrap_or(u32::MAX);
    if extra > 0 {
        env.ctx.charge_work(extra);
    }

    if total_len <= BATCH {
        let any_overflow = first_batch[..total_len]
            .iter()
            .any(|w| (w.0 & dreamvm_core_word::TAG_MASK) == dreamvm_core_word::TAG_OVERFLOW);
        let need = total_len * 2;
        let top = env.ctx.heap.young_top;
        if !any_overflow
            && let Some(end) = top.checked_add(need)
            && let Some(dst) = env.ctx.heap.young.get_mut(top..end)
        {
            for (i, cell) in dst.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                cell[0] = first_batch[total_len - 1 - i];
                cell[1] = if i + 1 < total_len {
                    RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
                } else {
                    RawWord::nil()
                };
            }
            env.ctx.heap.young_top = end;
            return BifRet::ok(BifVal::from_raw_unchecked_call(
                BIF_RAW,
                RawWord::direct(TAG_CONS, SPACE_YOUNG, top),
            ));
        }
        let ov = env.ctx.heap.overflow_mut();
        let start = ov.words.len();
        ov.words.reserve(need);
        for i in 0..total_len {
            ov.words.push(first_batch[total_len - 1 - i]);
            ov.words.push(if i + 1 < total_len {
                RawWord::overflow_ref(TAG_CONS, start + (i + 1) * 2)
            } else {
                RawWord::nil()
            });
        }
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord::overflow_ref(TAG_CONS, start),
        ));
    }

    crate::yielding_lists::reverse(env.ctx, head_root, RawWord::nil())
}

fn cbif_lists_subtract<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lhs, rhs] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    crate::yielding_lists::subtract(env.ctx, env.meta.atoms, lhs.raw(BIF_RAW), rhs.raw(BIF_RAW))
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
        reentrant: None,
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
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_keysearch"),
    }
}

// `Lhs -- Rhs`: the operator is the same work as `lists:subtract/2`, whose slices are bounded.
inventory::submit! {
    CoreBifRegistration {
        module: "erlang",
        function: "--",
        arity: 2,
        base_cost: 4,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_lists_subtract,
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_subtract"),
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
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_subtract"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "lists",
        function: "reverse",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_lists_reverse_1,
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_lists_reverse_1"),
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
        reentrant: None,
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
        reentrant: None,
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
        cbif_lists_reverse_1 as *const (),
        cbif_lists_seq_2 as *const (),
        cbif_lists_seq_3 as *const (),
    ];
    core::hint::black_box(fns).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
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
                    .map(|&w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
                    .collect();
                func(&mut env, &branded)
                    .into_result()
                    .map(|v| v.raw(BIF_RAW))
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

    #[test]
    fn reverse_1_slice_batched_fast_path_and_overflow_match_otp() {
        assert!(CoreBifRegistry::declines_to_erlang("lists", "reverse", 1));

        for young_words in [16usize, 2048] {
            let mut owner = RegionOwner::with_capacity(young_words, 64);
            let atoms = AtomTable::with_bootstrap();
            let ets = EtsRegistry::new();
            for len in [0usize, 1, 7, 300] {
                let (res, ov) = owner
                    .with_bif_ctx(|ctx| {
                        let mut list = RawWord::nil();
                        for v in (1..=len as i64).rev() {
                            list = ctx.heap.alloc_cons(RawWord::small(v), list);
                        }
                        let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                        cbif_lists_reverse_1(
                            &mut env,
                            &[BifVal::from_raw_unchecked_call(BIF_RAW, list)],
                        )
                        .into_result()
                        .map(|v| v.raw(BIF_RAW))
                    })
                    .unwrap();
                let mut root = res.unwrap();
                if let Some(ov) = ov {
                    let mut roots = [root];
                    owner.absorb_overflow(ov, 0, &mut roots);
                    root = roots[0];
                }
                let got = owner
                    .with_turn_read(root, |read, mut cur| {
                        let mut vals = Vec::new();
                        while !cur.raw().is_nil() {
                            let (h, t) = read.as_cons(cur).unwrap();
                            vals.push(h.raw().as_small().unwrap());
                            cur = t;
                        }
                        vals
                    })
                    .unwrap();
                let expected: Vec<i64> = (1..=len as i64).rev().collect();
                assert_eq!(got, expected);
            }
        }
    }

    /// `Lhs -- Rhs` over lists of small integers and floats, finished by
    /// stepping any parked continuation with `budget` reductions a slice.
    /// Returns the elements (`Err` for `badarg`) and the slices it took.
    fn run_subtract(
        lhs: &[Term],
        rhs: &[Term],
        improper: Option<bool>,
        budget: u32,
    ) -> (Result<Vec<Term>, ()>, usize) {
        use dreamvm_core_bif::yielding::CoreYieldStep;
        use dreamvm_core_heap::cold_resources::ColdResourceTable;

        let mut owner = RegionOwner::with_capacity(1 << 19, 64);
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut slices = 0;
        let (result, _) = owner
            .with_bif_ctx(|ctx| {
                let alloc = |ctx: &mut dreamvm_core_bif::BifCtx<'_>, terms: &[Term], tail| {
                    terms.iter().rev().fold(tail, |acc, term| {
                        let word = match *term {
                            Term::Int(n) => RawWord::small(n),
                            Term::Float(f) => ctx.heap.alloc_float(f),
                        };
                        ctx.heap.alloc_cons(word, acc)
                    })
                };
                let bad_tail = RawWord::small(7);
                let lhs_w = alloc(
                    ctx,
                    lhs,
                    if improper == Some(true) {
                        bad_tail
                    } else {
                        RawWord::nil()
                    },
                );
                let rhs_w = alloc(
                    ctx,
                    rhs,
                    if improper == Some(false) {
                        bad_tail
                    } else {
                        RawWord::nil()
                    },
                );
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let ret = cbif_lists_subtract(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, lhs_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, rhs_w),
                    ],
                );
                let outcome = match ret.into_result() {
                    Ok(v) => Ok(v.raw(BIF_RAW)),
                    Err(_) => match take_pending_cold_outcome().map(|b| *b) {
                        Some(BifColdOutcome::Yield {
                            mut work,
                            mut roots,
                        }) => {
                            let mut cold = ColdResourceTable::new();
                            loop {
                                slices += 1;
                                match work.step(
                                    env.ctx,
                                    env.meta.atoms,
                                    &mut cold,
                                    &mut roots,
                                    budget,
                                ) {
                                    CoreYieldStep::Complete { result, .. } => break Ok(result),
                                    CoreYieldStep::BudgetExhausted { .. } => {}
                                    CoreYieldStep::Failed { .. } => break Err(()),
                                    _ => panic!("unexpected yield step"),
                                }
                            }
                        }
                        _ => Err(()),
                    },
                };
                outcome.map(|root| {
                    let mut out = Vec::new();
                    let mut cur = root;
                    while let Some((h, t)) = env.as_cons(cur) {
                        out.push(match h.as_small() {
                            Some(n) => Term::Int(n),
                            None => Term::Float(f64::from_bits(
                                env.ctx
                                    .heap
                                    .object_tail(h, dreamvm_core_word::TAG_BOXED)
                                    .unwrap()[1]
                                    .0,
                            )),
                        });
                        cur = t;
                    }
                    out
                })
            })
            .expect("bif ctx");
        (result, slices)
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Term {
        Int(i64),
        Float(f64),
    }

    /// The first-occurrence removal `lists:subtract/2` is defined by.
    fn subtract_reference(lhs: &[Term], rhs: &[Term]) -> Vec<Term> {
        let mut out = lhs.to_vec();
        for r in rhs {
            if let Some(at) = out.iter().position(|l| l == r) {
                out.remove(at);
            }
        }
        out
    }

    #[test]
    fn subtract_removes_first_occurrences_and_keeps_exact_term_equality() {
        use Term::{Float, Int};
        let ints = |v: &[i64]| v.iter().map(|&n| Int(n)).collect::<Vec<_>>();
        let (got, slices) = run_subtract(&ints(&[1, 2, 3, 1, 2]), &ints(&[2, 1, 9]), None, 100);
        assert_eq!((got, slices), (Ok(ints(&[3, 1, 2])), 0));
        // `1 =:= 1.0` is false, so the float removes only the float.
        let (got, _) = run_subtract(&[Int(1), Float(1.0), Int(1)], &[Float(1.0)], None, 100);
        assert_eq!(got, Ok(vec![Int(1), Int(1)]));
        let (got, _) = run_subtract(&[], &ints(&[1]), None, 100);
        assert_eq!(got, Ok(vec![]));
        let (got, _) = run_subtract(&ints(&[1, 2]), &[], None, 100);
        assert_eq!(got, Ok(ints(&[1, 2])));
        // Either list improper is `badarg`, even when the other is empty.
        assert_eq!(
            run_subtract(&ints(&[1]), &ints(&[1]), Some(true), 100).0,
            Err(())
        );
        assert_eq!(
            run_subtract(&ints(&[1]), &ints(&[1]), Some(false), 100).0,
            Err(())
        );
        assert_eq!(run_subtract(&ints(&[1]), &[], Some(true), 100).0, Err(()));
        assert_eq!(run_subtract(&[], &ints(&[1]), Some(false), 100).0, Err(()));
    }

    #[test]
    fn subtract_of_long_lists_yields_in_slices_and_matches_the_reference() {
        use Term::Int;
        let lhs: Vec<Term> = (0..40_000i64).map(|n| Int(n % 997)).collect();
        let rhs: Vec<Term> = (0..30_000i64).map(|n| Int(n * 7 % 1013)).collect();
        let (got, slices) = run_subtract(&lhs, &rhs, None, 64);
        assert_eq!(got, Ok(subtract_reference(&lhs, &rhs)));
        assert!(slices > 10, "long inputs take many slices, took {slices}");
        // An improper tail past the inline work limit is still `badarg`.
        assert_eq!(run_subtract(&lhs, &rhs, Some(true), 64).0, Err(()));
        assert_eq!(run_subtract(&lhs, &rhs, Some(false), 64).0, Err(()));
    }
}
