#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::Mutex;

use dreamvm_core_heap::binary::{
    alloc_binary_raw, alloc_writable_bin_raw, offheap_buffer_ptr, read_binary, read_bits_be_u64,
    sub_bitstring_slice_raw,
};
use dreamvm_core_heap::bs_create::{
    BSF_LITTLE, BSF_NATIVE, BsCreateErr, BsCreateErrKind, BsCreateSeg, BsFailInfo, BsFailValue,
    bs_create_bin_raw, f64_to_f16_bits,
};
use dreamvm_core_heap::{AllocCategory, Binary, RegionOwner};
use dreamvm_core_word::{HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord};

static BINARY_ACCOUNTING_GUARD: Mutex<()> = Mutex::new(());

fn run_erl(expr: &str) -> String {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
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
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "erl exited with {:?}\nstdout: {}\nstderr: {stderr}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
    );
    String::from_utf8(out.stdout)
        .unwrap_or_else(|err| {
            panic!(
                "erl stdout was not UTF-8: {err}\nstdout bytes: {:?}\nstderr: {stderr}",
                err.as_bytes(),
            )
        })
        .trim()
        .to_string()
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

#[test]
fn bs_create_aligned_unaligned_f16_utf_and_eep54_match_otp29() {
    let _guard = BINARY_ACCOUNTING_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    // Ask pinned OTP 29 `erl` for ground truth bytes for the five construction
    // rows compared below (mixed aligned/unaligned segments, >64-bit BE/LE
    // integers, f16/f32/f64 floats, and utf8/utf16/utf32 segments).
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
        assert_eq!(
            parts.len(),
            3,
            "oracle row must be `bits|bytes|tail`: {line:?}"
        );
        let bit_sz: usize = parts[0].parse().unwrap();
        let bytes_str = parts[1];
        assert!(
            bytes_str.starts_with('[') && bytes_str.ends_with(']'),
            "oracle byte list must be bracketed: {line:?}"
        );
        let bytes = parse_csv_u8(&bytes_str[1..bytes_str.len() - 1]);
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

    // 3. Float f16/f32/f64 edge cases (subnormals, tie-even, overflow,
    //    Small value -> float, BE/LE; native endian is an integer case below)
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

    // 5. Native-endian integer & > 64 B RefcBin materialization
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

    // 6. EEP-54 failing 1-based segment indices, compared as structured errors:
    //    BadArg with `Size`, `Invalid` (bad float width), `Type` (UTF surrogate)
    //    and `Unit` (bitstring divisibility) fail infos, plus `SystemLimit`.
    let ((nan_res, inf_res), ov6) = owner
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

            // A float segment writes whatever float it is given, as `erts_bs_put_float`
            // does; the emitted NaN payload is asserted after the closure below.
            let nan_res = bs_create_bin_raw(
                heap,
                &[
                    BsCreateSeg::String {
                        seg: 1,
                        bytes: b"ok",
                    },
                    BsCreateSeg::Float {
                        seg: 2,
                        flags: 0,
                        unit: 1,
                        size: RawWord::small(64),
                        value: nan_w,
                    },
                ],
                &mut 0,
            )
            .expect("NaN float segment encodes");

            // An infinite f16 writes too (payload asserted below); a 24-bit float
            // is `invalid`, reporting the width
            let inf_res = bs_create_bin_raw(
                heap,
                &[
                    BsCreateSeg::String {
                        seg: 1,
                        bytes: b"ok",
                    },
                    BsCreateSeg::Float {
                        seg: 2,
                        flags: 0,
                        unit: 1,
                        size: RawWord::small(16),
                        value: inf_w,
                    },
                ],
                &mut 0,
            )
            .expect("infinite f16 segment encodes");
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
            (nan_res, inf_res)
        })
        .unwrap();
    assert!(ov6.is_none());

    // Nonfinite payloads are preserved bit-exactly, as `erts_bs_put_float` writes
    // the stored double's IEEE-754 representation: f64 quiet NaN and f16 +inf.
    owner
        .with_turn_read(nan_res, |read, bw| {
            let s = read_binary(read, bw).unwrap();
            assert_eq!(s.as_slice().len(), 10);
            assert_eq!(&s.as_slice()[..2], b"ok");
            assert_eq!(
                &s.as_slice()[2..],
                &f64::NAN.to_bits().to_be_bytes(),
                "f64 NaN payload must be preserved"
            );
        })
        .unwrap();
    owner
        .with_turn_read(inf_res, |read, bw| {
            let s = read_binary(read, bw).unwrap();
            assert_eq!(s.as_slice(), b"ok\x7C\x00");
        })
        .unwrap();

    // Cleanup guard: this fixture asserts whole-owner lifetime cleanup after
    // `drop`, not per-call heap rollback inside `bs_create_bin_raw`.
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

        // Exponential growth keeps the writable buffer in place; this counts
        // observed pointer changes, not allocation events.
        assert!(
            ptr_changes <= 10,
            "buffer base pointer moved too often: {ptr_changes}"
        );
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
