//! OTP 29.1.2 parity tests for `unicode:characters_to_binary/1,2,3` and
//! `unicode:characters_to_list/1,2`: UTF-16BE prefix validation, streaming
//! split multi-byte scalars across binary leaves and cooperative yield
//! boundaries, terminal incomplete binary shape, and Latin-1 output error
//! binary-suffix preservation.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;

use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
use dreamvm_core_bif::{BIF_RAW, BifVal, CoreBifEnv, RegionOwnerBifExt};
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
    call_uni_steps(owner, atoms, ets, name, args, 64).0
}

/// Calls `unicode:Name(Args...)` and resumes any yield with `budget`
/// reductions a step; returns the result and the number of resumed steps.
fn call_uni_steps(
    owner: &mut RegionOwner,
    atoms: &Arc<AtomTable>,
    ets: &Arc<EtsRegistry>,
    name: &str,
    args: &[RawWord],
    budget: u32,
) -> (RawWord, usize) {
    let entry = uni_bif(name, args.len() as u8);
    let mut cold = ColdResourceTable::new();
    owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), atoms, ets);
            let bv: Vec<BifVal<'_>> = args
                .iter()
                .map(|&w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
                .collect();
            let ret = (entry.func)(&mut env, &bv);
            if let Ok(val) = ret.into_result() {
                return (val.raw(BIF_RAW), 0);
            }
            match take_pending_cold_outcome().map(|b| *b) {
                Some(BifColdOutcome::Yield {
                    mut work,
                    mut roots,
                }) => {
                    let mut steps = 0;
                    loop {
                        steps += 1;
                        match work.step(env.ctx, env.meta.atoms, &mut cold, &mut roots, budget) {
                            CoreYieldStep::Complete { result, .. } => return (result, steps),
                            CoreYieldStep::BudgetExhausted { .. } => {}
                            _ => panic!("unexpected yield step"),
                        }
                    }
                }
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

    // Incomplete binary followed by an integer produces
    // `{error, ..., [PendingBin, Rest]}` with `Rest` the list from the integer.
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
    assert_eq!(
        read_list(&owner, rest_elems[1]),
        vec![RawWord::small(b'a' as i64)]
    );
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

fn smalls(owner: &RegionOwner, list: RawWord) -> Vec<u32> {
    read_list(owner, list)
        .into_iter()
        .map(|w| u32::try_from(w.as_small().expect("small")).expect("code point"))
        .collect()
}

/// A binary leaf larger than one step decodes in windows: the conversion
/// yields, and a scalar cut at any window edge is decoded exactly once.
#[test]
fn large_binary_leaves_yield_and_decode_scalars_across_window_edges() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4 * 1024 * 1024, 4096);
    let text = "a\u{e9}\u{20ac}\u{1F600}".repeat(20_000);
    let code_points: Vec<u32> = text.chars().map(u32::from).collect();
    let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let latin1: Vec<u8> = (0..=255u8).cycle().take(150_000).collect();
    let latin1_as_utf8: Vec<u8> = latin1
        .iter()
        .map(|&b| char::from(b))
        .collect::<String>()
        .into_bytes();
    let latin1_atom = RawWord::atom(atoms.intern("latin1"));
    let utf16_atom = RawWord::atom(atoms.intern("utf16"));

    for budget in [1, 7, 64] {
        let bin = alloc_bin(&mut owner, text.as_bytes());
        let z = RawWord::small(i64::from(b'z'));
        let list = alloc_list(&mut owner, &[bin, z]);
        let (res, steps) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[list],
            budget,
        );
        assert!(steps > 1, "budget {budget}: a large leaf yields");
        let mut expected = text.clone().into_bytes();
        expected.push(b'z');
        assert_eq!(read_bin(&owner, res), Some(expected), "budget {budget}");

        let (res, steps) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_list",
            &[bin],
            budget,
        );
        assert!(steps > 1, "budget {budget}: characters_to_list yields");
        assert_eq!(smalls(&owner, res), code_points, "budget {budget}");

        let wide = alloc_bin(&mut owner, &utf16);
        let (res, _) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[wide, utf16_atom],
            budget,
        );
        assert_eq!(read_bin(&owner, res).as_deref(), Some(text.as_bytes()));

        let narrow = alloc_bin(&mut owner, &latin1);
        let (res, _) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[narrow, latin1_atom],
            budget,
        );
        assert_eq!(read_bin(&owner, res), Some(latin1_as_utf8.clone()));
    }
}

/// An invalid or truncated scalar deep in a large leaf ends conversion with
/// the converted prefix and the leaf's unconverted remainder.
#[test]
fn large_binary_leaf_reports_a_deep_error_and_a_terminal_fragment() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4 * 1024 * 1024, 4096);
    let text = "\u{20ac}x".repeat(50_000);
    let error_tag = RawWord::atom(dreamvm_core_word::ATOM_ERROR);
    let incomplete_tag = RawWord::atom(atoms.intern("incomplete"));

    let mut bad = text.clone().into_bytes();
    bad.extend_from_slice(&[0xFF, b't', b'a', b'i', b'l']);
    let bad_bin = alloc_bin(&mut owner, &bad);
    let mut cut = text.clone().into_bytes();
    cut.extend_from_slice(&[0xE2, 0x82]);
    let cut_bin = alloc_bin(&mut owner, &cut);

    for budget in [1, 64] {
        let (res, steps) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[bad_bin],
            budget,
        );
        assert!(steps > 1);
        let (tag, prefix, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, error_tag);
        assert_eq!(read_bin(&owner, prefix).as_deref(), Some(text.as_bytes()));
        assert_eq!(
            read_bin(&owner, rest),
            Some(vec![0xFF, b't', b'a', b'i', b'l'])
        );

        let (res, _) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_list",
            &[bad_bin],
            budget,
        );
        let (tag, prefix, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, error_tag);
        assert_eq!(
            smalls(&owner, prefix),
            text.chars().map(u32::from).collect::<Vec<_>>()
        );
        assert_eq!(
            read_bin(&owner, rest),
            Some(vec![0xFF, b't', b'a', b'i', b'l'])
        );

        let (res, _) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[cut_bin],
            budget,
        );
        let (tag, prefix, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, incomplete_tag);
        assert_eq!(read_bin(&owner, prefix).as_deref(), Some(text.as_bytes()));
        assert_eq!(read_bin(&owner, rest), Some(vec![0xE2, 0x82]));
    }
}

/// Valid UTF-8 given as a sole binary comes back as that binary, also when
/// validating it takes several steps.
#[test]
fn large_valid_utf8_binary_is_returned_itself_after_yielding() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4 * 1024 * 1024, 4096);
    let bin = alloc_bin(&mut owner, "\u{e9}a".repeat(100_000).as_bytes());
    let singleton = alloc_list(&mut owner, &[bin]);
    for input in [bin, singleton] {
        let (res, steps) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[input],
            8,
        );
        assert!(steps > 1);
        assert_eq!(res, bin);
    }
}

/// A malformed scalar cut by a window edge is reported where it starts, with
/// the rest of the leaf, as when the whole leaf is decoded at once.
#[test]
fn malformed_scalar_across_a_window_edge_keeps_its_error_position() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4 * 1024 * 1024, 4096);
    let error_tag = RawWord::atom(dreamvm_core_word::ATOM_ERROR);
    // The first inline window ends a few bytes short of 128 KiB.
    for before in 131_060..131_072 {
        let mut bytes = vec![b'a'; before];
        bytes.extend_from_slice(&[0xE2, 0x82]);
        bytes.extend_from_slice(&[b'x'; 100]);
        let bin = alloc_bin(&mut owner, &bytes);
        let (res, _) = call_uni_steps(&mut owner, &atoms, &ets, "characters_to_list", &[bin], 4);
        let (tag, prefix, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, error_tag, "{before}");
        assert_eq!(read_list(&owner, prefix).len(), before);
        assert_eq!(
            read_bin(&owner, rest).as_deref(),
            Some(&bytes[before..]),
            "{before}"
        );
    }
}

fn alloc_enc_tuple(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    kind: &str,
    endian: &str,
) -> RawWord {
    let (kind, endian) = (
        RawWord::atom(atoms.intern(kind)),
        RawWord::atom(atoms.intern(endian)),
    );
    owner
        .with_bif_ctx(|ctx| ctx.heap.alloc_tuple(&[kind, endian]))
        .unwrap()
        .0
}

/// A UTF-32 scalar completed across two leaves shifts the second leaf's code
/// units off its window edges; a unit cut by a window edge waits for the next
/// window, including `<<254,255,0,0>>`, whose first three bytes cannot end
/// chardata.
#[test]
fn utf32_units_misaligned_with_window_edges_decode_whole() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4 * 1024 * 1024, 4096);
    let enc = alloc_enc_tuple(&mut owner, &atoms, "utf32", "little");
    let mut second = vec![0u8];
    for _ in 0..32_765 {
        second.extend_from_slice(&[65, 0, 0, 0]);
    }
    second.extend_from_slice(&[254, 255, 0, 0, 65, 0, 0, 0]);
    let first = alloc_bin(&mut owner, &[0, 0, 0]);
    let second = alloc_bin(&mut owner, &second);
    let data = alloc_list(&mut owner, &[first, second]);
    let mut expected = vec![0u32];
    expected.extend(std::iter::repeat_n(65, 32_765));
    expected.extend([0xFFFE, 65]);
    for budget in [1, 64] {
        let (list, _) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_list",
            &[data, enc],
            budget,
        );
        assert_eq!(smalls(&owner, list), expected, "budget {budget}");
        let (bin, _) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[data, enc],
            budget,
        );
        let utf8: String = expected.iter().filter_map(|&c| char::from_u32(c)).collect();
        assert_eq!(read_bin(&owner, bin).as_deref(), Some(utf8.as_bytes()));
    }
}

/// `characters_to_binary/3` converts between any encodings in bounded steps.
#[test]
fn characters_to_binary_3_converts_large_input_in_steps() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4 * 1024 * 1024, 4096);
    let utf8 = RawWord::atom(atoms.intern("utf8"));
    let utf16 = RawWord::atom(atoms.intern("utf16"));
    let latin1 = RawWord::atom(atoms.intern("latin1"));
    let utf32le = alloc_enc_tuple(&mut owner, &atoms, "utf32", "little");
    let text = "a\u{e9}\u{20ac}\u{1F600}".repeat(20_000);
    let bin = alloc_bin(&mut owner, text.as_bytes());

    let (res, steps) = call_uni_steps(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[bin, utf8, utf16],
        8,
    );
    assert!(steps > 1);
    let expected: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    assert_eq!(read_bin(&owner, res), Some(expected.clone()));

    let wide = alloc_bin(&mut owner, &expected);
    let (res, steps) = call_uni_steps(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[wide, utf16, utf32le],
        8,
    );
    assert!(steps > 1);
    let expected: Vec<u8> = text
        .chars()
        .flat_map(|c| u32::from(c).to_le_bytes())
        .collect();
    assert_eq!(read_bin(&owner, res), Some(expected));

    // Latin-1 output stops at the first scalar above 255. `unicode.erl`
    // converts a binary longer than 8,192 bytes as a list of parts, so the
    // rest of the leaf comes back in a list.
    let narrow_text = "a\u{e9}".repeat(60_000) + "\u{20ac}z";
    let narrow = alloc_bin(&mut owner, narrow_text.as_bytes());
    let (res, steps) = call_uni_steps(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[narrow, utf8, latin1],
        8,
    );
    assert!(steps > 1);
    let (tag, prefix, rest) = read_tuple3(&owner, res);
    assert_eq!(tag, RawWord::atom(dreamvm_core_word::ATOM_ERROR));
    let expected: Vec<u8> = "a\u{e9}"
        .repeat(60_000)
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap())
        .collect();
    assert_eq!(read_bin(&owner, prefix), Some(expected));
    let rest = read_list(&owner, rest);
    assert_eq!(rest.len(), 1);
    assert_eq!(
        read_bin(&owner, rest[0]).as_deref(),
        Some("\u{20ac}z".as_bytes())
    );
}

/// A whole-byte sub-binary at a bit offset decodes like an aligned one.
#[test]
fn unaligned_binary_leaf_decodes_like_an_aligned_one() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4 * 1024 * 1024, 4096);
    let text = "\u{e9}\u{20ac}x".repeat(40_000);
    // `text` shifted one bit right, after a leading 1 bit.
    let mut shifted = vec![0u8; text.len() + 1];
    for (i, &b) in text.as_bytes().iter().enumerate() {
        shifted[i] |= b >> 1;
        shifted[i + 1] |= b << 7;
    }
    shifted[0] |= 0x80;
    let backing = alloc_bin(&mut owner, &shifted);
    let leaf = owner
        .with_bif_ctx(|ctx| {
            dreamvm_core_heap::binary::sub_bitstring_slice_raw(
                &mut ctx.heap,
                backing,
                1,
                text.len() * 8,
            )
            .unwrap()
        })
        .unwrap()
        .0;
    let z = RawWord::small(i64::from(b'z'));
    let data = alloc_list(&mut owner, &[leaf, z]);
    let (res, steps) = call_uni_steps(&mut owner, &atoms, &ets, "characters_to_binary", &[data], 8);
    assert!(steps > 1);
    assert_eq!(read_bin(&owner, res), Some(format!("{text}z").into_bytes()));
    let (res, _) = call_uni_steps(&mut owner, &atoms, &ets, "characters_to_list", &[leaf], 8);
    assert_eq!(
        smalls(&owner, res),
        text.chars().map(u32::from).collect::<Vec<_>>()
    );
}

/// UTF-16 input converts in `unicode.erl`, which splits a binary into parts
/// of at most 8,192 bytes from where each element starts and joins a
/// character split between two parts into a binary of its own. The
/// remainder keeps those parts, whatever budget each step gets.
#[test]
fn utf16_remainders_keep_unicode_erl_parts_across_steps() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(8 * 1024 * 1024, 4096);
    let utf16 = RawWord::atom(atoms.intern("utf16"));
    let units = |n: usize| [0u8, b'a'].repeat(n);
    let z = RawWord::small(i64::from(b'z'));

    // A surrogate pair straddles the first part edge at byte 8,192, so the
    // later parts start at 8,194 + k * 8,192. A lone low surrogate at byte
    // 300,000 lies in the part 294,914..303,106; pinned OTP leaves
    // `[3,106 bytes, 105,088 bytes, $z]`.
    let mut text = units(4095);
    text.extend_from_slice(&[0xD8, 0, 0xDC, 0]);
    text.extend(units(200_000));
    text[300_000] = 0xDC;
    let len = text.len();
    let leaf = alloc_bin(&mut owner, &text);
    let data = alloc_list(&mut owner, &[leaf, z]);

    // A character split between two nested leaves after the large leaf is
    // joined into one binary at the inner level: pinned OTP leaves
    // `[[<<216,0,0,98>>, <<>>]]`.
    let big = alloc_bin(&mut owner, &units(70_000));
    let high = alloc_bin(&mut owner, &[0xD8]);
    let low = alloc_bin(&mut owner, &[0, 0, b'b']);
    let high = alloc_list(&mut owner, &[high]);
    let low = alloc_list(&mut owner, &[low]);
    let joined = alloc_list(&mut owner, &[big, high, low]);

    for budget in [1, 7, 64] {
        let (res, steps) = call_uni_steps(
            &mut owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[data, utf16],
            budget,
        );
        assert!(steps > 1, "budget {budget}: the conversion yields");
        let (tag, converted, rest) = read_tuple3(&owner, res);
        assert_eq!(tag, RawWord::atom(dreamvm_core_word::ATOM_ERROR));
        assert_eq!(read_bin(&owner, converted).map(|b| b.len()), Some(150_002));
        let rest = read_list(&owner, rest);
        assert_eq!(rest.len(), 3, "budget {budget}");
        assert_eq!(
            read_bin(&owner, rest[0]).as_deref(),
            Some(&text[300_000..303_106]),
            "budget {budget}"
        );
        assert_eq!(
            read_bin(&owner, rest[1]).as_deref(),
            Some(&text[303_106..len]),
            "budget {budget}"
        );
        assert_eq!(rest[2], z);

        for bif in ["characters_to_binary", "characters_to_list"] {
            let (res, steps) =
                call_uni_steps(&mut owner, &atoms, &ets, bif, &[joined, utf16], budget);
            assert!(steps > 1, "budget {budget}: {bif} yields");
            let (tag, _, rest) = read_tuple3(&owner, res);
            assert_eq!(tag, RawWord::atom(dreamvm_core_word::ATOM_ERROR));
            let rest = read_list(&owner, rest);
            assert_eq!(rest.len(), 1, "budget {budget}: {bif}");
            let inner = read_list(&owner, rest[0]);
            assert_eq!(inner.len(), 2, "budget {budget}: {bif}");
            assert_eq!(read_bin(&owner, inner[0]), Some(vec![0xD8, 0, 0, b'b']));
            assert_eq!(read_bin(&owner, inner[1]), Some(Vec::new()));
        }
    }
}

#[test]
fn utf8_incomplete_vs_error_classification_and_chunk_splits_match_otp29() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(8192, 512);

    let utf8 = RawWord::atom(atoms.intern("utf8"));
    let utf16 = RawWord::atom(atoms.intern("utf16"));
    let inc_atom = RawWord::atom(atoms.intern("incomplete"));
    let err_atom = RawWord::atom(atoms.intern("error"));

    // Pinned OTP 29 (`erl_unicode.c::check_leftovers` and `unicode.erl::cbv/2`)
    // classifies truncated UTF-8 prefixes by lead and continuation bit patterns:
    // 1-byte leads 0xC0..=0xF7 are `incomplete`; 0x80..=0xBF and 0xF8..=0xFF are `error`.
    for b in 0xC0u8..=0xF7 {
        let bin = alloc_bin(&mut owner, &[b]);
        for (bif, args) in [
            ("characters_to_binary", vec![bin]),
            ("characters_to_list", vec![bin]),
            ("characters_to_binary", vec![bin, utf8, utf16]),
        ] {
            let res = call_uni(&mut owner, &atoms, &ets, bif, &args);
            let (tag, _, rest) = read_tuple3(&owner, res);
            assert_eq!(tag, inc_atom, "{bif}({b:#04x}) must be incomplete in OTP");
            assert_eq!(read_bin(&owner, rest), Some(vec![b]));
        }
    }
    for b in (0x80u8..=0xBF).chain(0xF8u8..=0xFF) {
        let bin = alloc_bin(&mut owner, &[b]);
        for (bif, args) in [
            ("characters_to_binary", vec![bin]),
            ("characters_to_list", vec![bin]),
            ("characters_to_binary", vec![bin, utf8, utf16]),
        ] {
            let res = call_uni(&mut owner, &atoms, &ets, bif, &args);
            let (tag, _, rest) = read_tuple3(&owner, res);
            assert_eq!(tag, err_atom, "{bif}({b:#04x}) must be error in OTP");
            assert_eq!(read_bin(&owner, rest), Some(vec![b]));
        }
    }

    // 2-byte and 3-byte truncated prefixes: valid continuation bytes are `incomplete`;
    // non-continuation bytes are immediately `error`.
    let incomplete_prefixes: &[&[u8]] = &[
        &[0xE0, 0x80],
        &[0xE0, 0x9F],
        &[0xE0, 0xA0],
        &[0xED, 0x80],
        &[0xED, 0x9F],
        &[0xED, 0xA0],
        &[0xF0, 0x80],
        &[0xF0, 0x90],
        &[0xF0, 0x90, 0x80],
        &[0xF4, 0x80],
        &[0xF4, 0x8F],
        &[0xF4, 0x90],
        &[0xF4, 0x90, 0x80],
        &[0xF5, 0x80, 0x80],
    ];
    for &seq in incomplete_prefixes {
        let bin = alloc_bin(&mut owner, seq);
        for (bif, args) in [
            ("characters_to_binary", vec![bin]),
            ("characters_to_list", vec![bin]),
            ("characters_to_binary", vec![bin, utf8, utf16]),
        ] {
            let res = call_uni(&mut owner, &atoms, &ets, bif, &args);
            let (tag, _, rest) = read_tuple3(&owner, res);
            assert_eq!(tag, inc_atom, "{bif}({seq:02x?}) must be incomplete");
            assert_eq!(read_bin(&owner, rest), Some(seq.to_vec()));
        }
    }

    let error_prefixes: &[&[u8]] = &[
        &[0xC0, 0x00],
        &[0xC0, 0x80],
        &[0xE0, 0x00],
        &[0xE0, 0x80, 0x80],
        &[0xED, 0xA0, 0x80],
        &[0xF0, 0x00, 0x80],
        &[0xF0, 0x80, 0xC0],
        &[0xF0, 0x80, 0x80, 0x80],
        &[0xF4, 0x90, 0x80, 0x80],
        &[0xF5, 0x80, 0x80, 0x80],
    ];
    for &seq in error_prefixes {
        let bin = alloc_bin(&mut owner, seq);
        for (bif, args) in [
            ("characters_to_binary", vec![bin]),
            ("characters_to_list", vec![bin]),
            ("characters_to_binary", vec![bin, utf8, utf16]),
        ] {
            let res = call_uni(&mut owner, &atoms, &ets, bif, &args);
            let (tag, _, rest) = read_tuple3(&owner, res);
            assert_eq!(tag, err_atom, "{bif}({seq:02x?}) must be error");
            assert_eq!(read_bin(&owner, rest), Some(seq.to_vec()));
        }
    }

    // Mid-iolist split chunks: invalid completed sequences fail with `error`,
    // while valid split sequences succeed.
    let split_errors: &[(&[u8], &[u8])] = &[
        (&[0xED, 0xA0], &[0x80]),
        (&[0xE0, 0x80], &[0x80]),
        (&[0xF0, 0x80], &[0x80, 0x80]),
        (&[0xF4, 0x90], &[0x80, 0x80]),
        (&[0xC0], &[0x80]),
    ];
    for &(head, tail) in split_errors {
        let b1 = alloc_bin(&mut owner, head);
        let b2 = alloc_bin(&mut owner, tail);
        let list = alloc_list(&mut owner, &[b1, b2]);
        for bif in ["characters_to_binary", "characters_to_list"] {
            let res = call_uni(&mut owner, &atoms, &ets, bif, &[list]);
            let (tag, _, _) = read_tuple3(&owner, res);
            assert_eq!(tag, err_atom, "{bif}([{head:02x?}, {tail:02x?}]) -> error");
        }
    }

    // Valid split Euro sign `[<<0xE2, 0x82>>, <<0xAC>>]` decodes cleanly.
    let e1 = alloc_bin(&mut owner, &[0xE2, 0x82]);
    let e2 = alloc_bin(&mut owner, &[0xAC]);
    let euro_list = alloc_list(&mut owner, &[e1, e2]);
    let euro_bin = call_uni(
        &mut owner,
        &atoms,
        &ets,
        "characters_to_binary",
        &[euro_list],
    );
    assert_eq!(read_bin(&owner, euro_bin), Some(vec![0xE2, 0x82, 0xAC]));
    let euro_cps = call_uni(&mut owner, &atoms, &ets, "characters_to_list", &[euro_list]);
    assert_eq!(
        read_list(&owner, euro_cps)
            .into_iter()
            .map(|w| w.as_small().unwrap())
            .collect::<Vec<_>>(),
        vec![0x20AC]
    );
}

/// A Latin-1 output failure is reported with the bytes converted before it,
/// even when the input has a later error or an incomplete tail. Each case is
/// what the pinned OTP's `unicode:characters_to_binary(Input, utf8, latin1)`
/// returns.
#[test]
fn latin1_output_failure_keeps_earlier_output_ahead_of_a_later_input_error() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(4096, 256);
    let utf8 = RawWord::atom(atoms.intern("utf8"));
    let latin1 = RawWord::atom(atoms.intern("latin1"));
    let error = RawWord::atom(atoms.intern("error"));
    let euro: &[u8] = &[0xE2, 0x82, 0xAC];

    let convert = |input: RawWord, owner: &mut RegionOwner| {
        let res = call_uni(
            owner,
            &atoms,
            &ets,
            "characters_to_binary",
            &[input, utf8, latin1],
        );
        let (tag, converted, rest) = read_tuple3(owner, res);
        assert_eq!(tag, error, "an output failure is an `error` result");
        (read_bin(owner, converted).expect("binary"), rest)
    };

    // <<"a", Euro, 255>>: the output failure at Euro comes before the bad byte.
    let input = alloc_bin(&mut owner, &[b"a", euro, &[0xFF]].concat());
    let (converted, rest) = convert(input, &mut owner);
    assert_eq!(converted, b"a");
    assert_eq!(read_bin(&owner, rest), Some([euro, &[0xFF]].concat()));

    // <<"a", e-acute, Euro, 16#E2>>: the same with an incomplete tail.
    let input = alloc_bin(&mut owner, &[b"a\xC3\xA9", euro, &[0xE2]].concat());
    let (converted, rest) = convert(input, &mut owner);
    assert_eq!(converted, [b'a', 0xE9]);
    assert_eq!(read_bin(&owner, rest), Some([euro, &[0xE2]].concat()));

    // [$a, 16#100, <<16#E2>>]: a code point above 255 given as an integer.
    let tail = alloc_bin(&mut owner, &[0xE2]);
    let input = alloc_list(
        &mut owner,
        &[RawWord::small(i64::from(b'a')), RawWord::small(0x100), tail],
    );
    let (converted, rest) = convert(input, &mut owner);
    assert_eq!(converted, b"a");
    let parts = read_list(&owner, rest);
    assert_eq!(parts.len(), 2);
    assert_eq!(read_list(&owner, parts[0]), [RawWord::small(0x100)]);
    assert_eq!(read_bin(&owner, parts[1]), Some(vec![0xE2]));

    // [<<"a">>, <<255>>, 16#100]: here the input error is the earlier failure.
    let (a, bad) = (alloc_bin(&mut owner, b"a"), alloc_bin(&mut owner, &[0xFF]));
    let input = alloc_list(&mut owner, &[a, bad, RawWord::small(0x100)]);
    let (converted, rest) = convert(input, &mut owner);
    assert_eq!(converted, b"a");
    let parts = read_list(&owner, rest);
    assert_eq!(read_bin(&owner, parts[0]), Some(vec![0xFF]));
    assert_eq!(parts[1], RawWord::small(0x100));
}
