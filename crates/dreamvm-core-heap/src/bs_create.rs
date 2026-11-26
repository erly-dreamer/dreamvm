//! Complete OTP 29 `BsCreateBin` Bit-Syntax Construction Engine (`#[forbid(unsafe_code)]`)
//! with exact `EEP-54` 1-based failing segment reporting (`Result<RawWord, BsCreateErr>`),
//! IEEE-754 binary16 round-to-nearest-even float encoding, arbitrary-width `HDR_BIG_INT`
//! two's-complement packing, UTF-8/16/32 scalar validation, unaligned bit-stream copying,
//! and amortized `O(1)` in-place `WritableBin` (`Append` / `PrivateAppend`) growth. The
//! in-place frontier is a byte-aligned, directly referenced `WritableBin`; a result with
//! partial tail bits wraps in a `SubBin`, so a nonempty append onto it forks a fresh `WritableBin`.

use core::hint::cold_path;
use std::sync::Arc;

use dreamvm_core_word::{
    HDR_FLOAT, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG,
    TAG_BOXED,
};

use crate::binary::{
    ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_shared_refc_bin_raw, alloc_sub_bin_raw,
    check_offheap_binary_quota,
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

/// Why a construction failed: the reason it raises.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum BsCreateErrKind {
    BadArg,
    SystemLimit,
}

/// What a failed segment got wrong: the third element of OTP's
/// `{Segment, Type, Kind, Value}` cause (`erts_prepare_bs_construct_fail_info`,
/// `beam_emu.c`), which `erl_erts_errors:format_bs_fail/2` explains.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum BsFailInfo {
    Type,
    Size,
    Unit,
    Short,
    Invalid,
    NoFloat,
}

impl BsFailInfo {
    /// The atom OTP names this kind with.
    #[must_use]
    pub const fn atom_name(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Size => "size",
            Self::Unit => "unit",
            Self::Short => "short",
            Self::Invalid => "invalid",
            Self::NoFloat => "no_float",
        }
    }
}

/// The cause's fourth element: the failed segment's value, its size, or a
/// resolved width in bits (a float segment's `invalid` size).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum BsFailValue {
    Source,
    Size,
    Bits(u64),
}

/// A failed construction, as `i_bs_create_bin` reports it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct BsCreateErr {
    pub segment_1based: u32,
    pub kind: BsCreateErrKind,
    pub info: BsFailInfo,
    pub value: BsFailValue,
}

impl BsCreateErr {
    const fn badarg(segment_1based: u32, info: BsFailInfo, value: BsFailValue) -> Self {
        Self {
            segment_1based,
            kind: BsCreateErrKind::BadArg,
            info,
            value,
        }
    }

    const fn system_limit(segment_1based: u32, value: BsFailValue) -> Self {
        Self {
            segment_1based,
            kind: BsCreateErrKind::SystemLimit,
            info: BsFailInfo::Size,
            value,
        }
    }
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

/// Internal bit-copy work rate: copying this many bits charges one reduction so
/// large binary constructions yield proportionally to copied payload size.
const BITS_PER_REDUCTION: usize = 8 * 1024;

/// Internal amortized growth policy for writable append buffers: doubles up to
/// 16 MiB and adds 20% above that to keep repeated appends amortized `O(1)`.
fn grow_proc_bin_size(size: usize) -> usize {
    if size > 1 << 24 {
        (size as f64 * 1.2) as usize
    } else {
        size.saturating_mul(2)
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
    /// Must appear only as the first segment; any later `Append` segment is rejected as
    /// a `BsFailInfo::Type` error during value planning.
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
/// directly from `f64::to_bits()` (zero double-rounding), preserving signed infinities
/// (`sign | 0x7C00`) and mapping NaNs to canonical quiet NaNs (`sign | 0x7E00`).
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

/// Validates that `raw` is a readable `HeapBin`, `RefcBin`, or `SubBin` (excluding
/// `HDR_MATCH_CTX`, unlike `binary::unwrap_bit_window_in_heap`) and that its bit range
/// lies within readable root storage.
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

fn refc_bin_id(heap: &HeapMut<'_>, raw: RawWord) -> Option<(usize, u32)> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let pair = tail.first_chunk::<2>()?;
    if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
        return None;
    }
    Some((RawWord::header_payload(pair[0].0), pair[1].0 as u32))
}

/// A dynamic segment size times its unit, in bits (`i_bs_create_bin`'s size pass):
/// `badarg` for a negative or non-integer size, `system_limit` when the product
/// exceeds a signed 64-bit word (`0..=i64::MAX`, also bounded to `usize`).
fn dynamic_size_bits(
    heap: &HeapMut<'_>,
    size: RawWord,
    unit: u16,
    seg: u32,
) -> Result<usize, BsCreateErr> {
    if let Some(sz) = size.as_small() {
        if sz < 0 {
            return Err(BsCreateErr::badarg(
                seg,
                BsFailInfo::Size,
                BsFailValue::Size,
            ));
        }
        let bits = (sz as u128) * u128::from(unit);
        return i64::try_from(bits)
            .ok()
            .and_then(|b| usize::try_from(b).ok())
            .ok_or(BsCreateErr::system_limit(seg, BsFailValue::Size));
    }
    match crate::bigint::view_bigint_in_heap(heap, size) {
        Some(view) if !view.is_negative => Err(BsCreateErr::system_limit(seg, BsFailValue::Size)),
        _ => Err(BsCreateErr::badarg(
            seg,
            BsFailInfo::Size,
            BsFailValue::Size,
        )),
    }
}

/// Whether the JIT's size pass estimates `value` as one UTF-16 unit: its tagged
/// word compares below `make_small(0x10000)` unsigned. That holds for a small
/// below `0x10000` and for immediates with small tagged words (`[]`, atoms with
/// small indices, local pids and ports); a negative small or a boxed term
/// estimates as two units.
fn utf16_estimate_is_short(value: RawWord) -> bool {
    const SMALL_0X10000: u64 = (0x1_0000 << 4) | 0xF;
    if let Some(v) = value.as_small() {
        return (0..0x1_0000).contains(&v);
    }
    if let Some(index) = value.as_atom() {
        // `make_atom(index)`: the index above the 6-bit atom tag.
        return ((u64::from(index) << 6) | 0xB) < SMALL_0X10000;
    }
    value.is_nil() || value.as_pid().is_some() || value.as_port().is_some()
}

/// The Unicode scalar `value` names, if it is one.
#[inline(always)]
fn unicode_scalar(value: RawWord) -> Option<char> {
    let cp = u32::try_from(value.as_small()?).ok()?;
    char::from_u32(cp)
}

/// `i_bs_create_bin`'s size pass for one segment: its size in bits. It checks a
/// dynamic size, a whole binary's type, and a `utf32` value; UTF-8 and UTF-16
/// sizes are estimates, as OTP's are, which the value pass makes exact.
fn segment_bits(heap: &HeapMut<'_>, seg_desc: BsCreateSeg<'_>) -> Result<usize, BsCreateErr> {
    match seg_desc {
        BsCreateSeg::Integer {
            seg, unit, size, ..
        }
        | BsCreateSeg::Float {
            seg, unit, size, ..
        }
        | BsCreateSeg::Binary {
            seg,
            unit,
            size: Some(size),
            ..
        } => dynamic_size_bits(heap, size, unit, seg),
        BsCreateSeg::Binary {
            seg,
            size: None,
            value,
            ..
        } => inspect_bin_source(heap, value)
            .map(|info| info.total_bits)
            .ok_or(BsCreateErr::badarg(
                seg,
                BsFailInfo::Type,
                BsFailValue::Source,
            )),
        // The JIT's size pass (`emit_i_bs_create_bin`) checks a UTF-8 value
        // and sizes it exactly.
        BsCreateSeg::Utf8 { seg, value } => unicode_scalar(value)
            .map(|ch| ch.len_utf8() * 8)
            .ok_or(BsCreateErr::badarg(
                seg,
                BsFailInfo::Type,
                BsFailValue::Source,
            )),
        // A UTF-16 value is only estimated, from its tagged word; the value pass
        // checks it.
        BsCreateSeg::Utf16 { value, .. } => Ok(if utf16_estimate_is_short(value) {
            16
        } else {
            32
        }),
        BsCreateSeg::Utf32 { seg, value, .. } => unicode_scalar(value).map(|_| 32).ok_or(
            BsCreateErr::badarg(seg, BsFailInfo::Type, BsFailValue::Source),
        ),
        BsCreateSeg::String { bytes, .. } => Ok(bytes.len().saturating_mul(8)),
        BsCreateSeg::Append { .. } => Ok(0),
    }
}

/// The error for a construction past [`MAX_BS_CREATE_BITS`], DREAM's bound on
/// one binary: `system_limit` naming the segment that crosses it.
fn over_cap(seg_desc: BsCreateSeg<'_>) -> BsCreateErr {
    match seg_desc {
        BsCreateSeg::Integer { seg, .. }
        | BsCreateSeg::Float { seg, .. }
        | BsCreateSeg::Binary {
            seg, size: Some(_), ..
        } => BsCreateErr::system_limit(seg, BsFailValue::Size),
        BsCreateSeg::Binary { seg, .. }
        | BsCreateSeg::Utf8 { seg, .. }
        | BsCreateSeg::Utf16 { seg, .. }
        | BsCreateSeg::Utf32 { seg, .. }
        | BsCreateSeg::String { seg, .. }
        | BsCreateSeg::Append { seg, .. } => BsCreateErr::system_limit(seg, BsFailValue::Source),
    }
}

/// `i_bs_create_bin`'s construction pass for one segment of `bits` bits: checks
/// its value as `erts_bs_put_*` does and plans its bytes.
fn plan_value<'a>(
    heap: &HeapMut<'_>,
    seg_desc: BsCreateSeg<'a>,
    bits: usize,
) -> Result<SegPlan<'a>, BsCreateErr> {
    let type_error = |seg| BsCreateErr::badarg(seg, BsFailInfo::Type, BsFailValue::Source);
    match seg_desc {
        BsCreateSeg::Integer {
            seg, flags, value, ..
        } => {
            let little = is_little_endian(flags);
            if let Some(val) = value.as_small() {
                Ok(SegPlan::Integer { val, bits, little })
            } else if crate::bigint::view_bigint_in_heap(heap, value).is_some() {
                Ok(SegPlan::BigInt {
                    raw: value,
                    bits,
                    little,
                })
            } else {
                Err(type_error(seg))
            }
        }
        BsCreateSeg::Float {
            seg, flags, value, ..
        } => {
            let width: u8 = match bits {
                16 => 16,
                32 => 32,
                64 => 64,
                _ => {
                    return Err(BsCreateErr::badarg(
                        seg,
                        BsFailInfo::Invalid,
                        BsFailValue::Bits(bits as u64),
                    ));
                }
            };
            let val = if let Some(f) = read_heap_float(heap, value) {
                f
            } else {
                match crate::bigint::bigint_to_f64_in_heap(heap, value) {
                    Ok(Some(f)) => f,
                    Ok(None) => {
                        return Err(BsCreateErr::badarg(
                            seg,
                            BsFailInfo::NoFloat,
                            BsFailValue::Source,
                        ));
                    }
                    Err(_) => return Err(type_error(seg)),
                }
            };
            Ok(SegPlan::Float {
                val,
                bits: width,
                little: is_little_endian(flags),
            })
        }
        BsCreateSeg::Utf8 { seg, value } => {
            let ch = unicode_scalar(value).ok_or(type_error(seg))?;
            let mut buf = [0u8; 4];
            let len = ch.encode_utf8(&mut buf).len() as u8;
            Ok(SegPlan::Bytes4 { buf, len })
        }
        BsCreateSeg::Utf16 { seg, flags, value } => {
            let ch = unicode_scalar(value).ok_or(type_error(seg))?;
            let little = is_little_endian(flags);
            let unit_bytes = |u: u16| {
                if little {
                    u.to_le_bytes()
                } else {
                    u.to_be_bytes()
                }
            };
            let mut units = [0u16; 2];
            let encoded = ch.encode_utf16(&mut units);
            let mut buf = [0u8; 4];
            for (dst, &u) in buf.as_chunks_mut::<2>().0.iter_mut().zip(encoded.iter()) {
                *dst = unit_bytes(u);
            }
            Ok(SegPlan::Bytes4 {
                buf,
                len: (encoded.len() * 2) as u8,
            })
        }
        BsCreateSeg::Utf32 { seg, flags, value } => {
            let cp = unicode_scalar(value).ok_or(type_error(seg))? as u32;
            let buf = if is_little_endian(flags) {
                cp.to_le_bytes()
            } else {
                cp.to_be_bytes()
            };
            Ok(SegPlan::Bytes4 { buf, len: 4 })
        }
        BsCreateSeg::Binary {
            seg,
            unit,
            size,
            value,
        } => {
            let info = inspect_bin_source(heap, value).ok_or(type_error(seg))?;
            let copy_bits = if size.is_some() {
                if info.total_bits < bits {
                    return Err(BsCreateErr::badarg(
                        seg,
                        BsFailInfo::Short,
                        BsFailValue::Source,
                    ));
                }
                bits
            } else {
                if unit > 1 && !info.total_bits.is_multiple_of(usize::from(unit)) {
                    return Err(BsCreateErr::badarg(
                        seg,
                        BsFailInfo::Unit,
                        BsFailValue::Source,
                    ));
                }
                info.total_bits
            };
            Ok(SegPlan::Binary {
                root_bin: info.root_bin,
                base_bit_off: info.base_bit_off,
                copy_bits,
            })
        }
        BsCreateSeg::String { bytes, .. } => Ok(SegPlan::String(bytes)),
        BsCreateSeg::Append { seg, .. } => Err(type_error(seg)),
    }
}

/// The bits `plan` writes.
fn plan_bits(plan: &SegPlan<'_>) -> usize {
    match *plan {
        SegPlan::Integer { bits, .. } | SegPlan::BigInt { bits, .. } => bits,
        SegPlan::Float { bits, .. } => usize::from(bits),
        SegPlan::Bytes4 { len, .. } => usize::from(len) * 8,
        SegPlan::String(bytes) => bytes.len() * 8,
        SegPlan::Binary { copy_bits, .. } => copy_bits,
    }
}

/// Executes an OTP 29 `bs_create_bin` segment list against `heap`
/// (`i_bs_create_bin`, `bs_instrs.tab`, and the JIT's `emit_i_bs_create_bin`):
/// a size pass over every segment, then `append`/`private_append` validation on
/// Segment 1, then a value-planning pass over the remaining segments, and finally
/// placement, isolate quota admission, and materialization.
///
/// Attribution and accounting:
/// - Crossing [`MAX_BS_CREATE_BITS`] attributes `SystemLimit` to the segment that crosses it.
/// - Aggregate off-heap binary quota refusal attributes `SystemLimit` to Segment 1 (`Size` on
///   non-append construction, `Source` on `Append`), leaving any existing writable frontier
///   unmodified so a full-GC retry can re-run cleanly.
/// - `reductions` accrues proportional copy work for binary segments and for append prefix
///   reallocation or forking when that backing work actually occurs.
pub fn bs_create_bin_raw<'a>(
    heap: &mut HeapMut<'_>,
    segs: &[BsCreateSeg<'a>],
    reductions: &mut u64,
) -> Result<RawWord, BsCreateErr> {
    let mut inline_sizes = [0usize; INLINE_PLAN_CAP];
    let mut inline_plans = [SegPlan::String(&[]); INLINE_PLAN_CAP];
    let (mut spill_sizes, mut spill_plans) = (Vec::new(), Vec::new());
    let (sizes, plans): (&mut [usize], &mut [SegPlan<'a>]) = if segs.len() <= INLINE_PLAN_CAP {
        (
            &mut inline_sizes[..segs.len()],
            &mut inline_plans[..segs.len()],
        )
    } else {
        cold_path();
        spill_sizes.resize(segs.len(), 0);
        spill_plans.resize(segs.len(), SegPlan::String(&[]));
        (&mut spill_sizes[..], &mut spill_plans[..])
    };

    let mut build_bits = 0usize;
    for (slot, &seg_desc) in sizes.iter_mut().zip(segs) {
        *slot = segment_bits(heap, seg_desc)?;
        build_bits = build_bits.saturating_add(*slot);
        if build_bits > MAX_BS_CREATE_BITS {
            return Err(over_cap(seg_desc));
        }
    }

    let append = match segs.first() {
        Some(&BsCreateSeg::Append {
            seg,
            unit,
            private,
            value,
        }) => Some(prepare_append(heap, seg, unit, private, value, build_bits)?),
        _ => None,
    };

    let mut total_bits = 0usize;
    let first_built = usize::from(append.is_some());
    for ((slot, &seg_desc), &bits) in plans
        .iter_mut()
        .zip(segs)
        .zip(sizes.iter())
        .skip(first_built)
    {
        let plan = plan_value(heap, seg_desc, bits)?;
        if let SegPlan::Binary { copy_bits, .. } = plan {
            *reductions += (copy_bits / BITS_PER_REDUCTION) as u64;
        }
        total_bits += plan_bits(&plan);
        *slot = plan;
    }
    let plans = &plans[first_built..];

    match append {
        Some(target) => append_plans(heap, target, plans, total_bits, reductions),
        None => materialize_plans(heap, plans, total_bits),
    }
}

/// Validated append source ready for final placement in [`append_plans`].
#[derive(Clone, Copy)]
enum AppendTarget {
    /// Nothing is appended: the source is the result.
    Unchanged(RawWord),
    /// Validated append source; in-place vs fork placement, quota admission, and
    /// copy-work billing happen together once all segments have been planned.
    Prepared {
        seg: u32,
        private: bool,
        value: RawWord,
        info: BinSourceInfo,
    },
}

/// Validates Segment 1's append source (`type`, `unit`, and `MAX_BS_CREATE_BITS`)
/// before value-planning subsequent segments so Segment 1 errors retain OTP precedence
/// without mutating backing capacity or charging copy work before placement is decided.
fn prepare_append(
    heap: &HeapMut<'_>,
    seg: u32,
    unit: u16,
    private: bool,
    value: RawWord,
    build_bits: usize,
) -> Result<AppendTarget, BsCreateErr> {
    let info = inspect_bin_source(heap, value).ok_or(BsCreateErr::badarg(
        seg,
        BsFailInfo::Type,
        BsFailValue::Source,
    ))?;
    if unit > 1 && !info.total_bits.is_multiple_of(usize::from(unit)) {
        return Err(BsCreateErr::badarg(
            seg,
            BsFailInfo::Unit,
            BsFailValue::Source,
        ));
    }
    let used_bits = info.total_bits.saturating_add(build_bits);
    if used_bits > MAX_BS_CREATE_BITS {
        return Err(BsCreateErr::system_limit(seg, BsFailValue::Source));
    }
    if build_bits == 0 {
        return Ok(AppendTarget::Unchanged(value));
    }
    Ok(AppendTarget::Prepared {
        seg,
        private,
        value,
        info,
    })
}

/// Chooses the final append backing (in-place frontier vs forked `WritableBin`),
/// enforces the active isolate binary quota before mutating or allocating backing,
/// charges actual prefix-copy/reallocation reductions, and writes `plans`.
///
/// Ownership invariant: no GC runs between [`prepare_append`], `plan_value`, and
/// `append_plans`, so `bin_id` identifies the same slot throughout; `self_aliased`
/// ensures no `SegPlan::Binary` reads the temporarily detached writable buffer.
#[inline(never)]
#[cold]
fn append_plans(
    heap: &mut HeapMut<'_>,
    target: AppendTarget,
    plans: &[SegPlan<'_>],
    added_bits: usize,
    reductions: &mut u64,
) -> Result<RawWord, BsCreateErr> {
    let AppendTarget::Prepared {
        seg,
        private,
        value,
        info,
    } = target
    else {
        let AppendTarget::Unchanged(source) = target else {
            unreachable!();
        };
        return Ok(source);
    };

    let total_bits = info.total_bits.saturating_add(added_bits);
    if total_bits > MAX_BS_CREATE_BITS {
        return Err(BsCreateErr::system_limit(seg, BsFailValue::Source));
    }
    let total_bytes = total_bits.div_ceil(8);

    let frontier_bin_id = refc_bin_id(heap, value).and_then(|(hdr_byte_len, bin_id)| {
        let slot = heap.bins.slots.get(bin_id as usize)?;
        let Some(BinBacking::Writable(vec)) = slot.backing.as_ref() else {
            return None;
        };
        (hdr_byte_len == vec.len()).then_some(bin_id)
    });

    if let Some(bin_id) = frontier_bin_id {
        let self_aliased = plans.iter().any(|p| {
            matches!(
                p,
                SegPlan::Binary { root_bin, .. }
                    if refc_bin_id(heap, *root_bin).map(|(_, id)| id) == Some(bin_id)
            )
        });
        if !self_aliased
            && let Some(slot) = heap.bins.slots.get_mut(bin_id as usize)
            && let Some(BinBacking::Writable(vec)) = slot.backing.as_mut()
        {
            if vec.capacity() < total_bytes {
                let grown = grow_proc_bin_size(total_bytes);
                check_offheap_binary_quota(grown.saturating_sub(vec.capacity()))
                    .map_err(|_| BsCreateErr::system_limit(seg, BsFailValue::Source))?;
                vec.reserve_exact(grown - vec.len());
                *reductions += (info.total_bits / BITS_PER_REDUCTION) as u64;
            }
            if let Some(BinBacking::Writable(mut vec)) = slot.backing.take() {
                let prefix_bytes = vec.len();
                vec.resize(total_bytes, 0);
                let mut bit_pos = info.total_bits;
                for &plan in plans {
                    write_plan(heap, &mut vec, &mut bit_pos, plan);
                }
                debug_assert_eq!(bit_pos, total_bits);
                if let Some(restore) = heap.bins.slots.get_mut(bin_id as usize) {
                    restore.backing = Some(BinBacking::Writable(vec));
                }
                heap.note_refc_bin_young(total_bytes.saturating_sub(prefix_bytes));
                return Ok(finish_refc_result(heap, total_bits, total_bytes, bin_id));
            }
        }
    }

    let grown = grow_proc_bin_size(total_bytes);
    let fork_cap = if private { grown } else { grown.max(256) }.max(total_bytes);
    check_offheap_binary_quota(fork_cap)
        .map_err(|_| BsCreateErr::system_limit(seg, BsFailValue::Source))?;
    *reductions += (info.total_bits / BITS_PER_REDUCTION) as u64;
    let mut vec: TrackedBinVec = Vec::with_capacity_in(fork_cap, OriginAlloc::new());
    vec.resize(total_bytes, 0);
    let mut bit_pos = 0usize;
    write_binary_bits(
        heap,
        &mut vec,
        &mut bit_pos,
        info.root_bin,
        info.base_bit_off,
        info.total_bits,
    );
    for &plan in plans {
        write_plan(heap, &mut vec, &mut bit_pos, plan);
    }
    debug_assert_eq!(bit_pos, total_bits);
    let bin_id = heap.bins.alloc_writable(vec);
    heap.note_refc_bin_young(total_bytes);
    Ok(finish_refc_result(heap, total_bits, total_bytes, bin_id))
}

#[inline(always)]
fn materialize_plans(
    heap: &mut HeapMut<'_>,
    plans: &[SegPlan<'_>],
    total_bits: usize,
) -> Result<RawWord, BsCreateErr> {
    if total_bits == 0 {
        return Ok(alloc_binary_raw(heap, &[]));
    }

    let total_bytes = total_bits.div_ceil(8);
    if total_bytes <= ON_HEAP_BIN_LIMIT {
        let mut stack_buf = [0u8; ON_HEAP_BIN_LIMIT];
        if let Some(dst) = stack_buf.get_mut(..total_bytes) {
            let mut bit_pos = 0usize;
            for &plan in plans {
                write_plan(heap, dst, &mut bit_pos, plan);
            }
            debug_assert_eq!(bit_pos, total_bits);
            let base_bin = alloc_binary_raw(heap, dst);
            return finish_bits(heap, base_bin, total_bits);
        }
    }
    materialize_offheap_plans(heap, plans, total_bits, total_bytes)
}

#[inline(never)]
#[cold]
fn materialize_offheap_plans(
    heap: &mut HeapMut<'_>,
    plans: &[SegPlan<'_>],
    total_bits: usize,
    total_bytes: usize,
) -> Result<RawWord, BsCreateErr> {
    cold_path();
    check_offheap_binary_quota(total_bytes)
        .map_err(|_| BsCreateErr::system_limit(1, BsFailValue::Size))?;
    let mut vec: TrackedBinVec = Vec::with_capacity_in(total_bytes, OriginAlloc::new());
    vec.resize(total_bytes, 0);
    let mut bit_pos = 0usize;
    for &plan in plans {
        write_plan(heap, &mut vec, &mut bit_pos, plan);
    }
    debug_assert_eq!(bit_pos, total_bits);
    let shared = Arc::new(TrackedBinBox::from(vec));
    let base_bin = alloc_shared_refc_bin_raw(heap, shared);
    finish_bits(heap, base_bin, total_bits)
}

/// `base_bin` itself for a whole number of bytes, else a sub binary of its
/// `total_bits`.
fn finish_bits(
    heap: &mut HeapMut<'_>,
    base_bin: RawWord,
    total_bits: usize,
) -> Result<RawWord, BsCreateErr> {
    if total_bits.is_multiple_of(8) {
        return Ok(base_bin);
    }
    alloc_sub_bin_raw(
        heap,
        (total_bits & 7) as u8,
        0,
        base_bin,
        0,
        total_bits >> 3,
    )
    .map_err(|_| BsCreateErr::system_limit(1, BsFailValue::Source))
}

/// Writes the result's `RefcBin` header for `bin_id` and wraps a partial tail
/// byte in a `SubBin`. The sub-binary allocator is infallible (it spills to
/// `OverflowScratch`), so the wrap cannot fail by construction.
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
        .expect("SubBin wrap spills to OverflowScratch and cannot fail")
    }
}

/// Writes one validated [`SegPlan`] into `dst` starting at `*bit_pos`, advancing
/// `*bit_pos` by `plan_bits(&plan)`. Callers must have validated source terms and
/// allocated `dst` large enough for all planned bits.
fn write_plan(heap: &HeapMut<'_>, dst: &mut [u8], bit_pos: &mut usize, plan: SegPlan<'_>) {
    let expected_end = *bit_pos + plan_bits(&plan);
    match plan {
        SegPlan::Integer { val, bits, little } => {
            write_int_segment(dst, bit_pos, val, bits, little);
        }
        SegPlan::BigInt { raw, bits, little } => {
            let Some(view) = crate::bigint::view_bigint_in_heap(heap, raw) else {
                debug_assert!(false, "validated BigInt segment missing during write_plan");
                return;
            };
            write_bigint_segment(
                dst,
                bit_pos,
                view.is_negative,
                view.raw_limbs(),
                bits,
                little,
            );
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
            let Some(slice) = buf.get(..len as usize) else {
                debug_assert!(false, "Bytes4 len exceeds 4 bytes");
                return;
            };
            write_bytes_unaligned(dst, bit_pos, slice);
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
    debug_assert_eq!(*bit_pos, expected_end);
}

#[inline(always)]
fn write_bytes_unaligned(dst: &mut [u8], bit_pos: &mut usize, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    debug_assert!((*bit_pos + bytes.len() * 8).div_ceil(8) <= dst.len());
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
        debug_assert!(
            false,
            "validated binary root missing during write_binary_bits"
        );
        return;
    };
    let Some(&hdr_w) = tail.first() else {
        debug_assert!(
            false,
            "validated binary header missing during write_binary_bits"
        );
        return;
    };
    let hdr = hdr_w.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total_len = RawWord::header_payload(hdr);
            let Some(&id_w) = tail.get(1) else {
                debug_assert!(false, "validated RefcBin slot id missing");
                return;
            };
            let Some(src) = heap.bins.get_slice(id_w.0 as u32, total_len) else {
                debug_assert!(false, "validated RefcBin backing missing");
                return;
            };
            copy_slice_bits(src, base_bit_off, dst, bit_pos, copy_bits);
        }
        HDR_HEAP_BIN => {
            let total_len = RawWord::header_payload(hdr);
            let data_words = total_len.div_ceil(8);
            let Some(words) = tail.get(1..1 + data_words) else {
                debug_assert!(false, "validated HeapBin payload words missing");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::{alloc_writable_bin_raw, read_binary};
    use crate::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
    use crate::region::RegionOwner;

    #[test]
    fn self_aliased_append_enforces_binary_quota_and_preserves_frontier() {
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 512,
            ..IsolateMemoryQuota::default()
        });
        let mut owner = RegionOwner::with_capacity(256, 256);
        let (acc, initial_len) = with_isolate_quota(Some(&quota), || {
            let (acc, _) = owner
                .with_heap_mut(|heap| alloc_writable_bin_raw(heap, &[0xAB; 120], 300))
                .unwrap();
            let mut reds = 0u64;
            let (err, _) = owner
                .with_heap_mut(|heap| {
                    // Self-aliased append (`<<Acc/binary, Acc/binary>>`) must fork to a new
                    // backing (~480 B), which together with the live 300 B frontier exceeds 512 B.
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
                    bs_create_bin_raw(heap, &segs, &mut reds)
                })
                .unwrap();
            assert_eq!(
                err,
                Err(BsCreateErr {
                    segment_1based: 1,
                    kind: BsCreateErrKind::SystemLimit,
                    info: BsFailInfo::Size,
                    value: BsFailValue::Source,
                })
            );
            assert_eq!(reds, 0);
            (acc, 120usize)
        });
        assert_eq!(owner.offheap_bin_count(), 1);
        owner
            .with_turn_read(acc, |read, bw| {
                assert_eq!(
                    read_binary(read, bw).unwrap().as_slice(),
                    &[0xAB; 120][..initial_len]
                );
            })
            .unwrap();
    }

    #[test]
    fn self_aliased_append_charges_prefix_copy_and_failed_plan_charges_no_fork_copy() {
        let mut owner = RegionOwner::with_capacity(256, 256);
        let payload = vec![0x5Au8; 4096];
        let (acc, _) = owner
            .with_heap_mut(|heap| alloc_writable_bin_raw(heap, &payload, 10_000))
            .unwrap();

        // A self-aliased append with a spacious frontier still forks and copies the 4096 B prefix
        // (32,768 bits / 8,192 = 4 reductions for prefix + 4 reductions for binary segment = 8).
        let mut alias_reds = 0u64;
        let (aliased, _) = owner
            .with_heap_mut(|heap| {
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
                bs_create_bin_raw(heap, &segs, &mut alias_reds).unwrap()
            })
            .unwrap();
        assert_eq!(alias_reds, 8);
        owner
            .with_turn_read(aliased, |read, bw| {
                let bytes = read_binary(read, bw).unwrap();
                assert_eq!(bytes.as_slice().len(), 8192);
                assert!(bytes.as_slice().iter().all(|&b| b == 0x5A));
            })
            .unwrap();

        // When a later segment fails value planning, no fork copy happens so prefix copy work is 0.
        let mut fail_reds = 0u64;
        let (fail_res, _) = owner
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
                        value: RawWord::nil(),
                    },
                ];
                bs_create_bin_raw(heap, &segs, &mut fail_reds)
            })
            .unwrap();
        assert!(fail_res.is_err());
        assert_eq!(fail_reds, 0);
    }

    #[test]
    fn aliased_fork_result_becomes_the_in_place_frontier_for_later_appends() {
        let mut owner = RegionOwner::with_capacity(256, 512);
        let ((acc, orig_id), _) = owner
            .with_heap_mut(|heap| {
                let acc = alloc_writable_bin_raw(heap, &[0xAB; 64], 10_000);
                let id = refc_bin_id(heap, acc).map(|(_, id)| id);
                (acc, id)
            })
            .unwrap();
        assert!(orig_id.is_some());

        // A self-aliased append must fork: the result carries a fresh bin id.
        let ((forked, forked_id), _) = owner
            .with_heap_mut(|heap| {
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
                let forked = bs_create_bin_raw(heap, &segs, &mut 0).unwrap();
                let id = refc_bin_id(heap, forked).map(|(_, id)| id);
                (forked, id)
            })
            .unwrap();
        assert_ne!(forked_id, orig_id);

        // A later append onto that byte-aligned fork grows it in place: the
        // result reuses the fork's bin id instead of forking again.
        let ((grown, grown_id), _) = owner
            .with_heap_mut(|heap| {
                let segs = [
                    BsCreateSeg::Append {
                        seg: 1,
                        unit: 8,
                        private: true,
                        value: forked,
                    },
                    BsCreateSeg::Integer {
                        seg: 2,
                        flags: 0,
                        unit: 1,
                        size: RawWord::small(8),
                        value: RawWord::small(0x5A),
                    },
                ];
                let grown = bs_create_bin_raw(heap, &segs, &mut 0).unwrap();
                let id = refc_bin_id(heap, grown).map(|(_, id)| id);
                (grown, id)
            })
            .unwrap();
        assert_eq!(grown_id, forked_id);
        owner
            .with_turn_read(grown, |read, bw| {
                let bytes = read_binary(read, bw).unwrap();
                assert_eq!(bytes.as_slice().len(), 129);
                assert!(bytes.as_slice().starts_with(&[0xAB; 64]));
                assert_eq!(bytes.as_slice()[128], 0x5A);
            })
            .unwrap();
    }

    #[test]
    fn float_segment_uses_shared_bigint_rounding_and_overflow_rejection() {
        let mut owner = RegionOwner::with_capacity(256, 256);
        let (res, _) = owner
            .with_heap_mut(|heap| {
                // 2^1024 overflows f64 -> NoFloat on segment 1.
                let mut limbs = [0u64; 17];
                limbs[16] = 1;
                let huge = crate::bigint::from_sign_and_limbs(heap, false, &limbs);
                let segs = [BsCreateSeg::Float {
                    seg: 1,
                    flags: 0,
                    unit: 1,
                    size: RawWord::small(64),
                    value: huge,
                }];
                bs_create_bin_raw(heap, &segs, &mut 0)
            })
            .unwrap();
        assert_eq!(
            res,
            Err(BsCreateErr {
                segment_1based: 1,
                kind: BsCreateErrKind::BadArg,
                info: BsFailInfo::NoFloat,
                value: BsFailValue::Source,
            })
        );

        // Hand-built non-canonical `HDR_BIG_INT` with a zero top limb must be rejected as
        // `BsFailInfo::Type` by the shared `bigint` validator (both float and integer segments).
        let ((float_noncanon, int_noncanon), _) = owner
            .with_heap_mut(|heap| {
                let top = heap.young_top;
                heap.young[top] = RawWord::big_int_header(false, 2);
                heap.young[top + 1] = RawWord(1);
                heap.young[top + 2] = RawWord(0);
                heap.young_top = top + 3;
                let noncanon = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);

                let f_res = bs_create_bin_raw(
                    heap,
                    &[BsCreateSeg::Float {
                        seg: 1,
                        flags: 0,
                        unit: 1,
                        size: RawWord::small(64),
                        value: noncanon,
                    }],
                    &mut 0,
                );
                let i_res = bs_create_bin_raw(
                    heap,
                    &[BsCreateSeg::Integer {
                        seg: 1,
                        flags: 0,
                        unit: 1,
                        size: RawWord::small(64),
                        value: noncanon,
                    }],
                    &mut 0,
                );
                (f_res, i_res)
            })
            .unwrap();
        let expected_type_err = Err(BsCreateErr {
            segment_1based: 1,
            kind: BsCreateErrKind::BadArg,
            info: BsFailInfo::Type,
            value: BsFailValue::Source,
        });
        assert_eq!(float_noncanon, expected_type_err);
        assert_eq!(int_noncanon, expected_type_err);
    }
}
