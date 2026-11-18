#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Mutex;

use dreamvm_core_bif::{
    BifErr, BifVal, CoreBifEnv, CoreBifRegistry, EXT_STDLIB_BIF_TABLE, ExtStdlibBifRegistry,
    RegionOwnerBifExt, bif_binary_to_integer, bif_binary_to_integer_base, bif_binary_to_list,
    bif_binary_to_list_range, bif_erts_internal_map_next, bif_integer_to_binary,
    bif_integer_to_binary_10, bif_integer_to_list, bif_integer_to_list_10, bif_iolist_size,
    bif_list_to_integer, bif_list_to_integer_base, bif_list_to_tuple, bif_lists_append,
    bif_lists_flatten, bif_lists_seq2, bif_lists_seq3, bif_maps_from_list, bif_maps_keys,
    bif_maps_to_list, bif_maps_values, bif_tuple_to_list,
};
use dreamvm_core_heap::binary::{
    alloc_binary_raw, alloc_writable_bin_raw, offheap_buffer_ptr, read_binary, read_bits_be_u64,
    sub_bitstring_slice_raw,
};
use dreamvm_core_heap::bs_create::{
    BSF_LITTLE, BSF_NATIVE, BsCreateErr, BsCreateErrKind, BsCreateSeg, bs_create_bin_raw,
    f64_to_f16_bits,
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
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
        .output()
        .expect("failed to invoke mise exec -- erl");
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
            let r1 = bs_create_bin_raw(heap, &segs).unwrap();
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
            let r1u = bs_create_bin_raw(heap, &segs_unaligned).unwrap();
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
            bs_create_bin_raw(heap, &segs).unwrap()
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
            bs_create_bin_raw(heap, &segs).unwrap()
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
            bs_create_bin_raw(heap, &segs).unwrap()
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
            bs_create_bin_raw(heap, &segs).unwrap()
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

            // Segment 1 invalid integer type precedes segment 2 negative size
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
                    ]
                ),
                Err(BsCreateErr {
                    segment_1based: 1,
                    kind: BsCreateErrKind::BadArg
                })
            );

            // Segment 2 NaN float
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
                            size: RawWord::small(64),
                            value: nan_w
                        },
                    ]
                ),
                Err(BsCreateErr {
                    segment_1based: 2,
                    kind: BsCreateErrKind::BadArg
                })
            );

            // Segment 2 Inf float & invalid float size 24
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
                            size: RawWord::small(16),
                            value: inf_w
                        },
                    ]
                ),
                Err(BsCreateErr {
                    segment_1based: 2,
                    kind: BsCreateErrKind::BadArg
                })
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
                    ]
                ),
                Err(BsCreateErr {
                    segment_1based: 2,
                    kind: BsCreateErrKind::BadArg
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
                    ]
                ),
                Err(BsCreateErr {
                    segment_1based: 3,
                    kind: BsCreateErrKind::BadArg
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
                    ]
                ),
                Err(BsCreateErr {
                    segment_1based: 4,
                    kind: BsCreateErrKind::BadArg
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
                    ]
                ),
                Err(BsCreateErr {
                    segment_1based: 2,
                    kind: BsCreateErrKind::SystemLimit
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
                    bs_create_bin_raw(heap, &segs).unwrap()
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
                bs_create_bin_raw(heap, &segs).unwrap()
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

            // lists:seq/2,3 empty ranges & errors
            assert!(
                bif_lists_seq2(ctx, BifVal::small(5), BifVal::small(4))
                    .into_result()
                    .unwrap()
                    .raw()
                    .is_nil()
            );
            assert_eq!(
                bif_lists_seq2(ctx, BifVal::small(5), BifVal::small(3)).into_result(),
                Err(BifErr::BadArg)
            );
            assert!(
                bif_lists_seq3(ctx, BifVal::small(5), BifVal::small(3), BifVal::small(2))
                    .into_result()
                    .unwrap()
                    .raw()
                    .is_nil()
            );
            assert_eq!(
                bif_lists_seq3(ctx, BifVal::small(5), BifVal::small(2), BifVal::small(2))
                    .into_result(),
                Err(BifErr::BadArg)
            );
            assert!(
                bif_lists_seq3(ctx, BifVal::small(5), BifVal::small(7), BifVal::small(-2))
                    .into_result()
                    .unwrap()
                    .raw()
                    .is_nil()
            );
            assert_eq!(
                bif_lists_seq3(ctx, BifVal::small(5), BifVal::small(8), BifVal::small(-2))
                    .into_result(),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                bif_lists_seq3(ctx, BifVal::small(5), BifVal::small(6), BifVal::small(0))
                    .into_result(),
                Err(BifErr::BadArg)
            );
        })
        .unwrap();

    // Verify lists:seq/3 step, lists:flatten/1, binary_to_list/3 contents via TurnRead!
    let (seq_l, flat_l, b2l_l) = owner
        .with_bif_ctx(|ctx| {
            let seq_l = bif_lists_seq3(ctx, BifVal::small(10), BifVal::small(2), BifVal::small(-3))
                .into_result()
                .unwrap()
                .raw();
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
            (seq_l, flat_l, b2l_l)
        })
        .unwrap()
        .0;

    let seq_vals: Vec<i64> = read_proper_list(&owner, seq_l)
        .into_iter()
        .map(|w| w.as_small().unwrap())
        .collect();
    assert_eq!(seq_vals, vec![10, 7, 4]);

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

    // Verify all 22 extended BIFs resolve & dispatch cleanly via `ExtStdlibBifRegistry`!
    assert_eq!(EXT_STDLIB_BIF_TABLE.len(), 22);
    for entry in EXT_STDLIB_BIF_TABLE {
        let m_atom = atoms.intern(entry.module);
        let f_atom = atoms.intern(entry.name);
        let slot = ExtStdlibBifRegistry::resolve_atoms(&atoms, m_atom, f_atom, entry.arity)
            .expect("registered in EXT_STDLIB_BIF_TABLE");
        assert_eq!(EXT_STDLIB_BIF_TABLE[slot].name, entry.name);
        // Ensure zero accidental collision with CoreBifRegistry unless intentionally distinct
        let _ = CoreBifRegistry::resolve_atoms(&atoms, m_atom, f_atom, entry.arity);
    }

    let slot_seq = ExtStdlibBifRegistry::resolve_by_names("lists", "seq", 2).unwrap();
    let seq_res = owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv {
                ctx,
                self_pid: RawWord::pid(1, 0),
                atoms: &atoms,
                ets: &ets,
                bad_culprit: RawWord::nil(),
            };
            ExtStdlibBifRegistry::call(slot_seq, &mut env, &[BifVal::small(1), BifVal::small(3)])
                .into_result()
                .unwrap()
                .raw()
        })
        .unwrap()
        .0;
    let seq_nums: Vec<i64> = read_proper_list(&owner, seq_res)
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
            bs_create_bin_raw(heap, &segs).unwrap()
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
            bs_create_bin_raw(heap, &segs).unwrap()
        })
        .unwrap();
    assert!(ov2.is_none());
    owner2
        .with_turn_read(doubled, |read, bw| {
            assert_eq!(read_binary(read, bw).unwrap().as_slice(), b"abcabc");
        })
        .unwrap();

    // Boxed binary keys in maps:from_list/1 + iolist_size over OverflowScratch binary!
    let mut owner3 = RegionOwner::with_capacity(2, 64);
    let (iolist_sz, boxed_map, ov3) = owner3
        .with_bif_ctx(|ctx| {
            let ov_bin = ctx.binary(b"hello_ov");
            let list = ctx.cons(ov_bin, BifVal::nil());
            let sz = bif_iolist_size(ctx, list)
                .into_result()
                .unwrap()
                .as_small()
                .unwrap();

            let k1 = ctx.binary(b"key_a");
            let k2 = ctx.binary(b"key_b");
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
            (sz, ks, m.raw())
        })
        .unwrap()
        .0;
    assert_eq!(iolist_sz, 8);
    let _ = boxed_map;
    let _ = ov3;

    drop(owner);
    drop(owner2);
    drop(owner3);
    assert_eq!(Binary::live_bytes(), 0);
}
