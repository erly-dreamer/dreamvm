#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_bif_stdlib::{
    EXT_STDLIB_BIF_TABLE, ExtStdlibBifRegistry, bif_binary_to_integer, bif_binary_to_integer_base,
    bif_binary_to_list, bif_binary_to_list_range, bif_erts_internal_map_next,
    bif_integer_to_binary, bif_integer_to_binary_10, bif_integer_to_list, bif_integer_to_list_10,
    bif_iolist_size, bif_list_to_integer, bif_list_to_integer_base, bif_list_to_tuple,
    bif_lists_append, bif_lists_flatten, bif_maps_from_list, bif_maps_keys, bif_maps_to_list,
    bif_maps_values, bif_tuple_to_list,
};
use dreamvm_core_bif::registry::CORE_BIF_TABLE;
use dreamvm_core_bif::{BIF_RAW, BifErr, BifVal, CoreBifEnv, CoreBifRegistry, RegionOwnerBifExt};
use dreamvm_core_heap::binary::{
    alloc_binary_raw, alloc_writable_bin_raw, read_binary, read_bits_be_u64,
    sub_bitstring_slice_raw,
};
use dreamvm_core_heap::bs_create::{
    BSF_LITTLE, BsCreateErr, BsCreateErrKind, BsCreateSeg, BsFailInfo, BsFailValue,
    bs_create_bin_raw,
};
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::{AllocCategory, Binary, RegionOwner};
use dreamvm_core_word::{
    AtomTable, HDR_FLATMAP, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN,
    HDR_SUBTAG_MASK, RawWord, SMALL_MAX, SMALL_MIN, TAG_CONS, TAG_TUPLE,
};

/// Serializes tests in this integration binary that inspect global `Binary::live_bytes()`.
static BINARY_ACCOUNTING_GUARD: Mutex<()> = Mutex::new(());

fn run_erl(expr: &str) -> String {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let mut cmd = Command::new(erl);
    cmd.args([
        "-noshell",
        "-eval",
        expr,
        "-env",
        "ERL_CRASH_DUMP",
        "/dev/null",
    ])
    .stdin(std::process::Stdio::null());
    let out = dreamvm_test_toolchain::output_bounded(&mut cmd, Duration::from_secs(30));
    assert!(
        out.status.success(),
        "erl exited with {:?}\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn parse_csv_u8(s: &str) -> Vec<u8> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split(',')
        .map(|tok| tok.trim().parse::<u8>().unwrap())
        .collect()
}

fn read_bitstring_bits(owner: &RegionOwner, raw: RawWord) -> (Vec<u8>, usize) {
    owner
        .with_turn_read(raw, |read, bw| {
            let s = read.space_slice(raw.0);
            let idx = raw.ptr_index();
            let hdr = s[idx].0;
            let total_bits = match hdr & HDR_SUBTAG_MASK {
                HDR_HEAP_BIN | HDR_REFC_BIN => RawWord::header_payload(hdr) * 8,
                HDR_SUB_BIN => {
                    let (rem_bits, _) = RawWord::sub_bin_rem_bits(hdr);
                    (s[idx + 3].0 as usize) * 8 + (rem_bits as usize)
                }
                _ => panic!("unexpected non-binary header: {hdr:#x}"),
            };
            let total_bytes = total_bits.div_ceil(8);
            let mut out = Vec::with_capacity(total_bytes);
            let mut pos = 0;
            while pos < total_bits {
                let chunk = (total_bits - pos).min(8);
                let v = read_bits_be_u64(read, bw, pos, chunk).unwrap() as u8;
                out.push(v << (8 - chunk));
                pos += chunk;
            }
            (out, total_bits)
        })
        .unwrap()
}

fn read_proper_list(owner: &RegionOwner, list: RawWord) -> Vec<RawWord> {
    owner
        .with_turn_read(list, |read, bw| {
            let mut out = Vec::new();
            let mut cur = bw;
            while !cur.raw().is_nil() {
                let (h, t) = read.as_cons(cur).expect("proper list cons");
                out.push(h.raw());
                cur = t;
            }
            out
        })
        .unwrap()
}

fn read_byte_string(owner: &RegionOwner, list: RawWord) -> Vec<u8> {
    read_proper_list(owner, list)
        .into_iter()
        .map(|w| u8::try_from(w.as_small().expect("small integer")).expect("byte value"))
        .collect()
}

fn build_list(owner: &mut RegionOwner, elems: &[RawWord], tail: RawWord) -> RawWord {
    owner
        .with_heap_mut(|heap| {
            let mut acc = tail;
            for &e in elems.iter().rev() {
                acc = heap.alloc_cons(e, acc);
            }
            acc
        })
        .unwrap()
        .0
}

#[test]
fn stdlib_ext_conversions_lists_maps_and_map_next_match_otp29() {
    let _guard = BINARY_ACCOUNTING_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let iterator_atom = atoms.intern("iterator");
    let none_atom = atoms.intern("none");

    // Probe OTP 29 `erl` for expected values!
    let erl_script = r#"
      io:format("i2b_0: ~s~n", [integer_to_binary(0)]),
      io:format("i2b_neg: ~s~n", [integer_to_binary(-42, 16)]),
      io:format("i2b_36: ~s~n", [integer_to_binary(1295, 36)]),
      io:format("b2i_plus: ~p~n", [binary_to_integer(<<"+ff">>, 16)]),
      io:format("b2i_neg0: ~p~n", [binary_to_integer(<<"-0">>)]),
      io:format("seq_empty1: ~p~n", [lists:seq(5, 4)]),
      io:format("seq_empty2: ~p~n", [lists:seq(5, 3, 2)]),
      io:format("seq_empty3: ~p~n", [lists:seq(5, 7, -2)]),
      io:format("seq_zero: ~p~n", [lists:seq(5, 5, 0)]),
      io:format("seq_step: ~p~n", [lists:seq(10, 2, -3)]),
      io:format("flatten: ~p~n", [lists:flatten([[1, []], [2, [3, 4]], 5])]),
      io:format("iolist: ~p~n", [iolist_size([1, [<<"ab">> | <<"cd">>], 255])]),
      io:format("b2l_range: ~p~n", [binary_to_list(<<"abcdef">>, 2, 5)]),
      halt().
    "#;
    let erl_out = run_erl(erl_script);
    let otp: BTreeMap<&str, &str> = erl_out.lines().filter_map(|l| l.split_once(": ")).collect();

    let mut owner = RegionOwner::with_capacity(65536, 8192);

    owner
        .with_bif_ctx(|ctx| {
            // integer_to_binary /1, /2 across bases 2..=36
            let b0 = bif_integer_to_binary_10(ctx, BifVal::small(BIF_RAW, 0))
                .into_result()
                .unwrap();
            let bm42 =
                bif_integer_to_binary(ctx, BifVal::small(BIF_RAW, -42), BifVal::small(BIF_RAW, 16))
                    .into_result()
                    .unwrap();
            let b36 = bif_integer_to_binary(
                ctx,
                BifVal::small(BIF_RAW, 1295),
                BifVal::small(BIF_RAW, 36),
            )
            .into_result()
            .unwrap();

            assert_eq!(
                bif_binary_to_integer(ctx, b0)
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(0)
            );
            assert_eq!(
                bif_binary_to_integer_base(ctx, bm42, BifVal::small(BIF_RAW, 16))
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(-42)
            );
            assert_eq!(
                bif_binary_to_integer_base(ctx, b36, BifVal::small(BIF_RAW, 36))
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(1295)
            );

            // Test every base 2..=36 roundtrip + SMALL_MIN / SMALL_MAX!
            for base in 2..=36i64 {
                for &v in &[0i64, 1, -1, 123456, -987654, SMALL_MIN, SMALL_MAX] {
                    let bin = bif_integer_to_binary(
                        ctx,
                        BifVal::small(BIF_RAW, v),
                        BifVal::small(BIF_RAW, base),
                    )
                    .into_result()
                    .unwrap();
                    let parsed = bif_binary_to_integer_base(ctx, bin, BifVal::small(BIF_RAW, base))
                        .into_result()
                        .unwrap();
                    assert_eq!(parsed.as_small(), Some(v), "base={base} v={v}");

                    let lst = bif_integer_to_list(
                        ctx,
                        BifVal::small(BIF_RAW, v),
                        BifVal::small(BIF_RAW, base),
                    )
                    .into_result()
                    .unwrap();
                    let parsed_l = bif_list_to_integer_base(ctx, lst, BifVal::small(BIF_RAW, base))
                        .into_result()
                        .unwrap();
                    assert_eq!(parsed_l.as_small(), Some(v), "list base={base} v={v}");
                }
            }

            // OTP binary_to_integer edge cases: +ff, -0, bad base, empty, whitespace
            let b_plus_ff = ctx.binary(b"+ff");
            assert_eq!(
                bif_binary_to_integer_base(ctx, b_plus_ff, BifVal::small(BIF_RAW, 16))
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(otp["b2i_plus"].parse::<i64>().unwrap())
            );
            let b_neg0 = ctx.binary(b"-0");
            assert_eq!(
                bif_binary_to_integer(ctx, b_neg0)
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(otp["b2i_neg0"].parse::<i64>().unwrap())
            );
            let b_empty = ctx.binary(b"");
            let b_space = ctx.binary(b" 10");
            assert_eq!(
                bif_binary_to_integer(ctx, b_empty).into_result(),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                bif_binary_to_integer(ctx, b_space).into_result(),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                bif_integer_to_binary(ctx, BifVal::small(BIF_RAW, 10), BifVal::small(BIF_RAW, 1))
                    .into_result(),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                bif_integer_to_binary(ctx, BifVal::small(BIF_RAW, 10), BifVal::small(BIF_RAW, 37))
                    .into_result(),
                Err(BifErr::BadArg)
            );

            // integer_to_list_10 / list_to_integer
            let l10 = bif_integer_to_list_10(ctx, BifVal::small(BIF_RAW, -2026))
                .into_result()
                .unwrap();
            assert_eq!(
                bif_list_to_integer(ctx, l10)
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(-2026)
            );

            // Check formatted bytes match erl strings
            let b_m42_bytes = {
                let s = dreamvm_core_heap::bs_match::extract_aligned_bytes_in_heap(
                    &ctx.heap,
                    bm42.raw(dreamvm_core_bif::BIF_RAW),
                )
                .unwrap();
                String::from_utf8(s).unwrap()
            };
            assert_eq!(b_m42_bytes, otp["i2b_neg"]);
            let b_36_bytes = {
                let s = dreamvm_core_heap::bs_match::extract_aligned_bytes_in_heap(
                    &ctx.heap,
                    b36.raw(dreamvm_core_bif::BIF_RAW),
                )
                .unwrap();
                String::from_utf8(s).unwrap()
            };
            assert_eq!(b_36_bytes, otp["i2b_36"]);

            // tuple_to_list / list_to_tuple
            let t0 = BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::EMPTY_TUPLE);
            assert!(
                bif_tuple_to_list(ctx, t0)
                    .into_result()
                    .unwrap()
                    .raw(dreamvm_core_bif::BIF_RAW)
                    .is_nil()
            );
            assert_eq!(
                bif_list_to_tuple(ctx, BifVal::nil())
                    .into_result()
                    .unwrap()
                    .raw(dreamvm_core_bif::BIF_RAW),
                RawWord::EMPTY_TUPLE
            );
            let t4 = ctx.tuple(&[
                BifVal::small(BIF_RAW, 10),
                BifVal::small(BIF_RAW, 20),
                BifVal::small(BIF_RAW, 30),
                BifVal::small(BIF_RAW, 40),
            ]);
            let l4 = bif_tuple_to_list(ctx, t4).into_result().unwrap();
            let t4_rt = bif_list_to_tuple(ctx, l4).into_result().unwrap();
            assert_ne!(t4_rt.raw(dreamvm_core_bif::BIF_RAW), RawWord::EMPTY_TUPLE);
            assert_eq!(
                t4_rt.raw(dreamvm_core_bif::BIF_RAW).tag(),
                dreamvm_core_word::TAG_TUPLE
            );

            // binary_to_list/1,3
            let b_abcdef = ctx.binary(b"abcdef");
            let l_full = bif_binary_to_list(ctx, b_abcdef).into_result().unwrap();
            assert_eq!(l_full.raw(dreamvm_core_bif::BIF_RAW).tag(), TAG_CONS);
            let l_sub = bif_binary_to_list_range(
                ctx,
                b_abcdef,
                BifVal::small(BIF_RAW, 2),
                BifVal::small(BIF_RAW, 5),
            )
            .into_result()
            .unwrap();
            let tup_sub = bif_list_to_tuple(ctx, l_sub).into_result().unwrap();
            assert_eq!(tup_sub.raw(dreamvm_core_bif::BIF_RAW).tag(), TAG_TUPLE);
            assert_eq!(
                bif_binary_to_list_range(
                    ctx,
                    b_abcdef,
                    BifVal::small(BIF_RAW, 4),
                    BifVal::small(BIF_RAW, 2)
                )
                .into_result(),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                bif_binary_to_list_range(
                    ctx,
                    b_abcdef,
                    BifVal::small(BIF_RAW, 1),
                    BifVal::small(BIF_RAW, 0)
                )
                .into_result(),
                Err(BifErr::BadArg)
            );

            // iolist_size/1
            let ab = ctx.binary(b"ab");
            let cd = ctx.binary(b"cd");
            let inner = ctx.cons(ab, cd);
            let c3 = ctx.cons(BifVal::small(BIF_RAW, 255), BifVal::nil());
            let c2 = ctx.cons(inner, c3);
            let iolist = ctx.cons(BifVal::small(BIF_RAW, 1), c2);
            assert_eq!(
                bif_iolist_size(ctx, iolist)
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(otp["iolist"].parse::<i64>().unwrap())
            );
            // Bitstring in iolist -> BadArg
            let bit3 = BifVal::from_raw_unchecked_call(
                BIF_RAW,
                sub_bitstring_slice_raw(&mut ctx.heap, ab.raw(dreamvm_core_bif::BIF_RAW), 0, 3)
                    .unwrap(),
            );
            assert_eq!(
                bif_iolist_size(ctx, bit3).into_result(),
                Err(BifErr::BadArg)
            );

            // lists:append/2
            assert_eq!(
                bif_lists_append(ctx, BifVal::nil(), BifVal::small(BIF_RAW, 42))
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(42)
            );
            let improper_lhs = ctx.cons(BifVal::small(BIF_RAW, 1), BifVal::small(BIF_RAW, 2));
            assert_eq!(
                bif_lists_append(ctx, improper_lhs, BifVal::nil()).into_result(),
                Err(BifErr::BadArg)
            );
        })
        .unwrap();

    // Verify lists:flatten/1, binary_to_list/3 contents via TurnRead!
    let (flat_l, b2l_l) = owner
        .with_bif_ctx(|ctx| {
            let l34 = {
                let c4 = ctx.cons(BifVal::small(BIF_RAW, 4), BifVal::nil());
                ctx.cons(BifVal::small(BIF_RAW, 3), c4)
            };
            let l234 = {
                let cl = ctx.cons(l34, BifVal::nil());
                ctx.cons(BifVal::small(BIF_RAW, 2), cl)
            };
            let l1e = {
                let ce = ctx.cons(BifVal::nil(), BifVal::nil());
                ctx.cons(BifVal::small(BIF_RAW, 1), ce)
            };
            let nested = {
                let c5 = ctx.cons(BifVal::small(BIF_RAW, 5), BifVal::nil());
                let c_l234 = ctx.cons(l234, c5);
                ctx.cons(l1e, c_l234)
            };
            let flat_l = bif_lists_flatten(ctx, nested)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let b_abcdef = ctx.binary(b"abcdef");
            let b2l_l = bif_binary_to_list_range(
                ctx,
                b_abcdef,
                BifVal::small(BIF_RAW, 2),
                BifVal::small(BIF_RAW, 5),
            )
            .into_result()
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW);
            (flat_l, b2l_l)
        })
        .unwrap()
        .0;

    let flat_vals: Vec<i64> = read_proper_list(&owner, flat_l)
        .into_iter()
        .map(|w| w.as_small().unwrap())
        .collect();
    assert_eq!(flat_vals, vec![1, 2, 3, 4, 5]);

    assert_eq!(read_byte_string(&owner, b2l_l), b"bcde");

    // Verify maps:from_list/1, keys/1, values/1, to_list/1, erts_internal:map_next/3 on 10 keys (FlatMap) and 50 keys (HAMT)!
    let mut kv10_raw = Vec::new();
    for i in 1..=10i64 {
        let a = atoms.intern(&format!("k{i}"));
        let tup = owner
            .with_heap_mut(|h| h.alloc_tuple2(RawWord::atom(a), RawWord::small(i * 10)))
            .unwrap()
            .0;
        kv10_raw.push(tup);
    }
    // Add duplicate key `k1 => 999` at end (last wins!)
    let k1_dup = owner
        .with_heap_mut(|h| h.alloc_tuple2(RawWord::atom(atoms.intern("k1")), RawWord::small(999)))
        .unwrap()
        .0;
    kv10_raw.push(k1_dup);
    let list10 = build_list(&mut owner, &kv10_raw, RawWord::nil());

    let (map10, keys10, vals10, tolist10) = owner
        .with_bif_ctx(|ctx| {
            let m = bif_maps_from_list(ctx, Some(&atoms), ctx.brand_raw(list10))
                .into_result()
                .unwrap();
            let ks = bif_maps_keys(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let vs = bif_maps_values(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let tl = bif_maps_to_list(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            (m.raw(dreamvm_core_bif::BIF_RAW), ks, vs, tl)
        })
        .unwrap()
        .0;

    owner
        .with_turn_read(map10, |read, bw| {
            let hdr = read.space_slice(bw.raw().0)[bw.raw().ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_FLATMAP);
        })
        .unwrap();
    let ks10 = read_proper_list(&owner, keys10);
    let vs10 = read_proper_list(&owner, vals10);
    let tl10 = read_proper_list(&owner, tolist10);
    assert_eq!(ks10.len(), 10);
    assert_eq!(vs10.len(), 10);
    assert_eq!(tl10.len(), 10);
    let mut seen10: BTreeMap<u32, i64> = BTreeMap::new();
    for (&k, &v) in ks10.iter().zip(vs10.iter()) {
        seen10.insert(k.as_atom().unwrap(), v.as_small().unwrap());
    }
    assert_eq!(seen10[&atoms.intern("k1")], 999);
    assert_eq!(seen10[&atoms.intern("k10")], 100);

    // 50 keys -> HAMT promotion + erts_internal:map_next/3 chunked cursor iteration!
    let mut kv50_raw = Vec::new();
    for i in 1..=50i64 {
        let tup = owner
            .with_heap_mut(|h| h.alloc_tuple2(RawWord::small(i), RawWord::small(i * 100)))
            .unwrap()
            .0;
        kv50_raw.push(tup);
    }
    let list50 = build_list(&mut owner, &kv50_raw, RawWord::nil());

    let (map50, keys50, vals50) = owner
        .with_bif_ctx(|ctx| {
            let m = bif_maps_from_list(ctx, Some(&atoms), ctx.brand_raw(list50))
                .into_result()
                .unwrap();
            let ks = bif_maps_keys(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let vs = bif_maps_values(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            (m.raw(dreamvm_core_bif::BIF_RAW), ks, vs)
        })
        .unwrap()
        .0;

    owner
        .with_turn_read(map50, |read, bw| {
            let hdr = read.space_slice(bw.raw().0)[bw.raw().ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_HAMT_NODE);
        })
        .unwrap();

    let ks50 = read_proper_list(&owner, keys50);
    let vs50 = read_proper_list(&owner, vals50);
    assert_eq!(ks50.len(), 50);
    assert_eq!(vs50.len(), 50);

    // Drain all 50 keys via `erts_internal:map_next/3` cursor chunks (`0 -> chunk1 -> [32|map] -> chunk2 -> none`)!
    let mut drained: BTreeMap<i64, i64> = BTreeMap::new();
    let mut cursor = owner
        .with_bif_ctx(|ctx| {
            bif_erts_internal_map_next(
                ctx,
                None,
                BifVal::small(BIF_RAW, 0),
                ctx.brand_raw(map50),
                BifVal::atom(BIF_RAW, iterator_atom),
                iterator_atom,
                none_atom,
            )
            .into_result()
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW)
        })
        .unwrap()
        .0;

    loop {
        if cursor == RawWord::atom(none_atom) {
            break;
        }
        enum Step {
            Entry(i64, i64, RawWord),
            NextPos(i64, RawWord),
        }
        let step = owner
            .with_turn_read(cursor, |read, bw| {
                if cursor.tag() == TAG_TUPLE {
                    let k = read
                        .tuple_element_1based(bw, 1)
                        .unwrap()
                        .as_small()
                        .unwrap();
                    let v = read
                        .tuple_element_1based(bw, 2)
                        .unwrap()
                        .as_small()
                        .unwrap();
                    let next = read.tuple_element_1based(bw, 3).unwrap().raw();
                    Step::Entry(k, v, next)
                } else {
                    let (pos_w, map_w) = read.as_cons(bw).unwrap();
                    assert_eq!(map_w.raw(), map50);
                    Step::NextPos(pos_w.as_small().unwrap(), map_w.raw())
                }
            })
            .unwrap();

        match step {
            Step::Entry(k, v, next) => {
                assert_eq!(drained.insert(k, v), None, "map_next emitted key {k} twice");
                cursor = next;
            }
            Step::NextPos(pos, m) => {
                cursor = owner
                    .with_bif_ctx(|ctx| {
                        bif_erts_internal_map_next(
                            ctx,
                            None,
                            BifVal::small(BIF_RAW, pos),
                            ctx.brand_raw(m),
                            BifVal::atom(BIF_RAW, iterator_atom),
                            iterator_atom,
                            none_atom,
                        )
                        .into_result()
                        .unwrap()
                        .raw(dreamvm_core_bif::BIF_RAW)
                    })
                    .unwrap()
                    .0;
            }
        }
    }
    assert_eq!(drained.len(), 50);
    for i in 1..=50i64 {
        assert_eq!(drained[&i], i * 100);
    }

    // Verify all 23 extended BIFs resolve & dispatch cleanly via `ExtStdlibBifRegistry`!
    assert_eq!(EXT_STDLIB_BIF_TABLE.len(), 23);
    for entry in EXT_STDLIB_BIF_TABLE {
        let m_atom = atoms.intern(entry.module);
        let f_atom = atoms.intern(entry.name);
        let slot = ExtStdlibBifRegistry::resolve_atoms(&atoms, m_atom, f_atom, entry.arity)
            .expect("registered in EXT_STDLIB_BIF_TABLE");
        assert_eq!(EXT_STDLIB_BIF_TABLE[slot].name, entry.name);
        // The VM-wide registry selects this crate's implementation for the
        // same name, not a colliding entry elsewhere.
        let core_slot = CoreBifRegistry::resolve_atoms(&atoms, m_atom, f_atom, entry.arity)
            .expect("ext entry resolves in the VM registry");
        let selected = CORE_BIF_TABLE.get(core_slot).unwrap_or_else(|| {
            &CoreBifRegistry::contrib_bif_entries()[core_slot - CORE_BIF_TABLE.len()]
        });
        assert!(
            std::ptr::fn_addr_eq(selected.func, entry.func),
            "{}:{}/{} resolves to another implementation",
            entry.module,
            entry.name,
            entry.arity
        );
    }

    let slot_append = ExtStdlibBifRegistry::resolve_by_names("lists", "append", 2).unwrap();
    let append_res = owner
        .with_bif_ctx(|ctx| {
            let c2 = ctx.cons(BifVal::small(BIF_RAW, 2), BifVal::nil());
            let lhs = ctx.cons(BifVal::small(BIF_RAW, 1), c2);
            let rhs = ctx.cons(BifVal::small(BIF_RAW, 3), BifVal::nil());
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            ExtStdlibBifRegistry::call(slot_append, &mut env, &[lhs, rhs])
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW)
        })
        .unwrap()
        .0;
    let seq_nums: Vec<i64> = read_proper_list(&owner, append_res)
        .into_iter()
        .map(|w| w.as_small().unwrap())
        .collect();
    assert_eq!(seq_nums, vec![1, 2, 3]);
}

#[test]
fn bs_create_and_stdlib_overflow_scratch_and_self_append() {
    let _guard = BINARY_ACCOUNTING_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(2, 64);

    // Force OverflowScratch during bs_create_bin (2-word Young fills immediately!)
    let (mut spilled_bits, ov1) = owner
        .with_heap_mut(|heap| {
            let segs = [
                BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(5),
                    value: RawWord::small(0b10110),
                },
                BsCreateSeg::String {
                    seg: 2,
                    bytes: b"hi",
                },
            ];
            bs_create_bin_raw(heap, &segs, &mut 0).unwrap()
        })
        .unwrap();
    assert!(ov1.is_some());
    owner.collect_minor(core::slice::from_mut(&mut spilled_bits), ov1.as_ref());
    let (bits_bytes, total_bits) = read_bitstring_bits(&owner, spilled_bits);
    assert_eq!(total_bits, 21);
    assert_eq!(bits_bytes, vec![0b1011_0011, 0b0100_0011, 0b0100_1000]);

    // Self-aliased append (`<<Acc/binary, Acc/binary>>`) on WritableBin!
    let mut owner2 = RegionOwner::with_capacity(64, 64);
    let (doubled, ov2) = owner2
        .with_heap_mut(|heap| {
            let acc = alloc_writable_bin_raw(heap, b"abc", 64);
            let segs = [
                BsCreateSeg::Append {
                    seg: 1,
                    unit: 8,
                    private: true,
                    value: acc,
                },
                BsCreateSeg::Binary {
                    seg: 2,
                    unit: 8,
                    size: None,
                    value: acc,
                },
            ];
            bs_create_bin_raw(heap, &segs, &mut 0).unwrap()
        })
        .unwrap();
    assert!(ov2.is_none());
    owner2
        .with_turn_read(doubled, |read, bw| {
            assert_eq!(read_binary(read, bw).unwrap().as_slice(), b"abcabc");
        })
        .unwrap();

    // Boxed binary keys in maps:from_list/1 + iolist_size over OverflowScratch binary!
    // Allocate `key_b` BEFORE `key_a` inside `OverflowScratch` (`capacity = 2`) so raw scratch
    // indices are in reverse order of lexicographical binary order (`key_b < key_a` by raw index).
    let mut owner3 = RegionOwner::with_capacity(2, 64);
    let ((iolist_sz, mut ks_raw, mut vs_raw), ov3) = owner3
        .with_bif_ctx(|ctx| {
            let ov_bin = ctx.binary(b"hello_ov");
            let list = ctx.cons(ov_bin, BifVal::nil());
            let sz = bif_iolist_size(ctx, list)
                .into_result()
                .unwrap()
                .as_small()
                .unwrap();

            let k2 = ctx.binary(b"key_b");
            let k1 = ctx.binary(b"key_a");
            let k1_dup = ctx.binary(b"key_a");
            let p1 = ctx.tuple2(k1, BifVal::small(BIF_RAW, 1));
            let p2 = ctx.tuple2(k2, BifVal::small(BIF_RAW, 2));
            let p3 = ctx.tuple2(k1_dup, BifVal::small(BIF_RAW, 99));
            let l3 = ctx.cons(p3, BifVal::nil());
            let l2 = ctx.cons(p2, l3);
            let l1 = ctx.cons(p1, l2);
            let m = bif_maps_from_list(ctx, Some(&atoms), l1)
                .into_result()
                .unwrap();
            let ks = bif_maps_keys(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let vs = bif_maps_values(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            (sz, ks, vs)
        })
        .unwrap();
    assert_eq!(iolist_sz, 8);
    assert!(ov3.is_some());
    let mut roots3 = [ks_raw, vs_raw];
    owner3.collect_minor(&mut roots3, ov3.as_ref());
    ks_raw = roots3[0];
    vs_raw = roots3[1];
    let key_words = read_proper_list(&owner3, ks_raw);
    assert_eq!(key_words.len(), 2);
    owner3
        .with_turn_read(key_words[0], |read, bw| {
            assert_eq!(read_binary(read, bw).unwrap().as_slice(), b"key_a");
        })
        .unwrap();
    owner3
        .with_turn_read(key_words[1], |read, bw| {
            assert_eq!(read_binary(read, bw).unwrap().as_slice(), b"key_b");
        })
        .unwrap();
    let val_ints: Vec<i64> = read_proper_list(&owner3, vs_raw)
        .into_iter()
        .map(|w| w.as_small().unwrap())
        .collect();
    assert_eq!(val_ints, vec![99, 2]);

    drop(owner);
    drop(owner2);
    drop(owner3);
    assert_eq!(Binary::live_bytes(), 0);
}

#[test]
fn remediation_h2_d1_bigint_bs_create_and_integer_conversions_otp29_differential() {
    let _guard = BINARY_ACCOUNTING_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut owner = RegionOwner::with_capacity(4096, 256);

    // 1. Exact small-integer boundary + multi-limb HDR_BIG_INT roundtrips across bases 2, 10, 16, 36.
    let (
        small_min_w,
        plus_2p59_w,
        minus_2p59_m1_w,
        u64_max_w,
        big128_dec,
        big128_base36_round_trip,
        neg100_hex,
        bad_tail,
    ) = owner
        .with_bif_ctx(|ctx| {
            let b_smin = ctx.binary(b"-1152921504606846976"); // -(1 << 60) == SMALL_MIN
            let smin = bif_binary_to_integer(ctx, b_smin).into_result().unwrap();

            let b_p60 = ctx.binary(b"1152921504606846976"); // +(1 << 60) == SMALL_MAX + 1 -> HDR_BIG_INT!
            let p59 = bif_binary_to_integer(ctx, b_p60).into_result().unwrap();

            let b_m60_1 = ctx.binary(b"-1152921504606846977"); // -(1 << 60) - 1 -> HDR_BIG_INT!
            let m59_1 = bif_binary_to_integer(ctx, b_m60_1).into_result().unwrap();

            let b_u64 = ctx.binary(b"FFFFFFFFFFFFFFFF");
            let u64_max = bif_binary_to_integer_base(ctx, b_u64, BifVal::small(BIF_RAW, 16))
                .into_result()
                .unwrap();

            // 2^128 + 12345 = 340282366920938463463374607431768223801
            let b_128 = ctx.binary(b"340282366920938463463374607431768223801");
            let big128 = bif_binary_to_integer(ctx, b_128).into_result().unwrap();
            let big128_b10 = bif_integer_to_binary_10(ctx, big128)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let big128_l36 = bif_integer_to_list(ctx, big128, BifVal::small(BIF_RAW, 36))
                .into_result()
                .unwrap();
            let big128_rt = bif_list_to_integer_base(ctx, big128_l36, BifVal::small(BIF_RAW, 36))
                .into_result()
                .unwrap();
            let big128_rt_b10 = bif_integer_to_binary_10(ctx, big128_rt)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);

            // -(1 << 100) = -1267650600228229401496703205376 -> "-10000000000000000000000000" in base 16
            let b_neg100 = ctx.binary(b"-1267650600228229401496703205376");
            let neg100 = bif_binary_to_integer(ctx, b_neg100).into_result().unwrap();
            let neg100_b16 = bif_integer_to_binary(ctx, neg100, BifVal::small(BIF_RAW, 16))
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);

            // Invalid trailing syntax after overflowing u64 MUST return BadArg, not SystemLimit!
            let b_bad = ctx.binary(b"99999999999999999999999999999xyz");
            let bad_res = bif_binary_to_integer(ctx, b_bad)
                .into_result()
                .map(|w| w.raw(BIF_RAW));

            (
                smin.raw(dreamvm_core_bif::BIF_RAW),
                p59.raw(dreamvm_core_bif::BIF_RAW),
                m59_1.raw(dreamvm_core_bif::BIF_RAW),
                u64_max.raw(dreamvm_core_bif::BIF_RAW),
                big128_b10,
                big128_rt_b10,
                neg100_b16,
                bad_res,
            )
        })
        .unwrap()
        .0;

    assert_eq!(small_min_w.as_small(), Some(SMALL_MIN));
    assert!(
        plus_2p59_w.as_small().is_none(),
        "+(1<<59) == SMALL_MAX + 1 must be HDR_BIG_INT"
    );
    assert!(
        minus_2p59_m1_w.as_small().is_none(),
        "-(1<<59)-1 == SMALL_MIN - 1 must be HDR_BIG_INT"
    );
    assert_eq!(bad_tail, Err(BifErr::BadArg));

    for decimal in [big128_dec, big128_base36_round_trip] {
        owner
            .with_turn_read(decimal, |read, bw| {
                assert_eq!(
                    read_binary(read, bw).unwrap().as_slice(),
                    b"340282366920938463463374607431768223801"
                );
            })
            .unwrap();
    }
    owner
        .with_turn_read(neg100_hex, |read, bw| {
            assert_eq!(
                read_binary(read, bw).unwrap().as_slice(),
                b"-10000000000000000000000000"
            );
        })
        .unwrap();

    // 2. Differential check against the pinned OTP `erl` for `BsCreateBin` with `HDR_BIG_INT`
    // integer, float, and size operands!
    let erl_out = run_erl(
        "Id = fun(X) -> X end, \
         B1 = <<(Id(16#FFFFFFFFFFFFFFFF)):64>>, \
         B2 = <<(Id(16#F123456789ABCDEF0)):68/little>>, \
         B3 = <<(Id(-(1 bsl 80))):96>>, \
         B4 = <<(Id(-(1 bsl 80))):96/little>>, \
         B5 = <<(Id(1 bsl 60)):64/float>>, \
         Fmt = fun(Bin) -> lists:join(\",\", [integer_to_list(X) || <<X:8>> <= Bin]) end, \
         Nib = fun(Bin) -> lists:join(\",\", [integer_to_list(X) || <<X:4>> <= Bin]) end, \
         io:format(\"~s|~s|~s|~s|~s\", [Fmt(B1), Nib(B2), Fmt(B3), Fmt(B4), Fmt(B5)]), halt().",
    );
    let parts: Vec<&str> = erl_out.split('|').collect();
    assert_eq!(parts.len(), 5);

    let (b1_w, b2_w, b3_w, b4_w, b5_w, err_pos_sz, err_neg_sz, err_float_ovf) = owner
        .with_bif_ctx(|ctx| {
            let bin_68 = ctx.binary(b"F123456789ABCDEF0");
            let v_68 = bif_binary_to_integer_base(ctx, bin_68, BifVal::small(BIF_RAW, 16))
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let bin_neg80 = ctx.binary(b"-1208925819614629174706176");
            let v_neg80 = bif_binary_to_integer(ctx, bin_neg80)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let bin_pos70 = ctx.binary(b"1180591620717411303424");
            let v_pos70 = bif_binary_to_integer(ctx, bin_pos70)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let mut big_1024_hex = Vec::with_capacity(260);
            big_1024_hex.push(b'1');
            big_1024_hex.resize(257, b'0');
            let bin_pos1024 = ctx.binary(&big_1024_hex);
            let v_pos1024 =
                bif_binary_to_integer_base(ctx, bin_pos1024, BifVal::small(BIF_RAW, 16))
                    .into_result()
                    .unwrap()
                    .raw(dreamvm_core_bif::BIF_RAW);

            let b1 = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(64),
                    value: u64_max_w,
                }],
                &mut 0,
            )
            .unwrap();
            let b2 = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 1,
                    flags: BSF_LITTLE,
                    unit: 1,
                    size: RawWord::small(68),
                    value: v_68,
                }],
                &mut 0,
            )
            .unwrap();
            let b3 = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(96),
                    value: v_neg80,
                }],
                &mut 0,
            )
            .unwrap();
            let b4 = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 1,
                    flags: BSF_LITTLE,
                    unit: 1,
                    size: RawWord::small(96),
                    value: v_neg80,
                }],
                &mut 0,
            )
            .unwrap();
            let b5 = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Float {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(64),
                    value: plus_2p59_w,
                }],
                &mut 0,
            )
            .unwrap();

            let e_pos = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 2,
                    flags: 0,
                    unit: 8,
                    size: v_pos70,
                    value: RawWord::small(0),
                }],
                &mut 0,
            );
            let e_neg = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 3,
                    flags: 0,
                    unit: 8,
                    size: v_neg80,
                    value: RawWord::small(0),
                }],
                &mut 0,
            );
            let e_fovf = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Float {
                    seg: 4,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(64),
                    value: v_pos1024,
                }],
                &mut 0,
            );
            (b1, b2, b3, b4, b5, e_pos, e_neg, e_fovf)
        })
        .unwrap()
        .0;

    for (w, expected_csv) in [
        (b1_w, parts[0]),
        (b3_w, parts[2]),
        (b4_w, parts[3]),
        (b5_w, parts[4]),
    ] {
        owner
            .with_turn_read(w, |read, bw| {
                assert_eq!(
                    read_binary(read, bw).unwrap().as_slice(),
                    parse_csv_u8(expected_csv).as_slice()
                );
            })
            .unwrap();
    }

    owner
        .with_turn_read(b2_w, |read, bw| {
            let mut nibs = Vec::new();
            for off in (0..68).step_by(4) {
                nibs.push(read_bits_be_u64(read, bw, off, 4).unwrap() as u8);
            }
            assert_eq!(nibs, parse_csv_u8(parts[1]));
        })
        .unwrap();

    assert_eq!(
        err_pos_sz,
        Err(BsCreateErr {
            segment_1based: 2,
            kind: BsCreateErrKind::SystemLimit,
            info: BsFailInfo::Size,
            value: BsFailValue::Size,
        })
    );
    assert_eq!(
        err_neg_sz,
        Err(BsCreateErr {
            segment_1based: 3,
            kind: BsCreateErrKind::BadArg,
            info: BsFailInfo::Size,
            value: BsFailValue::Size,
        })
    );
    assert_eq!(
        err_float_ovf,
        Err(BsCreateErr {
            segment_1based: 4,
            kind: BsCreateErrKind::BadArg,
            info: BsFailInfo::NoFloat,
            value: BsFailValue::Source,
        })
    );
}

#[test]
fn remediation_h2_d2_huge_size_system_limit_without_oom() {
    let mut owner = RegionOwner::with_capacity(256, 64);

    let bs_err = owner
        .with_bif_ctx(|ctx| {
            bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 8,
                    size: RawWord::small(1i64 << 50),
                    value: RawWord::small(0),
                }],
                &mut 0,
            )
        })
        .unwrap()
        .0;

    assert_eq!(
        bs_err,
        Err(BsCreateErr {
            segment_1based: 1,
            kind: BsCreateErrKind::SystemLimit,
            info: BsFailInfo::Size,
            value: BsFailValue::Size,
        })
    );
}

#[test]
fn remediation_h2_d3_maps_from_list_overflow_floats_bitstrings_and_atom_order_otp29() {
    let atoms = AtomTable::with_bootstrap();
    // Intern `"zzz_slot_first"` BEFORE `"aaa_slot_second"` so `atom_idx(zzz) < atom_idx(aaa)`.
    let zzz = atoms.intern("zzz_slot_first");
    let aaa = atoms.intern("aaa_slot_second");
    assert!(zzz < aaa);

    // 1. Mixed FlatMap (`<= 32` keys) with `[1.0, zzz, aaa]` vs compound `[{aaa, 1}, {zzz, 1}]`
    // verified against the pinned OTP `erl` AND `bif_map_get` lookup!
    let mut owner = RegionOwner::with_capacity(1024, 64);
    let (top_keys_raw, get_z, get_a, compound_keys_raw) = owner
        .with_bif_ctx(|ctx| {
            let f1_raw = ctx.heap.alloc_float(1.0);
            let f1 = ctx.brand_raw(f1_raw);
            let p_a = ctx.tuple2(BifVal::atom(BIF_RAW, aaa), BifVal::small(BIF_RAW, 11));
            let p_z = ctx.tuple2(BifVal::atom(BIF_RAW, zzz), BifVal::small(BIF_RAW, 22));
            let p_f = ctx.tuple2(f1, BifVal::small(BIF_RAW, 33));
            let l_zf = ctx.cons(p_z, BifVal::nil());
            let l_azf = ctx.cons(p_a, l_zf);
            let l = ctx.cons(p_f, l_azf);
            let m = bif_maps_from_list(ctx, Some(&atoms), l)
                .into_result()
                .unwrap();
            let ks = bif_maps_keys(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let vz = dreamvm_core_bif::bif_map_get(ctx, None, BifVal::atom(BIF_RAW, zzz), m)
                .into_result()
                .unwrap()
                .as_small()
                .unwrap();
            let va = dreamvm_core_bif::bif_map_get(ctx, None, BifVal::atom(BIF_RAW, aaa), m)
                .into_result()
                .unwrap()
                .as_small()
                .unwrap();

            let kt_a = ctx.tuple2(BifVal::atom(BIF_RAW, aaa), BifVal::small(BIF_RAW, 1));
            let kt_z = ctx.tuple2(BifVal::atom(BIF_RAW, zzz), BifVal::small(BIF_RAW, 1));
            let cp_z = ctx.tuple2(kt_z, BifVal::small(BIF_RAW, 100));
            let cp_a = ctx.tuple2(kt_a, BifVal::small(BIF_RAW, 200));
            let cl_a = ctx.cons(cp_a, BifVal::nil());
            let cl = ctx.cons(cp_z, cl_a);
            let cm = bif_maps_from_list(ctx, Some(&atoms), cl)
                .into_result()
                .unwrap();
            let cks = bif_maps_keys(ctx, cm)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            (ks, vz, va, cks)
        })
        .unwrap()
        .0;

    assert_eq!(get_z, 22);
    assert_eq!(get_a, 11);
    let top_keys = read_proper_list(&owner, top_keys_raw);
    assert_eq!(top_keys.len(), 3);
    // Mixed (non-all-atom) FlatMaps sort in canonical `map_key_cmp` order (`aaa < zzz`).
    assert_eq!(top_keys[1].as_atom(), Some(aaa));
    assert_eq!(top_keys[2].as_atom(), Some(zzz));

    let comp_keys = read_proper_list(&owner, compound_keys_raw);
    assert_eq!(comp_keys.len(), 2);
    owner
        .with_turn_read(comp_keys[0], |read, bw| {
            assert_eq!(
                read.tuple_element_1based(bw, 1).unwrap().as_atom(),
                Some(aaa)
            );
        })
        .unwrap();
    owner
        .with_turn_read(comp_keys[1], |read, bw| {
            assert_eq!(
                read.tuple_element_1based(bw, 1).unwrap().as_atom(),
                Some(zzz)
            );
        })
        .unwrap();

    // 2. OverflowScratch (`capacity = 2`) with duplicate `Float(1.0)`, `+0.0` vs `-0.0` vs `0`,
    // and unaligned `SubBin` bitstrings `<<1:3>>` vs `<<1:4>>`!
    let mut ov_owner = RegionOwner::with_capacity(2, 64);
    let ((mut ov_ks, mut ov_vs), ov) = ov_owner
        .with_bif_ctx(|ctx| {
            let r_pos0 = ctx.heap.alloc_float(0.0);
            let r_neg0 = ctx.heap.alloc_float(-0.0);
            let r_one_a = ctx.heap.alloc_float(1.0);
            let r_one_b = ctx.heap.alloc_float(1.0);
            let r_bs_1_4 = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(4),
                    value: RawWord::small(1),
                }],
                &mut 0,
            )
            .unwrap();
            let r_bs_1_3_a = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(3),
                    value: RawWord::small(1),
                }],
                &mut 0,
            )
            .unwrap();
            let r_bs_1_3_b = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(3),
                    value: RawWord::small(1),
                }],
                &mut 0,
            )
            .unwrap();
            let f_pos0 = ctx.brand_raw(r_pos0);
            let f_neg0 = ctx.brand_raw(r_neg0);
            let f_one_a = ctx.brand_raw(r_one_a);
            let f_one_b = ctx.brand_raw(r_one_b);
            let bs_1_4 = ctx.brand_raw(r_bs_1_4);
            let bs_1_3_a = ctx.brand_raw(r_bs_1_3_a);
            let bs_1_3_b = ctx.brand_raw(r_bs_1_3_b);

            let items = [
                (bs_1_4, 50),
                (bs_1_3_a, 40),
                (f_one_a, 30),
                (f_pos0, 20),
                (f_neg0, 10),
                (BifVal::small(BIF_RAW, 0), 1),
                (f_one_b, 31),
                (bs_1_3_b, 41),
            ];
            let mut list = BifVal::nil();
            for &(k, v) in items.iter().rev() {
                let p = ctx.tuple2(k, BifVal::small(BIF_RAW, v));
                list = ctx.cons(p, list);
            }
            let m = bif_maps_from_list(ctx, Some(&atoms), list)
                .into_result()
                .unwrap();
            let ks = bif_maps_keys(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let vs = bif_maps_values(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            (ks, vs)
        })
        .unwrap();
    assert!(ov.is_some());
    let mut roots = [ov_ks, ov_vs];
    ov_owner.collect_minor(&mut roots, ov.as_ref());
    ov_ks = roots[0];
    ov_vs = roots[1];
    let sorted_vals: Vec<i64> = read_proper_list(&ov_owner, ov_vs)
        .into_iter()
        .map(|w| w.as_small().unwrap())
        .collect();
    // Order: 0 (1), -0.0 (10), +0.0 (20), 1.0 (31 last-wins), <<1:4>> = 0b0001 < <<1:3>> = 0b001 -> (50, 41)!
    assert_eq!(sorted_vals, vec![1, 10, 20, 31, 50, 41]);
    assert_eq!(read_proper_list(&ov_owner, ov_ks).len(), 6);
}

#[test]
fn remediation_h2_d4_erts_internal_map_next_list_accumulator_and_badarg_otp29() {
    let atoms = AtomTable::with_bootstrap();
    let iterator_atom = atoms.intern("iterator");
    let none_atom = atoms.intern("none");
    let sentinel_atom = atoms.intern("sentinel");
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(8192, 256);

    // 1. Non-map in `erts_internal:map_next/3` MUST raise `BadArg` (not `BadMap`) in both modes!
    let slot_mn = ExtStdlibBifRegistry::resolve_by_names("erts_internal", "map_next", 3).unwrap();
    let (err_iter, err_list, culprit_unchanged, m0_list_res) = owner
        .with_bif_ctx(|ctx| {
            let e1 = bif_erts_internal_map_next(
                ctx,
                None,
                BifVal::small(BIF_RAW, 0),
                BifVal::atom(BIF_RAW, sentinel_atom),
                BifVal::atom(BIF_RAW, iterator_atom),
                iterator_atom,
                none_atom,
            )
            .into_result()
            .map(|w| w.raw(BIF_RAW));
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let e2 = ExtStdlibBifRegistry::call(
                slot_mn,
                &mut env,
                &[
                    BifVal::small(BIF_RAW, 0),
                    BifVal::atom(BIF_RAW, sentinel_atom),
                    BifVal::nil(),
                ],
            )
            .into_result()
            .map(|w| w.raw(BIF_RAW));
            let culprit = env.bad_culprit;
            let empty_map = bif_maps_from_list(env.ctx, Some(&atoms), BifVal::nil())
                .into_result()
                .unwrap();
            let sentinel_list = env
                .ctx
                .cons(BifVal::atom(BIF_RAW, sentinel_atom), BifVal::nil());
            let m0_res = bif_erts_internal_map_next(
                env.ctx,
                None,
                BifVal::small(BIF_RAW, 0),
                empty_map,
                sentinel_list,
                iterator_atom,
                none_atom,
            )
            .into_result()
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW);
            (e1, e2, culprit, m0_res)
        })
        .unwrap()
        .0;

    assert_eq!(err_iter, Err(BifErr::BadArg));
    assert_eq!(err_list, Err(BifErr::BadArg));
    assert_eq!(culprit_unchanged, RawWord::nil());
    let m0_elems = read_proper_list(&owner, m0_list_res);
    assert_eq!(m0_elems, vec![RawWord::atom(sentinel_atom)]);

    // 2. Multi-chunk list-accumulator drain on a 45-entry HAMT (`> 32` chunk size)!
    let (map45, mut next_acc) = owner
        .with_bif_ctx(|ctx| {
            let mut l = BifVal::nil();
            for i in (1..=45i64).rev() {
                let p = ctx.tuple2(BifVal::small(BIF_RAW, i), BifVal::small(BIF_RAW, i * 10));
                l = ctx.cons(p, l);
            }
            let m = bif_maps_from_list(ctx, Some(&atoms), l)
                .into_result()
                .unwrap();
            let init_acc = ctx.cons(BifVal::atom(BIF_RAW, sentinel_atom), BifVal::nil());
            let first = bif_erts_internal_map_next(
                ctx,
                None,
                BifVal::small(BIF_RAW, 0),
                m,
                init_acc,
                iterator_atom,
                none_atom,
            )
            .into_result()
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW);
            (m.raw(dreamvm_core_bif::BIF_RAW), first)
        })
        .unwrap()
        .0;

    loop {
        let maybe_step = owner
            .with_turn_read(next_acc, |read, bw| {
                let (h1, t1) = read.as_cons(bw)?;
                let pos = h1.as_small()?;
                let (h2, rest) = read.as_cons(t1)?;
                if h2.raw() == map45 {
                    Some((pos, rest.raw()))
                } else {
                    None
                }
            })
            .unwrap();
        let Some((pos, rest_acc)) = maybe_step else {
            break;
        };
        next_acc = owner
            .with_bif_ctx(|ctx| {
                let m_bv = ctx.brand_raw(map45);
                let r_bv = ctx.brand_raw(rest_acc);
                bif_erts_internal_map_next(
                    ctx,
                    None,
                    BifVal::small(BIF_RAW, pos),
                    m_bv,
                    r_bv,
                    iterator_atom,
                    none_atom,
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW)
            })
            .unwrap()
            .0;
    }

    let final_elems = read_proper_list(&owner, next_acc);
    assert_eq!(final_elems.len(), 46);
    assert_eq!(final_elems[45], RawWord::atom(sentinel_atom));
    let mut seen = BTreeMap::new();
    for &item in &final_elems[..45] {
        owner
            .with_turn_read(item, |read, bw| {
                let k = read
                    .tuple_element_1based(bw, 1)
                    .unwrap()
                    .as_small()
                    .unwrap();
                let v = read
                    .tuple_element_1based(bw, 2)
                    .unwrap()
                    .as_small()
                    .unwrap();
                seen.insert(k, v);
            })
            .unwrap();
    }
    assert_eq!(seen.len(), 45);
    for i in 1..=45i64 {
        assert_eq!(seen[&i], i * 10);
    }
}

#[test]
fn remediation_h2_d5_d6_malformed_subbin_empty_args_and_deep_10k_traversal() {
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(65_536, 256);

    // 1. Every `EXT_STDLIB_BIF_TABLE` entry returns `BadArity` (`0` panics!) on empty `&[]` args.
    owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            for slot in 0..EXT_STDLIB_BIF_TABLE.len() {
                assert_eq!(
                    ExtStdlibBifRegistry::call(slot, &mut env, &[]).into_result(),
                    Err(BifErr::BadArity)
                );
            }
        })
        .unwrap();

    // 2. Malformed `HDR_SUB_BIN` (out-of-bounds window over a 3-byte `HeapBin`) degrades cleanly
    // to `BadArg` without panicking across `bs_create_bin_raw`, `bif_iolist_size`, and `bif_binary_to_list`.
    let (bs_res, io_res, bl_res) = owner
        .with_bif_ctx(|ctx| {
            let root = alloc_binary_raw(&mut ctx.heap, b"abc");
            let top = ctx.heap.young_top;
            ctx.heap.young[top] = RawWord::sub_bin_header(0, 0);
            ctx.heap.young[top + 1] = root;
            ctx.heap.young[top + 2] = RawWord(10); // byte_off = 10 > 3!
            ctx.heap.young[top + 3] = RawWord(4);
            ctx.heap.young_top = top + 4;
            let bad_sub = RawWord::direct(
                dreamvm_core_word::TAG_BOXED,
                dreamvm_core_word::SPACE_YOUNG,
                top,
            );

            let r1 = bs_create_bin_raw(
                &mut ctx.heap,
                &[BsCreateSeg::Binary {
                    seg: 1,
                    unit: 8,
                    size: None,
                    value: bad_sub,
                }],
                &mut 0,
            );
            let bad_sub_bv = ctx.brand_raw(bad_sub);
            let r2 = bif_iolist_size(ctx, bad_sub_bv)
                .into_result()
                .map(|w| w.raw(BIF_RAW));
            let r3 = bif_binary_to_list(ctx, bad_sub_bv)
                .into_result()
                .map(|w| w.raw(BIF_RAW));
            (r1, r2, r3)
        })
        .unwrap()
        .0;

    assert_eq!(
        bs_res,
        Err(BsCreateErr {
            segment_1based: 1,
            kind: BsCreateErrKind::BadArg,
            info: BsFailInfo::Type,
            value: BsFailValue::Source,
        })
    );
    assert_eq!(io_res, Err(BifErr::BadArg));
    assert_eq!(bl_res, Err(BifErr::BadArg));

    // 3. 10,000-deep left-nested list `[[[[...], 65], 65], ...]` in `lists:flatten/1` & `iolist_size/1`
    // executes iteratively with zero Rust call-stack overflow!
    let (flat_len, io_sz) = owner
        .with_bif_ctx(|ctx| {
            let mut deep = BifVal::nil();
            for _ in 0..10_000 {
                let tail = ctx.cons(BifVal::small(BIF_RAW, 65), BifVal::nil());
                deep = ctx.cons(deep, tail);
            }
            let io_sz = bif_iolist_size(ctx, deep)
                .into_result()
                .unwrap()
                .as_small()
                .unwrap();
            let flat = bif_lists_flatten(ctx, deep)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            (flat, io_sz)
        })
        .unwrap()
        .0;
    assert_eq!(io_sz, 10_000);
    assert_eq!(read_proper_list(&owner, flat_len).len(), 10_000);
}

#[test]
fn maps_from_list_nested_map_key_uses_atom_table_comparator() {
    let atoms = AtomTable::with_bootstrap();
    // Intern `"zz_node@host"` BEFORE `"aa_node@host"` so atom ID order reverses lexical order.
    let zz_atom = atoms.intern("zz_node@host");
    let aa_atom = atoms.intern("aa_node@host");
    assert!(zz_atom < aa_atom);

    let mut owner = RegionOwner::with_capacity(8192, 256);
    let (dedup_len, winning_val) = owner
        .with_bif_ctx(|ctx| {
            // Build two structurally equal flatmaps whose two keys are late-interned atoms
            // constructed in opposite input orders so `heap_term_eq_exact` sorts both maps'
            // keys via `beam_cmp_in_heap`.
            let p1 = ctx.tuple2(BifVal::atom(BIF_RAW, zz_atom), BifVal::small(BIF_RAW, 1));
            let p2 = ctx.tuple2(BifVal::atom(BIF_RAW, aa_atom), BifVal::small(BIF_RAW, 2));
            let t1 = ctx.cons(p2, BifVal::nil());
            let l1 = ctx.cons(p1, t1);
            let t2 = ctx.cons(p1, BifVal::nil());
            let l2 = ctx.cons(p2, t2);
            let km1 = bif_maps_from_list(ctx, Some(&atoms), l1)
                .into_result()
                .unwrap();
            let km2 = bif_maps_from_list(ctx, Some(&atoms), l2)
                .into_result()
                .unwrap();
            let outer_1 = ctx.tuple2(km1, BifVal::small(BIF_RAW, 100));
            let outer_2 = ctx.tuple2(km2, BifVal::small(BIF_RAW, 200));
            let outer_tail = ctx.cons(outer_2, BifVal::nil());
            let outer_list = ctx.cons(outer_1, outer_tail);
            let outer_map = bif_maps_from_list(ctx, Some(&atoms), outer_list)
                .into_result()
                .unwrap();
            let pairs = bif_maps_to_list(ctx, outer_map)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let vals = bif_maps_values(ctx, outer_map)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            (pairs, vals)
        })
        .unwrap()
        .0;

    let pair_elems = read_proper_list(&owner, dedup_len);
    assert_eq!(pair_elems.len(), 1, "nested map keys must deduplicate");
    let val_elems = read_proper_list(&owner, winning_val);
    assert_eq!(val_elems, vec![RawWord::small(200)]);

    // Also verify two distinct heap allocations of the same `HDR_COLD_HANDLE` deduplicate in `maps:from_list/1`.
    let cold_tbl = dreamvm_core_heap::cold_resources::SharedColdResourceTable::new();
    let cold_ref = cold_tbl.alloc_resource(77_u64);
    let (cold_pairs, cold_vals) = owner
        .with_bif_ctx(|ctx| {
            let h1 = dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap(
                &mut ctx.heap,
                &cold_ref,
            );
            let h2 = dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap(
                &mut ctx.heap,
                &cold_ref,
            );
            assert_ne!(h1.0, h2.0, "distinct heap words for same ColdRef");
            let p1 = ctx.tuple2(ctx.brand_raw(h1), BifVal::small(BIF_RAW, 11));
            let p2 = ctx.tuple2(ctx.brand_raw(h2), BifVal::small(BIF_RAW, 22));
            let tail = ctx.cons(p2, BifVal::nil());
            let lst = ctx.cons(p1, tail);
            let m = bif_maps_from_list(ctx, Some(&atoms), lst)
                .into_result()
                .unwrap();
            let ps = bif_maps_to_list(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let vs = bif_maps_values(ctx, m)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            (ps, vs)
        })
        .unwrap()
        .0;
    assert_eq!(read_proper_list(&owner, cold_pairs).len(), 1);
    assert_eq!(
        read_proper_list(&owner, cold_vals),
        vec![RawWord::small(22)]
    );
}

#[test]
fn lists_flatten_raises_function_clause_on_non_list_and_improper_tail() {
    use dreamvm_core_bif::CoreBifEnv;
    use dreamvm_core_bif::yielding::{BifColdOutcome, ExcClass, take_pending_cold_outcome};
    use dreamvm_core_heap::ets::EtsRegistry;
    use std::sync::Arc;

    let entry = dreamvm_bif_stdlib::EXT_STDLIB_BIF_TABLE
        .iter()
        .copied()
        .find(|e| e.module == "lists" && e.name == "flatten" && e.arity == 1)
        .expect("lists:flatten/1 registered");
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(2048, 128);
    let fc_atom = RawWord::atom(atoms.intern("function_clause"));
    let bad_atom = RawWord::atom(atoms.intern("atom"));

    owner
        .with_bif_ctx(|ctx| {
            let improper = ctx
                .cons(BifVal::small(BIF_RAW, 1), BifVal::small(BIF_RAW, 2))
                .raw(dreamvm_core_bif::BIF_RAW);
            let nested_inner = ctx.cons(BifVal::small(BIF_RAW, 1), BifVal::nil());
            let nested_improper = ctx
                .cons(nested_inner, BifVal::small(BIF_RAW, 2))
                .raw(dreamvm_core_bif::BIF_RAW);

            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
            for bad in [bad_atom, improper, nested_improper] {
                let ret = (entry.func)(&mut env, &[BifVal::from_raw_unchecked_call(BIF_RAW, bad)]);
                assert!(ret.into_result().is_err());
                let outcome = take_pending_cold_outcome().map(|b| *b);
                assert!(
                    matches!(
                        outcome,
                        Some(BifColdOutcome::Exception {
                            class: ExcClass::Error,
                            reason_raw,
                            ..
                        }) if reason_raw == fc_atom
                    ),
                    "expected error:function_clause, got {outcome:?}"
                );
            }
        })
        .unwrap();
}

#[test]
fn shifted_whole_byte_binary_to_list_uses_work_selection_and_yields() {
    use dreamvm_core_bif::CoreBifEnv;
    use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
    use dreamvm_core_heap::cold_resources::ColdResourceTable;
    use dreamvm_core_heap::ets::EtsRegistry;
    use std::sync::Arc;

    let b2l_1 = dreamvm_bif_stdlib::EXT_STDLIB_BIF_TABLE
        .iter()
        .copied()
        .find(|e| e.module == "erlang" && e.name == "binary_to_list" && e.arity == 1)
        .expect("erlang:binary_to_list/1");
    let b2l_3 = dreamvm_bif_stdlib::EXT_STDLIB_BIF_TABLE
        .iter()
        .copied()
        .find(|e| e.module == "erlang" && e.name == "binary_to_list" && e.arity == 3)
        .expect("erlang:binary_to_list/3");

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(256 * 1024, 4096);
    let mut cold = ColdResourceTable::new();

    // 20_000 bytes (> INLINE_B2L_BYTES = 16_384) shifted by 3 bits inside parent.
    let len = 20_000usize;
    let payload: Vec<u8> = (0..len)
        .map(|i| (i.wrapping_mul(37) & 0xFF) as u8)
        .collect();
    let mut parent = vec![0u8; len + 2];
    for (i, &b) in payload.iter().enumerate() {
        parent[i] |= b >> 3;
        parent[i + 1] |= b << 5;
    }

    let shifted_w = owner
        .with_bif_ctx(|ctx| {
            let p = ctx.binary(&parent).raw(dreamvm_core_bif::BIF_RAW);
            sub_bitstring_slice_raw(&mut ctx.heap, p, 3, len * 8).expect("shifted sub-binary")
        })
        .unwrap()
        .0;

    // Arity 1 must enter cooperative yielding rather than completing inline.
    let result_w = owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
            let ret = (b2l_1.func)(
                &mut env,
                &[BifVal::from_raw_unchecked_call(BIF_RAW, shifted_w)],
            );
            assert!(
                ret.into_result().is_err(),
                "20_000-byte shifted binary must yield instead of bypassing work selection"
            );
            let Some(BifColdOutcome::Yield {
                mut work,
                mut roots,
            }) = take_pending_cold_outcome().map(|b| *b)
            else {
                panic!("expected Yield continuation for large shifted binary");
            };
            loop {
                match work.step(env.ctx, env.meta.atoms, &mut cold, &mut roots, 32) {
                    CoreYieldStep::Complete { result, .. } => return result,
                    CoreYieldStep::BudgetExhausted { .. } => {}
                    _ => panic!("unexpected yield step"),
                }
            }
        })
        .unwrap()
        .0;
    let got_bytes = read_byte_string(&owner, result_w);
    assert_eq!(got_bytes, payload);

    // Arity 3 over a > 16_384-byte subrange also yields and returns exact slice.
    let range_w = owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
            let ret = (b2l_3.func)(
                &mut env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, shifted_w),
                    BifVal::small(BIF_RAW, 101),
                    BifVal::small(BIF_RAW, 18_100),
                ],
            );
            assert!(ret.into_result().is_err());
            let Some(BifColdOutcome::Yield {
                mut work,
                mut roots,
            }) = take_pending_cold_outcome().map(|b| *b)
            else {
                panic!("expected Yield continuation for large shifted binary range");
            };
            loop {
                match work.step(env.ctx, env.meta.atoms, &mut cold, &mut roots, 32) {
                    CoreYieldStep::Complete { result, .. } => return result,
                    CoreYieldStep::BudgetExhausted { .. } => {}
                    _ => panic!("unexpected yield step"),
                }
            }
        })
        .unwrap()
        .0;
    let got_range = read_byte_string(&owner, range_w);
    assert_eq!(got_range, payload[100..18_100]);
}

#[test]
fn maps_to_list_accepts_boxed_bigint_iterator_cursor() {
    use dreamvm_core_bif::CoreBifEnv;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_word::{SPACE_YOUNG, TAG_BOXED};
    use std::sync::Arc;

    let to_list = dreamvm_bif_stdlib::EXT_STDLIB_BIF_TABLE
        .iter()
        .copied()
        .find(|e| e.module == "maps" && e.name == "to_list" && e.arity == 1)
        .expect("maps:to_list/1");
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = Arc::new(EtsRegistry::new());
    let mut owner = RegionOwner::with_capacity(16 * 1024, 512);

    // Build a HAMT map (> 32 entries) and construct a boxed HDR_BIG_INT path
    // word (the same representation `from_u128` produces when a deep HAMT
    // cursor exceeds TAG_SMALL).
    let (count_boxed, bad_wide_err) = owner
        .with_bif_ctx(|ctx| {
            let mut pairs_list = BifVal::nil();
            for i in 0..48i64 {
                let p = ctx.tuple2(BifVal::small(BIF_RAW, i), BifVal::small(BIF_RAW, i * 10));
                pairs_list = ctx.cons(p, pairs_list);
            }
            let map = bif_maps_from_list(ctx, Some(&atoms), pairs_list)
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);

            // Allocate a boxed positive HDR_BIG_INT holding limb 0 so
            // `as_small()` is `None` while `otp_map_path` reads `Some(0)`.
            let top = ctx.heap.young_top;
            ctx.heap.young[top] = RawWord::big_int_header(false, 1);
            ctx.heap.young[top + 1] = RawWord(0);
            ctx.heap.young_top = top + 2;
            let boxed_zero = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
            assert!(boxed_zero.as_small().is_none());
            let iter = ctx.heap.alloc_cons(boxed_zero, map);

            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
            let res = (to_list.func)(&mut env, &[BifVal::from_raw_unchecked_call(BIF_RAW, iter)])
                .into_result()
                .expect("maps:to_list/1 must accept boxed bigint cursor")
                .raw(dreamvm_core_bif::BIF_RAW);

            // A > 128-bit bignum cursor (3 limbs) must be rejected as BadMap.
            let wide = dreamvm_core_heap::bigint::from_sign_and_limbs(
                &mut env.ctx.heap,
                false,
                &[0, 0, 1],
            );
            let bad_iter = env.ctx.heap.alloc_cons(wide, map);
            let bad_res = (to_list.func)(
                &mut env,
                &[BifVal::from_raw_unchecked_call(BIF_RAW, bad_iter)],
            )
            .into_result()
            .err();
            (res, bad_res)
        })
        .unwrap()
        .0;

    assert_eq!(read_proper_list(&owner, count_boxed).len(), 48);
    assert_eq!(bad_wide_err, Some(BifErr::BadMap));
}
