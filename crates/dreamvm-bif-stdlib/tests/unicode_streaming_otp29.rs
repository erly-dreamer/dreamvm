//! OTP 29.1.2 parity tests for `unicode:characters_to_binary/1,2,3` and
//! `unicode:characters_to_list/1,2`: UTF-16BE prefix validation, streaming
//! split multi-byte scalars across binary leaves and cooperative yield
//! boundaries, terminal incomplete binary shape, and Latin-1 output error
//! binary-suffix preservation.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;

use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
use dreamvm_core_bif::{BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};

fn uni_bif(name: &str, arity: u8) -> dreamvm_core_bif::CoreBifEntry {
    dreamvm_bif_stdlib::ORACLE_STDLIB_BIF_TABLE
        .iter()
        .copied()
        .find(|e| e.module == "unicode" && e.name == name && e.arity == arity)
        .unwrap_or_else(|| panic!("unicode:{name}/{arity} not registered"))
}

fn call_uni(
    owner: &mut RegionOwner,
    atoms: &Arc<AtomTable>,
    ets: &Arc<EtsRegistry>,
    name: &str,
    args: &[RawWord],
) -> RawWord {
    let entry = uni_bif(name, args.len() as u8);
    let mut cold = ColdResourceTable::new();
    owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), atoms, ets);
            let bv: Vec<BifVal<'_>> = args
                .iter()
                .map(|&w| BifVal::from_raw_unchecked_call(w))
                .collect();
            let ret = (entry.func)(&mut env, &bv);
            if let Ok(val) = ret.into_result() {
                return val.raw();
            }
            match take_pending_cold_outcome().map(|b| *b) {
                Some(BifColdOutcome::Yield {
                    mut work,
                    mut roots,
                }) => loop {
                    match work.step(env.ctx, env.atoms, &mut cold, &mut roots, 64) {
                        CoreYieldStep::Complete { result, .. } => return result,
                        CoreYieldStep::BudgetExhausted { .. } => {}
                        _ => panic!("unexpected yield step"),
                    }
                },
                other => panic!("unexpected error/cold outcome for unicode:{name}: {other:?}"),
            }
        })
        .unwrap()
        .0
}

fn read_bin(owner: &RegionOwner, w: RawWord) -> Option<Vec<u8>> {
    owner
        .with_turn_read(w, |read, bw| {
            read_binary(read, bw).map(|v| v.as_slice().to_vec())
        })
        .unwrap()
}

fn read_tuple3(owner: &RegionOwner, w: RawWord) -> (RawWord, RawWord, RawWord) {
    owner
        .with_turn_read(w, |read, bw| {
            let e1 = read.tuple_element_1based(bw, 1).expect("e1").raw();
            let e2 = read.tuple_element_1based(bw, 2).expect("e2").raw();
            let e3 = read.tuple_element_1based(bw, 3).expect("e3").raw();
            (e1, e2, e3)
        })
        .unwrap()
}

fn read_list(owner: &RegionOwner, mut w: RawWord) -> Vec<RawWord> {
    let mut out = Vec::new();
    while !w.is_nil() {
        let (h, t) = owner
            .with_turn_read(w, |read, bw| {
                let (h, t) = read.as_cons(bw).expect("cons");
                (h.raw(), t.raw())
            })
            .unwrap();
        out.push(h);
        w = t;
    }
    out
}

fn alloc_list(owner: &mut RegionOwner, items: &[RawWord]) -> RawWord {
    owner
        .with_bif_ctx(|ctx| {
            let mut acc = RawWord::nil();
            for &item in items.iter().rev() {
                acc = ctx.heap.alloc_cons(item, acc);
            }
            acc
        })
        .unwrap()
        .0
}

fn alloc_bin(owner: &mut RegionOwner, bytes: &[u8]) -> RawWord {
    owner
        .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, bytes))
        .unwrap()
        .0
}

#[test]
fn utf16be_prefix_validation_distinguishes_error_from_incomplete() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4096, 256);

    let utf16 = RawWord::atom(atoms.intern("utf16"));
    let utf8 = RawWord::atom(atoms.intern("utf8"));
    let little = RawWord::atom(atoms.intern("little"));
    let utf16_le = owner
        .with_bif_ctx(|ctx| ctx.heap.alloc_tuple2(utf16, little))
        .unwrap()
        .0;
    let err_atom = RawWord::atom(atoms.intern("error"));
    let inc_atom = RawWord::atom(atoms.intern("incomplete"));

    // Lone low-surrogate high byte 0xDC cannot start a valid UTF-16BE unit -> error.
    let low_1b = alloc_bin(&mut owner, &[0xDC]);
    for res in [
        call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[low_1b, utf16, utf8],
        ),
        call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[low_1b, utf16],
        ),
        call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_list",
            &[low_1b, utf16],
        ),
    ] {
        let (tag, _, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, err_atom, "0xDC in UTF-16BE must be error");
        assert_eq!(read_bin(&owner, rest), Some(vec![0xDC]));
    }

    // High-surrogate high byte 0xD8 can begin a surrogate pair -> incomplete.
    let high_1b = alloc_bin(&mut owner, &[0xD8]);
    let high_res = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[high_1b, utf16, utf8],
    );
    let (tag, _, rest) = read_tuple3(&owner, high_res);
    assert_eq!(tag, inc_atom);
    assert_eq!(read_bin(&owner, rest), Some(vec![0xD8]));

    // High surrogate followed by 1 byte 0x00 (not 0xDC..=0xDF) in UTF-16BE -> error.
    let bad_3b = alloc_bin(&mut owner, &[0xD8, 0x00, 0x00]);
    for res in [
        call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[bad_3b, utf16, utf8],
        ),
        call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[bad_3b, utf16],
        ),
        call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_list",
            &[bad_3b, utf16],
        ),
    ] {
        let (tag, _, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, err_atom, "0xD8 0x00 0x00 in UTF-16BE must be error");
        assert_eq!(read_bin(&owner, rest), Some(vec![0xD8, 0x00, 0x00]));
    }

    // High surrogate followed by 0xDC (valid low-surrogate high byte) -> incomplete.
    let good_3b = alloc_bin(&mut owner, &[0xD8, 0x00, 0xDC]);
    let good_res = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[good_3b, utf16, utf8],
    );
    let (tag, _, rest) = read_tuple3(&owner, good_res);
    assert_eq!(tag, inc_atom);
    assert_eq!(read_bin(&owner, rest), Some(vec![0xD8, 0x00, 0xDC]));

    // UTF-16LE 3-byte high surrogate + low byte 0x00 of second unit -> incomplete.
    let le_3b = alloc_bin(&mut owner, &[0x00, 0xD8, 0x00]);
    let le_res = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[le_3b, utf16_le, utf8],
    );
    let (tag, _, rest) = read_tuple3(&owner, le_res);
    assert_eq!(tag, inc_atom);
    assert_eq!(read_bin(&owner, rest), Some(vec![0x00, 0xD8, 0x00]));

    // UTF-32LE 3-byte noncharacter prefixes <<254, 255, 0>> and <<255, 255, 0>> -> error,
    // while <<253, 255, 0>> -> incomplete (matching OTP 29.1.2 `unicode:cbv/2`).
    let utf32 = RawWord::atom(atoms.intern("utf32"));
    let utf32_le = owner
        .with_bif_ctx(|ctx| ctx.heap.alloc_tuple2(utf32, little))
        .unwrap()
        .0;
    for bad in [[0xFEu8, 0xFF, 0x00], [0xFFu8, 0xFF, 0x00]] {
        let bin = alloc_bin(&mut owner, &bad);
        let res = call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[bin, utf32_le, utf8],
        );
        let (tag, _, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, err_atom, "utf32-le {bad:?} must be error");
        assert_eq!(read_bin(&owner, rest), Some(bad.to_vec()));
    }
    let ok_u32le = alloc_bin(&mut owner, &[0xFD, 0xFF, 0x00]);
    let res_ok = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[ok_u32le, utf32_le, utf8],
    );
    let (tag, _, rest) = read_tuple3(&owner, res_ok);
    assert_eq!(tag, inc_atom);
    assert_eq!(read_bin(&owner, rest), Some(vec![0xFD, 0xFF, 0x00]));
}

#[test]
fn split_scalars_across_binary_leaves_and_terminal_incomplete_shape() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(8192, 512);

    let utf8 = RawWord::atom(atoms.intern("utf8"));
    let utf16 = RawWord::atom(atoms.intern("utf16"));
    let inc_atom = RawWord::atom(atoms.intern("incomplete"));
    let err_atom = RawWord::atom(atoms.intern("error"));

    // Split 2-byte UTF-8 ("é" = 0xC3 0xA9) across consecutive binaries with [] in between.
    let b1 = alloc_bin(&mut owner, &[0xC3]);
    let b2 = alloc_bin(&mut owner, &[0xA9]);
    let split_list = alloc_list(&mut owner, &[b1, RawWord::nil(), b2]);

    let res_list = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_list",
        &[split_list],
    );
    let cps: Vec<i64> = read_list(&owner, res_list)
        .into_iter()
        .map(|w| w.as_small().unwrap())
        .collect();
    assert_eq!(cps, vec![0xE9]);

    let res_bin1 = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[split_list],
    );
    assert_eq!(read_bin(&owner, res_bin1), Some(vec![0xC3, 0xA9]));

    let res_bin3 = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[split_list, utf8, utf16],
    );
    assert_eq!(read_bin(&owner, res_bin3), Some(vec![0x00, 0xE9]));

    // 3-way split UTF-8 ("€" = 0xE2 0x82 0xAC) and 4-way split UTF-16BE ("😀").
    let e1 = alloc_bin(&mut owner, &[0xE2]);
    let e2 = alloc_bin(&mut owner, &[0x82]);
    let e3 = alloc_bin(&mut owner, &[0xAC]);
    let euro_split = alloc_list(&mut owner, &[e1, e2, e3]);
    let euro_res = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[euro_split],
    );
    assert_eq!(read_bin(&owner, euro_res), Some(vec![0xE2, 0x82, 0xAC]));

    let u1 = alloc_bin(&mut owner, &[0xD8]);
    let u2 = alloc_bin(&mut owner, &[0x3D]);
    let u3 = alloc_bin(&mut owner, &[0xDE]);
    let u4 = alloc_bin(&mut owner, &[0x00]);
    let emoji_split = alloc_list(&mut owner, &[u1, u2, u3, u4]);
    let emoji_res = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[emoji_split, utf16],
    );
    assert_eq!(read_bin(&owner, emoji_res), Some("😀".as_bytes().to_vec()));

    // Terminal incomplete fragment inside a nested list returns a bare binary, NOT a list.
    let inner = alloc_list(&mut owner, &[RawWord::small(b'a' as i64), b1]);
    let nested_inc = alloc_list(&mut owner, &[inner, RawWord::nil()]);
    for res in [
        call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[nested_inc],
        ),
        call_uni(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[nested_inc, utf8, utf16],
        ),
    ] {
        let (tag, _prefix, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, inc_atom);
        assert_eq!(
            read_bin(&owner, rest),
            Some(vec![0xC3]),
            "incomplete remainder must be a bare binary, not list-wrapped"
        );
    }
    let list_inc_res = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_list",
        &[nested_inc],
    );
    let (tag, prefix, rest) = read_tuple3(&owner, list_inc_res);
    assert_eq!(tag, inc_atom);
    assert_eq!(read_list(&owner, prefix), vec![RawWord::small(b'a' as i64)]);
    assert_eq!(read_bin(&owner, rest), Some(vec![0xC3]));

    // Incomplete binary followed by an integer produces `{error, ..., [PendingBin | Tail]}`.
    let inc_then_int = alloc_list(&mut owner, &[b1, RawWord::small(b'a' as i64)]);
    let inc_int_res = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_list",
        &[inc_then_int],
    );
    let (tag, _, rest) = read_tuple3(&owner, inc_int_res);
    assert_eq!(tag, err_atom);
    let rest_elems = read_list(&owner, rest);
    assert_eq!(rest_elems.len(), 2);
    assert_eq!(read_bin(&owner, rest_elems[0]), Some(vec![0xC3]));
    assert_eq!(rest_elems[1], RawWord::small(b'a' as i64));
}

#[test]
fn latin1_output_error_preserves_unconverted_binary_remainder() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4096, 256);

    let utf8 = RawWord::atom(atoms.intern("utf8"));
    let latin1 = RawWord::atom(atoms.intern("latin1"));
    let err_atom = RawWord::atom(atoms.intern("error"));

    // Single binary: <<"a", 0xC3, 0xA9, 0xE2, 0x82, 0xAC, "z">> ->
    // {error, <<"a", 0xE9>>, <<0xE2, 0x82, 0xAC, "z">>}
    let src = alloc_bin(&mut owner, b"a\xC3\xA9\xE2\x82\xACz");
    let res = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[src, utf8, latin1],
    );
    let (tag, prefix, rest) = read_tuple3(&owner, res);
    assert_eq!(tag, err_atom);
    assert_eq!(read_bin(&owner, prefix), Some(vec![b'a', 0xE9]));
    assert_eq!(read_bin(&owner, rest), Some(b"\xE2\x82\xACz".to_vec()));

    // Split scalar exceeding Latin-1: [<<"a", 0xE2>>, <<0x82, 0xAC, "z">>, $x] ->
    // {error, <<"a">>, [<<0xE2, 0x82, 0xAC>>, <<"z">>, $x]}
    let p1 = alloc_bin(&mut owner, b"a\xE2");
    let p2 = alloc_bin(&mut owner, b"\x82\xACz");
    let split = alloc_list(&mut owner, &[p1, p2, RawWord::small(b'x' as i64)]);
    let res2 = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[split, utf8, latin1],
    );
    let (tag2, prefix2, rest2) = read_tuple3(&owner, res2);
    assert_eq!(tag2, err_atom);
    assert_eq!(read_bin(&owner, prefix2), Some(b"a".to_vec()));
    let rest2_elems = read_list(&owner, rest2);
    assert_eq!(rest2_elems.len(), 3);
    assert_eq!(
        read_bin(&owner, rest2_elems[0]),
        Some(vec![0xE2, 0x82, 0xAC])
    );
    assert_eq!(read_bin(&owner, rest2_elems[1]), Some(b"z".to_vec()));
    assert_eq!(rest2_elems[2], RawWord::small(b'x' as i64));
}

#[test]
fn streamed_utf8_preserves_pending_scalar_across_yield_boundary() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(256 * 1024, 4096);

    // 32_767 'a' code points + <<0xC3>> (element 32_768 -> triggers cooperative yield!)
    // + <<0xA9>> (processed in the resumed continuation slice).
    let b1 = alloc_bin(&mut owner, &[0xC3]);
    let b2 = alloc_bin(&mut owner, &[0xA9]);
    let list = owner
        .with_bif_ctx(|ctx| {
            let mut acc = ctx.heap.alloc_cons(b2, RawWord::nil());
            acc = ctx.heap.alloc_cons(b1, acc);
            for _ in 0..32_767 {
                acc = ctx.heap.alloc_cons(RawWord::small(b'a' as i64), acc);
            }
            acc
        })
        .unwrap()
        .0;

    let res = call_uni(&mut owner, &atoms, &ets, "characters_to_binary", &[list]);
    let bytes = read_bin(&owner, res).expect("completed binary");
    assert_eq!(bytes.len(), 32_767 + 2);
    assert!(bytes[..32_767].iter().all(|&b| b == b'a'));
    assert_eq!(&bytes[32_767..], &[0xC3, 0xA9]);
}
