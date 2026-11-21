//! Complete OTP 29 `BsCreateBin` Bit-Syntax Construction Engine (`#[forbid(unsafe_code)]`)
//! with exact `EEP-54` 1-based failing segment reporting (`BsCreateErr`), single-register
//! `BsCreateRet` (`8 B` in `rax`, `0` `sret` spills), IEEE-754 binary16 round-to-nearest-even
//! float encoding, arbitrary-width `HDR_BIG_INT` two's-complement packing, UTF-8/16/32 scalar
//! validation, unaligned bit-stream copying, and amortized `O(1)` in-place `WritableBin`
//! (`Append` / `PrivateAppend`) growth.

use core::hint::cold_path;
use std::sync::Arc;

use dreamvm_core_word::{
    ERR_SENTINEL_TAG, HDR_BIG_INT, HDR_FLOAT, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN,
    HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG, TAG_BOXED,
};

use crate::binary::{
    ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_shared_refc_bin_raw, alloc_sub_bin_raw,
};
use crate::origin_alloc::OriginAlloc;
use crate::region::{BinBacking, HeapErr, HeapMut, TrackedBinBox, TrackedBinVec};

/// Bit-syntax field flags (`erl_bits.h` / BEAM `bs_field_flags`).
pub const BSF_ALIGNED: u8 = 1 << 0;
pub const BSF_LITTLE: u8 = 1 << 1;
pub const BSF_SIGNED: u8 = 1 << 2;
pub const BSF_EXACT: u8 = 1 << 3;
pub const BSF_NATIVE: u8 = 1 << 4;

/// Hard per-binary construction cap (`256 MiB` = `2,147,483,648` bits) returning `SystemLimit`
/// cleanly rather than aborting the host allocator on pathological `<<0:(1 bsl 50)/unit:8>>`.
pub const MAX_BS_CREATE_BYTES: usize = 1 << 28;
pub const MAX_BS_CREATE_BITS: usize = MAX_BS_CREATE_BYTES * 8;

#[inline(always)]
pub const fn is_little_endian(flags: u8) -> bool {
    if (flags & BSF_NATIVE) != 0 {
        cfg!(target_endian = "little")
    } else {
        (flags & BSF_LITTLE) != 0
    }
}

/// Failure category for `BsCreateBin` (`EEP-54` `{segment, N}` diagnostics).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum BsCreateErrKind {
    BadArg = 1,
    SystemLimit = 2,
}

impl BsCreateErrKind {
    #[inline(always)]
    const fn from_code(code: u8) -> Self {
        match code {
            2 => Self::SystemLimit,
            _ => Self::BadArg,
        }
    }
}

/// Exact `EEP-54` segment-indexed error returned by [`bs_create_bin_raw`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct BsCreateErr {
    pub segment_1based: u32,
    pub kind: BsCreateErrKind,
}

impl From<BsCreateErr> for HeapErr {
    #[inline(always)]
    fn from(err: BsCreateErr) -> Self {
        match err.kind {
            BsCreateErrKind::BadArg => Self::BadArg,
            BsCreateErrKind::SystemLimit => Self::SystemLimit,
        }
    }
}

/// Single-register (`8 B` in `rax`) return value for `bs_create_bin_ret`.
/// Encodes `BsCreateErr` via `ERR_SENTINEL_TAG` (`0x7D`):
/// `(segment_1based << 16) | (kind << 8) | ERR_SENTINEL_TAG`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct BsCreateRet(pub u64);

const _: () = assert!(core::mem::size_of::<BsCreateRet>() == 8);

impl BsCreateRet {
    #[inline(always)]
    pub const fn ok(word: RawWord) -> Self {
        Self(word.0)
    }

    #[inline(always)]
    pub const fn err(err: BsCreateErr) -> Self {
        Self(((err.segment_1based as u64) << 16) | ((err.kind as u64) << 8) | ERR_SENTINEL_TAG)
    }

    #[inline(always)]
    pub const fn is_err(self) -> bool {
        (self.0 & 0xFF) == ERR_SENTINEL_TAG
    }

    #[inline(always)]
    pub const fn into_result(self) -> Result<RawWord, BsCreateErr> {
        if (self.0 & 0xFF) == ERR_SENTINEL_TAG {
            let kind = BsCreateErrKind::from_code(((self.0 >> 8) & 0xFF) as u8);
            let segment_1based = (self.0 >> 16) as u32;
            Err(BsCreateErr {
                segment_1based,
                kind,
            })
        } else {
            Ok(RawWord(self.0))
        }
    }
}

/// Resolved segment descriptor for `bs_create_bin`.
#[derive(Clone, Copy, Debug)]
pub enum BsCreateSeg<'a> {
    /// `<<Value:Size/integer-unit:Unit-flags>>`
    Integer {
        seg: u32,
        flags: u8,
        unit: u16,
        size: RawWord,
        value: RawWord,
    },
    /// `<<Value:Size/float-unit:Unit-flags>>` (`16`, `32`, or `64` total bits)
    Float {
        seg: u32,
        flags: u8,
        unit: u16,
        size: RawWord,
        value: RawWord,
    },
    /// `<<Value/utf8>>`
    Utf8 { seg: u32, value: RawWord },
    /// `<<Value/utf16-flags>>`
    Utf16 { seg: u32, flags: u8, value: RawWord },
    /// `<<Value/utf32-flags>>`
    Utf32 { seg: u32, flags: u8, value: RawWord },
    /// `<<Value/binary-unit:Unit>>` (`size: None`) or `<<Value:Size/binary-unit:Unit>>`
    Binary {
        seg: u32,
        unit: u16,
        size: Option<RawWord>,
        value: RawWord,
    },
    /// Constant literal byte sequence (`"abc"`, `<<"xyz">>`).
    String { seg: u32, bytes: &'a [u8] },
    /// `Append` (`private: false`) or `PrivateAppend` (`private: true`) as Segment 1.
    Append {
        seg: u32,
        unit: u16,
        private: bool,
        value: RawWord,
    },
}

#[derive(Clone, Copy)]
enum SegPlan<'a> {
    Integer {
        val: i64,
        bits: usize,
        little: bool,
    },
    BigInt {
        raw: RawWord,
        bits: usize,
        little: bool,
    },
    Float {
        val: f64,
        bits: u8,
        little: bool,
    },
    Bytes4 {
        buf: [u8; 4],
        len: u8,
    },
    String(&'a [u8]),
    Binary {
        root_bin: RawWord,
        base_bit_off: usize,
        copy_bits: usize,
    },
}

const INLINE_PLAN_CAP: usize = 8;

/// Pure-Rust IEEE-754 binary16 (`f64 -> f16`) conversion using round-to-nearest-even
/// directly from `f64::to_bits()` (zero double-rounding).
#[inline]
pub fn f64_to_f16_bits(val: f64) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 48) & 0x8000) as u16;
    let exp = ((bits >> 52) & 0x7FF) as i32;
    let frac = bits & ((1u64 << 52) - 1);

    if exp == 0 {
        return sign;
    }
    if exp == 0x7FF {
        return if frac == 0 {
            sign | 0x7C00
        } else {
            sign | 0x7E00
        };
    }

    let unbiased_exp = exp - 1023;
    if unbiased_exp > 15 {
        return sign | 0x7C00;
    }
    if unbiased_exp >= -14 {
        let mant10 = (frac >> 42) as u16;
        let round_bit = (frac >> 41) & 1;
        let sticky = (frac & ((1u64 << 41) - 1)) != 0;
        let mut res = sign | (((unbiased_exp + 15) as u16) << 10) | mant10;
        if round_bit != 0 && (sticky || (mant10 & 1) != 0) {
            res += 1;
        }
        return res;
    }
    if unbiased_exp < -25 {
        return sign;
    }

    let sig = (1u64 << 52) | frac;
    let shift = (28 - unbiased_exp) as u32;
    let mant10 = (sig >> shift) as u16;
    let round_bit = (sig >> (shift - 1)) & 1;
    let sticky = (sig & ((1u64 << (shift - 1)) - 1)) != 0;
    let mut res = sign | mant10;
    if round_bit != 0 && (sticky || (mant10 & 1) != 0) {
        res += 1;
    }
    res
}

#[derive(Clone, Copy)]
struct BinSourceInfo {
    root_bin: RawWord,
    base_bit_off: usize,
    total_bits: usize,
}

fn validate_root_bin_byte_len(heap: &HeapMut<'_>, raw: RawWord) -> Option<usize> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let byte_len = RawWord::header_payload(hdr);
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let data_words = byte_len.div_ceil(8);
            let _ = tail.get(1..1 + data_words)?;
            Some(byte_len)
        }
        HDR_REFC_BIN => {
            let bin_id = tail.get(1)?.0 as u32;
            let _ = heap.bins.get_slice(bin_id, byte_len)?;
            Some(byte_len)
        }
        _ => None,
    }
}

fn inspect_bin_source(heap: &HeapMut<'_>, raw: RawWord) -> Option<BinSourceInfo> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => {
            let byte_len = validate_root_bin_byte_len(heap, raw)?;
            Some(BinSourceInfo {
                root_bin: raw,
                base_bit_off: 0,
                total_bits: byte_len.checked_mul(8)?,
            })
        }
        HDR_SUB_BIN => {
            let sub = tail.first_chunk::<4>()?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig = sub[1];
            let orig_bytes = validate_root_bin_byte_len(heap, orig)?;
            let orig_bits = orig_bytes.checked_mul(8)?;
            let byte_off = sub[2].0 as usize;
            let byte_len = sub[3].0 as usize;
            let base_bit_off = byte_off.checked_mul(8)?.checked_add(bit_off_rem as usize)?;
            let total_bits = byte_len.checked_mul(8)?.checked_add(bit_len_rem as usize)?;
            if base_bit_off.checked_add(total_bits)? > orig_bits {
                return None;
            }
            Some(BinSourceInfo {
                root_bin: orig,
                base_bit_off,
                total_bits,
            })
        }
        _ => None,
    }
}

fn read_heap_float(heap: &HeapMut<'_>, raw: RawWord) -> Option<f64> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let pair = tail.first_chunk::<2>()?;
    if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_FLOAT {
        return None;
    }
    Some(f64::from_bits(pair[1].0))
}

fn read_heap_bigint<'a>(heap: &'a HeapMut<'_>, raw: RawWord) -> Option<(bool, &'a [RawWord])> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return None;
    }
    let limb_count = RawWord::header_payload(hdr);
    if limb_count == 0 {
        return None;
    }
    let is_neg = ((hdr >> 7) & 1) != 0;
    let limbs = tail.get(1..1 + limb_count)?;
    Some((is_neg, limbs))
}

/// Lossless IEEE-754 round-to-nearest-even conversion of `HDR_BIG_INT` magnitude limbs to `f64`,
/// returning `None` when the rounded result overflows `f64::MAX` (`>= 2^1024`).
fn bigint_limbs_to_f64(is_neg: bool, limbs: &[RawWord]) -> Option<f64> {
    let mut n = limbs.len();
    while n > 0 && limbs.get(n - 1).is_some_and(|w| w.0 == 0) {
        n -= 1;
    }
    let Some(top_w) = limbs.get(n.wrapping_sub(1)) else {
        return Some(if is_neg { -0.0 } else { 0.0 });
    };
    let top = top_w.0;
    let lz = top.leading_zeros();
    let bit_len = ((n - 1) as u64)
        .saturating_mul(64)
        .saturating_add(64 - u64::from(lz));
    if bit_len > 1024 {
        return None;
    }
    if bit_len <= 53 {
        let mag = top as f64;
        return Some(if is_neg { -mag } else { mag });
    }
    let lo_limb = if n >= 2 {
        limbs.get(n - 2).map_or(0, |w| w.0)
    } else {
        0
    };
    let hi128 = ((top as u128) << 64) | (lo_limb as u128);
    let norm = hi128 << lz;
    let mut sig53 = (norm >> 75) as u64;
    let round_bit = ((norm >> 74) & 1) != 0;
    let tail_nonzero = n > 2
        && limbs
            .get(..n - 2)
            .is_some_and(|s| s.iter().any(|w| w.0 != 0));
    let sticky = ((norm & ((1u128 << 74) - 1)) != 0) || tail_nonzero;
    let mut unbiased_exp = (bit_len - 1) as i32;
    if round_bit && (sticky || (sig53 & 1) != 0) {
        sig53 += 1;
        if sig53 == (1u64 << 53) {
            sig53 >>= 1;
            unbiased_exp += 1;
        }
    }
    if unbiased_exp > 1023 {
        return None;
    }
    let biased_exp = (unbiased_exp + 1023) as u64;
    let sign_bit = if is_neg { 1u64 << 63 } else { 0 };
    Some(f64::from_bits(
        sign_bit | (biased_exp << 52) | (sig53 & ((1u64 << 52) - 1)),
    ))
}

fn refc_bin_id(heap: &HeapMut<'_>, raw: RawWord) -> Option<(usize, u32)> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let pair = tail.first_chunk::<2>()?;
    if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
        return None;
    }
    Some((RawWord::header_payload(pair[0].0), pair[1].0 as u32))
}

#[inline(always)]
fn decode_seg_bits(
    heap: &HeapMut<'_>,
    size_word: RawWord,
    unit: u16,
    seg: u32,
) -> Result<usize, BsCreateErr> {
    if let Some(sz) = size_word.as_small() {
        if sz < 0 {
            return Err(BsCreateErr {
                segment_1based: seg,
                kind: BsCreateErrKind::BadArg,
            });
        }
        let bits_u128 = (sz as u128) * (unit as u128);
        return usize::try_from(bits_u128)
            .ok()
            .filter(|&b| b <= MAX_BS_CREATE_BITS)
            .ok_or(BsCreateErr {
                segment_1based: seg,
                kind: BsCreateErrKind::SystemLimit,
            });
    }
    if let Some((is_neg, _)) = read_heap_bigint(heap, size_word) {
        if is_neg {
            return Err(BsCreateErr {
                segment_1based: seg,
                kind: BsCreateErrKind::BadArg,
            });
        }
        return if unit == 0 {
            Ok(0)
        } else {
            Err(BsCreateErr {
                segment_1based: seg,
                kind: BsCreateErrKind::SystemLimit,
            })
        };
    }
    Err(BsCreateErr {
        segment_1based: seg,
        kind: BsCreateErrKind::BadArg,
    })
}

/// Single-register (`rax`, `0` `sret` spills, `0` heap allocs on `<= 8`-segment `<= 64 B` fast path)
/// `bs_create_bin` entrypoint.
pub fn bs_create_bin_ret<'a>(heap: &mut HeapMut<'_>, segs: &[BsCreateSeg<'a>]) -> BsCreateRet {
    let Some(&first) = segs.first() else {
        return BsCreateRet::ok(alloc_binary_raw(heap, &[]));
    };

    if let BsCreateSeg::Append {
        seg,
        unit,
        private,
        value,
    } = first
    {
        return bs_create_append_ret(
            heap,
            seg,
            unit,
            private,
            value,
            segs.get(1..).unwrap_or(&[]),
        );
    }

    if segs.len() > INLINE_PLAN_CAP {
        return bs_create_spill_ret(heap, segs);
    }

    let mut inline_plans = [SegPlan::String(&[]); INLINE_PLAN_CAP];
    let mut total_bits: usize = 0;
    for (dst_slot, &seg_desc) in inline_plans.iter_mut().zip(segs.iter()) {
        let (plan, seg_bits, seg_num) = match plan_segment(heap, seg_desc) {
            Ok(v) => v,
            Err(e) => return BsCreateRet::err(e),
        };
        let Some(next_bits) = total_bits
            .checked_add(seg_bits)
            .filter(|&b| b <= MAX_BS_CREATE_BITS)
        else {
            return BsCreateRet::err(BsCreateErr {
                segment_1based: seg_num,
                kind: BsCreateErrKind::SystemLimit,
            });
        };
        total_bits = next_bits;
        *dst_slot = plan;
    }

    let plans = inline_plans.get(..segs.len()).unwrap_or(&[]);
    materialize_plans_ret(heap, plans, total_bits)
}

/// Executes an OTP 29 `bs_create_bin` segment list against `heap`, returning either the
/// constructed binary/bitstring (`HeapBin`, `RefcBin`, `WritableBin`, or `SubBin`) or an
/// exact `EEP-54` segment-indexed [`BsCreateErr`].
#[inline]
pub fn bs_create_bin_raw<'a>(
    heap: &mut HeapMut<'_>,
    segs: &[BsCreateSeg<'a>],
) -> Result<RawWord, BsCreateErr> {
    bs_create_bin_ret(heap, segs).into_result()
}

#[inline(never)]
#[cold]
fn bs_create_spill_ret<'a>(heap: &mut HeapMut<'_>, segs: &[BsCreateSeg<'a>]) -> BsCreateRet {
    cold_path();
    let mut spill_plans: Vec<SegPlan<'a>> = Vec::with_capacity(segs.len());
    let mut total_bits: usize = 0;
    for &seg_desc in segs {
        let (plan, seg_bits, seg_num) = match plan_segment(heap, seg_desc) {
            Ok(v) => v,
            Err(e) => return BsCreateRet::err(e),
        };
        let Some(next_bits) = total_bits
            .checked_add(seg_bits)
            .filter(|&b| b <= MAX_BS_CREATE_BITS)
        else {
            return BsCreateRet::err(BsCreateErr {
                segment_1based: seg_num,
                kind: BsCreateErrKind::SystemLimit,
            });
        };
        total_bits = next_bits;
        spill_plans.push(plan);
    }
    materialize_plans_ret(heap, &spill_plans, total_bits)
}

fn plan_segment<'a>(
    heap: &HeapMut<'_>,
    seg_desc: BsCreateSeg<'a>,
) -> Result<(SegPlan<'a>, usize, u32), BsCreateErr> {
    match seg_desc {
        BsCreateSeg::Integer {
            seg,
            flags,
            unit,
            size,
            value,
        } => {
            let bits = decode_seg_bits(heap, size, unit, seg)?;
            let little = is_little_endian(flags);
            if let Some(val) = value.as_small() {
                return Ok((SegPlan::Integer { val, bits, little }, bits, seg));
            }
            if read_heap_bigint(heap, value).is_some() {
                return Ok((
                    SegPlan::BigInt {
                        raw: value,
                        bits,
                        little,
                    },
                    bits,
                    seg,
                ));
            }
            Err(BsCreateErr {
                segment_1based: seg,
                kind: BsCreateErrKind::BadArg,
            })
        }
        BsCreateSeg::Float {
            seg,
            flags,
            unit,
            size,
            value,
        } => {
            let raw_bits = match decode_seg_bits(heap, size, unit, seg) {
                Ok(b) => b,
                Err(BsCreateErr {
                    kind: BsCreateErrKind::SystemLimit,
                    ..
                }) => {
                    return Err(BsCreateErr {
                        segment_1based: seg,
                        kind: BsCreateErrKind::BadArg,
                    });
                }
                Err(e) => return Err(e),
            };
            let bits: u8 = match raw_bits {
                16 => 16,
                32 => 32,
                64 => 64,
                _ => {
                    return Err(BsCreateErr {
                        segment_1based: seg,
                        kind: BsCreateErrKind::BadArg,
                    });
                }
            };
            let fval = if let Some(i) = value.as_small() {
                i as f64
            } else if let Some(f) = read_heap_float(heap, value) {
                f
            } else if let Some((is_neg, limbs)) = read_heap_bigint(heap, value) {
                bigint_limbs_to_f64(is_neg, limbs).ok_or(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                })?
            } else {
                return Err(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                });
            };
            if !fval.is_finite() {
                return Err(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                });
            }
            Ok((
                SegPlan::Float {
                    val: fval,
                    bits,
                    little: is_little_endian(flags),
                },
                bits as usize,
                seg,
            ))
        }
        BsCreateSeg::Utf8 { seg, value } => {
            let ch = decode_unicode_scalar(value, seg)?;
            let mut buf = [0u8; 4];
            let len = ch.encode_utf8(&mut buf).len() as u8;
            Ok((SegPlan::Bytes4 { buf, len }, (len as usize) * 8, seg))
        }
        BsCreateSeg::Utf16 { seg, flags, value } => {
            let ch = decode_unicode_scalar(value, seg)?;
            let cp = ch as u32;
            let little = is_little_endian(flags);
            let (buf, len) = if cp <= 0xFFFF {
                let b = if little {
                    (cp as u16).to_le_bytes()
                } else {
                    (cp as u16).to_be_bytes()
                };
                ([b[0], b[1], 0, 0], 2u8)
            } else {
                let v = cp - 0x1_0000;
                let hi = 0xD800u16 | ((v >> 10) as u16);
                let lo = 0xDC00u16 | ((v & 0x3FF) as u16);
                let hb = if little {
                    hi.to_le_bytes()
                } else {
                    hi.to_be_bytes()
                };
                let lb = if little {
                    lo.to_le_bytes()
                } else {
                    lo.to_be_bytes()
                };
                ([hb[0], hb[1], lb[0], lb[1]], 4u8)
            };
            Ok((SegPlan::Bytes4 { buf, len }, (len as usize) * 8, seg))
        }
        BsCreateSeg::Utf32 { seg, flags, value } => {
            let ch = decode_unicode_scalar(value, seg)?;
            let cp = ch as u32;
            let buf = if is_little_endian(flags) {
                cp.to_le_bytes()
            } else {
                cp.to_be_bytes()
            };
            Ok((SegPlan::Bytes4 { buf, len: 4 }, 32, seg))
        }
        BsCreateSeg::Binary {
            seg,
            unit,
            size,
            value,
        } => {
            let explicit_bits = match size {
                Some(sz_word) => Some(decode_seg_bits(heap, sz_word, unit, seg)?),
                None => None,
            };
            let Some(info) = inspect_bin_source(heap, value) else {
                return Err(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                });
            };
            let copy_bits = match explicit_bits {
                Some(req_bits) => {
                    if info.total_bits < req_bits {
                        return Err(BsCreateErr {
                            segment_1based: seg,
                            kind: BsCreateErrKind::BadArg,
                        });
                    }
                    req_bits
                }
                None => {
                    if unit == 0 {
                        if info.total_bits != 0 {
                            return Err(BsCreateErr {
                                segment_1based: seg,
                                kind: BsCreateErrKind::BadArg,
                            });
                        }
                    } else if unit > 1 && !info.total_bits.is_multiple_of(unit as usize) {
                        return Err(BsCreateErr {
                            segment_1based: seg,
                            kind: BsCreateErrKind::BadArg,
                        });
                    }
                    info.total_bits
                }
            };
            Ok((
                SegPlan::Binary {
                    root_bin: info.root_bin,
                    base_bit_off: info.base_bit_off,
                    copy_bits,
                },
                copy_bits,
                seg,
            ))
        }
        BsCreateSeg::String { seg, bytes } => {
            let bits = bytes
                .len()
                .checked_mul(8)
                .filter(|&b| b <= MAX_BS_CREATE_BITS)
                .ok_or(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::SystemLimit,
                })?;
            Ok((SegPlan::String(bytes), bits, seg))
        }
        BsCreateSeg::Append { seg, .. } => Err(BsCreateErr {
            segment_1based: seg,
            kind: BsCreateErrKind::BadArg,
        }),
    }
}

#[inline(always)]
fn decode_unicode_scalar(value: RawWord, seg: u32) -> Result<char, BsCreateErr> {
    let Some(cp) = value.as_small() else {
        return Err(BsCreateErr {
            segment_1based: seg,
            kind: BsCreateErrKind::BadArg,
        });
    };
    if !(0..=0x10_FFFF).contains(&cp) {
        return Err(BsCreateErr {
            segment_1based: seg,
            kind: BsCreateErrKind::BadArg,
        });
    }
    char::from_u32(cp as u32).ok_or(BsCreateErr {
        segment_1based: seg,
        kind: BsCreateErrKind::BadArg,
    })
}

#[inline(always)]
fn materialize_plans_ret<'a>(
    heap: &mut HeapMut<'_>,
    plans: &[SegPlan<'a>],
    total_bits: usize,
) -> BsCreateRet {
    if total_bits == 0 {
        return BsCreateRet::ok(alloc_binary_raw(heap, &[]));
    }

    let total_bytes = total_bits.div_ceil(8);
    if total_bytes <= ON_HEAP_BIN_LIMIT {
        let mut stack_buf = [0u8; ON_HEAP_BIN_LIMIT];
        if let Some(dst) = stack_buf.get_mut(..total_bytes) {
            let mut bit_pos = 0usize;
            for &plan in plans {
                write_plan(heap, dst, &mut bit_pos, plan);
            }
            let base_bin = alloc_binary_raw(heap, dst);
            if total_bits.is_multiple_of(8) {
                return BsCreateRet::ok(base_bin);
            }
            if let Ok(sub) = alloc_sub_bin_raw(
                heap,
                (total_bits & 7) as u8,
                0,
                base_bin,
                0,
                total_bits >> 3,
            ) {
                return BsCreateRet::ok(sub);
            }
        }
    }

    materialize_offheap_plans_ret(heap, plans, total_bits, total_bytes)
}

#[inline(never)]
#[cold]
fn materialize_offheap_plans_ret<'a>(
    heap: &mut HeapMut<'_>,
    plans: &[SegPlan<'a>],
    total_bits: usize,
    total_bytes: usize,
) -> BsCreateRet {
    cold_path();
    let mut vec: TrackedBinVec = Vec::with_capacity_in(total_bytes, OriginAlloc::new());
    vec.resize(total_bytes, 0);
    let mut bit_pos = 0usize;
    for &plan in plans {
        write_plan(heap, &mut vec, &mut bit_pos, plan);
    }
    let shared = Arc::new(TrackedBinBox::from(vec));
    let base_bin = alloc_shared_refc_bin_raw(heap, shared);
    if total_bits.is_multiple_of(8) {
        BsCreateRet::ok(base_bin)
    } else {
        match alloc_sub_bin_raw(
            heap,
            (total_bits & 7) as u8,
            0,
            base_bin,
            0,
            total_bits >> 3,
        ) {
            Ok(sub) => BsCreateRet::ok(sub),
            Err(_) => BsCreateRet::err(BsCreateErr {
                segment_1based: 1,
                kind: BsCreateErrKind::BadArg,
            }),
        }
    }
}

#[inline(never)]
#[cold]
fn bs_create_append_ret<'a>(
    heap: &mut HeapMut<'_>,
    seg: u32,
    unit: u16,
    _private: bool,
    prefix_word: RawWord,
    rest_segs: &[BsCreateSeg<'a>],
) -> BsCreateRet {
    let Some(prefix_info) = inspect_bin_source(heap, prefix_word) else {
        return BsCreateRet::err(BsCreateErr {
            segment_1based: seg,
            kind: BsCreateErrKind::BadArg,
        });
    };
    if unit == 0 {
        if prefix_info.total_bits != 0 {
            return BsCreateRet::err(BsCreateErr {
                segment_1based: seg,
                kind: BsCreateErrKind::BadArg,
            });
        }
    } else if unit > 1 && !prefix_info.total_bits.is_multiple_of(unit as usize) {
        return BsCreateRet::err(BsCreateErr {
            segment_1based: seg,
            kind: BsCreateErrKind::BadArg,
        });
    }

    let mut inline_plans = [SegPlan::String(&[]); INLINE_PLAN_CAP];
    let mut spill_plans: Vec<SegPlan<'a>> = Vec::new();
    let use_inline = rest_segs.len() <= INLINE_PLAN_CAP;
    if !use_inline {
        spill_plans.reserve(rest_segs.len());
    }

    let mut added_bits: usize = 0;
    for (idx, &seg_desc) in rest_segs.iter().enumerate() {
        let (plan, seg_bits, seg_num) = match plan_segment(heap, seg_desc) {
            Ok(v) => v,
            Err(e) => return BsCreateRet::err(e),
        };
        let Some(next_added) = added_bits
            .checked_add(seg_bits)
            .filter(|&b| b <= MAX_BS_CREATE_BITS)
        else {
            return BsCreateRet::err(BsCreateErr {
                segment_1based: seg_num,
                kind: BsCreateErrKind::SystemLimit,
            });
        };
        added_bits = next_added;
        if let Some(slot) = use_inline.then(|| inline_plans.get_mut(idx)).flatten() {
            *slot = plan;
        } else {
            spill_plans.push(plan);
        }
    }

    let Some(total_bits) = prefix_info
        .total_bits
        .checked_add(added_bits)
        .filter(|&b| b <= MAX_BS_CREATE_BITS)
    else {
        return BsCreateRet::err(BsCreateErr {
            segment_1based: seg,
            kind: BsCreateErrKind::SystemLimit,
        });
    };

    if added_bits == 0 {
        return BsCreateRet::ok(prefix_word);
    }

    let plans = if use_inline {
        inline_plans.get(..rest_segs.len()).unwrap_or(&[])
    } else {
        spill_plans.as_slice()
    };

    // Fast in-place `WritableBin` path when `prefix_word` owns the active append frontier!
    if let Some((hdr_byte_len, bin_id)) = refc_bin_id(heap, prefix_word)
        && let Some(slot) = heap.bins.slots.get(bin_id as usize)
        && let Some(BinBacking::Writable(vec_ro)) = slot.backing.as_ref()
        && hdr_byte_len == vec_ro.len()
    {
        let self_aliased = plans.iter().any(|p| {
            matches!(
                p,
                SegPlan::Binary { root_bin, .. }
                    if refc_bin_id(heap, *root_bin).map(|(_, id)| id) == Some(bin_id)
            )
        });

        if !self_aliased
            && let Some(slot_mut) = heap.bins.slots.get_mut(bin_id as usize)
            && let Some(BinBacking::Writable(mut vec)) = slot_mut.backing.take()
        {
            let prefix_bits = hdr_byte_len * 8;
            let total_bytes = total_bits.div_ceil(8);
            if vec.capacity() < total_bytes {
                vec.reserve(total_bytes.saturating_sub(vec.len()).max(vec.len()));
            }
            vec.resize(total_bytes, 0);
            let mut bit_pos = prefix_bits;
            for &plan in plans {
                write_plan(heap, &mut vec, &mut bit_pos, plan);
            }
            if let Some(restore) = heap.bins.slots.get_mut(bin_id as usize) {
                restore.backing = Some(BinBacking::Writable(vec));
            }
            heap.note_refc_bin_young(total_bytes.saturating_sub(hdr_byte_len));
            return BsCreateRet::ok(finish_refc_result(heap, total_bits, total_bytes, bin_id));
        }
    }

    // Fork path: materialize a fresh `WritableBin` so subsequent loop iterations are O(1).
    cold_path();
    let total_bytes = total_bits.div_ceil(8);
    let cap = total_bytes
        .saturating_mul(2)
        .clamp(128, MAX_BS_CREATE_BYTES.max(total_bytes));
    let mut vec: TrackedBinVec = Vec::with_capacity_in(cap, OriginAlloc::new());
    vec.resize(total_bytes, 0);

    let mut bit_pos = 0usize;
    write_binary_bits(
        heap,
        &mut vec,
        &mut bit_pos,
        prefix_info.root_bin,
        prefix_info.base_bit_off,
        prefix_info.total_bits,
    );
    for &plan in plans {
        write_plan(heap, &mut vec, &mut bit_pos, plan);
    }

    let bin_id = heap.bins.alloc_writable(vec);
    heap.note_refc_bin_young(total_bytes);
    BsCreateRet::ok(finish_refc_result(heap, total_bits, total_bytes, bin_id))
}

#[inline(always)]
fn finish_refc_result(
    heap: &mut HeapMut<'_>,
    total_bits: usize,
    total_bytes: usize,
    bin_id: u32,
) -> RawWord {
    let top = heap.young_top;
    let refc_word = if let Some(end) = top.checked_add(2)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::refc_bin_header(total_bytes);
        dst[1] = RawWord(bin_id as u64);
        heap.young_top = end;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_refc_bin(total_bytes, bin_id)
    };

    if total_bits.is_multiple_of(8) {
        refc_word
    } else {
        alloc_sub_bin_raw(
            heap,
            (total_bits & 7) as u8,
            0,
            refc_word,
            0,
            total_bits >> 3,
        )
        .unwrap_or(refc_word)
    }
}

fn write_plan(heap: &HeapMut<'_>, dst: &mut [u8], bit_pos: &mut usize, plan: SegPlan<'_>) {
    match plan {
        SegPlan::Integer { val, bits, little } => {
            write_int_segment(dst, bit_pos, val, bits, little);
        }
        SegPlan::BigInt { raw, bits, little } => {
            if let Some((is_neg, limbs)) = read_heap_bigint(heap, raw) {
                write_bigint_segment(dst, bit_pos, is_neg, limbs, bits, little);
            }
        }
        SegPlan::Float { val, bits, little } => match bits {
            16 => {
                let bits16 = f64_to_f16_bits(val);
                let bytes = if little {
                    bits16.to_le_bytes()
                } else {
                    bits16.to_be_bytes()
                };
                write_bytes_unaligned(dst, bit_pos, &bytes);
            }
            32 => {
                let bits32 = (val as f32).to_bits();
                let bytes = if little {
                    bits32.to_le_bytes()
                } else {
                    bits32.to_be_bytes()
                };
                write_bytes_unaligned(dst, bit_pos, &bytes);
            }
            _ => {
                let bits64 = val.to_bits();
                let bytes = if little {
                    bits64.to_le_bytes()
                } else {
                    bits64.to_be_bytes()
                };
                write_bytes_unaligned(dst, bit_pos, &bytes);
            }
        },
        SegPlan::Bytes4 { buf, len } => {
            if let Some(slice) = buf.get(..len as usize) {
                write_bytes_unaligned(dst, bit_pos, slice);
            }
        }
        SegPlan::String(bytes) => {
            write_bytes_unaligned(dst, bit_pos, bytes);
        }
        SegPlan::Binary {
            root_bin,
            base_bit_off,
            copy_bits,
        } => {
            write_binary_bits(heap, dst, bit_pos, root_bin, base_bit_off, copy_bits);
        }
    }
}

#[inline(always)]
fn write_bytes_unaligned(dst: &mut [u8], bit_pos: &mut usize, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let shift = *bit_pos & 7;
    let byte_pos = *bit_pos >> 3;
    if shift == 0 {
        if let Some(sub) = byte_pos
            .checked_add(bytes.len())
            .and_then(|end| dst.get_mut(byte_pos..end))
        {
            sub.copy_from_slice(bytes);
        }
    } else {
        let rshift = 8 - shift;
        let need = bytes.len() + 1;
        if let Some((first, tail_dst)) = byte_pos
            .checked_add(need)
            .and_then(|end| dst.get_mut(byte_pos..end))
            .and_then(|s| s.split_first_mut())
        {
            let mut prev = first;
            for (next, &b) in tail_dst.iter_mut().zip(bytes.iter()) {
                *prev |= b >> shift;
                *next |= b << rshift;
                prev = next;
            }
        } else {
            for (bp, &b) in (byte_pos..).zip(bytes.iter()) {
                if let Some(s0) = dst.get_mut(bp) {
                    *s0 |= b >> shift;
                }
                if let Some(s1) = dst.get_mut(bp + 1) {
                    *s1 |= b << rshift;
                }
            }
        }
    }
    *bit_pos += bytes.len() * 8;
}

#[inline(always)]
fn write_bits_be_u64(dst: &mut [u8], bit_pos: &mut usize, val: u64, n_bits: usize) {
    if n_bits == 0 {
        return;
    }
    if (*bit_pos & 7) == 0 && n_bits.is_multiple_of(8) {
        let byte_pos = *bit_pos >> 3;
        let n_bytes = n_bits >> 3;
        let be = val.to_be_bytes();
        if let (Some(src), Some(sub)) = (
            8usize.checked_sub(n_bytes).and_then(|s| be.get(s..)),
            byte_pos
                .checked_add(n_bytes)
                .and_then(|end| dst.get_mut(byte_pos..end)),
        ) {
            sub.copy_from_slice(src);
        }
        *bit_pos += n_bits;
        return;
    }
    let mut rem_val = val.unbounded_shl((64 - n_bits) as u32);
    let mut rem_bits = n_bits;
    while rem_bits > 0 {
        let b_idx = *bit_pos >> 3;
        let b_off = *bit_pos & 7;
        let space = 8 - b_off;
        let take = rem_bits.min(space);
        let top_bits = (rem_val >> (64 - take)) as u8;
        if let Some(slot) = dst.get_mut(b_idx) {
            *slot |= top_bits << (space - take);
        }
        rem_val = rem_val.unbounded_shl(take as u32);
        rem_bits -= take;
        *bit_pos += take;
    }
}

fn write_int_segment(dst: &mut [u8], bit_pos: &mut usize, val: i64, bits: usize, little: bool) {
    if bits == 0 {
        return;
    }
    if !little {
        if bits <= 64 {
            let shift = (64 - bits) as u32;
            let masked = (val as u64).unbounded_shl(shift).unbounded_shr(shift);
            write_bits_be_u64(dst, bit_pos, masked, bits);
            return;
        }
        let fill_bits = bits - 64;
        if val < 0 {
            let mut rem = fill_bits;
            while rem >= 64 {
                write_bits_be_u64(dst, bit_pos, u64::MAX, 64);
                rem -= 64;
            }
            if rem > 0 {
                write_bits_be_u64(dst, bit_pos, u64::MAX, rem);
            }
        } else {
            *bit_pos += fill_bits;
        }
        write_bits_be_u64(dst, bit_pos, val as u64, 64);
        return;
    }

    let whole_bytes = bits >> 3;
    let rem_bits = bits & 7;
    let le_bytes = (val as u64).to_le_bytes();
    let sign_fill: u8 = if val < 0 { 0xFF } else { 0x00 };

    let val_bytes = whole_bytes.min(8);
    if let Some(src) = (val_bytes > 0).then(|| le_bytes.get(..val_bytes)).flatten() {
        write_bytes_unaligned(dst, bit_pos, src);
    }
    if whole_bytes > 8 {
        let extra = whole_bytes - 8;
        if sign_fill != 0 {
            if (*bit_pos & 7) == 0 {
                let bp = *bit_pos >> 3;
                if let Some(sub) = bp.checked_add(extra).and_then(|end| dst.get_mut(bp..end)) {
                    sub.fill(0xFF);
                }
                *bit_pos += extra * 8;
            } else {
                for _ in 0..extra {
                    write_bits_be_u64(dst, bit_pos, 0xFF, 8);
                }
            }
        } else {
            *bit_pos += extra * 8;
        }
    }
    if rem_bits > 0 {
        let tail_val = if whole_bytes < 8 {
            (val as u64).unbounded_shr((whole_bytes * 8) as u32)
        } else {
            u64::from(sign_fill)
        };
        let mask = (1u64 << rem_bits) - 1;
        write_bits_be_u64(dst, bit_pos, tail_val & mask, rem_bits);
    }
}

#[inline(always)]
fn bigint_twos_word(limbs: &[RawWord], is_neg: bool, nz_idx: usize, k: usize) -> u64 {
    let m = limbs.get(k).map_or(0, |w| w.0);
    if !is_neg {
        m
    } else if k < nz_idx {
        0
    } else if k == nz_idx {
        m.wrapping_neg()
    } else {
        !m
    }
}

#[inline(never)]
#[cold]
fn write_bigint_segment(
    dst: &mut [u8],
    bit_pos: &mut usize,
    is_neg: bool,
    limbs: &[RawWord],
    bits: usize,
    little: bool,
) {
    if bits == 0 {
        return;
    }
    let Some(nz_idx) = limbs.iter().position(|w| w.0 != 0) else {
        write_int_segment(dst, bit_pos, 0, bits, little);
        return;
    };

    if !little {
        let top_word_idx = (bits - 1) >> 6;
        let top_bits = bits - (top_word_idx << 6);
        let top_w = bigint_twos_word(limbs, is_neg, nz_idx, top_word_idx);
        let shift = (64 - top_bits) as u32;
        let masked = top_w.unbounded_shl(shift).unbounded_shr(shift);
        write_bits_be_u64(dst, bit_pos, masked, top_bits);
        for k in (0..top_word_idx).rev() {
            if !is_neg && k >= limbs.len() {
                *bit_pos += 64;
            } else {
                write_bits_be_u64(dst, bit_pos, bigint_twos_word(limbs, is_neg, nz_idx, k), 64);
            }
        }
        return;
    }

    let whole_bytes = bits >> 3;
    let whole_words = whole_bytes >> 3;
    let rem_whole_bytes = whole_bytes & 7;
    let rem_bits = bits & 7;

    for k in 0..whole_words {
        if !is_neg && k >= limbs.len() {
            *bit_pos += 64;
        } else {
            let le = bigint_twos_word(limbs, is_neg, nz_idx, k).to_le_bytes();
            write_bytes_unaligned(dst, bit_pos, &le);
        }
    }
    if rem_whole_bytes > 0 {
        let le = bigint_twos_word(limbs, is_neg, nz_idx, whole_words).to_le_bytes();
        if let Some(sub) = le.get(..rem_whole_bytes) {
            write_bytes_unaligned(dst, bit_pos, sub);
        }
    }
    if rem_bits > 0 {
        let w = bigint_twos_word(limbs, is_neg, nz_idx, whole_words);
        let tail_byte = (w >> (rem_whole_bytes * 8)) & 0xFF;
        let mask = (1u64 << rem_bits) - 1;
        write_bits_be_u64(dst, bit_pos, tail_byte & mask, rem_bits);
    }
}

fn write_binary_bits(
    heap: &HeapMut<'_>,
    dst: &mut [u8],
    bit_pos: &mut usize,
    root_bin: RawWord,
    base_bit_off: usize,
    copy_bits: usize,
) {
    if copy_bits == 0 {
        return;
    }
    let Some(tail) = heap.object_tail(root_bin, TAG_BOXED) else {
        return;
    };
    let Some(&hdr_w) = tail.first() else {
        return;
    };
    let hdr = hdr_w.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total_len = RawWord::header_payload(hdr);
            let Some(&id_w) = tail.get(1) else {
                return;
            };
            let Some(src) = heap.bins.get_slice(id_w.0 as u32, total_len) else {
                return;
            };
            copy_slice_bits(src, base_bit_off, dst, bit_pos, copy_bits);
        }
        HDR_HEAP_BIN => {
            let total_len = RawWord::header_payload(hdr);
            let data_words = total_len.div_ceil(8);
            let Some(words) = tail.get(1..1 + data_words) else {
                return;
            };
            if let Some(stack_dst_slice_len) = (total_len <= ON_HEAP_BIN_LIMIT).then_some(total_len)
            {
                let mut stack_src = [0u8; ON_HEAP_BIN_LIMIT];
                for (chunk, w) in stack_src
                    .as_chunks_mut::<8>()
                    .0
                    .iter_mut()
                    .zip(words.iter())
                {
                    *chunk = w.0.to_le_bytes();
                }
                if let Some(src) = stack_src.get(..stack_dst_slice_len) {
                    copy_slice_bits(src, base_bit_off, dst, bit_pos, copy_bits);
                }
            } else {
                copy_le_words_bits(words, base_bit_off, dst, bit_pos, copy_bits);
            }
        }
        _ => {}
    }
}

#[inline]
fn copy_slice_bits(
    src: &[u8],
    src_bit_off: usize,
    dst: &mut [u8],
    dst_bit_pos: &mut usize,
    copy_bits: usize,
) {
    if (src_bit_off & 7) == 0 && (*dst_bit_pos & 7) == 0 {
        let src_byte = src_bit_off >> 3;
        let whole_bytes = copy_bits >> 3;
        let rem_bits = copy_bits & 7;
        if whole_bytes > 0 {
            let dst_byte = *dst_bit_pos >> 3;
            if let (Some(src_sub), Some(dst_sub)) = (
                src_byte
                    .checked_add(whole_bytes)
                    .and_then(|e| src.get(src_byte..e)),
                dst_byte
                    .checked_add(whole_bytes)
                    .and_then(|e| dst.get_mut(dst_byte..e)),
            ) {
                dst_sub.copy_from_slice(src_sub);
            }
            *dst_bit_pos += whole_bytes * 8;
        }
        if rem_bits > 0
            && let Some(&b) = src.get(src_byte + whole_bytes)
        {
            let top = (b >> (8 - rem_bits)) as u64;
            write_bits_be_u64(dst, dst_bit_pos, top, rem_bits);
        }
        return;
    }

    let mut cur_src = src_bit_off;
    let mut rem = copy_bits;
    while rem >= 8 && (cur_src & 7) == 0 {
        let n_bytes = rem >> 3;
        let sb = cur_src >> 3;
        if let Some(sub) = sb.checked_add(n_bytes).and_then(|e| src.get(sb..e)) {
            write_bytes_unaligned(dst, dst_bit_pos, sub);
        }
        let done = n_bytes * 8;
        cur_src += done;
        rem -= done;
    }
    while rem > 0 {
        let chunk = rem.min(64);
        let val = read_slice_bits_be_u64(src, cur_src, chunk);
        write_bits_be_u64(dst, dst_bit_pos, val, chunk);
        cur_src += chunk;
        rem -= chunk;
    }
}

#[inline]
fn read_slice_bits_be_u64(src: &[u8], bit_off: usize, n_bits: usize) -> u64 {
    let mut acc: u64 = 0;
    let mut cur = bit_off;
    let mut rem = n_bits;
    while rem > 0 {
        let b_idx = cur >> 3;
        let b_off = cur & 7;
        let avail = 8 - b_off;
        let take = rem.min(avail);
        let byte = src.get(b_idx).copied().unwrap_or(0);
        let shifted = (byte >> (avail - take)) & ((1u16 << take) - 1) as u8;
        acc = (acc.unbounded_shl(take as u32)) | (shifted as u64);
        cur += take;
        rem -= take;
    }
    acc
}

fn copy_le_words_bits(
    words: &[RawWord],
    src_bit_off: usize,
    dst: &mut [u8],
    dst_bit_pos: &mut usize,
    copy_bits: usize,
) {
    let mut cur = src_bit_off;
    let mut rem = copy_bits;
    while rem > 0 {
        let chunk = rem.min(64);
        let mut acc: u64 = 0;
        let mut c = cur;
        let mut r = chunk;
        while r > 0 {
            let byte_idx = c >> 3;
            let b_off = c & 7;
            let avail = 8 - b_off;
            let take = r.min(avail);
            let w = words.get(byte_idx >> 3).map_or(0, |rw| rw.0);
            let byte = ((w >> ((byte_idx & 7) * 8)) & 0xFF) as u8;
            let bits = (byte >> (avail - take)) & ((1u16 << take) - 1) as u8;
            acc = (acc.unbounded_shl(take as u32)) | (bits as u64);
            c += take;
            r -= take;
        }
        write_bits_be_u64(dst, dst_bit_pos, acc, chunk);
        cur += chunk;
        rem -= chunk;
    }
}
