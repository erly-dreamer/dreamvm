//! Complete OTP 29 `BsCreateBin` Bit-Syntax Construction Engine (`#![forbid(unsafe_code)]`)
//! with exact `EEP-54` 1-based failing segment reporting (`BsCreateErr`), IEEE-754 binary16
//! round-to-nearest-even float encoding, UTF-8/16/32 scalar validation, unaligned bit-stream
//! copying, and amortized `O(1)` in-place `WritableBin` (`Append` / `PrivateAppend`) growth.

use core::hint::cold_path;
use std::sync::Arc;

use dreamvm_core_word::{
    HDR_FLOAT, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, TAG_BOXED,
};

use crate::binary::{
    ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_shared_refc_bin_raw, alloc_sub_bin_raw,
};
use crate::origin_alloc::OriginAlloc;
use crate::region::{BinBacking, HeapErr, HeapMut, TrackedBinVec};

/// Bit-syntax field flags (`erl_bits.h` / BEAM `bs_field_flags`).
pub const BSF_ALIGNED: u8 = 1 << 0;
pub const BSF_LITTLE: u8 = 1 << 1;
pub const BSF_SIGNED: u8 = 1 << 2;
pub const BSF_EXACT: u8 = 1 << 3;
pub const BSF_NATIVE: u8 = 1 << 4;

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

const INLINE_PLAN_CAP: usize = 16;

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
        // NaN or Inf (callers of bs_create_bin reject non-finite inputs earlier).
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

fn inspect_bin_source(heap: &HeapMut<'_>, raw: RawWord) -> Option<BinSourceInfo> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => {
            let byte_len = RawWord::header_payload(hdr);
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
            let byte_off = sub[2].0 as usize;
            let byte_len = sub[3].0 as usize;
            let base_bit_off = byte_off.checked_mul(8)?.checked_add(bit_off_rem as usize)?;
            let total_bits = byte_len.checked_mul(8)?.checked_add(bit_len_rem as usize)?;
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
    if tail.len() < 2 || (tail[0].0 & HDR_SUBTAG_MASK) != HDR_FLOAT {
        return None;
    }
    Some(f64::from_bits(tail[1].0))
}

fn refc_bin_id(heap: &HeapMut<'_>, raw: RawWord) -> Option<(usize, u32)> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let pair = tail.first_chunk::<2>()?;
    if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
        return None;
    }
    Some((RawWord::header_payload(pair[0].0), pair[1].0 as u32))
}

/// Executes an OTP 29 `bs_create_bin` segment list against `heap`, returning either the
/// constructed binary/bitstring (`HeapBin`, `RefcBin`, `WritableBin`, or `SubBin`) or an
/// exact `EEP-54` segment-indexed [`BsCreateErr`].
pub fn bs_create_bin_raw<'a>(
    heap: &mut HeapMut<'_>,
    segs: &[BsCreateSeg<'a>],
) -> Result<RawWord, BsCreateErr> {
    if segs.is_empty() {
        return Ok(alloc_binary_raw(heap, &[]));
    }

    if let BsCreateSeg::Append {
        seg,
        unit,
        private,
        value,
    } = segs[0]
    {
        return bs_create_append(heap, seg, unit, private, value, &segs[1..]);
    }

    let mut inline_plans = [SegPlan::String(&[]); INLINE_PLAN_CAP];
    let mut spill_plans: Vec<SegPlan<'a>> = Vec::new();
    let use_inline = segs.len() <= INLINE_PLAN_CAP;
    if !use_inline {
        spill_plans.reserve(segs.len());
    }

    let mut total_bits: usize = 0;
    for (idx, &seg_desc) in segs.iter().enumerate() {
        let (plan, seg_bits, seg_num) = plan_segment(heap, seg_desc)?;
        total_bits = total_bits
            .checked_add(seg_bits)
            .filter(|&b| b <= (isize::MAX as usize))
            .ok_or(BsCreateErr {
                segment_1based: seg_num,
                kind: BsCreateErrKind::SystemLimit,
            })?;
        if use_inline {
            inline_plans[idx] = plan;
        } else {
            spill_plans.push(plan);
        }
    }

    let plans = if use_inline {
        &inline_plans[..segs.len()]
    } else {
        spill_plans.as_slice()
    };

    materialize_plans(heap, plans, total_bits)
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
            let Some(sz) = size.as_small() else {
                return Err(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                });
            };
            if sz < 0 {
                return Err(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                });
            }
            let bits_u128 = (sz as u128) * (unit as u128);
            let bits = usize::try_from(bits_u128)
                .ok()
                .filter(|&b| b <= (isize::MAX as usize))
                .ok_or(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::SystemLimit,
                })?;
            let Some(val) = value.as_small() else {
                return Err(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                });
            };
            Ok((
                SegPlan::Integer {
                    val,
                    bits,
                    little: is_little_endian(flags),
                },
                bits,
                seg,
            ))
        }
        BsCreateSeg::Float {
            seg,
            flags,
            unit,
            size,
            value,
        } => {
            let Some(sz) = size.as_small() else {
                return Err(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                });
            };
            if sz < 0 {
                return Err(BsCreateErr {
                    segment_1based: seg,
                    kind: BsCreateErrKind::BadArg,
                });
            }
            let bits_u128 = (sz as u128) * (unit as u128);
            let bits: u8 = match bits_u128 {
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
            let mut units = [0u16; 2];
            let encoded = ch.encode_utf16(&mut units);
            let little = is_little_endian(flags);
            let mut buf = [0u8; 4];
            let mut len = 0usize;
            for &u in encoded.iter() {
                let b = if little {
                    u.to_le_bytes()
                } else {
                    u.to_be_bytes()
                };
                buf[len] = b[0];
                buf[len + 1] = b[1];
                len += 2;
            }
            Ok((
                SegPlan::Bytes4 {
                    buf,
                    len: len as u8,
                },
                len * 8,
                seg,
            ))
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
                Some(sz_word) => {
                    let Some(sz) = sz_word.as_small() else {
                        return Err(BsCreateErr {
                            segment_1based: seg,
                            kind: BsCreateErrKind::BadArg,
                        });
                    };
                    if sz < 0 {
                        return Err(BsCreateErr {
                            segment_1based: seg,
                            kind: BsCreateErrKind::BadArg,
                        });
                    }
                    let bits_u128 = (sz as u128) * (unit as u128);
                    let bits = usize::try_from(bits_u128)
                        .ok()
                        .filter(|&b| b <= (isize::MAX as usize))
                        .ok_or(BsCreateErr {
                            segment_1based: seg,
                            kind: BsCreateErrKind::SystemLimit,
                        })?;
                    Some(bits)
                }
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
                .filter(|&b| b <= (isize::MAX as usize))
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

fn materialize_plans<'a>(
    heap: &mut HeapMut<'_>,
    plans: &[SegPlan<'a>],
    total_bits: usize,
) -> Result<RawWord, BsCreateErr> {
    if total_bits == 0 {
        return Ok(alloc_binary_raw(heap, &[]));
    }

    let total_bytes = total_bits.div_ceil(8);
    if total_bytes <= ON_HEAP_BIN_LIMIT {
        let mut stack_buf = [0u8; ON_HEAP_BIN_LIMIT];
        let mut bit_pos = 0usize;
        for &plan in plans {
            write_plan(heap, &mut stack_buf[..total_bytes], &mut bit_pos, plan);
        }
        let base_bin = alloc_binary_raw(heap, &stack_buf[..total_bytes]);
        if total_bits.is_multiple_of(8) {
            return Ok(base_bin);
        }
        return Ok(alloc_sub_bin_raw(
            heap,
            (total_bits & 7) as u8,
            0,
            base_bin,
            0,
            total_bits >> 3,
        )
        .expect("alloc_sub_bin_raw is infallible"));
    }

    let mut vec: TrackedBinVec = Vec::with_capacity_in(total_bytes, OriginAlloc::new());
    vec.resize(total_bytes, 0);
    let mut bit_pos = 0usize;
    for &plan in plans {
        write_plan(heap, &mut vec[..total_bytes], &mut bit_pos, plan);
    }
    let shared = Arc::new(vec.into_boxed_slice());
    let base_bin = alloc_shared_refc_bin_raw(heap, shared);
    if total_bits.is_multiple_of(8) {
        Ok(base_bin)
    } else {
        Ok(alloc_sub_bin_raw(
            heap,
            (total_bits & 7) as u8,
            0,
            base_bin,
            0,
            total_bits >> 3,
        )
        .expect("alloc_sub_bin_raw is infallible"))
    }
}

fn bs_create_append<'a>(
    heap: &mut HeapMut<'_>,
    seg: u32,
    unit: u16,
    _private: bool,
    prefix_word: RawWord,
    rest_segs: &[BsCreateSeg<'a>],
) -> Result<RawWord, BsCreateErr> {
    let Some(prefix_info) = inspect_bin_source(heap, prefix_word) else {
        return Err(BsCreateErr {
            segment_1based: seg,
            kind: BsCreateErrKind::BadArg,
        });
    };
    if unit == 0 {
        if prefix_info.total_bits != 0 {
            return Err(BsCreateErr {
                segment_1based: seg,
                kind: BsCreateErrKind::BadArg,
            });
        }
    } else if unit > 1 && !prefix_info.total_bits.is_multiple_of(unit as usize) {
        return Err(BsCreateErr {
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
        let (plan, seg_bits, seg_num) = plan_segment(heap, seg_desc)?;
        added_bits = added_bits
            .checked_add(seg_bits)
            .filter(|&b| b <= (isize::MAX as usize))
            .ok_or(BsCreateErr {
                segment_1based: seg_num,
                kind: BsCreateErrKind::SystemLimit,
            })?;
        if use_inline {
            inline_plans[idx] = plan;
        } else {
            spill_plans.push(plan);
        }
    }

    let total_bits = prefix_info
        .total_bits
        .checked_add(added_bits)
        .ok_or(BsCreateErr {
            segment_1based: seg,
            kind: BsCreateErrKind::SystemLimit,
        })?;

    if added_bits == 0 {
        return Ok(prefix_word);
    }

    let plans = if use_inline {
        &inline_plans[..rest_segs.len()]
    } else {
        spill_plans.as_slice()
    };

    // Fast in-place `WritableBin` path when `prefix_word` owns the active append frontier!
    if let Some((hdr_byte_len, bin_id)) = refc_bin_id(heap, prefix_word)
        && let Some(slot) = heap.bins.slots.get(bin_id as usize)
        && let Some(BinBacking::Writable(vec_ro)) = slot.backing.as_ref()
        && hdr_byte_len == vec_ro.len()
    {
        // Check if any appended Binary segment reads from the same `bin_id` (self-append).
        let self_aliased = plans.iter().any(|p| {
            matches!(p, SegPlan::Binary { root_bin, .. } if refc_bin_id(heap, *root_bin).map(|(_, id)| id) == Some(bin_id))
        });

        if !self_aliased {
            let prefix_bits = hdr_byte_len * 8;
            let total_bytes = total_bits.div_ceil(8);
            // Temporarily extract `Writable(vec)` so `write_plan` can read `&HeapMut` for any
            // non-aliased Binary segments without conflicting with `&mut vec`.
            let Some(BinBacking::Writable(mut vec)) =
                heap.bins.slots[bin_id as usize].backing.take()
            else {
                unreachable!();
            };
            if vec.capacity() < total_bytes {
                vec.reserve(total_bytes.saturating_sub(vec.len()).max(vec.len()));
            }
            vec.resize(total_bytes, 0);
            let mut bit_pos = prefix_bits;
            for &plan in plans {
                write_plan(heap, &mut vec[..total_bytes], &mut bit_pos, plan);
            }
            heap.bins.slots[bin_id as usize].backing = Some(BinBacking::Writable(vec));
            heap.note_refc_bin_young(total_bytes.saturating_sub(hdr_byte_len));
            return Ok(finish_refc_result(heap, total_bits, total_bytes, bin_id));
        }
    }

    // Fork path: `prefix_word` is a `HeapBin`, `SubBin`, `Shared` `RefcBin`, aliased `WritableBin`,
    // or self-aliased append. Materialize a fresh `WritableBin` so future loop iterations are O(1)!
    cold_path();
    let total_bytes = total_bits.div_ceil(8);
    let cap = total_bytes.saturating_mul(2).max(128);
    let mut vec: TrackedBinVec = Vec::with_capacity_in(cap, OriginAlloc::new());
    vec.resize(total_bytes, 0);

    let mut bit_pos = 0usize;
    write_binary_bits(
        heap,
        &mut vec[..total_bytes],
        &mut bit_pos,
        prefix_info.root_bin,
        prefix_info.base_bit_off,
        prefix_info.total_bits,
    );
    for &plan in plans {
        write_plan(heap, &mut vec[..total_bytes], &mut bit_pos, plan);
    }

    let bin_id = heap.bins.alloc_writable(vec);
    heap.note_refc_bin_young(total_bytes);
    Ok(finish_refc_result(heap, total_bits, total_bytes, bin_id))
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
        dreamvm_core_word::RawWord::direct(TAG_BOXED, dreamvm_core_word::SPACE_YOUNG, top)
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
        .expect("alloc_sub_bin_raw is infallible")
    }
}

fn write_plan(heap: &HeapMut<'_>, dst: &mut [u8], bit_pos: &mut usize, plan: SegPlan<'_>) {
    match plan {
        SegPlan::Integer { val, bits, little } => {
            write_int_segment(dst, bit_pos, val, bits, little);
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
            write_bytes_unaligned(dst, bit_pos, &buf[..len as usize]);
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
    let mut byte_pos = *bit_pos >> 3;
    if shift == 0 {
        dst[byte_pos..byte_pos + bytes.len()].copy_from_slice(bytes);
    } else {
        let rshift = 8 - shift;
        for &b in bytes {
            dst[byte_pos] |= b >> shift;
            dst[byte_pos + 1] |= b << rshift;
            byte_pos += 1;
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
        dst[byte_pos..byte_pos + n_bytes].copy_from_slice(&be[8 - n_bytes..]);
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
        dst[b_idx] |= top_bits << (space - take);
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
            // Destination buffer is pre-zeroed.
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
    if val_bytes > 0 {
        write_bytes_unaligned(dst, bit_pos, &le_bytes[..val_bytes]);
    }
    if whole_bytes > 8 {
        let extra = whole_bytes - 8;
        if sign_fill != 0 {
            if (*bit_pos & 7) == 0 {
                let bp = *bit_pos >> 3;
                dst[bp..bp + extra].fill(0xFF);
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
            let bin_id = tail[1].0 as u32;
            let Some(src) = heap.bins.get_slice(bin_id, total_len) else {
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
            if total_len <= ON_HEAP_BIN_LIMIT {
                let mut stack_src = [0u8; ON_HEAP_BIN_LIMIT];
                for (i, w) in words.iter().enumerate() {
                    let bytes = w.0.to_le_bytes();
                    let off = i * 8;
                    let n = (total_len - off).min(8);
                    stack_src[off..off + n].copy_from_slice(&bytes[..n]);
                }
                copy_slice_bits(
                    &stack_src[..total_len],
                    base_bit_off,
                    dst,
                    bit_pos,
                    copy_bits,
                );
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
            dst[dst_byte..dst_byte + whole_bytes]
                .copy_from_slice(&src[src_byte..src_byte + whole_bytes]);
            *dst_bit_pos += whole_bytes * 8;
        }
        if rem_bits > 0 {
            let top = (src[src_byte + whole_bytes] >> (8 - rem_bits)) as u64;
            write_bits_be_u64(dst, dst_bit_pos, top, rem_bits);
        }
        return;
    }

    let mut cur_src = src_bit_off;
    let mut rem = copy_bits;
    while rem >= 8 && (cur_src & 7) == 0 {
        let n_bytes = rem >> 3;
        let sb = cur_src >> 3;
        write_bytes_unaligned(dst, dst_bit_pos, &src[sb..sb + n_bytes]);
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
        let shifted = (src[b_idx] >> (avail - take)) & ((1u16 << take) - 1) as u8;
        acc = (acc << take) | (shifted as u64);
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
            let w = words[byte_idx >> 3].0;
            let byte = ((w >> ((byte_idx & 7) * 8)) & 0xFF) as u8;
            let bits = (byte >> (avail - take)) & ((1u16 << take) - 1) as u8;
            acc = (acc << take) | (bits as u64);
            c += take;
            r -= take;
        }
        write_bits_be_u64(dst, dst_bit_pos, acc, chunk);
        cur += chunk;
        rem -= chunk;
    }
}
