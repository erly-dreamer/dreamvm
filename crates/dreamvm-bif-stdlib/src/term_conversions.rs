//! Pure `erlang` term operations that need nothing beyond the caller's heap:
//! `append_element/2`, `insert_element/3`, `delete_element/2`, `append/2`,
//! `subtract/2`, and `list_to_ref/1`. They register as stateless BIFs.

use std::collections::HashMap;

use dreamvm_core_bif::registry::CoreBifEnv;
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::etf_wire::alloc_local_ref_from_numbers;
use dreamvm_core_heap::ets_full::hash_term_exact;
use dreamvm_core_heap::term_cmp::term_eq_exact;
use dreamvm_core_word::RawWord;

/// OTP's `ERTS_MAX_TUPLE_SIZE`: a tuple that would exceed it raises `badarg`.
pub(crate) const MAX_TUPLE_SIZE: usize = 16 * 1024 * 1024 - 1;

/// `erlang:append_element(Tuple1, Term) -> Tuple2` (`bif.c` `append_element_2`).
fn impl_erlang_append_element_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tuple), Some(term)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(elems) = env
        .tuple_elements(tuple)
        .filter(|e| e.len() < MAX_TUPLE_SIZE)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut elements = Vec::with_capacity(elems.len() + 1);
    elements.extend_from_slice(elems);
    elements.push(term);
    match env.alloc_tuple(&elements) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `erlang:insert_element(Index, Tuple1, Term) -> Tuple2` (`bif.c`
/// `insert_element_3`): `Index` is `1..=arity + 1`.
fn impl_erlang_insert_element_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(index), Some(tuple), Some(term)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
        args.get(2).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Some(index), Some(elems)) = (env.as_i64(index), env.tuple_elements(tuple)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let arity = elems.len();
    let before = match usize::try_from(index) {
        Ok(ix) if (1..=arity + 1).contains(&ix) && arity < MAX_TUPLE_SIZE => ix - 1,
        _ => return BifRet::err(BifErr::BadArg),
    };
    let mut elements = Vec::with_capacity(arity + 1);
    elements.extend_from_slice(&elems[..before]);
    elements.push(term);
    elements.extend_from_slice(&elems[before..]);
    match env.alloc_tuple(&elements) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `erlang:delete_element(Index, Tuple1) -> Tuple2` (`bif.c`
/// `delete_element_2`): `Index` is `1..=arity`.
fn impl_erlang_delete_element_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(index), Some(tuple)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Some(index), Some(elems)) = (env.as_i64(index), env.tuple_elements(tuple)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let arity = elems.len();
    let removed = match usize::try_from(index) {
        Ok(ix) if (1..=arity).contains(&ix) => ix - 1,
        _ => return BifRet::err(BifErr::BadArg),
    };
    let mut elements = Vec::with_capacity(arity - 1);
    elements.extend_from_slice(&elems[..removed]);
    elements.extend_from_slice(&elems[removed + 1..]);
    match env.alloc_tuple(&elements) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// The elements of a proper list, or `None` for an improper list or a
/// non-list.
fn proper_list_elements(env: &CoreBifEnv<'_, '_, '_>, list: RawWord) -> Option<Vec<RawWord>> {
    env.try_fold_list(list, Vec::new(), |mut elements, element| {
        elements.push(element);
        Ok::<_, ()>(elements)
    })
    .ok()
    .flatten()
}

/// `erlang:append(List1, List2) -> List3`, the function behind `List1 ++
/// List2` (`erl_bif_lists.c` `ebif_plusplus_2`): `List1` must be a proper list
/// and `List2` is shared as the tail.
fn impl_erlang_append_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(front), Some(tail)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(elements) = proper_list_elements(env, front) else {
        return BifRet::err(BifErr::BadArg);
    };
    match env.alloc_improper_list(&elements, tail) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `erlang:subtract(List1, List2) -> List3`, the function behind `List1 --
/// List2` (`erl_bif_lists.c` `ebif_minusminus_2`): each element of `List2`
/// removes the first remaining element of `List1` that matches it exactly.
///
/// Matching elements are interchangeable, so one pass over `List1` against the
/// multiset of `List2` removes the same elements as the one-removal-per-element
/// definition, in linear time.
fn impl_erlang_subtract_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(minuend), Some(subtrahend)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Some(elements), Some(removals)) = (
        proper_list_elements(env, minuend),
        proper_list_elements(env, subtrahend),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    // Hash buckets of (value, how many are still to remove).
    let read = env.turn_read();
    let funs = env.meta.atoms.fun_table();
    let mut pending: HashMap<u64, Vec<(RawWord, usize)>> = HashMap::new();
    for removal in removals {
        let h = hash_term_exact(&read, removal, funs);
        let bucket = pending.entry(h).or_default();
        match bucket
            .iter_mut()
            .find(|(value, _)| term_eq_exact(&read, Some(env.meta.atoms), *value, removal))
        {
            Some((_, count)) => *count += 1,
            None => bucket.push((removal, 1)),
        }
    }
    let mut kept = Vec::with_capacity(elements.len());
    for element in elements {
        let h = hash_term_exact(&read, element, funs);
        let hit = pending
            .get_mut(&h)
            .and_then(|bucket| {
                bucket
                    .iter_mut()
                    .find(|(value, _)| term_eq_exact(&read, Some(env.meta.atoms), *value, element))
            })
            .filter(|(_, count)| *count > 0);
        match hit {
            Some((_, count)) => *count -= 1,
            None => kept.push(element),
        }
    }
    match env.alloc_proper_list(&kept) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// Parses `#Ref<N.A.B.C>` into the OTP reference numbers `[C, B, A]` of the local
/// reference that prints that way, as `list_to_ref_1` reads it: each number
/// accumulates in a wrapping 64-bit word and must then fit 32 bits, and the
/// channel `N` must be this node's, `0`.
fn parse_local_ref(text: &str) -> Option<[u32; 3]> {
    let mut rest = text.strip_prefix("#Ref<")?.as_bytes();
    let mut parts = Vec::with_capacity(4);
    loop {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || parts.len() == 6 {
            return None;
        }
        let value = rest[..digits].iter().fold(0_u64, |acc, &b| {
            acc.wrapping_mul(10).wrapping_add(u64::from(b - b'0'))
        });
        parts.push(u32::try_from(value).ok()?);
        rest = &rest[digits..];
        match rest {
            [b'>'] => break,
            [b'.', tail @ ..] => rest = tail,
            _ => return None,
        }
    }
    match parts[..] {
        [0, n2, n1, n0] => Some([n0, n1, n2]),
        _ => None,
    }
}

/// `erlang:list_to_ref(String) -> reference()` (`bif.c` `list_to_ref_1`).
///
/// The argument is a list of byte values, as `intlist_to_buf` requires.
fn impl_erlang_list_to_ref_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    // `list_to_ref_1`'s buffer: `#Ref<`, six 10-digit numbers with separators, `>`.
    const MAX_BYTES: usize = 5 + 6 * 11;
    let bytes = args.first().and_then(|list| {
        env.try_fold_list(list.raw(BIF_RAW), Vec::new(), |mut bytes, element| {
            let byte = env
                .as_i64(element)
                .and_then(|value| u8::try_from(value).ok())
                .filter(|_| bytes.len() < MAX_BYTES)
                .ok_or(())?;
            bytes.push(byte);
            Ok::<_, ()>(bytes)
        })
        .ok()
        .flatten()
    });
    // A C string: a NUL ends the text.
    let numbers = bytes
        .map(|mut bytes| {
            if let Some(nul) = bytes.iter().position(|&b| b == 0) {
                bytes.truncate(nul);
            }
            bytes
        })
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| parse_local_ref(&text));
    // As `list_to_ref_1`: this node's first number is below `MAX_REFERENCE`, and
    // numbers that name a live resource or magic reference give that reference.
    let Some(numbers) = numbers else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(raw) =
        alloc_local_ref_from_numbers(&mut env.ctx.heap, numbers, Some(env.meta.resources))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    env.ret_raw(raw)
}

stateless_bif!(
    cbif_append_element_2,
    impl_erlang_append_element_2,
    "erlang",
    "append_element",
    2
);
stateless_bif!(
    cbif_insert_element_3,
    impl_erlang_insert_element_3,
    "erlang",
    "insert_element",
    3
);
stateless_bif!(
    cbif_delete_element_2,
    impl_erlang_delete_element_2,
    "erlang",
    "delete_element",
    2
);
stateless_bif!(cbif_append_2, impl_erlang_append_2, "erlang", "append", 2);
stateless_bif!(
    cbif_subtract_2,
    impl_erlang_subtract_2,
    "erlang",
    "subtract",
    2
);
stateless_bif!(
    cbif_list_to_ref_1,
    impl_erlang_list_to_ref_1,
    "erlang",
    "list_to_ref",
    1
);

/// Link anchor retaining these registrations in the assembled VM.
pub(crate) fn link_anchor() -> usize {
    let entries = [
        cbif_append_element_2 as *const (),
        cbif_insert_element_3 as *const (),
        cbif_delete_element_2 as *const (),
        cbif_append_2 as *const (),
        cbif_subtract_2 as *const (),
        cbif_list_to_ref_1 as *const (),
    ];
    core::hint::black_box(entries).len()
}

#[cfg(test)]
mod tests {
    use super::parse_local_ref;

    #[test]
    fn printed_refs_parse_to_their_reference_numbers() {
        assert_eq!(parse_local_ref("#Ref<0.7.5.3>"), Some([3, 5, 7]));
        assert_eq!(parse_local_ref("#Ref<0.0.0.0>"), Some([0, 0, 0]));
        // Each number wraps in 64 bits before the 32-bit check, as in OTP.
        assert_eq!(
            parse_local_ref("#Ref<0.18446744073709551616.0.1>"),
            Some([1, 0, 0])
        );
        assert_eq!(
            parse_local_ref("#Ref<18446744073709551616.1.2.3>"),
            Some([3, 2, 1])
        );
        // A resource reference's third number has bit 31 set.
        assert_eq!(
            parse_local_ref("#Ref<0.2147483651.22.1>"),
            Some([1, 22, 2_147_483_651])
        );
    }

    #[test]
    fn strings_that_name_no_local_reference_are_rejected() {
        for text in [
            "",
            "#Ref<0.1.2>",
            "#Ref<0.1.2.3.4>",
            "#Ref<1.1.2.3>",
            "#Ref<0.1.2.3",
            "Ref<0.1.2.3>",
            "#Ref<0.+1.2.3>",
            "#Ref<0..2.3>",
            "#Ref<0.1.4294967296.2>",
            "#Ref<0.4294967296.0.0>",
            "#Ref<0.1.2.3.4.5.6>",
        ] {
            assert_eq!(parse_local_ref(text), None, "{text:?}");
        }
    }
}
