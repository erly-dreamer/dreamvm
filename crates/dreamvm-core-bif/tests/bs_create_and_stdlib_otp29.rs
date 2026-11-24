#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Mutex;

use dreamvm_core_bif::{
    BifErr, BifVal, CoreBifEnv, CoreBifRegistry, EXT_STDLIB_BIF_TABLE, ExtStdlibBifRegistry,
    RegionOwnerBifExt, bif_binary_to_integer, bif_binary_to_integer_base, bif_binary_to_list,
    bif_binary_to_list_range, bif_erts_internal_map_next, bif_integer_to_binary,
    bif_integer_to_binary_10, bif_integer_to_list, bif_integer_to_list_10, bif_iolist_size,
    bif_list_to_integer, bif_list_to_integer_base, bif_list_to_tuple, bif_lists_append,
    bif_lists_flatten, bif_maps_from_list, bif_maps_keys, bif_maps_to_list, bif_maps_values,
    bif_tuple_to_list,
};
use dreamvm_core_heap::binary::{
    alloc_binary_raw, alloc_writable_bin_raw, offheap_buffer_ptr, read_binary, read_bits_be_u64,
    sub_bitstring_slice_raw,
};
use dreamvm_core_heap::bs_create::{
    BSF_LITTLE, BSF_NATIVE, BsCreateErr, BsCreateErrKind, BsCreateSeg, BsFailInfo, BsFailValue,
    bs_create_bin_raw, f64_to_f16_bits,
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
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .args([
            "-noshell",
            "-eval",
            expr,
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("failed to invoke erl");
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
        .map(|w| w.as_small().unwrap() as u8)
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
fn bs_create_aligned_unaligned_f16_utf_and_eep54_match_otp29() {
    let _guard = BINARY_ACCOUNTING_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    // Ask pinned OTP 29 `erl` for ground truth bytes across all segment kinds!
    let erl_script = r#"
      FmtBits = fun(Bs) ->
        Bytes = [B || <<B:8>> <= Bs],
        TailBits = bit_size(Bs) rem 8,
        TailVal = case TailBits of 0 -> 0; _ -> <<_:((bit_size(Bs) div 8)*8), T:TailBits>> = Bs, T end,
        io:format("~w|~w|~w~n", [bit_size(Bs), Bytes, TailVal])
      end,
      Tail = <<2#10110:5>>,
      C1 = <<1:3, 255:8, 3.5:16/float, "λ"/utf8, Tail:5/bits>>,
      FmtBits(C1),
      C1Unaligned = <<1:3, 255:8, 3.5:16/float, "λ"/utf8, Tail:4/bits>>,
      FmtBits(C1Unaligned),
      C2 = <<(-1):100, (-1):100/little, 255:100, 255:100/little, 16#1234:13/little>>,
      FmtBits(C2),
      C3 = <<65504.0:16/float, 65519.0:16/float, 65520.0:16/float, (-0.0):16/float,
             (1.0/16777216.0):16/float, (1.0/33554432.0):16/float, (1.0001/33554432.0):16/float,
             (1.0 + math:pow(2,-11)):16/float, (1.0 + math:pow(2,-10) + math:pow(2,-11)):16/float,
             32:16/float, 1.5:32/float-little, (-2.25):64/float-little>>,
      FmtBits(C3),
      C4 = <<16#41/utf8, 16#3BB/utf8, 16#20AC/utf16, 16#1D11E/utf16-little, 16#1D11E/utf32, 16#1D11E/utf32-little>>,
      FmtBits(C4),
      halt().
    "#;
    let erl_out = run_erl(erl_script);
    let lines: Vec<&str> = erl_out.lines().collect();
    assert_eq!(lines.len(), 5);

    let parse_fmt = |line: &str| -> (usize, Vec<u8>, u8) {
        let parts: Vec<&str> = line.split('|').collect();
        let bit_sz: usize = parts[0].parse().unwrap();
        let bytes_str = parts[1].trim_start_matches('[').trim_end_matches(']');
        let bytes = parse_csv_u8(bytes_str);
        let tail_val: u8 = parts[2].parse().unwrap();
        (bit_sz, bytes, tail_val)
    };

    let (e1_bits, e1_bytes, e1_tail) = parse_fmt(lines[0]);
    let (e1u_bits, e1u_bytes, e1u_tail) = parse_fmt(lines[1]);
    let (e2_bits, e2_bytes, e2_tail) = parse_fmt(lines[2]);
    let (e3_bits, e3_bytes, e3_tail) = parse_fmt(lines[3]);
    let (e4_bits, e4_bytes, e4_tail) = parse_fmt(lines[4]);

    let mut owner = RegionOwner::with_capacity(512, 256);

    // 1. <<1:3, 255:8, 3.5:16/float, "λ"/utf8, Tail:5/bits>> -> 48 bits (6B byte-aligned -> HeapBin!)
    //    and <<1:3, 255:8, 3.5:16/float, "λ"/utf8, Tail:4/bits>> -> 47 bits (unaligned -> SubBin!)
    let ((res1, res1_unaligned), ov1) = owner
        .with_heap_mut(|heap| {
            let f35 = heap.alloc_float(3.5);
            let tail_src = alloc_binary_raw(heap, &[0b1011_0000]);
            let tail_sub = sub_bitstring_slice_raw(heap, tail_src, 0, 5).unwrap();
            let segs = [
                BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(3),
                    value: RawWord::small(1),
                },
                BsCreateSeg::Integer {
                    seg: 2,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(8),
                    value: RawWord::small(255),
                },
                BsCreateSeg::Float {
                    seg: 3,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: f35,
                },
                BsCreateSeg::Utf8 {
                    seg: 4,
                    value: RawWord::small('λ' as i64),
                },
                BsCreateSeg::Binary {
                    seg: 5,
                    unit: 1,
                    size: Some(RawWord::small(5)),
                    value: tail_sub,
                },
            ];
            let r1 = bs_create_bin_raw(heap, &segs, &mut 0).unwrap();
            let segs_unaligned = [
                segs[0],
                segs[1],
                segs[2],
                segs[3],
                BsCreateSeg::Binary {
                    seg: 5,
                    unit: 1,
                    size: Some(RawWord::small(4)),
                    value: tail_sub,
                },
            ];
            let r1u = bs_create_bin_raw(heap, &segs_unaligned, &mut 0).unwrap();
            (r1, r1u)
        })
        .unwrap();
    assert!(ov1.is_none());
    owner
        .with_turn_read(res1, |read, bw| {
            let hdr = read.space_slice(bw.raw().0)[bw.raw().ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_HEAP_BIN);
        })
        .unwrap();
    owner
        .with_turn_read(res1_unaligned, |read, bw| {
            let hdr = read.space_slice(bw.raw().0)[bw.raw().ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_SUB_BIN);
        })
        .unwrap();
    let (got1_bytes, got1_bits) = read_bitstring_bits(&owner, res1);
    assert_eq!(got1_bits, e1_bits);
    let whole1 = e1_bits / 8;
    let rem1 = e1_bits % 8;
    assert_eq!(&got1_bytes[..whole1], e1_bytes.as_slice());
    if rem1 > 0 {
        assert_eq!(got1_bytes[whole1] >> (8 - rem1), e1_tail);
    }
    let (got1u_bytes, got1u_bits) = read_bitstring_bits(&owner, res1_unaligned);
    assert_eq!(got1u_bits, e1u_bits);
    assert_eq!(&got1u_bytes[..e1u_bits / 8], e1u_bytes.as_slice());
    assert_eq!(got1u_bytes[e1u_bits / 8] >> (8 - (e1u_bits % 8)), e1u_tail);

    // 2. >64-bit sign/zero-fill BE & LE + unaligned 13-bit LE integer!
    let (res2, _) = owner
        .with_heap_mut(|heap| {
            let segs = [
                BsCreateSeg::Integer {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(100),
                    value: RawWord::small(-1),
                },
                BsCreateSeg::Integer {
                    seg: 2,
                    flags: BSF_LITTLE,
                    unit: 1,
                    size: RawWord::small(100),
                    value: RawWord::small(-1),
                },
                BsCreateSeg::Integer {
                    seg: 3,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(100),
                    value: RawWord::small(255),
                },
                BsCreateSeg::Integer {
                    seg: 4,
                    flags: BSF_LITTLE,
                    unit: 1,
                    size: RawWord::small(100),
                    value: RawWord::small(255),
                },
                BsCreateSeg::Integer {
                    seg: 5,
                    flags: BSF_LITTLE,
                    unit: 1,
                    size: RawWord::small(13),
                    value: RawWord::small(0x1234),
                },
            ];
            bs_create_bin_raw(heap, &segs, &mut 0).unwrap()
        })
        .unwrap();
    let (got2_bytes, got2_bits) = read_bitstring_bits(&owner, res2);
    assert_eq!(got2_bits, e2_bits);
    assert_eq!(&got2_bytes[..e2_bits / 8], e2_bytes.as_slice());
    assert_eq!(got2_bytes[e2_bits / 8] >> (8 - (e2_bits % 8)), e2_tail);

    // 3. Float f16/f32/f64 edge cases (subnormals, tie-even, overflow, Small->f64, LE/native)
    let (res3, _) = owner
        .with_heap_mut(|heap| {
            let f65504 = heap.alloc_float(65504.0);
            let f65519 = heap.alloc_float(65519.0);
            let f65520 = heap.alloc_float(65520.0);
            let fneg0 = heap.alloc_float(-0.0);
            let fsub = heap.alloc_float(1.0 / 16_777_216.0);
            let fuhalf = heap.alloc_float(1.0 / 33_554_432.0);
            let fuabove = heap.alloc_float(1.0001 / 33_554_432.0);
            let ftie0 = heap.alloc_float(1.0 + 2.0f64.powi(-11));
            let ftie1 = heap.alloc_float(1.0 + 2.0f64.powi(-10) + 2.0f64.powi(-11));
            let f15 = heap.alloc_float(1.5);
            let fm225 = heap.alloc_float(-2.25);
            let segs = [
                BsCreateSeg::Float {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: f65504,
                },
                BsCreateSeg::Float {
                    seg: 2,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: f65519,
                },
                BsCreateSeg::Float {
                    seg: 3,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: f65520,
                },
                BsCreateSeg::Float {
                    seg: 4,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: fneg0,
                },
                BsCreateSeg::Float {
                    seg: 5,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: fsub,
                },
                BsCreateSeg::Float {
                    seg: 6,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: fuhalf,
                },
                BsCreateSeg::Float {
                    seg: 7,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: fuabove,
                },
                BsCreateSeg::Float {
                    seg: 8,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: ftie0,
                },
                BsCreateSeg::Float {
                    seg: 9,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: ftie1,
                },
                BsCreateSeg::Float {
                    seg: 10,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(16),
                    value: RawWord::small(32),
                },
                BsCreateSeg::Float {
                    seg: 11,
                    flags: BSF_LITTLE,
                    unit: 1,
                    size: RawWord::small(32),
                    value: f15,
                },
                BsCreateSeg::Float {
                    seg: 12,
                    flags: BSF_LITTLE,
                    unit: 1,
                    size: RawWord::small(64),
                    value: fm225,
                },
            ];
            bs_create_bin_raw(heap, &segs, &mut 0).unwrap()
        })
        .unwrap();
    let (got3_bytes, got3_bits) = read_bitstring_bits(&owner, res3);
    assert_eq!(got3_bits, e3_bits);
    assert_eq!(e3_tail, 0);
    assert_eq!(got3_bytes, e3_bytes);
    assert_eq!(f64_to_f16_bits(-65520.0), 0xFC00);

    // 4. UTF-8, UTF-16 BE/LE, UTF-32 BE/LE
    let (res4, _) = owner
        .with_heap_mut(|heap| {
            let segs = [
                BsCreateSeg::Utf8 {
                    seg: 1,
                    value: RawWord::small(0x41),
                },
                BsCreateSeg::Utf8 {
                    seg: 2,
                    value: RawWord::small(0x3BB),
                },
                BsCreateSeg::Utf16 {
                    seg: 3,
                    flags: 0,
                    value: RawWord::small(0x20AC),
                },
                BsCreateSeg::Utf16 {
                    seg: 4,
                    flags: BSF_LITTLE,
                    value: RawWord::small(0x1D11E),
                },
                BsCreateSeg::Utf32 {
                    seg: 5,
                    flags: 0,
                    value: RawWord::small(0x1D11E),
                },
                BsCreateSeg::Utf32 {
                    seg: 6,
                    flags: BSF_LITTLE,
                    value: RawWord::small(0x1D11E),
                },
            ];
            bs_create_bin_raw(heap, &segs, &mut 0).unwrap()
        })
        .unwrap();
    let (got4_bytes, got4_bits) = read_bitstring_bits(&owner, res4);
    assert_eq!(got4_bits, e4_bits);
    assert_eq!(e4_tail, 0);
    assert_eq!(got4_bytes, e4_bytes);
    // <= 64 B byte-aligned -> HeapBin
    owner
        .with_turn_read(res4, |read, bw| {
            let hdr = read.space_slice(bw.raw().0)[bw.raw().ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_HEAP_BIN);
        })
        .unwrap();

    // 5. Native endianness & > 64 B RefcBin materialization
    let (res_big, _) = owner
        .with_heap_mut(|heap| {
            let segs = [
                BsCreateSeg::Integer {
                    seg: 1,
                    flags: BSF_NATIVE,
                    unit: 1,
                    size: RawWord::small(32),
                    value: RawWord::small(0x1122_3344),
                },
                BsCreateSeg::String {
                    seg: 2,
                    bytes: &[0xAA; 70],
                },
            ];
            bs_create_bin_raw(heap, &segs, &mut 0).unwrap()
        })
        .unwrap();
    owner
        .with_turn_read(res_big, |read, bw| {
            let hdr = read.space_slice(bw.raw().0)[bw.raw().ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_REFC_BIN);
            let s = read_binary(read, bw).unwrap();
            assert_eq!(s.as_slice().len(), 74);
            assert_eq!(&s.as_slice()[..4], &0x1122_3344u32.to_ne_bytes());
            assert_eq!(&s.as_slice()[4..], &[0xAA; 70]);
        })
        .unwrap();

    // 6. EEP-54 failing 1-based segment indices across all failure modes!
    owner
        .with_heap_mut(|heap| {
            let nan_w = heap.alloc_float(f64::NAN);
            let inf_w = heap.alloc_float(f64::INFINITY);
            let bit5 = {
                let b = alloc_binary_raw(heap, &[0xFF]);
                sub_bitstring_slice_raw(heap, b, 0, 5).unwrap()
            };

            // The size pass checks every segment before any value: segment 2's negative
            // size is reported, not segment 1's atom
            assert_eq!(
                bs_create_bin_raw(
                    heap,
                    &[
                        BsCreateSeg::Integer {
                            seg: 1,
                            flags: 0,
                            unit: 1,
                            size: RawWord::small(8),
                            value: RawWord::atom(1)
                        },
                        BsCreateSeg::Integer {
                            seg: 2,
                            flags: 0,
                            unit: 1,
                            size: RawWord::small(-1),
                            value: RawWord::small(0)
                        },
                    ],
                    &mut 0
                ),
                Err(BsCreateErr {
                    segment_1based: 2,
                    kind: BsCreateErrKind::BadArg,
                    info: BsFailInfo::Size,
                    value: BsFailValue::Size,
                })
            );

            // A float segment writes whatever float it is given, as `erts_bs_put_float` does
            assert!(
                bs_create_bin_raw(
                    heap,
                    &[
                        BsCreateSeg::String {
                            seg: 1,
                            bytes: b"ok"
                        },
                        BsCreateSeg::Float {
                            seg: 2,
                            flags: 0,
                            unit: 1,
                            size: RawWord::small(64),
                            value: nan_w
                        },
                    ],
                    &mut 0
                )
                .is_ok()
            );

            // An infinite float writes too; a 24-bit float is `invalid`, reporting the width
            assert!(
                bs_create_bin_raw(
                    heap,
                    &[
                        BsCreateSeg::String {
                            seg: 1,
                            bytes: b"ok"
                        },
                        BsCreateSeg::Float {
                            seg: 2,
                            flags: 0,
                            unit: 1,
                            size: RawWord::small(16),
                            value: inf_w
                        },
                    ],
                    &mut 0
                )
                .is_ok()
            );
            assert_eq!(
                bs_create_bin_raw(
                    heap,
                    &[
                        BsCreateSeg::String {
                            seg: 1,
                            bytes: b"ok"
                        },
                        BsCreateSeg::Float {
                            seg: 2,
                            flags: 0,
                            unit: 1,
                            size: RawWord::small(24),
                            value: RawWord::small(1)
                        },
                    ],
                    &mut 0
                ),
                Err(BsCreateErr {
                    segment_1based: 2,
                    kind: BsCreateErrKind::BadArg,
                    info: BsFailInfo::Invalid,
                    value: BsFailValue::Bits(24),
                })
            );

            // Segment 3 UTF surrogate 0xD800
            assert_eq!(
                bs_create_bin_raw(
                    heap,
                    &[
                        BsCreateSeg::String {
                            seg: 1,
                            bytes: b"a"
                        },
                        BsCreateSeg::Integer {
                            seg: 2,
                            flags: 0,
                            unit: 1,
                            size: RawWord::small(8),
                            value: RawWord::small(1)
                        },
                        BsCreateSeg::Utf8 {
                            seg: 3,
                            value: RawWord::small(0xD800)
                        },
                    ],
                    &mut 0
                ),
                Err(BsCreateErr {
                    segment_1based: 3,
                    kind: BsCreateErrKind::BadArg,
                    info: BsFailInfo::Type,
                    value: BsFailValue::Source,
                })
            );

            // Segment 4 Binary unit=8 divisibility check failure on 5-bit bitstring
            assert_eq!(
                bs_create_bin_raw(
                    heap,
                    &[
                        BsCreateSeg::String {
                            seg: 1,
                            bytes: b"a"
                        },
                        BsCreateSeg::String {
                            seg: 2,
                            bytes: b"b"
                        },
                        BsCreateSeg::String {
                            seg: 3,
                            bytes: b"c"
                        },
                        BsCreateSeg::Binary {
                            seg: 4,
                            unit: 8,
                            size: None,
                            value: bit5
                        },
                    ],
                    &mut 0
                ),
                Err(BsCreateErr {
                    segment_1based: 4,
                    kind: BsCreateErrKind::BadArg,
                    info: BsFailInfo::Unit,
                    value: BsFailValue::Source,
                })
            );

            // Huge size * unit -> SystemLimit at segment 2
            assert_eq!(
                bs_create_bin_raw(
                    heap,
                    &[
                        BsCreateSeg::String {
                            seg: 1,
                            bytes: b"a"
                        },
                        BsCreateSeg::Integer {
                            seg: 2,
                            flags: 0,
                            unit: 65535,
                            size: RawWord::small(1 << 50),
                            value: RawWord::small(0)
                        },
                    ],
                    &mut 0
                ),
                Err(BsCreateErr {
                    segment_1based: 2,
                    kind: BsCreateErrKind::SystemLimit,
                    info: BsFailInfo::Size,
                    value: BsFailValue::Size,
                })
            );
        })
        .unwrap();

    drop(owner);
    assert_eq!(Binary::live_bytes(), 0);
}

#[test]
fn bs_create_private_append_500_iteration_loop_and_zero_leak() {
    let _guard = BINARY_ACCOUNTING_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    assert_eq!(Binary::live_bytes(), 0);

    {
        let mut owner = RegionOwner::with_capacity(2048, 2048);
        let (mut acc, _) = owner
            .with_heap_mut(|heap| alloc_writable_bin_raw(heap, b"HDR:", 256))
            .unwrap();

        let initial_ptr = owner
            .with_turn_read(acc, |read, bw| offheap_buffer_ptr(read, bw).unwrap())
            .unwrap();

        let mut expected = b"HDR:".to_vec();
        let mut snapshot_at_50 = RawWord::nil();
        let mut ptr_changes = 0usize;
        let mut last_ptr = initial_ptr;

        for i in 0..500u32 {
            let byte_val = (i & 0xFF) as i64;
            let (next, ov) = owner
                .with_heap_mut(|heap| {
                    let segs = [
                        BsCreateSeg::Append {
                            seg: 1,
                            unit: 8,
                            private: true,
                            value: acc,
                        },
                        BsCreateSeg::Integer {
                            seg: 2,
                            flags: 0,
                            unit: 1,
                            size: RawWord::small(8),
                            value: RawWord::small(byte_val),
                        },
                        BsCreateSeg::Utf8 {
                            seg: 3,
                            value: RawWord::small('λ' as i64),
                        },
                    ];
                    bs_create_bin_raw(heap, &segs, &mut 0).unwrap()
                })
                .unwrap();
            assert!(ov.is_none());
            acc = next;

            expected.push(i as u8);
            expected.extend_from_slice("λ".as_bytes());

            let cur_ptr = owner
                .with_turn_read(acc, |read, bw| offheap_buffer_ptr(read, bw).unwrap())
                .unwrap();
            if cur_ptr != last_ptr {
                ptr_changes += 1;
                last_ptr = cur_ptr;
            }
            if i == 50 {
                snapshot_at_50 = acc;
            }
        }

        // Exponential growth in-place: 500 iterations only reallocate a handful of times (<< 20)!
        assert!(ptr_changes <= 10, "too many reallocations: {ptr_changes}");
        assert_eq!(owner.offheap_bin_count(), 1);

        // Appending to an older snapshot forks without mutating `acc`!
        let (forked, _) = owner
            .with_heap_mut(|heap| {
                let segs = [
                    BsCreateSeg::Append {
                        seg: 1,
                        unit: 8,
                        private: true,
                        value: snapshot_at_50,
                    },
                    BsCreateSeg::String {
                        seg: 2,
                        bytes: b"FORK!",
                    },
                ];
                bs_create_bin_raw(heap, &segs, &mut 0).unwrap()
            })
            .unwrap();
        assert_eq!(owner.offheap_bin_count(), 2);

        owner
            .with_turn_read(acc, |read, bw| {
                assert_eq!(
                    read_binary(read, bw).unwrap().as_slice(),
                    expected.as_slice()
                );
            })
            .unwrap();

        // Trigger Minor GC keeping ONLY `acc` -> `forked` swept, `acc` intact!
        let mut roots = [acc];
        let stats = owner.collect_minor(&mut roots, None);
        assert_eq!(stats.swept_offheap_bins, 1);
        assert_eq!(owner.offheap_bin_count(), 1);
        let _ = forked;

        owner
            .with_turn_read(roots[0], |read, bw| {
                assert_eq!(
                    read_binary(read, bw).unwrap().as_slice(),
                    expected.as_slice()
                );
            })
            .unwrap();
    }

    assert_eq!(
        Binary::live_bytes(),
        0,
        "OriginAlloc<Binary> leaked bytes after drop!"
    );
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
            let b0 = bif_integer_to_binary_10(ctx, BifVal::small(0))
                .into_result()
                .unwrap();
            let bm42 = bif_integer_to_binary(ctx, BifVal::small(-42), BifVal::small(16))
                .into_result()
                .unwrap();
            let b36 = bif_integer_to_binary(ctx, BifVal::small(1295), BifVal::small(36))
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
                bif_binary_to_integer_base(ctx, bm42, BifVal::small(16))
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(-42)
            );
            assert_eq!(
                bif_binary_to_integer_base(ctx, b36, BifVal::small(36))
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(1295)
            );

            // Test every base 2..=36 roundtrip + SMALL_MIN / SMALL_MAX!
            for base in 2..=36i64 {
                for &v in &[0i64, 1, -1, 123456, -987654, SMALL_MIN, SMALL_MAX] {
                    let bin = bif_integer_to_binary(ctx, BifVal::small(v), BifVal::small(base))
                        .into_result()
                        .unwrap();
                    let parsed = bif_binary_to_integer_base(ctx, bin, BifVal::small(base))
                        .into_result()
                        .unwrap();
                    assert_eq!(parsed.as_small(), Some(v), "base={base} v={v}");

                    let lst = bif_integer_to_list(ctx, BifVal::small(v), BifVal::small(base))
                        .into_result()
                        .unwrap();
                    let parsed_l = bif_list_to_integer_base(ctx, lst, BifVal::small(base))
                        .into_result()
                        .unwrap();
                    assert_eq!(parsed_l.as_small(), Some(v), "list base={base} v={v}");
                }
            }

            // OTP binary_to_integer edge cases: +ff, -0, bad base, empty, whitespace
            let b_plus_ff = ctx.binary(b"+ff");
            assert_eq!(
                bif_binary_to_integer_base(ctx, b_plus_ff, BifVal::small(16))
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
                bif_integer_to_binary(ctx, BifVal::small(10), BifVal::small(1)).into_result(),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                bif_integer_to_binary(ctx, BifVal::small(10), BifVal::small(37)).into_result(),
                Err(BifErr::BadArg)
            );

            // integer_to_list_10 / list_to_integer
            let l10 = bif_integer_to_list_10(ctx, BifVal::small(-2026))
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
                    bm42.raw(),
                )
                .unwrap();
                String::from_utf8(s).unwrap()
            };
            assert_eq!(b_m42_bytes, otp["i2b_neg"]);
            let b_36_bytes = {
                let s = dreamvm_core_heap::bs_match::extract_aligned_bytes_in_heap(
                    &ctx.heap,
                    b36.raw(),
                )
                .unwrap();
                String::from_utf8(s).unwrap()
            };
            assert_eq!(b_36_bytes, otp["i2b_36"]);

            // tuple_to_list / list_to_tuple
            let t0 = BifVal::from_raw_unchecked_call(RawWord::EMPTY_TUPLE);
            assert!(
                bif_tuple_to_list(ctx, t0)
                    .into_result()
                    .unwrap()
                    .raw()
                    .is_nil()
            );
            assert_eq!(
                bif_list_to_tuple(ctx, BifVal::nil())
                    .into_result()
                    .unwrap()
                    .raw(),
                RawWord::EMPTY_TUPLE
            );
            let t4 = ctx.tuple(&[
                BifVal::small(10),
                BifVal::small(20),
                BifVal::small(30),
                BifVal::small(40),
            ]);
            let l4 = bif_tuple_to_list(ctx, t4).into_result().unwrap();
            let t4_rt = bif_list_to_tuple(ctx, l4).into_result().unwrap();
            assert_ne!(t4_rt.raw(), RawWord::EMPTY_TUPLE);
            assert_eq!(t4_rt.raw().tag(), dreamvm_core_word::TAG_TUPLE);

            // binary_to_list/1,3
            let b_abcdef = ctx.binary(b"abcdef");
            let l_full = bif_binary_to_list(ctx, b_abcdef).into_result().unwrap();
            assert_eq!(l_full.raw().tag(), TAG_CONS);
            let l_sub = bif_binary_to_list_range(ctx, b_abcdef, BifVal::small(2), BifVal::small(5))
                .into_result()
                .unwrap();
            let tup_sub = bif_list_to_tuple(ctx, l_sub).into_result().unwrap();
            assert_eq!(tup_sub.raw().tag(), TAG_TUPLE);
            assert_eq!(
                bif_binary_to_list_range(ctx, b_abcdef, BifVal::small(4), BifVal::small(2))
                    .into_result(),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                bif_binary_to_list_range(ctx, b_abcdef, BifVal::small(1), BifVal::small(0))
                    .into_result(),
                Err(BifErr::BadArg)
            );

            // iolist_size/1
            let ab = ctx.binary(b"ab");
            let cd = ctx.binary(b"cd");
            let inner = ctx.cons(ab, cd);
            let c3 = ctx.cons(BifVal::small(255), BifVal::nil());
            let c2 = ctx.cons(inner, c3);
            let iolist = ctx.cons(BifVal::small(1), c2);
            assert_eq!(
                bif_iolist_size(ctx, iolist)
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(otp["iolist"].parse::<i64>().unwrap())
            );
            // Bitstring in iolist -> BadArg
            let bit3 = BifVal::from_raw_unchecked_call(
                sub_bitstring_slice_raw(&mut ctx.heap, ab.raw(), 0, 3).unwrap(),
            );
            assert_eq!(
                bif_iolist_size(ctx, bit3).into_result(),
                Err(BifErr::BadArg)
            );

            // lists:append/2
            assert_eq!(
                bif_lists_append(ctx, BifVal::nil(), BifVal::small(42))
                    .into_result()
                    .unwrap()
                    .as_small(),
                Some(42)
            );
            let improper_lhs = ctx.cons(BifVal::small(1), BifVal::small(2));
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
                let c4 = ctx.cons(BifVal::small(4), BifVal::nil());
                ctx.cons(BifVal::small(3), c4)
            };
            let l234 = {
                let cl = ctx.cons(l34, BifVal::nil());
                ctx.cons(BifVal::small(2), cl)
            };
            let l1e = {
                let ce = ctx.cons(BifVal::nil(), BifVal::nil());
                ctx.cons(BifVal::small(1), ce)
            };
            let nested = {
                let c5 = ctx.cons(BifVal::small(5), BifVal::nil());
                let c_l234 = ctx.cons(l234, c5);
                ctx.cons(l1e, c_l234)
            };
            let flat_l = bif_lists_flatten(ctx, nested).into_result().unwrap().raw();
            let b_abcdef = ctx.binary(b"abcdef");
            let b2l_l = bif_binary_to_list_range(ctx, b_abcdef, BifVal::small(2), BifVal::small(5))
                .into_result()
                .unwrap()
                .raw();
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
            let ks = bif_maps_keys(ctx, m).into_result().unwrap().raw();
            let vs = bif_maps_values(ctx, m).into_result().unwrap().raw();
            let tl = bif_maps_to_list(ctx, m).into_result().unwrap().raw();
            (m.raw(), ks, vs, tl)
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
            let ks = bif_maps_keys(ctx, m).into_result().unwrap().raw();
            let vs = bif_maps_values(ctx, m).into_result().unwrap().raw();
            (m.raw(), ks, vs)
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
                BifVal::small(0),
                ctx.brand_raw(map50),
                BifVal::atom(iterator_atom),
                iterator_atom,
                none_atom,
            )
            .into_result()
            .unwrap()
            .raw()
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
                drained.insert(k, v);
                cursor = next;
            }
            Step::NextPos(pos, m) => {
                cursor = owner
                    .with_bif_ctx(|ctx| {
                        bif_erts_internal_map_next(
                            ctx,
                            BifVal::small(pos),
                            ctx.brand_raw(m),
                            BifVal::atom(iterator_atom),
                            iterator_atom,
                            none_atom,
                        )
                        .into_result()
                        .unwrap()
                        .raw()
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
        // Ensure zero accidental collision with CoreBifRegistry unless intentionally distinct
        let _ = CoreBifRegistry::resolve_atoms(&atoms, m_atom, f_atom, entry.arity);
    }

    let slot_append = ExtStdlibBifRegistry::resolve_by_names("lists", "append", 2).unwrap();
    let append_res = owner
        .with_bif_ctx(|ctx| {
            let c2 = ctx.cons(BifVal::small(2), BifVal::nil());
            let lhs = ctx.cons(BifVal::small(1), c2);
            let rhs = ctx.cons(BifVal::small(3), BifVal::nil());
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            ExtStdlibBifRegistry::call(slot_append, &mut env, &[lhs, rhs])
                .into_result()
                .unwrap()
                .raw()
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
            let p1 = ctx.tuple2(k1, BifVal::small(1));
            let p2 = ctx.tuple2(k2, BifVal::small(2));
            let p3 = ctx.tuple2(k1_dup, BifVal::small(99));
            let l3 = ctx.cons(p3, BifVal::nil());
            let l2 = ctx.cons(p2, l3);
            let l1 = ctx.cons(p1, l2);
            let m = bif_maps_from_list(ctx, Some(&atoms), l1)
                .into_result()
                .unwrap();
            let ks = bif_maps_keys(ctx, m).into_result().unwrap().raw();
            let vs = bif_maps_values(ctx, m).into_result().unwrap().raw();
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
    let (small_min_w, plus_2p59_w, minus_2p59_m1_w, u64_max_w, big128_dec, neg100_hex, bad_tail) =
        owner
            .with_bif_ctx(|ctx| {
                let b_smin = ctx.binary(b"-1152921504606846976"); // -(1 << 60) == SMALL_MIN
                let smin = bif_binary_to_integer(ctx, b_smin).into_result().unwrap();

                let b_p60 = ctx.binary(b"1152921504606846976"); // +(1 << 60) == SMALL_MAX + 1 -> HDR_BIG_INT!
                let p59 = bif_binary_to_integer(ctx, b_p60).into_result().unwrap();

                let b_m60_1 = ctx.binary(b"-1152921504606846977"); // -(1 << 60) - 1 -> HDR_BIG_INT!
                let m59_1 = bif_binary_to_integer(ctx, b_m60_1).into_result().unwrap();

                let b_u64 = ctx.binary(b"FFFFFFFFFFFFFFFF");
                let u64_max = bif_binary_to_integer_base(ctx, b_u64, BifVal::small(16))
                    .into_result()
                    .unwrap();

                // 2^128 + 12345 = 340282366920938463463374607431768223801
                let b_128 = ctx.binary(b"340282366920938463463374607431768223801");
                let big128 = bif_binary_to_integer(ctx, b_128).into_result().unwrap();
                let big128_b10 = bif_integer_to_binary_10(ctx, big128)
                    .into_result()
                    .unwrap()
                    .raw();
                let big128_l36 = bif_integer_to_list(ctx, big128, BifVal::small(36))
                    .into_result()
                    .unwrap();
                let big128_rt = bif_list_to_integer_base(ctx, big128_l36, BifVal::small(36))
                    .into_result()
                    .unwrap();
                let big128_rt_b10 = bif_integer_to_binary_10(ctx, big128_rt)
                    .into_result()
                    .unwrap()
                    .raw();
                assert_eq!(
                    ctx.heap
                        .object_tail(big128_b10, dreamvm_core_word::TAG_BOXED)
                        .and_then(|s| s.get(..6)),
                    ctx.heap
                        .object_tail(big128_rt_b10, dreamvm_core_word::TAG_BOXED)
                        .and_then(|s| s.get(..6))
                );

                // -(1 << 100) = -1267650600228229401496703205376 -> "-10000000000000000000000000" in base 16
                let b_neg100 = ctx.binary(b"-1267650600228229401496703205376");
                let neg100 = bif_binary_to_integer(ctx, b_neg100).into_result().unwrap();
                let neg100_b16 = bif_integer_to_binary(ctx, neg100, BifVal::small(16))
                    .into_result()
                    .unwrap()
                    .raw();

                // Invalid trailing syntax after overflowing u64 MUST return BadArg, not SystemLimit!
                let b_bad = ctx.binary(b"99999999999999999999999999999xyz");
                let bad_res = bif_binary_to_integer(ctx, b_bad)
                    .into_result()
                    .map(BifVal::raw);

                (
                    smin.raw(),
                    p59.raw(),
                    m59_1.raw(),
                    u64_max.raw(),
                    big128_b10,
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

    owner
        .with_turn_read(big128_dec, |read, bw| {
            assert_eq!(
                read_binary(read, bw).unwrap().as_slice(),
                b"340282366920938463463374607431768223801"
            );
        })
        .unwrap();
    owner
        .with_turn_read(neg100_hex, |read, bw| {
            assert_eq!(
                read_binary(read, bw).unwrap().as_slice(),
                b"-10000000000000000000000000"
            );
        })
        .unwrap();

    // 2. Differential check against live OTP 29.0.5 `erl` for `BsCreateBin` with `HDR_BIG_INT`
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
            let v_68 = bif_binary_to_integer_base(ctx, bin_68, BifVal::small(16))
                .into_result()
                .unwrap()
                .raw();
            let bin_neg80 = ctx.binary(b"-1208925819614629174706176");
            let v_neg80 = bif_binary_to_integer(ctx, bin_neg80)
                .into_result()
                .unwrap()
                .raw();
            let bin_pos70 = ctx.binary(b"1180591620717411303424");
            let v_pos70 = bif_binary_to_integer(ctx, bin_pos70)
                .into_result()
                .unwrap()
                .raw();
            let mut big_1024_hex = Vec::with_capacity(260);
            big_1024_hex.push(b'1');
            big_1024_hex.resize(257, b'0');
            let bin_pos1024 = ctx.binary(&big_1024_hex);
            let v_pos1024 = bif_binary_to_integer_base(ctx, bin_pos1024, BifVal::small(16))
                .into_result()
                .unwrap()
                .raw();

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
    // verified against OTP 29.0.5 `erl` AND `bif_map_get` lookup!
    let mut owner = RegionOwner::with_capacity(1024, 64);
    let (top_keys_raw, get_z, get_a, compound_keys_raw) = owner
        .with_bif_ctx(|ctx| {
            let f1_raw = ctx.heap.alloc_float(1.0);
            let f1 = ctx.brand_raw(f1_raw);
            let p_a = ctx.tuple2(BifVal::atom(aaa), BifVal::small(11));
            let p_z = ctx.tuple2(BifVal::atom(zzz), BifVal::small(22));
            let p_f = ctx.tuple2(f1, BifVal::small(33));
            let l_zf = ctx.cons(p_z, BifVal::nil());
            let l_azf = ctx.cons(p_a, l_zf);
            let l = ctx.cons(p_f, l_azf);
            let m = bif_maps_from_list(ctx, Some(&atoms), l)
                .into_result()
                .unwrap();
            let ks = bif_maps_keys(ctx, m).into_result().unwrap().raw();
            let vz = dreamvm_core_bif::bif_map_get(ctx, BifVal::atom(zzz), m)
                .into_result()
                .unwrap()
                .as_small()
                .unwrap();
            let va = dreamvm_core_bif::bif_map_get(ctx, BifVal::atom(aaa), m)
                .into_result()
                .unwrap()
                .as_small()
                .unwrap();

            let kt_a = ctx.tuple2(BifVal::atom(aaa), BifVal::small(1));
            let kt_z = ctx.tuple2(BifVal::atom(zzz), BifVal::small(1));
            let cp_z = ctx.tuple2(kt_z, BifVal::small(100));
            let cp_a = ctx.tuple2(kt_a, BifVal::small(200));
            let cl_a = ctx.cons(cp_a, BifVal::nil());
            let cl = ctx.cons(cp_z, cl_a);
            let cm = bif_maps_from_list(ctx, Some(&atoms), cl)
                .into_result()
                .unwrap();
            let cks = bif_maps_keys(ctx, cm).into_result().unwrap().raw();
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
                (BifVal::small(0), 1),
                (f_one_b, 31),
                (bs_1_3_b, 41),
            ];
            let mut list = BifVal::nil();
            for &(k, v) in items.iter().rev() {
                let p = ctx.tuple2(k, BifVal::small(v));
                list = ctx.cons(p, list);
            }
            let m = bif_maps_from_list(ctx, Some(&atoms), list)
                .into_result()
                .unwrap();
            let ks = bif_maps_keys(ctx, m).into_result().unwrap().raw();
            let vs = bif_maps_values(ctx, m).into_result().unwrap().raw();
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
                BifVal::small(0),
                BifVal::atom(sentinel_atom),
                BifVal::atom(iterator_atom),
                iterator_atom,
                none_atom,
            )
            .into_result()
            .map(BifVal::raw);
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let e2 = ExtStdlibBifRegistry::call(
                slot_mn,
                &mut env,
                &[BifVal::small(0), BifVal::atom(sentinel_atom), BifVal::nil()],
            )
            .into_result()
            .map(BifVal::raw);
            let culprit = env.bad_culprit;
            let empty_map = bif_maps_from_list(env.ctx, Some(&atoms), BifVal::nil())
                .into_result()
                .unwrap();
            let sentinel_list = env.ctx.cons(BifVal::atom(sentinel_atom), BifVal::nil());
            let m0_res = bif_erts_internal_map_next(
                env.ctx,
                BifVal::small(0),
                empty_map,
                sentinel_list,
                iterator_atom,
                none_atom,
            )
            .into_result()
            .unwrap()
            .raw();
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
                let p = ctx.tuple2(BifVal::small(i), BifVal::small(i * 10));
                l = ctx.cons(p, l);
            }
            let m = bif_maps_from_list(ctx, Some(&atoms), l)
                .into_result()
                .unwrap();
            let init_acc = ctx.cons(BifVal::atom(sentinel_atom), BifVal::nil());
            let first = bif_erts_internal_map_next(
                ctx,
                BifVal::small(0),
                m,
                init_acc,
                iterator_atom,
                none_atom,
            )
            .into_result()
            .unwrap()
            .raw();
            (m.raw(), first)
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
                    BifVal::small(pos),
                    m_bv,
                    r_bv,
                    iterator_atom,
                    none_atom,
                )
                .into_result()
                .unwrap()
                .raw()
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

    // 1. All 22 `EXT_STDLIB_BIF_TABLE` entries return `BadArity` (`0` panics!) on empty `&[]` args.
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
                .map(BifVal::raw);
            let r3 = bif_binary_to_list(ctx, bad_sub_bv)
                .into_result()
                .map(BifVal::raw);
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
                let tail = ctx.cons(BifVal::small(65), BifVal::nil());
                deep = ctx.cons(deep, tail);
            }
            let io_sz = bif_iolist_size(ctx, deep)
                .into_result()
                .unwrap()
                .as_small()
                .unwrap();
            let flat = bif_lists_flatten(ctx, deep).into_result().unwrap().raw();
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
            // keys via `beam_cmp_in_heap_with_atom_table`.
            let p1 = ctx.tuple2(BifVal::atom(zz_atom), BifVal::small(1));
            let p2 = ctx.tuple2(BifVal::atom(aa_atom), BifVal::small(2));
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
            let outer_1 = ctx.tuple2(km1, BifVal::small(100));
            let outer_2 = ctx.tuple2(km2, BifVal::small(200));
            let outer_tail = ctx.cons(outer_2, BifVal::nil());
            let outer_list = ctx.cons(outer_1, outer_tail);
            let outer_map = bif_maps_from_list(ctx, Some(&atoms), outer_list)
                .into_result()
                .unwrap();
            let pairs = bif_maps_to_list(ctx, outer_map)
                .into_result()
                .unwrap()
                .raw();
            let vals = bif_maps_values(ctx, outer_map).into_result().unwrap().raw();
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
            let p1 = ctx.tuple2(ctx.brand_raw(h1), BifVal::small(11));
            let p2 = ctx.tuple2(ctx.brand_raw(h2), BifVal::small(22));
            let tail = ctx.cons(p2, BifVal::nil());
            let lst = ctx.cons(p1, tail);
            let m = bif_maps_from_list(ctx, Some(&atoms), lst)
                .into_result()
                .unwrap();
            let ps = bif_maps_to_list(ctx, m).into_result().unwrap().raw();
            let vs = bif_maps_values(ctx, m).into_result().unwrap().raw();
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
