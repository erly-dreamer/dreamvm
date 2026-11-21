//! Pure `erlang` term operations that need nothing beyond the caller's heap:
//! `append_element/2`, `insert_element/3`, `delete_element/2`, `append/2`,
//! `subtract/2`, and `list_to_ref/1`. They register as stateless BIFs.

use std::collections::HashMap;

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuildErr, CompatBuilt, CompatExceptionSpec, CompatNativeBuild,
    CompatNativeCall, CompatOutcome, CompatTermRef,
};

/// OTP's `ERTS_MAX_TUPLE_SIZE`: a tuple that would exceed it raises `badarg`.
const MAX_TUPLE_SIZE: usize = 16 * 1024 * 1024 - 1;

/// `erlang:append_element(Tuple1, Term) -> Tuple2` (`bif.c` `append_element_2`).
fn impl_erlang_append_element_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(tuple), Some(term)) = (args.get(0), args.get(1)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(arity) = tuple.tuple_len().filter(|arity| *arity < MAX_TUPLE_SIZE) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_built(|b| {
        let mut elements = Vec::with_capacity(arity + 1);
        for index in 0..arity {
            let element = tuple
                .tuple_element(index)
                .expect("an element below the arity exists");
            elements.push(b.rehome(element)?);
        }
        elements.push(b.rehome(term)?);
        b.tuple(&elements)
    })
}

/// Copies `tuple`'s elements `range` into the builder's heap, in order.
fn rehome_elements<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    tuple: CompatTermRef<'call>,
    range: std::ops::Range<usize>,
    out: &mut Vec<CompatBuilt<'call>>,
) -> Result<(), CompatBuildErr> {
    for index in range {
        let element = tuple
            .tuple_element(index)
            .expect("an element below the arity exists");
        out.push(b.rehome(element)?);
    }
    Ok(())
}

/// `erlang:insert_element(Index, Tuple1, Term) -> Tuple2` (`bif.c`
/// `insert_element_3`): `Index` is `1..=arity + 1`.
fn impl_erlang_insert_element_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(index), Some(tuple), Some(term)) = (args.get(0), args.get(1), args.get(2)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let (Some(index), Some(arity)) = (index.as_i64(), tuple.tuple_len()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let before = match usize::try_from(index) {
        Ok(ix) if (1..=arity + 1).contains(&ix) && arity < MAX_TUPLE_SIZE => ix - 1,
        _ => return call.raise(CompatExceptionSpec::Badarg),
    };
    call.return_built(|b| {
        let mut elements = Vec::with_capacity(arity + 1);
        rehome_elements(b, tuple, 0..before, &mut elements)?;
        elements.push(b.rehome(term)?);
        rehome_elements(b, tuple, before..arity, &mut elements)?;
        b.tuple(&elements)
    })
}

/// `erlang:delete_element(Index, Tuple1) -> Tuple2` (`bif.c`
/// `delete_element_2`): `Index` is `1..=arity`.
fn impl_erlang_delete_element_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(index), Some(tuple)) = (args.get(0), args.get(1)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let (Some(index), Some(arity)) = (index.as_i64(), tuple.tuple_len()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let removed = match usize::try_from(index) {
        Ok(ix) if (1..=arity).contains(&ix) => ix - 1,
        _ => return call.raise(CompatExceptionSpec::Badarg),
    };
    call.return_built(|b| {
        let mut elements = Vec::with_capacity(arity - 1);
        rehome_elements(b, tuple, 0..removed, &mut elements)?;
        rehome_elements(b, tuple, removed + 1..arity, &mut elements)?;
        b.tuple(&elements)
    })
}

/// The elements of a proper list, or `None` for an improper list or a
/// non-list.
fn proper_list_elements<'call>(list: CompatTermRef<'call>) -> Option<Vec<CompatTermRef<'call>>> {
    list.try_fold_list(Vec::new(), |mut elements, element| {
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
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(front), Some(tail)) = (args.get(0), args.get(1)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(elements) = proper_list_elements(front) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_built(|b| {
        let mut built = Vec::with_capacity(elements.len());
        for element in elements {
            built.push(b.rehome(element)?);
        }
        let tail = b.rehome(tail)?;
        b.improper_list(&built, tail)
    })
}

/// `erlang:subtract(List1, List2) -> List3`, the function behind `List1 --
/// List2` (`erl_bif_lists.c` `ebif_minusminus_2`): each element of `List2`
/// removes the first remaining element of `List1` that matches it exactly.
///
/// Matching elements are interchangeable, so one pass over `List1` against the
/// multiset of `List2` removes the same elements as the one-removal-per-element
/// definition, in linear time.
fn impl_erlang_subtract_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(minuend), Some(subtrahend)) = (args.get(0), args.get(1)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let (Some(elements), Some(removals)) = (
        proper_list_elements(minuend),
        proper_list_elements(subtrahend),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    // Hash buckets of (value, how many are still to remove).
    let mut pending: HashMap<u32, Vec<(CompatTermRef<'call>, usize)>> = HashMap::new();
    for removal in removals {
        let bucket = pending
            .entry(removal.phash2().unwrap_or(u32::MAX))
            .or_default();
        match bucket
            .iter_mut()
            .find(|(value, _)| value.erl_eq_exact(removal))
        {
            Some((_, count)) => *count += 1,
            None => bucket.push((removal, 1)),
        }
    }
    let mut kept = Vec::with_capacity(elements.len());
    for element in elements {
        let hit = pending
            .get_mut(&element.phash2().unwrap_or(u32::MAX))
            .and_then(|bucket| {
                bucket
                    .iter_mut()
                    .find(|(value, _)| value.erl_eq_exact(element))
            })
            .filter(|(_, count)| *count > 0);
        match hit {
            Some((_, count)) => *count -= 1,
            None => kept.push(element),
        }
    }
    call.return_built(|b| {
        let mut built = Vec::with_capacity(kept.len());
        for element in kept {
            built.push(b.rehome(element)?);
        }
        b.proper_list(&built)
    })
}

/// Widths of the three parts a printed local reference carries, most significant
/// first.
///
/// `ref_to_list/1` prints `#Ref<0.A.B.C>`: `C` and `B` are the low two 18-bit
/// groups of the reference's 64-bit id and `A` is the remaining 28 bits, so every
/// local reference, aliases included, reads back to itself.
const REF_PART_BITS: [u32; 3] = [28, 18, 18];

/// Parses `#Ref<0.A.B.C>` into the id that prints that way.
///
/// The leading `0` is the local node's channel number; any other channel names
/// a connected node, which `ref_to_list/1` never prints.
fn parse_local_ref(text: &str) -> Option<u64> {
    let numbers = text.strip_prefix("#Ref<")?.strip_suffix('>')?;
    let mut parts = numbers.split('.');
    if parts.next()? != "0" {
        return None;
    }
    let mut id = 0u64;
    for bits in REF_PART_BITS {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        // Each number accumulates in a wrapping 64-bit word (`list_to_ref_1`).
        let value = part.bytes().fold(0_u64, |acc, b| {
            acc.wrapping_mul(10).wrapping_add(u64::from(b - b'0'))
        });
        let value = Some(value).filter(|v| *v < 1 << bits)?;
        id = (id << bits) | value;
    }
    parts.next().is_none().then_some(id)
}

/// `erlang:list_to_ref(String) -> reference()` (`bif.c` `list_to_ref_1`).
///
/// The argument is a list of byte values, as `intlist_to_buf` requires.
fn impl_erlang_list_to_ref_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    // `#Ref<` plus four 10-digit numbers, separators, and `>` fit in 64 bytes.
    const MAX_BYTES: usize = 64;
    let bytes = args.get(0).and_then(|list| {
        list.try_fold_list(Vec::new(), |mut bytes, element| {
            let byte = element
                .as_i64()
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
    let id = bytes
        .map(|mut bytes| {
            if let Some(nul) = bytes.iter().position(|&b| b == 0) {
                bytes.truncate(nul);
            }
            bytes
        })
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| parse_local_ref(&text));
    match id {
        Some(id) => call.return_built(|b| b.local_ref(id)),
        None => call.raise(CompatExceptionSpec::Badarg),
    }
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
    fn printed_refs_parse_back_to_their_id() {
        let id = (7u64 << 36) | (5 << 18) | 3;
        assert_eq!(parse_local_ref("#Ref<0.7.5.3>"), Some(id));
        assert_eq!(parse_local_ref("#Ref<0.0.0.0>"), Some(0));
        assert_eq!(
            parse_local_ref("#Ref<0.268435455.262143.262143>"),
            Some(u64::MAX)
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
            "#Ref<0.1.2.262144>",
            "#Ref<0.1.262144.2>",
            "#Ref<0.268435456.0.0>",
        ] {
            assert_eq!(parse_local_ref(text), None, "{text:?}");
        }
    }
}
