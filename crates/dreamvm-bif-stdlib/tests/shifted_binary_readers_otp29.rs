//! Stdlib BIFs read a whole-byte binary that starts at a bit offset inside its
//! parent (`<<_:3, Bin:N/binary, _/bits>>`) as the pinned OTP does, including
//! inputs large enough to be read across slices.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::{Command, Stdio};

use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
use dreamvm_core_bif::{
    BIF_RAW, BifCtx, BifErr, BifVal, CoreBifEnv, CoreBifRegistry, RegionOwnerBifExt,
};
use dreamvm_core_heap::binary::{
    alloc_binary_raw, bitstring_referenced_byte_size_raw, read_binary_any_offset_in_heap,
    sub_bitstring_slice_raw,
};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord, TAG_CONS, TAG_TUPLE};
use dreamvm_test_toolchain::OtpInstallation;

const SHIFTS: [usize; 3] = [1, 3, 7];

/// Binds `Shift = fun(Bin, Bits)`, which returns `Bin` as a window `Bits` bits into a parent.
const ERL_SHIFT: &str = "Shift = fun(B, N) -> S = byte_size(B), P = 8 - N, \
     <<_:N, W:S/binary, _/bits>> = <<0:N, B/binary, 0:P>>, W end, ";

fn run_erl(eval: &str) -> String {
    let otp = OtpInstallation::discover().expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let out = Command::new(otp.executable("erl").expect("erl executable"))
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(Stdio::null())
        .args(["-noshell", "-eval", &format!("{ERL_SHIFT}{eval}, halt().")])
        .output()
        .expect("failed to invoke erl");
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// `bytes` as a window `shift` bits (`1..8`) into a parent binary.
fn shifted(ctx: &mut BifCtx<'_>, bytes: &[u8], shift: usize) -> RawWord {
    let mut parent = vec![0u8; bytes.len() + 1];
    for (i, &b) in bytes.iter().enumerate() {
        parent[i] |= b >> shift;
        parent[i + 1] = b << (8 - shift);
    }
    let parent = alloc_binary_raw(&mut ctx.heap, &parent);
    sub_bitstring_slice_raw(&mut ctx.heap, parent, shift, bytes.len() * 8).unwrap()
}

/// The three-bit bitstring `<<1:3>>`.
fn trailing_bits(ctx: &mut BifCtx<'_>) -> RawWord {
    let parent = alloc_binary_raw(&mut ctx.heap, &[0b0010_0000]);
    sub_bitstring_slice_raw(&mut ctx.heap, parent, 0, 3).unwrap()
}

/// Calls a BIF, resuming a continuation in small slices; returns the result and the slice count.
fn call(
    ctx: &mut BifCtx<'_>,
    atoms: &AtomTable,
    (module, name): (&str, &str),
    args: &[RawWord],
) -> Result<(RawWord, usize), BifErr> {
    let arity = u8::try_from(args.len()).unwrap();
    let slot = CoreBifRegistry::resolve_by_names(module, name, arity)
        .unwrap_or_else(|| panic!("{module}:{name}/{arity} not registered"));
    let ets = EtsRegistry::new();
    let args: Vec<BifVal<'_>> = args
        .iter()
        .map(|&w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
        .collect();
    let ret = CoreBifRegistry::call(
        slot,
        &mut CoreBifEnv::with_defaults(ctx, RawWord::nil(), atoms, &ets),
        &args,
    );
    if !ret.is_cold_outcome() {
        return ret.into_result().map(|v| (v.raw(BIF_RAW), 0));
    }
    let Some(outcome) = take_pending_cold_outcome() else {
        panic!("{module}:{name}/{arity} left no outcome");
    };
    let BifColdOutcome::Yield {
        mut work,
        mut roots,
    } = *outcome
    else {
        return Err(BifErr::BadArg);
    };
    let mut resources = ColdResourceTable::new();
    for slices in 1.. {
        match work.step(ctx, atoms, &mut resources, &mut roots, 8) {
            CoreYieldStep::Complete { result, .. } => return Ok((result, slices)),
            CoreYieldStep::BudgetExhausted { .. } | CoreYieldStep::Yielded { .. } => {}
            CoreYieldStep::Failed { err, .. } => return Err(err),
            _ => panic!("{module}:{name}/{arity} aborted"),
        }
    }
    unreachable!()
}

fn bytes_of(ctx: &BifCtx<'_>, w: RawWord) -> Vec<u8> {
    read_binary_any_offset_in_heap(&ctx.heap, w)
        .expect("whole-byte binary")
        .into_vec()
}

fn byte_list(ctx: &BifCtx<'_>, mut w: RawWord) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(&[head, tail]) = ctx.heap.object_tail(w, TAG_CONS).and_then(|c| c.get(..2)) {
        out.push(u8::try_from(head.as_small().unwrap()).unwrap());
        w = tail;
    }
    assert!(w.is_nil());
    out
}

fn with_ctx(f: impl FnOnce(&mut BifCtx<'_>, &AtomTable)) {
    assert_ne!(dreamvm_bif_stdlib::core_bif_link_anchor(), 0);
    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(1 << 20, 1 << 12);
    owner.with_bif_ctx(|ctx| f(ctx, &atoms)).unwrap();
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

#[test]
fn decode_packet_parses_a_shifted_buffer_and_rest_stays_a_sub_binary() {
    let mut input = vec![0, 70];
    input.extend(pattern(70 + 100));
    for shift in SHIFTS {
        let oracle = run_erl(&format!(
            "B = <<0, 70, (<< <<(I * 7 rem 251)>> || I <- lists:seq(0, 169) >>)/binary>>, \
             {{ok, P, R}} = erlang:decode_packet(2, Shift(B, {shift}), []), \
             {{more, M}} = erlang:decode_packet(4, Shift(<<0,0,0,9,1>>, {shift}), []), \
             E = try erlang:decode_packet(raw, <<1:3>>, []) catch error:X -> X end, \
             io:format(\"~w|~w|~w|~w|~w\", [P =:= binary:part(B, 2, 70), \
                 R =:= binary:part(B, 72, 100), binary:referenced_byte_size(R), M, E])"
        ));
        assert_eq!(oracle, "true|true|173|13|badarg");
        with_ctx(|ctx, atoms| {
            let decode = ("erlang", "decode_packet");
            let nil = RawWord::nil();
            let buffer = shifted(ctx, &input, shift);
            let (res, _) = call(ctx, atoms, decode, &[RawWord::small(2), buffer, nil]).unwrap();
            let &[_, _, packet, rest] = ctx.heap.object_tail(res, TAG_TUPLE).unwrap()[..4]
                .first_chunk()
                .unwrap();
            assert_eq!(bytes_of(ctx, packet), &input[2..72]);
            assert_eq!(bytes_of(ctx, rest), &input[72..]);
            assert_eq!(bitstring_referenced_byte_size_raw(&ctx.heap, rest), Ok(173));

            let short = shifted(ctx, &[0, 0, 0, 9, 1], shift);
            let (res, _) = call(ctx, atoms, decode, &[RawWord::small(4), short, nil]).unwrap();
            let more = ctx.heap.object_tail(res, TAG_TUPLE).unwrap();
            assert_eq!(more[1], RawWord::atom(atoms.intern("more")));
            assert_eq!(more[2], RawWord::small(13));

            let bits = trailing_bits(ctx);
            let raw = RawWord::atom(atoms.intern("raw"));
            let res = call(ctx, atoms, decode, &[raw, bits, nil]);
            assert!(matches!(res, Err(BifErr::BadArg)));
        });
    }
}

#[test]
fn binary_to_list_reads_a_shifted_binary_inline_and_across_slices() {
    for (len, yields) in [(64, false), (5_000, false), (50_000, true)] {
        let input = pattern(len);
        for shift in SHIFTS {
            with_ctx(|ctx, atoms| {
                let to_list = ("erlang", "binary_to_list");
                let bin = shifted(ctx, &input, shift);
                let (list, slices) = call(ctx, atoms, to_list, &[bin]).unwrap();
                assert_eq!(byte_list(ctx, list), input);
                assert_eq!(slices > 1, yields, "{len} bytes took {slices} slices");

                // Ranges `First..=Last` at both ends, across and past the binary.
                for (first, last) in [(3, len - 1), (1, 1), (len, len), (len, len + 1)] {
                    let range = [first, last].map(|n| RawWord::small(n as i64));
                    let res = call(ctx, atoms, to_list, &[bin, range[0], range[1]]);
                    let bytes = res.map(|(list, _)| byte_list(ctx, list));
                    let expected = input.get(first - 1..last).ok_or(BifErr::BadArg);
                    assert_eq!(bytes.as_deref(), expected.as_ref().map(|b| *b));
                }
            });
        }
    }
    with_ctx(|ctx, atoms| {
        let bits = trailing_bits(ctx);
        let res = call(ctx, atoms, ("erlang", "binary_to_list"), &[bits]);
        assert!(matches!(res, Err(BifErr::BadArg)));
    });
}

#[test]
fn iodata_walks_read_shifted_binaries_across_slices() {
    let input = pattern(150_000);
    let oracle = run_erl(
        "B = << <<(I * 7 rem 251)>> || I <- lists:seq(0, 149999) >>, \
         L = [1, Shift(B, 3) | Shift(<<\"tail\">>, 5)], \
         true = iolist_to_binary(L) =:= <<1, B/binary, \"tail\">>, \
         io:format(\"~w\", [binary_to_list(erlang:md5(L))])",
    );
    with_ctx(|ctx, atoms| {
        let (big, tail) = (shifted(ctx, &input, 3), shifted(ctx, b"tail", 5));
        let rest = ctx.heap.alloc_cons(big, tail);
        let list = ctx.heap.alloc_cons(RawWord::small(1), rest);
        let (bin, slices) = call(ctx, atoms, ("erlang", "iolist_to_binary"), &[list]).unwrap();
        assert!(slices > 1, "{slices} slices");
        assert_eq!(bytes_of(ctx, bin), [&[1], &input[..], b"tail"].concat());

        let (md5, slices) = call(ctx, atoms, ("erlang", "md5"), &[list]).unwrap();
        assert!(slices > 1, "{slices} slices");
        assert_eq!(format!("{:?}", bytes_of(ctx, md5)).replace(' ', ""), oracle);

        // A whole-byte binary is returned as it is, at any offset.
        let (same, _) = call(ctx, atoms, ("erlang", "iolist_to_binary"), &[big]).unwrap();
        assert_eq!(same, big);

        let bits = trailing_bits(ctx);
        let list = ctx.heap.alloc_cons(RawWord::small(1), bits);
        let res = call(ctx, atoms, ("erlang", "iolist_to_binary"), &[list]);
        assert!(matches!(res, Err(BifErr::BadArg)));
    });
}

#[test]
fn binary_byte_access_reads_a_shifted_binary() {
    let input = pattern(300);
    for shift in SHIFTS {
        let oracle = run_erl(&format!(
            "B = Shift(<< <<(I * 7 rem 251)>> || I <- lists:seq(0, 299) >>, {shift}), \
             E = try binary:at(B, 300) catch error:X -> X end, \
             io:format(\"~w\", [{{binary:first(B), binary:at(B, 200), binary:last(B), E}}])"
        ));
        assert_eq!(
            oracle,
            format!("{{{},{},{},badarg}}", input[0], input[200], input[299])
        );
        with_ctx(|ctx, atoms| {
            let bin = shifted(ctx, &input, shift);
            let mut byte = |name, args: &[RawWord]| {
                call(ctx, atoms, ("binary", name), args).map(|(w, _)| w.as_small().unwrap())
            };
            let at = |pos| [bin, RawWord::small(pos)];
            assert_eq!(byte("first", &[bin]), Ok(i64::from(input[0])));
            assert_eq!(byte("at", &at(200)), Ok(i64::from(input[200])));
            assert_eq!(byte("last", &[bin]), Ok(i64::from(input[299])));
            assert_eq!(byte("at", &at(300)), Err(BifErr::BadArg));

            let empty = shifted(ctx, b"", shift);
            for name in ["first", "last"] {
                let res = call(ctx, atoms, ("binary", name), &[empty]);
                assert!(matches!(res, Err(BifErr::BadArg)));
            }
        });
    }
}

/// A BIF can receive a term an earlier allocation in the same call spilled: the `SubBin`
/// descriptor (and the list cell holding it) is in overflow while its root stays in young.
#[test]
fn live_heap_readers_follow_a_shifted_descriptor_in_overflow() {
    let input = pattern(200);
    for shift in SHIFTS {
        with_ctx(|ctx, atoms| {
            let aligned = alloc_binary_raw(&mut ctx.heap, &input);
            let needle = alloc_binary_raw(&mut ctx.heap, &input[120..122]);
            let mut parent = vec![0u8; input.len() + 1];
            for (i, &b) in input.iter().enumerate() {
                parent[i] |= b >> shift;
                parent[i + 1] = b << (8 - shift);
            }
            let parent = alloc_binary_raw(&mut ctx.heap, &parent);
            ctx.heap.young_top = ctx.heap.young.len();
            let spilled =
                sub_bitstring_slice_raw(&mut ctx.heap, parent, shift, input.len() * 8).unwrap();
            let list = ctx.heap.alloc_cons(spilled, RawWord::nil());
            assert!(parent.as_overflow_ref().is_none());
            assert!(spilled.as_overflow_ref().is_some());
            assert!(list.as_overflow_ref().is_some());

            for (name, byte) in [("first", input[0]), ("last", input[199])] {
                let res = call(ctx, atoms, ("binary", name), &[spilled]);
                assert_eq!(res, Ok((RawWord::small(i64::from(byte)), 0)));
            }
            let range = [RawWord::small(2), RawWord::small(4)];
            let args = [spilled, range[0], range[1]];
            let (bytes, _) = call(ctx, atoms, ("erlang", "binary_to_list"), &args).unwrap();
            assert_eq!(byte_list(ctx, bytes), &input[1..4]);
            assert!(call(ctx, atoms, ("binary", "matches"), &[spilled, needle]).is_ok());

            // `IoWalk` over the binary itself and over a list holding it.
            let (md5, _) = call(ctx, atoms, ("erlang", "md5"), &[aligned]).unwrap();
            let expected = bytes_of(ctx, md5);
            for iodata in [spilled, list] {
                let (md5, _) = call(ctx, atoms, ("erlang", "md5"), &[iodata]).unwrap();
                assert_eq!(bytes_of(ctx, md5), expected);
            }
            let to_binary = ("erlang", "iolist_to_binary");
            let (same, _) = call(ctx, atoms, to_binary, &[list]).unwrap();
            assert_eq!(bytes_of(ctx, same), input);

            // A one-element list is answered without a walk; `[1, [Bin], Bin | Bin]` is not.
            let rest = ctx.heap.alloc_cons(spilled, spilled);
            let rest = ctx.heap.alloc_cons(list, rest);
            let cells = ctx.heap.alloc_cons(RawWord::small(1), rest);
            assert!(rest.as_overflow_ref().is_some() && cells.as_overflow_ref().is_some());
            let (joined, _) = call(ctx, atoms, to_binary, &[cells]).unwrap();
            let expected = [&[1], &input[..], &input, &input].concat();
            assert_eq!(bytes_of(ctx, joined), expected);

            let bad = ctx.heap.alloc_cons(spilled, RawWord::small(1));
            let bad = ctx.heap.alloc_cons(spilled, bad);
            assert_eq!(call(ctx, atoms, to_binary, &[bad]), Err(BifErr::BadArg));
        });
    }
}

/// `jiffy` reads binaries with `enif_inspect_binary`, which accepts one at any bit offset.
#[cfg(feature = "json")]
#[test]
fn jiffy_reads_shifted_documents_strings_and_keys() {
    let long = "x".repeat(200);
    for text in ["short", long.as_str()] {
        let json = format!("{{\"{text}\":\"{text}\"}}");
        for shift in SHIFTS {
            with_ctx(|ctx, atoms| {
                let (encode, decode) = (("jiffy", "encode"), ("jiffy", "decode"));
                let key = shifted(ctx, text.as_bytes(), shift);
                let pair = ctx.heap.alloc_tuple2(key, key);
                let members = ctx.heap.alloc_cons(pair, RawWord::nil());
                let object =
                    dreamvm_core_bif::term_ops::alloc_tuple_in_heap(&mut ctx.heap, &[members]);
                let (encoded, _) = call(ctx, atoms, encode, &[object]).unwrap();
                assert_eq!(bytes_of(ctx, encoded), json.as_bytes());

                // A whole document, and one split inside an iolist.
                let whole = shifted(ctx, json.as_bytes(), shift);
                let (head, tail) = json.as_bytes().split_at(5);
                let (head, tail) = (shifted(ctx, head, shift), shifted(ctx, tail, shift));
                let split = ctx.heap.alloc_cons(head, tail);
                for doc in [whole, split] {
                    let (decoded, _) = call(ctx, atoms, decode, &[doc]).unwrap();
                    let (encoded, _) = call(ctx, atoms, encode, &[decoded]).unwrap();
                    assert_eq!(bytes_of(ctx, encoded), json.as_bytes());
                }

                let bits = trailing_bits(ctx);
                assert!(call(ctx, atoms, encode, &[bits]).is_err());
            });
        }
    }
}
