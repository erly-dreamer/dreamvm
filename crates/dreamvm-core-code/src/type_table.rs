#![forbid(unsafe_code)]

//! Compact, `OriginAlloc<Code>`-accounted 4-language [`ModuleTypeTable`] distilled at load/build
//! time from:
//! 1. OTP 29 `.beam` `"Type"` chunks (`beam_ssa_type` parameter/register bounds),
//! 2. Erlang `Dbgi` `abstract_code` `-spec` / `-type` declarations (lowered by `erly-types`),
//! 3. Elixir `1.20.5+` `:elixir_v1` `Dbgi` `@spec`, `%Struct{}` closed key shapes, and
//!    `@behaviour` / `@callback` attributes (decoded through `erly-syntax`),
//! 4. Gleam `1.19.2+` `.cache` `ModuleInterface` custom-type ADT variant arities, `Int`/`Float`
//!    function signatures, and cross-module value references, plus an optional ancillary `.beam`
//!    `"DrmT"` (`DreamType`) IFF chunk of untrusted hints.

#[cfg(feature = "loader")]
use std::collections::{BTreeMap, HashMap, HashSet};

use dreamvm_core_heap::{Code, OriginAlloc};
use dreamvm_core_word::{AtomTable, SMALL_MAX, SMALL_MIN};
#[cfg(feature = "loader")]
use erly_beam::disasm::{
    BeamType, BeamTypeBound, BeamTypeKind, Function as DisasmFunction, Operand,
};
#[cfg(feature = "loader")]
use erly_beam::{BeamError, DebugInfo, Export};
#[cfg(feature = "loader")]
use erly_etf::Term;
#[cfg(feature = "loader")]
use erly_symbols::{Atom, ModuleRef};
#[cfg(feature = "loader")]
use erly_syntax::behaviours::{CallbackDecl, CallbackSurface, FunRef as AstFunRef, validate};
#[cfg(feature = "loader")]
use erly_syntax::erl_ast::{Anno, Form, Module as AstModule};
#[cfg(feature = "loader")]
use erly_syntax::gleam_cache::types::{
    ModuleInterface, Type as GleamType, TypeVar as GleamTypeVar, ValueConstructorVariant,
};
#[cfg(feature = "loader")]
use erly_syntax::spec::SpecDb;
#[cfg(feature = "loader")]
use erly_types::spec_lower::{LoweredClause, LoweredSpec, lower_spec_db};
#[cfg(feature = "loader")]
use erly_types::{AtomKind, IntBound, ParamId, Type as ErlyType, TypeCtx, TypeKind};
#[cfg(feature = "loader")]
use sha2::{Digest, Sha256};

use crate::{CodeBytes, alloc_code_slice, alloc_code_vec_with};

/// Sentinel when a [`ParamTypeSummary`] does not name a closed `FlatMap` struct shape.
pub const NO_STRUCT_SHAPE: u16 = u16::MAX;
/// Sentinel when a [`ParamTypeSummary`] does not carry a singleton ADT tag atom.
pub const NO_ADT_TAG: u32 = u32::MAX;
/// Sentinel when a [`FuncTypeSummary`] has no formatted spec string entry.
pub const NO_SPEC_TEXT: u32 = u32::MAX;
/// Sentinel when a string index is absent.
pub const NO_STRING_IDX: u32 = u32::MAX;
/// Sentinel when a `StructShapeHint` has no materialized `root_literals` tuple index.
pub const NO_ROOT_LIT_IDX: u32 = u32::MAX;
/// Fingerprint value for dynamically typed functions with no static signature.
pub const UNTYPED_SIG_FINGERPRINT: u64 = 0;

/// 4-byte IFF chunk tag for the ancillary `DreamType` (`DrmT`) IFF chunk of
/// untrusted hints.
pub const DRMT_CHUNK_ID: &[u8; 4] = b"DrmT";

/// Compact `Copy` bitmask of runtime `RawWord` tag/shape families a value may inhabit.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
#[repr(transparent)]
pub struct TypeTagBits(pub u16);

impl TypeTagBits {
    pub const NONE: Self = Self(0);
    pub const SMALL_I61: Self = Self(1 << 0);
    pub const BIG_INT: Self = Self(1 << 1);
    pub const FINITE_FLOAT: Self = Self(1 << 2);
    pub const ATOM: Self = Self(1 << 3);
    pub const BOOLEAN: Self = Self(1 << 4);
    pub const NIL: Self = Self(1 << 5);
    pub const CONS: Self = Self(1 << 6);
    pub const EMPTY_TUPLE: Self = Self(1 << 7);
    pub const TUPLE: Self = Self(1 << 8);
    pub const FLAT_MAP: Self = Self(1 << 9);
    pub const MAP: Self = Self(1 << 10);
    pub const BINARY: Self = Self(1 << 11);
    pub const BITSTRING: Self = Self(1 << 12);
    pub const PID: Self = Self(1 << 13);
    pub const PORT_OR_REF: Self = Self(1 << 14);
    pub const FUN: Self = Self(1 << 15);

    pub const INTEGER: Self = Self(Self::SMALL_I61.0 | Self::BIG_INT.0);
    pub const NUMBER: Self = Self(Self::INTEGER.0 | Self::FINITE_FLOAT.0);
    pub const LIST: Self = Self(Self::NIL.0 | Self::CONS.0);
    pub const ANY_TUPLE: Self = Self(Self::EMPTY_TUPLE.0 | Self::TUPLE.0);
    pub const ANY_MAP: Self = Self(Self::FLAT_MAP.0 | Self::MAP.0);
    pub const ANY_BITSTRING: Self = Self(Self::BINARY.0 | Self::BITSTRING.0);
    pub const ANY: Self = Self(0xFFFF);

    #[inline(always)]
    #[must_use]
    pub const fn is_known(self) -> bool {
        self.0 != 0 && self.0 != Self::ANY.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_any(self) -> bool {
        self.0 == Self::ANY.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_exact_float(self) -> bool {
        self.0 == Self::FINITE_FLOAT.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_exact_small_i61(self) -> bool {
        self.0 == Self::SMALL_I61.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_integer(self) -> bool {
        self.0 != 0 && (self.0 & !Self::INTEGER.0) == 0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_number(self) -> bool {
        self.0 != 0 && (self.0 & !Self::NUMBER.0) == 0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_binary(self) -> bool {
        self.0 == Self::BINARY.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_bitstring(self) -> bool {
        self.0 != 0 && (self.0 & !Self::ANY_BITSTRING.0) == 0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_flat_map(self) -> bool {
        self.0 == Self::FLAT_MAP.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_map(self) -> bool {
        self.0 != 0 && (self.0 & !Self::ANY_MAP.0) == 0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_nonempty_tuple(self) -> bool {
        self.0 == Self::TUPLE.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_any_tuple(self) -> bool {
        self.0 != 0 && (self.0 & !Self::ANY_TUPLE.0) == 0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_cons(self) -> bool {
        self.0 == Self::CONS.0
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_list(self) -> bool {
        self.0 != 0 && (self.0 & !Self::LIST.0) == 0
    }

    /// Widens supertype tags to the leaf variants they cover (`ATOM` also
    /// covers `BOOLEAN`, `MAP` also covers `FLAT_MAP`, `BITSTRING` also covers
    /// `BINARY`) before testing set disjointness so subtypes never register as
    /// disjoint.
    #[inline]
    #[must_use]
    pub const fn semantic_disjoint(self, other: Self) -> bool {
        if self.0 == 0 || other.0 == 0 || self.is_any() || other.is_any() {
            return false;
        }
        (expand_supertype_tags(self) & expand_supertype_tags(other)) == 0
    }

    /// Drops a leaf variant that arrives together with its covering
    /// supertype, so an expanded intersection keeps the compact spelling it
    /// was built from.
    #[inline]
    #[must_use]
    pub const fn collapse_covered_leaves(self) -> Self {
        let mut out = self.0;
        if (out & Self::ATOM.0) != 0 {
            out &= !Self::BOOLEAN.0;
        }
        if (out & Self::MAP.0) != 0 {
            out &= !Self::FLAT_MAP.0;
        }
        if (out & Self::BITSTRING.0) != 0 {
            out &= !Self::BINARY.0;
        }
        Self(out)
    }
}

/// Widens supertype tags to the leaf variants they cover (`ATOM` also covers
/// `BOOLEAN`, `MAP` also covers `FLAT_MAP`, `BITSTRING` also covers `BINARY`).
#[inline]
#[must_use]
pub const fn expand_supertype_tags(tags: TypeTagBits) -> u16 {
    let mut out = tags.0;
    if (out & TypeTagBits::ATOM.0) != 0 {
        out |= TypeTagBits::BOOLEAN.0;
    }
    if (out & TypeTagBits::MAP.0) != 0 {
        out |= TypeTagBits::FLAT_MAP.0;
    }
    if (out & TypeTagBits::BITSTRING.0) != 0 {
        out |= TypeTagBits::BINARY.0;
    }
    out
}

impl core::ops::BitOr for TypeTagBits {
    type Output = Self;

    #[inline(always)]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl core::ops::BitOrAssign for TypeTagBits {
    #[inline(always)]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl core::ops::BitAnd for TypeTagBits {
    type Output = Self;

    #[inline(always)]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

/// Provenance flags recording which compiler or specification channel supplied a type summary.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
#[repr(transparent)]
pub struct TypeSourceFlags(pub u8);

impl TypeSourceFlags {
    pub const NONE: Self = Self(0);
    /// OTP 29 `.beam` `"Type"` chunk (`beam_ssa_type` compiler-verified).
    pub const OTP_TYPE_CHUNK: Self = Self(1 << 0);
    /// Erlang `Dbgi` `-spec` / `-type` (`erly-spec-lower`).
    pub const ERLANG_SPEC: Self = Self(1 << 1);
    /// Elixir `:elixir_v1` `Dbgi` `@spec` (`erly-elixir-spec`).
    pub const ELIXIR_SPEC: Self = Self(1 << 2);
    /// Elixir `defstruct` closed `ALL_ATOM_KEYS` `FlatMap` proof.
    pub const ELIXIR_STRUCT: Self = Self(1 << 3);
    /// Gleam `1.19.2+` `.cache` `ModuleInterface` (`erly-gleam-cache`).
    pub const GLEAM_CACHE: Self = Self(1 << 4);
    /// Ancillary `.beam` `"DrmT"` (`DreamType`) IFF chunk (untrusted hint in open-world mode).
    pub const DRMT_CHUNK: Self = Self(1 << 5);
    /// Build-time verified (`dreamvm check --specs` / `-dreamvm_spec_verified(true)`).
    pub const SPEC_VERIFIED: Self = Self(1 << 6);

    #[inline(always)]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl core::ops::BitOr for TypeSourceFlags {
    type Output = Self;

    #[inline(always)]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl core::ops::BitOrAssign for TypeSourceFlags {
    #[inline(always)]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Optional closed/half-open signed 64-bit integer interval bounds (`[low, high]`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub struct IntBounds {
    pub flags: u8,
    pub low: i64,
    pub high: i64,
}

impl IntBounds {
    pub const HAS_LOW: u8 = 1 << 0;
    pub const HAS_HIGH: u8 = 1 << 1;

    pub const UNBOUNDED: Self = Self {
        flags: 0,
        low: 0,
        high: 0,
    };

    #[inline]
    #[must_use]
    pub const fn bounded(low: i64, high: i64) -> Self {
        Self {
            flags: Self::HAS_LOW | Self::HAS_HIGH,
            low,
            high,
        }
    }

    #[inline]
    #[must_use]
    pub const fn at_least(low: i64) -> Self {
        Self {
            flags: Self::HAS_LOW,
            low,
            high: 0,
        }
    }

    #[inline]
    #[must_use]
    pub const fn at_most(high: i64) -> Self {
        Self {
            flags: Self::HAS_HIGH,
            low: 0,
            high,
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn lower(self) -> Option<i64> {
        if (self.flags & Self::HAS_LOW) != 0 {
            Some(self.low)
        } else {
            None
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn upper(self) -> Option<i64> {
        if (self.flags & Self::HAS_HIGH) != 0 {
            Some(self.high)
        } else {
            None
        }
    }

    /// Whether both ends are present and exclude each other, so no value
    /// satisfies the interval.
    #[inline(always)]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        (self.flags & (Self::HAS_LOW | Self::HAS_HIGH)) == (Self::HAS_LOW | Self::HAS_HIGH)
            && self.low > self.high
    }

    #[inline(always)]
    #[must_use]
    pub const fn fits_i61(self) -> bool {
        !self.is_empty()
            && (self.flags & (Self::HAS_LOW | Self::HAS_HIGH)) == (Self::HAS_LOW | Self::HAS_HIGH)
            && self.low >= SMALL_MIN
            && self.high <= SMALL_MAX
    }

    #[inline]
    #[must_use]
    pub const fn contains_i64(self, v: i64) -> bool {
        if (self.flags & Self::HAS_LOW) != 0 && v < self.low {
            return false;
        }
        if (self.flags & Self::HAS_HIGH) != 0 && v > self.high {
            return false;
        }
        true
    }

    #[inline]
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let (has_lo, lo) = match (self.lower(), other.lower()) {
            (Some(a), Some(b)) => (true, a.min(b)),
            _ => (false, 0),
        };
        let (has_hi, hi) = match (self.upper(), other.upper()) {
            (Some(a), Some(b)) => (true, a.max(b)),
            _ => (false, 0),
        };
        let mut flags = 0u8;
        if has_lo {
            flags |= Self::HAS_LOW;
        }
        if has_hi {
            flags |= Self::HAS_HIGH;
        }
        Self {
            flags,
            low: lo,
            high: hi,
        }
    }

    #[inline]
    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        let (has_lo, lo) = match (self.lower(), other.lower()) {
            (Some(a), Some(b)) => (true, a.max(b)),
            (Some(a), None) => (true, a),
            (None, Some(b)) => (true, b),
            (None, None) => (false, 0),
        };
        let (has_hi, hi) = match (self.upper(), other.upper()) {
            (Some(a), Some(b)) => (true, a.min(b)),
            (Some(a), None) => (true, a),
            (None, Some(b)) => (true, b),
            (None, None) => (false, 0),
        };
        let mut flags = 0u8;
        if has_lo {
            flags |= Self::HAS_LOW;
        }
        if has_hi {
            flags |= Self::HAS_HIGH;
        }
        Self {
            flags,
            low: lo,
            high: hi,
        }
    }
}

/// Compact `Copy` type summary for a single function parameter, return slot, or ADT field.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ParamTypeSummary {
    pub tags: TypeTagBits,
    pub source: TypeSourceFlags,
    pub exact_tuple_arity: bool,
    pub min_tuple_arity: u16,
    pub struct_shape_idx: u16,
    pub adt_tag_atom: u32,
    pub bounds: IntBounds,
}

impl Default for ParamTypeSummary {
    fn default() -> Self {
        Self::any()
    }
}

impl ParamTypeSummary {
    #[inline]
    #[must_use]
    pub const fn any() -> Self {
        Self {
            tags: TypeTagBits::ANY,
            source: TypeSourceFlags::NONE,
            exact_tuple_arity: false,
            min_tuple_arity: 0,
            struct_shape_idx: NO_STRUCT_SHAPE,
            adt_tag_atom: NO_ADT_TAG,
            bounds: IntBounds::UNBOUNDED,
        }
    }

    #[inline]
    #[must_use]
    pub const fn from_tags(tags: TypeTagBits) -> Self {
        Self {
            tags,
            source: TypeSourceFlags::NONE,
            exact_tuple_arity: false,
            min_tuple_arity: 0,
            struct_shape_idx: NO_STRUCT_SHAPE,
            adt_tag_atom: NO_ADT_TAG,
            bounds: IntBounds::UNBOUNDED,
        }
    }

    #[inline]
    #[must_use]
    pub const fn with_bounds(tags: TypeTagBits, bounds: IntBounds) -> Self {
        Self {
            tags: if bounds.fits_i61() && tags.0 == TypeTagBits::INTEGER.0 {
                TypeTagBits::SMALL_I61
            } else {
                tags
            },
            source: TypeSourceFlags::NONE,
            exact_tuple_arity: false,
            min_tuple_arity: 0,
            struct_shape_idx: NO_STRUCT_SHAPE,
            adt_tag_atom: NO_ADT_TAG,
            bounds,
        }
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        if self.tags == TypeTagBits::NONE {
            return other;
        }
        if other.tags == TypeTagBits::NONE {
            return self;
        }
        let tags = self.tags | other.tags;
        let bounds = if self.tags.is_integer() && other.tags.is_integer() {
            self.bounds.union(other.bounds)
        } else if self.tags.is_integer()
            && !other.tags.contains(TypeTagBits::BIG_INT)
            && !other.tags.contains(TypeTagBits::SMALL_I61)
        {
            self.bounds
        } else if other.tags.is_integer()
            && !self.tags.contains(TypeTagBits::BIG_INT)
            && !self.tags.contains(TypeTagBits::SMALL_I61)
        {
            other.bounds
        } else {
            IntBounds::UNBOUNDED
        };
        let (min_tuple_arity, exact_tuple_arity) =
            if self.tags.is_any_tuple() && other.tags.is_any_tuple() {
                let s_min = if self.tags == TypeTagBits::EMPTY_TUPLE {
                    0
                } else {
                    self.min_tuple_arity
                };
                let o_min = if other.tags == TypeTagBits::EMPTY_TUPLE {
                    0
                } else {
                    other.min_tuple_arity
                };
                let s_ex = self.tags == TypeTagBits::EMPTY_TUPLE || self.exact_tuple_arity;
                let o_ex = other.tags == TypeTagBits::EMPTY_TUPLE || other.exact_tuple_arity;
                (s_min.min(o_min), s_ex && o_ex && s_min == o_min)
            } else {
                (0, false)
            };
        let struct_shape_idx = if self.struct_shape_idx != NO_STRUCT_SHAPE
            && self.struct_shape_idx == other.struct_shape_idx
        {
            self.struct_shape_idx
        } else {
            NO_STRUCT_SHAPE
        };
        let adt_tag_atom =
            if self.adt_tag_atom != NO_ADT_TAG && self.adt_tag_atom == other.adt_tag_atom {
                self.adt_tag_atom
            } else {
                NO_ADT_TAG
            };
        let mut final_tags = tags;
        if final_tags == TypeTagBits::INTEGER && bounds.fits_i61() {
            final_tags = TypeTagBits::SMALL_I61;
        }
        Self {
            tags: final_tags,
            source: self.source | other.source,
            exact_tuple_arity,
            min_tuple_arity,
            struct_shape_idx,
            adt_tag_atom,
            bounds,
        }
    }

    /// Refines `self` (e.g. OTP `"Type"` chunk summary) with a richer spec/Gleam/`DrmT` summary.
    ///
    /// Both summaries' tags are widened to the leaf variants they cover before
    /// intersection, so a subtype of one side keeps its membership. A part of
    /// the spec that contradicts `self` is discarded: no common tags keep
    /// `self` whole, contradictory bounds keep `self`'s bounds, and a tuple
    /// minimum that contradicts `self`'s exact arity keeps `self`'s arity.
    #[must_use]
    pub fn refine_with(self, spec: Self) -> Self {
        if !spec.tags.is_known() {
            return self;
        }
        if !self.tags.is_known() {
            return spec;
        }
        let mut tags =
            TypeTagBits(expand_supertype_tags(self.tags) & expand_supertype_tags(spec.tags))
                .collapse_covered_leaves();
        if tags == TypeTagBits::NONE {
            return self;
        }
        let mut bounds = self.bounds.intersect(spec.bounds);
        if bounds.is_empty() {
            bounds = self.bounds;
        }
        if tags == TypeTagBits::INTEGER && bounds.fits_i61() {
            tags = TypeTagBits::SMALL_I61;
        }
        let merged_min = self.min_tuple_arity.max(spec.min_tuple_arity);
        let (exact_tuple_arity, min_tuple_arity) =
            if self.exact_tuple_arity && merged_min > self.min_tuple_arity {
                // The spec minimum contradicts the proven exact arity: keep
                // the original summary.
                (true, self.min_tuple_arity)
            } else {
                // An exact arity that satisfies the other minimum is retained.
                let exact = (self.exact_tuple_arity && self.min_tuple_arity >= merged_min)
                    || (spec.exact_tuple_arity && spec.min_tuple_arity >= merged_min);
                (exact, merged_min)
            };
        let struct_shape_idx = if spec.struct_shape_idx != NO_STRUCT_SHAPE {
            spec.struct_shape_idx
        } else {
            self.struct_shape_idx
        };
        let adt_tag_atom = if spec.adt_tag_atom != NO_ADT_TAG {
            spec.adt_tag_atom
        } else {
            self.adt_tag_atom
        };
        Self {
            tags,
            source: self.source | spec.source,
            exact_tuple_arity,
            min_tuple_arity,
            struct_shape_idx,
            adt_tag_atom,
            bounds,
        }
    }

    /// Fallback human-readable expected type name when raw spec text is unavailable.
    #[must_use]
    pub fn expected_type_label(&self) -> String {
        if self.tags.is_exact_float() {
            return "float()".to_owned();
        }
        if self.tags.is_integer() {
            return match (self.bounds.lower(), self.bounds.upper()) {
                (Some(lo), Some(hi)) => format!("{lo}..{hi}"),
                (Some(1), None) => "pos_integer()".to_owned(),
                (Some(0), None) => "non_neg_integer()".to_owned(),
                (Some(lo), None) => format!("{lo}.."),
                (None, Some(hi)) => format!("..{hi}"),
                (None, None) => "integer()".to_owned(),
            };
        }
        if self.tags.is_number() {
            return "number()".to_owned();
        }
        if self.tags == TypeTagBits::BOOLEAN {
            return "boolean()".to_owned();
        }
        if self.tags == TypeTagBits::ATOM || self.tags == (TypeTagBits::ATOM | TypeTagBits::BOOLEAN)
        {
            return "atom()".to_owned();
        }
        if self.tags.is_binary() {
            return "binary()".to_owned();
        }
        if self.tags.is_bitstring() {
            return "bitstring()".to_owned();
        }
        if self.tags.is_cons() {
            return "nonempty_list()".to_owned();
        }
        if self.tags.is_list() {
            return "list()".to_owned();
        }
        if self.tags.is_map() {
            return "map()".to_owned();
        }
        if self.tags == TypeTagBits::EMPTY_TUPLE {
            return "{}".to_owned();
        }
        if self.tags.is_any_tuple() {
            return "tuple()".to_owned();
        }
        if self.tags == TypeTagBits::PID {
            return "pid()".to_owned();
        }
        if self.tags == TypeTagBits::FUN {
            return "fun()".to_owned();
        }
        "term()".to_owned()
    }
}

/// Per-function type summary stored in [`ModuleTypeTable::functions`] (sorted by `(fun_atom, arity)`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FuncTypeSummary {
    pub fun_atom: u32,
    pub arity: u8,
    pub is_exported: bool,
    pub source: TypeSourceFlags,
    pub param_offset: u32,
    pub ret: ParamTypeSummary,
    pub sig_fingerprint: u64,
    pub spec_text_idx: u32,
    pub fun_name_idx: u32,
}

/// Cold-path formatted signature strings for EEP-54 diagnostics and reload mismatch reporting.
#[derive(Debug)]
pub struct SpecTextEntry {
    pub full_spec: CodeBytes,
    pub compact_sig: CodeBytes,
    pub arg_types: Box<[CodeBytes], OriginAlloc<Code>>,
    pub ret_type: CodeBytes,
}

impl Clone for SpecTextEntry {
    fn clone(&self) -> Self {
        let arg_types = alloc_code_vec_with(self.arg_types.len(), |i| {
            alloc_code_slice(&self.arg_types[i])
        });
        Self {
            full_spec: alloc_code_slice(&self.full_spec),
            compact_sig: alloc_code_slice(&self.compact_sig),
            arg_types,
            ret_type: alloc_code_slice(&self.ret_type),
        }
    }
}

/// Closed `ALL_ATOM_KEYS` `FlatMap` shape (`Elixir` `defstruct`, `@spec %Struct{}`, or `DrmT`).
#[derive(Debug)]
pub struct StructShapeHint {
    pub name_atom: u32,
    pub sorted_key_atoms: Box<[u32], OriginAlloc<Code>>,
    pub root_lit_idx: u32,
}

impl Clone for StructShapeHint {
    fn clone(&self) -> Self {
        Self {
            name_atom: self.name_atom,
            sorted_key_atoms: alloc_code_slice(&self.sorted_key_atoms),
            root_lit_idx: self.root_lit_idx,
        }
    }
}

/// Gleam `1.19.2+` custom-type constructor or `DrmT` sum-type variant arity & field summary.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AdtVariantHint {
    pub type_name_atom: u32,
    pub tag_atom: u32,
    pub field_arity: u16,
    pub field_offset: u32,
}

/// Explicit cross-module typed import contract carried by a caller module (`DrmT`, remote `-spec`,
/// `-dreamvm_import_spec`, or Gleam `.cache` dependency resolution).
#[derive(Debug)]
pub struct TypedImportContract {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u8,
    pub caller_fun_atom: u32,
    pub caller_arity: u8,
    pub sig_fingerprint: u64,
    pub mod_name: CodeBytes,
    pub fun_name: CodeBytes,
    pub caller_fun_name: CodeBytes,
    pub expected_sig: CodeBytes,
}

impl Clone for TypedImportContract {
    fn clone(&self) -> Self {
        Self {
            mod_atom: self.mod_atom,
            fun_atom: self.fun_atom,
            arity: self.arity,
            caller_fun_atom: self.caller_fun_atom,
            caller_arity: self.caller_arity,
            sig_fingerprint: self.sig_fingerprint,
            mod_name: alloc_code_slice(&self.mod_name),
            fun_name: alloc_code_slice(&self.fun_name),
            caller_fun_name: alloc_code_slice(&self.caller_fun_name),
            expected_sig: alloc_code_slice(&self.expected_sig),
        }
    }
}

/// Inferred reverse-import contract recorded in [`crate::CodeServer`] for
/// a current caller of a typed export. The caller MFA is a representative
/// function label when available, or the module name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundReverseImport {
    pub caller_mod_atom: u32,
    pub caller_mfa: String,
    pub callee_mfa: String,
    pub sig_fingerprint: u64,
    pub expected_sig: String,
}

/// A typed import mismatch encountered during module admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncompatibleSignatureError {
    pub caller_mfa: String,
    pub callee_mfa: String,
    pub expected: String,
    pub actual: String,
}

impl core::fmt::Display for IncompatibleSignatureError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "incompatible hot-reload signature on {}: caller {} expected `{}`, got `{}`",
            self.callee_mfa, self.caller_mfa, self.expected, self.actual
        )
    }
}

/// Compact `-callback` / `@callback` entry stored on a behaviour module's [`ModuleTypeTable`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CallbackEntry {
    pub fun_atom: u32,
    pub arity: u8,
    pub is_optional: bool,
    pub ret_tags: TypeTagBits,
    pub fun_name_idx: u32,
}

/// Structured load-time `-behaviour` / `@behaviour` callback verification warning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BehaviourCheckWarning {
    pub module: String,
    pub behaviour: String,
    pub missing_required: Vec<(String, u32)>,
    pub incompatible_returns: Vec<(String, u8, String, String)>,
}

/// Immutable per-module type, struct, ADT, behaviour, and signature fingerprint side-table.
#[derive(Debug)]
pub struct ModuleTypeTable {
    pub module_name: CodeBytes,
    pub functions: Box<[FuncTypeSummary], OriginAlloc<Code>>,
    pub param_types: Box<[ParamTypeSummary], OriginAlloc<Code>>,
    pub spec_texts: Box<[SpecTextEntry], OriginAlloc<Code>>,
    pub struct_shapes: Box<[StructShapeHint], OriginAlloc<Code>>,
    pub adt_variants: Box<[AdtVariantHint], OriginAlloc<Code>>,
    pub adt_field_types: Box<[ParamTypeSummary], OriginAlloc<Code>>,
    pub typed_imports: Box<[TypedImportContract], OriginAlloc<Code>>,
    pub declared_behaviours: Box<[(u32, CodeBytes)], OriginAlloc<Code>>,
    pub behaviour_exports: Box<[(u32, u32)], OriginAlloc<Code>>,
    pub callbacks: Box<[CallbackEntry], OriginAlloc<Code>>,
    pub strings: Box<[CodeBytes], OriginAlloc<Code>>,
}

impl Clone for ModuleTypeTable {
    fn clone(&self) -> Self {
        Self {
            module_name: alloc_code_slice(&self.module_name),
            functions: alloc_code_slice(&self.functions),
            param_types: alloc_code_slice(&self.param_types),
            spec_texts: alloc_code_vec_with(self.spec_texts.len(), |i| self.spec_texts[i].clone()),
            struct_shapes: alloc_code_vec_with(self.struct_shapes.len(), |i| {
                self.struct_shapes[i].clone()
            }),
            adt_variants: alloc_code_slice(&self.adt_variants),
            adt_field_types: alloc_code_slice(&self.adt_field_types),
            typed_imports: alloc_code_vec_with(self.typed_imports.len(), |i| {
                self.typed_imports[i].clone()
            }),
            declared_behaviours: alloc_code_vec_with(self.declared_behaviours.len(), |i| {
                (
                    self.declared_behaviours[i].0,
                    alloc_code_slice(&self.declared_behaviours[i].1),
                )
            }),
            behaviour_exports: alloc_code_slice(&self.behaviour_exports),
            callbacks: alloc_code_slice(&self.callbacks),
            strings: alloc_code_vec_with(self.strings.len(), |i| {
                alloc_code_slice(&self.strings[i])
            }),
        }
    }
}

impl Default for ModuleTypeTable {
    fn default() -> Self {
        Self::empty()
    }
}

impl ModuleTypeTable {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            module_name: alloc_code_slice(&[]),
            functions: alloc_code_slice(&[]),
            param_types: alloc_code_slice(&[]),
            spec_texts: alloc_code_vec_with(0, |_| unreachable!()),
            struct_shapes: alloc_code_vec_with(0, |_| unreachable!()),
            adt_variants: alloc_code_slice(&[]),
            adt_field_types: alloc_code_slice(&[]),
            typed_imports: alloc_code_vec_with(0, |_| unreachable!()),
            declared_behaviours: alloc_code_vec_with(0, |_| unreachable!()),
            behaviour_exports: alloc_code_slice(&[]),
            callbacks: alloc_code_slice(&[]),
            strings: alloc_code_vec_with(0, |_| unreachable!()),
        }
    }

    #[inline]
    #[must_use]
    pub fn module_name_str(&self) -> Option<&str> {
        if self.module_name.is_empty() {
            None
        } else {
            core::str::from_utf8(&self.module_name).ok()
        }
    }

    #[inline]
    #[must_use]
    pub fn string_at(&self, idx: u32) -> Option<&str> {
        let bytes = self.strings.get(idx as usize)?;
        core::str::from_utf8(bytes).ok()
    }

    /// Binary-searches `self.functions` (`O(log N)`) for `(fun_atom, arity)`.
    ///
    /// The lookup requires the keys sorted and unique, which the distilling
    /// builder guarantees (`BTreeMap` order). Tables built by other producers,
    /// such as a snapshot decode, must uphold the same ordering.
    #[inline]
    #[must_use]
    pub fn find_function(&self, fun_atom: u32, arity: u8) -> Option<&FuncTypeSummary> {
        let idx = self
            .functions
            .binary_search_by_key(&(fun_atom, arity), |f| (f.fun_atom, f.arity))
            .ok()?;
        self.functions.get(idx)
    }

    #[inline]
    #[must_use]
    pub fn params_of(&self, f: &FuncTypeSummary) -> &[ParamTypeSummary] {
        let start = f.param_offset as usize;
        let end = start.saturating_add(usize::from(f.arity));
        self.param_types.get(start..end).unwrap_or(&[])
    }

    #[inline]
    #[must_use]
    pub fn spec_text_for(&self, f: &FuncTypeSummary) -> Option<&str> {
        let st = self.spec_texts.get(f.spec_text_idx as usize)?;
        core::str::from_utf8(&st.full_spec).ok()
    }

    #[inline]
    #[must_use]
    pub fn compact_sig_for(&self, f: &FuncTypeSummary) -> Option<&str> {
        let st = self.spec_texts.get(f.spec_text_idx as usize)?;
        core::str::from_utf8(&st.compact_sig).ok()
    }

    #[inline]
    #[must_use]
    pub fn arg_type_string(&self, f: &FuncTypeSummary, arg_idx: usize) -> Option<&str> {
        let st = self.spec_texts.get(f.spec_text_idx as usize)?;
        let bytes = st.arg_types.get(arg_idx)?;
        core::str::from_utf8(bytes).ok()
    }

    #[inline]
    #[must_use]
    pub fn adt_fields_of(&self, v: &AdtVariantHint) -> &[ParamTypeSummary] {
        let start = v.field_offset as usize;
        let end = start.saturating_add(usize::from(v.field_arity));
        self.adt_field_types.get(start..end).unwrap_or(&[])
    }

    /// Attaches a decoded Gleam `1.19.2+` `.cache` [`ModuleInterface`] (and optional dependency
    /// interfaces for cross-module static import contracts) onto `self`.
    #[cfg(feature = "loader")]
    pub fn attach_gleam_interface(
        &mut self,
        iface: &ModuleInterface,
        dep_interfaces: &[&ModuleInterface],
        exports_map: &HashMap<(u32, u8), u32>,
        atoms: &AtomTable,
    ) {
        let mut builder = TableBuilder::from_existing(self);
        apply_gleam_interface(&mut builder, iface, dep_interfaces, exports_map, atoms);
        *self = builder.finish();
    }
}

/// Deferred `"Dbgi"` payload held inside [`LazyTypeTable`] until a Tier-2 JIT compile,
/// hot-reload signature check, behaviour return check, snapshot export, or cold EEP-54
/// formatter first queries `CodeModule::type_table`. All buffers live in `OriginAlloc<Code>`
/// and are freed the instant `OnceLock<ModuleTypeTable>` initializes!
#[cfg(feature = "loader")]
struct LazyDbgiSeed {
    pub(super) mod_atom: u32,
    pub(super) raw_dbgi: CodeBytes,
    pub(super) sorted_mod_atoms: Box<[(CodeBytes, u32)], OriginAlloc<Code>>,
    pub(super) exports_meta: Box<[(CodeBytes, u32)], OriginAlloc<Code>>,
}

#[cfg(feature = "loader")]
impl Clone for LazyDbgiSeed {
    fn clone(&self) -> Self {
        Self {
            mod_atom: self.mod_atom,
            raw_dbgi: alloc_code_slice(&self.raw_dbgi),
            sorted_mod_atoms: alloc_code_vec_with(self.sorted_mod_atoms.len(), |i| {
                (
                    alloc_code_slice(&self.sorted_mod_atoms[i].0),
                    self.sorted_mod_atoms[i].1,
                )
            }),
            exports_meta: alloc_code_vec_with(self.exports_meta.len(), |i| {
                (
                    alloc_code_slice(&self.exports_meta[i].0),
                    self.exports_meta[i].1,
                )
            }),
        }
    }
}

/// Lazily distilled `CodeModule::type_table` wrapper (`Deref<Target = ModuleTypeTable>`):
/// - Cold boot (`load_beam_module_with`) eagerly builds only the binary `"Type"` chunk, `"Attr"`
///   behaviour/import attributes, optional `"DrmT"` chunk, and (when `"__struct__"` is present)
///   Elixir `defstruct` `SPACE_LITERAL` key tuples — touching zero `-spec`/`@spec` ASTs or BDDs!
/// - First dereference (`&*module.type_table` or `get_with_atoms`) distills `"Dbgi"` once into
///   `OnceLock<ModuleTypeTable>` and drops the raw seed immediately.
pub struct LazyTypeTable {
    module_name: CodeBytes,
    has_declared_behaviours: bool,
    has_explicit_import_specs: bool,
    /// The loader's `"Attr"` result (`Some(true/false)`), or `None` for hand-built modules
    /// whose `"Attr"` list lives in the literal pool.
    pub(super) module_spec_verified: Option<bool>,
    eager_base: ModuleTypeTable,
    cell: std::sync::OnceLock<ModuleTypeTable>,
    #[cfg(feature = "loader")]
    seed: std::sync::Mutex<Option<Box<LazyDbgiSeed, OriginAlloc<Code>>>>,
}

impl core::fmt::Debug for LazyTypeTable {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LazyTypeTable")
            .field("module_name", &self.module_name_fast())
            .field("ready", &self.cell.get().is_some())
            .finish()
    }
}

impl Default for LazyTypeTable {
    fn default() -> Self {
        Self::empty()
    }
}

impl Clone for LazyTypeTable {
    fn clone(&self) -> Self {
        if let Some(tbl) = self.cell.get() {
            return Self {
                module_spec_verified: self.module_spec_verified,
                ..Self::ready(tbl.clone())
            };
        }
        #[cfg(feature = "loader")]
        let cloned_seed = self
            .seed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|b| Box::new_in((**b).clone(), OriginAlloc::new()));
        Self {
            module_name: alloc_code_slice(&self.module_name),
            has_declared_behaviours: self.has_declared_behaviours,
            has_explicit_import_specs: self.has_explicit_import_specs,
            module_spec_verified: self.module_spec_verified,
            eager_base: self.eager_base.clone(),
            cell: std::sync::OnceLock::new(),
            #[cfg(feature = "loader")]
            seed: std::sync::Mutex::new(cloned_seed),
        }
    }
}

impl core::ops::Deref for LazyTypeTable {
    type Target = ModuleTypeTable;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.get()
    }
}

impl LazyTypeTable {
    #[must_use]
    pub fn empty() -> Self {
        let empty_tbl = ModuleTypeTable::empty();
        Self {
            module_name: alloc_code_slice(&[]),
            has_declared_behaviours: false,
            has_explicit_import_specs: false,
            module_spec_verified: None,
            eager_base: ModuleTypeTable::empty(),
            cell: {
                let c = std::sync::OnceLock::new();
                let _ = c.set(empty_tbl);
                c
            },
            #[cfg(feature = "loader")]
            seed: std::sync::Mutex::new(None),
        }
    }

    #[must_use]
    pub fn ready(tbl: ModuleTypeTable) -> Self {
        let module_name = alloc_code_slice(&tbl.module_name);
        let has_declared_behaviours = !tbl.declared_behaviours.is_empty();
        let has_explicit_import_specs = !tbl.typed_imports.is_empty();
        let cell = std::sync::OnceLock::new();
        let _ = cell.set(tbl);
        Self {
            module_name,
            has_declared_behaviours,
            has_explicit_import_specs,
            module_spec_verified: None,
            eager_base: ModuleTypeTable::empty(),
            cell,
            #[cfg(feature = "loader")]
            seed: std::sync::Mutex::new(None),
        }
    }

    /// Non-forcing module name query for cold-boot `CodeServer` registration:
    /// reads the cached name without initializing the lazy type table. The
    /// conversion itself validates the cached UTF-8 bytes, so its cost scales
    /// with the admitted atom-name length rather than being a fixed bound.
    #[inline]
    #[must_use]
    pub fn module_name_fast(&self) -> Option<&str> {
        if self.module_name.is_empty() {
            None
        } else {
            core::str::from_utf8(&self.module_name).ok()
        }
    }

    /// `O(1)` non-forcing check for `-behaviour` / `@behaviour` attributes.
    #[inline]
    #[must_use]
    pub const fn has_declared_behaviours_fast(&self) -> bool {
        self.has_declared_behaviours
    }

    /// `O(1)` non-forcing check for `-dreamvm_import_spec` attributes.
    #[inline]
    #[must_use]
    pub const fn has_explicit_import_specs_fast(&self) -> bool {
        self.has_explicit_import_specs
    }

    /// Returns `true` if `OnceLock<ModuleTypeTable>` has already been initialized.
    #[inline]
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.cell.get().is_some()
    }

    /// `O(1)` non-forcing access to the eager load-time [`ModuleTypeTable`] (returning the full
    /// distilled table once `OnceLock` is initialized, or the eager `base_table` built from the
    /// binary `"Type"` chunk, `"Attr"`, `"DrmT"`, and Elixir `defstruct` shapes without
    /// decompressing `"Dbgi"`).
    #[inline]
    #[must_use]
    pub fn eager_table(&self) -> &ModuleTypeTable {
        match self.cell.get() {
            Some(distilled) => distilled,
            None => &self.eager_base,
        }
    }

    /// `O(1)` non-forcing access to struct shapes populated eagerly at `.beam` load time
    /// (returning `&distilled.struct_shapes` once `OnceLock` is initialized, or the eager
    /// `base_table.struct_shapes` slice without decompressing `"Dbgi"`).
    #[inline]
    #[must_use]
    pub fn eager_struct_shapes(&self) -> &[StructShapeHint] {
        &self.eager_table().struct_shapes
    }

    #[inline]
    #[must_use]
    pub fn get(&self) -> &ModuleTypeTable {
        if let Some(tbl) = self.cell.get() {
            return tbl;
        }
        self.init_slow(None)
    }

    #[inline]
    #[must_use]
    pub fn get_with_atoms(&self, atoms: &AtomTable) -> &ModuleTypeTable {
        if let Some(tbl) = self.cell.get() {
            return tbl;
        }
        self.init_slow(Some(atoms))
    }

    #[cold]
    fn init_slow(&self, live_atoms: Option<&AtomTable>) -> &ModuleTypeTable {
        #[cfg(feature = "loader")]
        {
            self.cell.get_or_init(|| {
                let taken = self.seed.lock().unwrap_or_else(|e| e.into_inner()).take();
                match taken {
                    Some(seed) => distill_from_lazy_seed(
                        *seed,
                        &self.eager_base,
                        self.module_spec_verified == Some(true),
                        live_atoms,
                    ),
                    None => self.eager_base.clone(),
                }
            })
        }
        #[cfg(not(feature = "loader"))]
        {
            let _ = live_atoms;
            self.cell.get_or_init(|| self.eager_base.clone())
        }
    }

    /// Attaches a decoded Gleam `1.19.2+` `.cache` [`ModuleInterface`] onto `self`.
    #[cfg(feature = "loader")]
    pub fn attach_gleam_interface(
        &mut self,
        iface: &ModuleInterface,
        dep_interfaces: &[&ModuleInterface],
        exports_map: &HashMap<(u32, u8), u32>,
        atoms: &AtomTable,
    ) {
        let _ = self.get_with_atoms(atoms);
        if let Some(tbl_mut) = self.cell.get_mut() {
            tbl_mut.attach_gleam_interface(iface, dep_interfaces, exports_map, atoms);
            self.has_declared_behaviours = !tbl_mut.declared_behaviours.is_empty();
            self.has_explicit_import_specs = !tbl_mut.typed_imports.is_empty();
        }
    }
}

/// Converts a Gleam `/` module path (`"my_app/math/vec"`) to its BEAM atom spelling (`"my_app@math@vec"`).
#[must_use]
pub fn gleam_module_to_beam_name(gleam_mod: &str) -> String {
    gleam_mod.replace('/', "@")
}

/// Converts a Gleam PascalCase constructor (`"SomeItem"`, `"Ok"`, `"Http2Error"`) to the snake_case
/// atom Gleam's Erlang code generator emits (`"some_item"`, `"ok"`, `"http2_error"`).
#[must_use]
pub fn gleam_constructor_to_erlang_atom(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let chars: Vec<char> = name.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                let prev = chars[i - 1];
                let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
                if prev.is_ascii_lowercase() || prev.is_ascii_digit() || next_lower {
                    out.push('_');
                }
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod type_summary_refinement {
    use super::*;

    /// A compound summary refined by one that names a leaf keeps the leaf's
    /// membership instead of losing it to the raw-bit intersection.
    #[test]
    fn refinement_keeps_a_leaf_membership_inside_a_compound_summary() {
        let compound = ParamTypeSummary::from_tags(TypeTagBits::ATOM | TypeTagBits::PID);
        let leaf_named = ParamTypeSummary::from_tags(TypeTagBits::BOOLEAN | TypeTagBits::PID);
        let refined = compound.refine_with(leaf_named);
        assert_eq!(refined.tags, TypeTagBits::BOOLEAN | TypeTagBits::PID);
    }

    /// A supertype summary refined by one of its subtypes stays on the
    /// subtype instead of widening to the spec.
    #[test]
    fn refinement_of_a_supertype_by_its_subtype_stays_on_the_subtype() {
        let refined = ParamTypeSummary::from_tags(TypeTagBits::BOOLEAN)
            .refine_with(ParamTypeSummary::from_tags(TypeTagBits::ATOM));
        assert_eq!(refined.tags, TypeTagBits::BOOLEAN);
        let refined = ParamTypeSummary::from_tags(TypeTagBits::MAP)
            .refine_with(ParamTypeSummary::from_tags(TypeTagBits::FLAT_MAP));
        assert_eq!(refined.tags, TypeTagBits::FLAT_MAP);
    }

    /// A spec with no semantic overlap with the trusted summary is a
    /// contradictory narrowing and is discarded whole.
    #[test]
    fn refinement_discards_a_contradictory_summary() {
        let trusted = ParamTypeSummary::from_tags(TypeTagBits::ATOM);
        let contradictory = ParamTypeSummary::from_tags(TypeTagBits::MAP);
        let refined = trusted.refine_with(contradictory);
        assert_eq!(refined.tags, TypeTagBits::ATOM);
    }

    /// Bounds that exclude each other are a contradictory narrowing: the
    /// refined summary keeps the trusted bounds and never describes a
    /// reversed interval.
    #[test]
    fn refinement_discards_contradictory_bounds() {
        let trusted = ParamTypeSummary::with_bounds(TypeTagBits::INTEGER, IntBounds::bounded(0, 2));
        let contradictory =
            ParamTypeSummary::with_bounds(TypeTagBits::INTEGER, IntBounds::bounded(4, 6));
        let refined = trusted.refine_with(contradictory);
        assert_eq!(refined.bounds, IntBounds::bounded(0, 2));
        assert_eq!(refined.tags, TypeTagBits::SMALL_I61);
        assert!(IntBounds::bounded(4, 2).is_empty());
        let reversed =
            ParamTypeSummary::with_bounds(TypeTagBits::INTEGER, IntBounds::bounded(4, 2));
        assert_eq!(
            reversed.tags,
            TypeTagBits::INTEGER,
            "a reversed interval must not claim the small representation"
        );
    }

    /// A spec minimum that contradicts the proven exact arity is discarded:
    /// the refined summary keeps the original exact two-tuple.
    #[test]
    fn refinement_keeps_the_original_exact_arity_on_contradiction() {
        let exact_two = ParamTypeSummary {
            tags: TypeTagBits::TUPLE,
            exact_tuple_arity: true,
            min_tuple_arity: 2,
            ..ParamTypeSummary::from_tags(TypeTagBits::TUPLE)
        };
        let at_least_three = ParamTypeSummary {
            tags: TypeTagBits::TUPLE,
            exact_tuple_arity: false,
            min_tuple_arity: 3,
            ..ParamTypeSummary::from_tags(TypeTagBits::TUPLE)
        };
        let refined = exact_two.refine_with(at_least_three);
        assert!(refined.exact_tuple_arity);
        assert_eq!(refined.min_tuple_arity, 2);

        // An exact arity that satisfies the other minimum is retained.
        let at_least_two = ParamTypeSummary {
            tags: TypeTagBits::TUPLE,
            exact_tuple_arity: false,
            min_tuple_arity: 2,
            ..ParamTypeSummary::from_tags(TypeTagBits::TUPLE)
        };
        let exact_three = ParamTypeSummary {
            tags: TypeTagBits::TUPLE,
            exact_tuple_arity: true,
            min_tuple_arity: 3,
            ..ParamTypeSummary::from_tags(TypeTagBits::TUPLE)
        };
        let retained = at_least_two.refine_with(exact_three);
        assert!(retained.exact_tuple_arity);
        assert_eq!(retained.min_tuple_arity, 3);
    }
}

#[cfg(feature = "loader")]
mod loader_distill {
    use super::*;

    // ============================================================================
    // Mutable Builder Used During Load-Time Distillation & Gleam Attachment
    // ============================================================================

    pub(super) struct PendingFunc {
        fun_atom: u32,
        fun_name: String,
        arity: u8,
        is_exported: bool,
        source: TypeSourceFlags,
        params: Vec<ParamTypeSummary>,
        ret: ParamTypeSummary,
        sig_fingerprint: u64,
        spec_text: Option<(String, String, Vec<String>, String)>,
    }

    pub(super) struct TableBuilder {
        module_name: String,
        funcs: BTreeMap<(u32, u8), PendingFunc>,
        struct_shapes: Vec<(u32, Vec<u32>, u32)>,
        adt_variants: Vec<(u32, u32, Vec<ParamTypeSummary>)>,
        typed_imports: Vec<TypedImportContract>,
        declared_behaviours: Vec<(u32, String)>,
        behaviour_exports: Vec<(String, u32)>,
        callbacks: Vec<(u32, String, u8, bool, TypeTagBits)>,
    }

    impl TableBuilder {
        fn new(module_name: String) -> Self {
            Self {
                module_name,
                funcs: BTreeMap::new(),
                struct_shapes: Vec::new(),
                adt_variants: Vec::new(),
                typed_imports: Vec::new(),
                declared_behaviours: Vec::new(),
                behaviour_exports: Vec::new(),
                callbacks: Vec::new(),
            }
        }

        pub(super) fn from_existing(tbl: &ModuleTypeTable) -> Self {
            let module_name = tbl.module_name_str().unwrap_or_default().to_owned();
            let mut funcs = BTreeMap::new();
            for f in &tbl.functions {
                let params = tbl.params_of(f).to_vec();
                let fun_name = tbl.string_at(f.fun_name_idx).unwrap_or_default().to_owned();
                let spec_text = tbl.spec_texts.get(f.spec_text_idx as usize).map(|st| {
                    let full = String::from_utf8_lossy(&st.full_spec).into_owned();
                    let compact = String::from_utf8_lossy(&st.compact_sig).into_owned();
                    let args = st
                        .arg_types
                        .iter()
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                        .collect();
                    let ret = String::from_utf8_lossy(&st.ret_type).into_owned();
                    (full, compact, args, ret)
                });
                funcs.insert(
                    (f.fun_atom, f.arity),
                    PendingFunc {
                        fun_atom: f.fun_atom,
                        fun_name,
                        arity: f.arity,
                        is_exported: f.is_exported,
                        source: f.source,
                        params,
                        ret: f.ret,
                        sig_fingerprint: f.sig_fingerprint,
                        spec_text,
                    },
                );
            }
            let struct_shapes = tbl
                .struct_shapes
                .iter()
                .map(|s| (s.name_atom, s.sorted_key_atoms.to_vec(), s.root_lit_idx))
                .collect();
            let adt_variants = tbl
                .adt_variants
                .iter()
                .map(|v| (v.type_name_atom, v.tag_atom, tbl.adt_fields_of(v).to_vec()))
                .collect();
            let typed_imports = tbl.typed_imports.to_vec();
            let declared_behaviours = tbl
                .declared_behaviours
                .iter()
                .map(|(a, b)| (*a, String::from_utf8_lossy(b).into_owned()))
                .collect();
            let behaviour_exports = tbl
                .behaviour_exports
                .iter()
                .filter_map(|&(name_idx, ar)| tbl.string_at(name_idx).map(|s| (s.to_owned(), ar)))
                .collect();
            let callbacks = tbl
                .callbacks
                .iter()
                .map(|c| {
                    let fname = tbl.string_at(c.fun_name_idx).unwrap_or_default().to_owned();
                    (c.fun_atom, fname, c.arity, c.is_optional, c.ret_tags)
                })
                .collect();
            Self {
                module_name,
                funcs,
                struct_shapes,
                adt_variants,
                typed_imports,
                declared_behaviours,
                behaviour_exports,
                callbacks,
            }
        }

        fn upsert_struct_shape(
            &mut self,
            name_atom: u32,
            sorted_key_atoms: Vec<u32>,
            intern_kt: &mut dyn FnMut(&[u32]) -> Option<u32>,
        ) -> Option<u16> {
            if sorted_key_atoms.is_empty() || sorted_key_atoms.len() > 32 {
                return None;
            }
            // `NO_STRUCT_SHAPE` (`u16::MAX`) is the absence sentinel: an
            // admitted shape index must never collide with it.
            let admit = |raw: usize| -> Option<u16> {
                let idx = u16::try_from(raw).ok()?;
                (idx != NO_STRUCT_SHAPE).then_some(idx)
            };
            if let Some(pos) = self
                .struct_shapes
                .iter()
                .position(|(_, keys, _)| *keys == sorted_key_atoms)
            {
                if self.struct_shapes[pos].2 == NO_ROOT_LIT_IDX
                    && let Some(ridx) = intern_kt(&sorted_key_atoms)
                {
                    self.struct_shapes[pos].2 = ridx;
                }
                return admit(pos);
            }
            let idx = admit(self.struct_shapes.len())?;
            let root_lit_idx = intern_kt(&sorted_key_atoms).unwrap_or(NO_ROOT_LIT_IDX);
            self.struct_shapes
                .push((name_atom, sorted_key_atoms, root_lit_idx));
            Some(idx)
        }

        fn merge_func(&mut self, incoming: PendingFunc) {
            use std::collections::btree_map::Entry;
            match self.funcs.entry((incoming.fun_atom, incoming.arity)) {
                Entry::Vacant(v) => {
                    v.insert(incoming);
                }
                Entry::Occupied(mut o) => {
                    let cur = o.get_mut();
                    cur.is_exported |= incoming.is_exported;
                    cur.source |= incoming.source;
                    if cur.fun_name.is_empty() && !incoming.fun_name.is_empty() {
                        cur.fun_name = incoming.fun_name;
                    }
                    for (dst_p, src_p) in cur.params.iter_mut().zip(incoming.params) {
                        *dst_p = dst_p.refine_with(src_p);
                    }
                    cur.ret = cur.ret.refine_with(incoming.ret);
                    if incoming.sig_fingerprint != UNTYPED_SIG_FINGERPRINT {
                        cur.sig_fingerprint = incoming.sig_fingerprint;
                    }
                    if incoming.spec_text.is_some() {
                        cur.spec_text = incoming.spec_text;
                    }
                }
            }
        }

        fn add_declared_behaviour(&mut self, beh_atom: u32, beh_name: String) {
            if !self.declared_behaviours.iter().any(|(a, _)| *a == beh_atom) {
                self.declared_behaviours.push((beh_atom, beh_name));
            }
        }

        fn upsert_callback(
            &mut self,
            fun_atom: u32,
            fun_name: String,
            arity: u8,
            is_optional: bool,
            ret_tags: TypeTagBits,
        ) {
            if let Some(existing) = self
                .callbacks
                .iter_mut()
                .find(|(fa, _, ar, _, _)| *fa == fun_atom && *ar == arity)
            {
                existing.3 |= is_optional;
                if ret_tags.is_known() {
                    existing.4 = ret_tags;
                }
            } else {
                self.callbacks
                    .push((fun_atom, fun_name, arity, is_optional, ret_tags));
            }
        }

        pub(super) fn finish(self) -> ModuleTypeTable {
            let mut strings_vec: Vec<CodeBytes> = Vec::new();
            let mut string_dedup: HashMap<String, u32> = HashMap::new();
            let mut intern_str = |s: &str| -> u32 {
                if s.is_empty() {
                    return NO_STRING_IDX;
                }
                if let Some(&idx) = string_dedup.get(s) {
                    return idx;
                }
                let Ok(idx) = u32::try_from(strings_vec.len()) else {
                    return NO_STRING_IDX;
                };
                strings_vec.push(alloc_code_slice(s.as_bytes()));
                string_dedup.insert(s.to_owned(), idx);
                idx
            };

            let mut param_types: Vec<ParamTypeSummary> = Vec::new();
            let mut spec_texts: Vec<SpecTextEntry> = Vec::new();
            let mut functions: Vec<FuncTypeSummary> = Vec::with_capacity(self.funcs.len());

            for (_, pf) in self.funcs {
                let param_offset = param_types.len() as u32;
                param_types.extend_from_slice(&pf.params);
                let fun_name_idx = intern_str(&pf.fun_name);
                let spec_text_idx = if let Some((full, compact, args, ret)) = pf.spec_text {
                    let idx = spec_texts.len() as u32;
                    let arg_slices =
                        alloc_code_vec_with(args.len(), |i| alloc_code_slice(args[i].as_bytes()));
                    spec_texts.push(SpecTextEntry {
                        full_spec: alloc_code_slice(full.as_bytes()),
                        compact_sig: alloc_code_slice(compact.as_bytes()),
                        arg_types: arg_slices,
                        ret_type: alloc_code_slice(ret.as_bytes()),
                    });
                    idx
                } else {
                    NO_SPEC_TEXT
                };
                functions.push(FuncTypeSummary {
                    fun_atom: pf.fun_atom,
                    arity: pf.arity,
                    is_exported: pf.is_exported,
                    source: pf.source,
                    param_offset,
                    ret: pf.ret,
                    sig_fingerprint: pf.sig_fingerprint,
                    spec_text_idx,
                    fun_name_idx,
                });
            }
            // `BTreeMap<(u32, u8), _>` already yields sorted `(fun_atom, arity)` order!

            let struct_shapes = alloc_code_vec_with(self.struct_shapes.len(), |i| {
                let (name_atom, ref keys, root_lit_idx) = self.struct_shapes[i];
                StructShapeHint {
                    name_atom,
                    sorted_key_atoms: alloc_code_slice(keys),
                    root_lit_idx,
                }
            });

            let mut adt_field_types: Vec<ParamTypeSummary> = Vec::new();
            let mut adt_variants: Vec<AdtVariantHint> = Vec::with_capacity(self.adt_variants.len());
            for (type_name_atom, tag_atom, fields) in self.adt_variants {
                let field_offset = adt_field_types.len() as u32;
                let field_arity = u16::try_from(fields.len()).unwrap_or(u16::MAX);
                adt_field_types.extend_from_slice(&fields);
                adt_variants.push(AdtVariantHint {
                    type_name_atom,
                    tag_atom,
                    field_arity,
                    field_offset,
                });
            }

            let callbacks: Vec<CallbackEntry> = self
                .callbacks
                .into_iter()
                .map(
                    |(fun_atom, fname, arity, is_optional, ret_tags)| CallbackEntry {
                        fun_atom,
                        arity,
                        is_optional,
                        ret_tags,
                        fun_name_idx: intern_str(&fname),
                    },
                )
                .collect();

            let declared_behaviours = alloc_code_vec_with(self.declared_behaviours.len(), |i| {
                let (a, ref name) = self.declared_behaviours[i];
                (a, alloc_code_slice(name.as_bytes()))
            });
            let behaviour_exports: Vec<(u32, u32)> = if declared_behaviours.is_empty() {
                Vec::new()
            } else {
                self.behaviour_exports
                    .into_iter()
                    .map(|(n, ar)| (intern_str(&n), ar))
                    .collect()
            };
            let typed_imports =
                alloc_code_vec_with(self.typed_imports.len(), |i| self.typed_imports[i].clone());

            ModuleTypeTable {
                module_name: alloc_code_slice(self.module_name.as_bytes()),
                functions: alloc_code_slice(&functions),
                param_types: alloc_code_slice(&param_types),
                spec_texts: alloc_code_vec_with(spec_texts.len(), |i| spec_texts[i].clone()),
                struct_shapes,
                adt_variants: alloc_code_slice(&adt_variants),
                adt_field_types: alloc_code_slice(&adt_field_types),
                typed_imports,
                declared_behaviours,
                behaviour_exports: alloc_code_slice(&behaviour_exports),
                callbacks: alloc_code_slice(&callbacks),
                strings: alloc_code_vec_with(strings_vec.len(), |i| {
                    alloc_code_slice(&strings_vec[i])
                }),
            }
        }
    }

    // ============================================================================
    // 4-Language + `DrmT` Load-Time Distillation Entry Point
    // ============================================================================

    /// Decodes a `.beam` `"Dbgi"` chunk into [`DebugInfo`] while skipping `{function, ...}` clause ASTs
    /// (Erlang `erl_abstract_code`) and `:definitions` AST bodies (Elixir `:elixir_v1`) directly at the
    /// raw ETF byte level, so no `erly_etf::Term` tree for the discarded clause bodies is built.
    /// The only tracked caller is the lazy distiller, which keeps its eager table when this
    /// returns `None`, so a decline omits the lazy debug metadata (specs and callbacks
    /// distilled from it). Returns `None` on unfamiliar ETF tags or a malformed envelope;
    /// a compressed payload whose declared uncompressed size disagrees with the inflated
    /// bytes is declined as [`DebugInfo::Empty`].
    #[must_use]
    pub fn decode_slim_dbgi(raw: &[u8]) -> Option<DebugInfo> {
        use std::io::Read;

        if raw.is_empty() {
            return Some(DebugInfo::Empty);
        }
        if raw[0] != 131 {
            return None;
        }
        const MAX_DBGI_UNCOMPRESSED: usize = 32 * 1024 * 1024;
        let decompressed_buf: Vec<u8>;
        let body: &[u8] = if raw.get(1) == Some(&80) {
            if raw.len() < 6 {
                return Some(DebugInfo::Empty);
            }
            let uncomp_len = u32::from_be_bytes([raw[2], raw[3], raw[4], raw[5]]) as usize;
            if uncomp_len > MAX_DBGI_UNCOMPRESSED {
                return Some(DebugInfo::Empty);
            }
            let init_cap = uncomp_len.min(raw.len().saturating_mul(8)).min(1024 * 1024);
            let mut out = Vec::with_capacity(init_cap);
            let z = flate2::read::ZlibDecoder::new(&raw[6..]);
            if z.take((MAX_DBGI_UNCOMPRESSED + 1) as u64)
                .read_to_end(&mut out)
                .is_err()
                || out.len() != uncomp_len
            {
                return Some(DebugInfo::Empty);
            }
            decompressed_buf = out;
            &decompressed_buf
        } else {
            &raw[1..]
        };

        let has_contracts = contains_subslice(body, b"spec")
            || contains_subslice(body, b"callback")
            || contains_subslice(body, b"behaviour")
            || contains_subslice(body, b"behavior")
            || contains_subslice(body, b"struct")
            || contains_subslice(body, b"elixir_v1")
            || contains_subslice(body, b"dreamvm");
        if !has_contracts {
            return Some(DebugInfo::Empty);
        }

        let mut pos = 0usize;
        if etf_read_small_tuple_arity(body, &mut pos)? != 3 {
            return None;
        }
        if etf_read_atom_str(body, &mut pos)? != "debug_info_v1" {
            return None;
        }
        let backend = etf_read_atom_str(body, &mut pos)?;
        match backend {
            "erl_abstract_code" => {
                if etf_read_small_tuple_arity(body, &mut pos)? != 2 {
                    return None;
                }
                if *body.get(pos)? == 106 {
                    return Some(DebugInfo::Erlang {
                        abstract_code: Term::Nil,
                        compile_opts: Term::Nil,
                    });
                }
                if *body.get(pos)? != 108 || pos + 5 > body.len() {
                    return None;
                }
                let list_len = u32::from_be_bytes([
                    body[pos + 1],
                    body[pos + 2],
                    body[pos + 3],
                    body[pos + 4],
                ]) as usize;
                pos += 5;
                let mut slim_etf = Vec::with_capacity(4096);
                slim_etf.push(131);
                slim_etf.push(108);
                slim_etf.extend_from_slice(&0u32.to_be_bytes());
                let mut kept = 0u32;
                for _ in 0..list_len {
                    let elem_start = pos;
                    let mut peek = pos;
                    let is_attr = etf_read_tuple_arity(body, &mut peek).is_some_and(|ar| ar >= 1)
                        && etf_read_atom_str(body, &mut peek) == Some("attribute");
                    etf_skip_term(body, &mut pos)?;
                    if is_attr {
                        slim_etf.extend_from_slice(&body[elem_start..pos]);
                        kept = kept.checked_add(1)?;
                    }
                }
                // Skip list tail (expected `NIL_EXT = 106`).
                if *body.get(pos)? != 106 {
                    return None;
                }
                if kept == 0 {
                    return Some(DebugInfo::Erlang {
                        abstract_code: Term::Nil,
                        compile_opts: Term::Nil,
                    });
                }
                slim_etf[2..6].copy_from_slice(&kept.to_be_bytes());
                slim_etf.push(106);
                let abstract_code = erly_etf::decode_with_prefix(&slim_etf).ok()?;
                Some(DebugInfo::Erlang {
                    abstract_code,
                    compile_opts: Term::Nil,
                })
            }
            "elixir_erl" => {
                if etf_read_small_tuple_arity(body, &mut pos)? != 3 {
                    return None;
                }
                let ver_str = etf_read_atom_str(body, &mut pos)?;
                let version: Atom = ver_str.parse().ok()?;
                if *body.get(pos)? != 116 || pos + 5 > body.len() {
                    return None;
                }
                let map_len = u32::from_be_bytes([
                    body[pos + 1],
                    body[pos + 2],
                    body[pos + 3],
                    body[pos + 4],
                ]) as usize;
                pos += 5;
                let mut slim_meta = Vec::with_capacity(2048);
                slim_meta.push(131);
                slim_meta.push(116);
                slim_meta.extend_from_slice(&(map_len as u32).to_be_bytes());
                for _ in 0..map_len {
                    let k_start = pos;
                    let mut k_peek = pos;
                    let key_atom = etf_read_atom_str(body, &mut k_peek);
                    etf_skip_term(body, &mut pos)?;
                    let k_end = pos;
                    let v_start = pos;
                    etf_skip_term(body, &mut pos)?;
                    let v_end = pos;
                    slim_meta.extend_from_slice(&body[k_start..k_end]);
                    if matches!(key_atom, Some("definitions")) {
                        slim_meta.push(106); // `NIL_EXT`
                    } else {
                        slim_meta.extend_from_slice(&body[v_start..v_end]);
                    }
                }
                let specs_start = pos;
                etf_skip_term(body, &mut pos)?;
                let specs_end = pos;
                let mut slim_specs = Vec::with_capacity(1 + (specs_end - specs_start));
                slim_specs.push(131);
                slim_specs.extend_from_slice(&body[specs_start..specs_end]);
                let metadata = erly_etf::decode_with_prefix(&slim_meta).ok()?;
                let specs = erly_etf::decode_with_prefix(&slim_specs).ok()?;
                Some(DebugInfo::Elixir {
                    version,
                    metadata,
                    specs,
                })
            }
            _ => None,
        }
    }

    #[inline]
    fn etf_read_small_tuple_arity(buf: &[u8], pos: &mut usize) -> Option<usize> {
        if *buf.get(*pos)? != 104 {
            return None;
        }
        let ar = *buf.get(*pos + 1)? as usize;
        *pos += 2;
        Some(ar)
    }

    #[inline]
    fn etf_read_tuple_arity(buf: &[u8], pos: &mut usize) -> Option<usize> {
        match *buf.get(*pos)? {
            104 => {
                let ar = *buf.get(*pos + 1)? as usize;
                *pos += 2;
                Some(ar)
            }
            105 => {
                let s = buf.get(*pos + 1..*pos + 5)?;
                let ar = u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize;
                *pos += 5;
                Some(ar)
            }
            _ => None,
        }
    }

    /// Reads an ETF atom header into its name text. Both the Latin-1-tagged
    /// families (`ATOM_EXT`, `SMALL_ATOM_EXT`) and the UTF-8-tagged families
    /// (`ATOM_UTF8_EXT`, `SMALL_ATOM_UTF8_EXT`) are decoded as UTF-8, unlike
    /// `erly_etf`'s full decoder which distinguishes them; a non-ASCII
    /// Latin-1-tagged atom therefore decodes lossily here. Callers compare
    /// ASCII tokens only, which keeps this narrow use correct.
    #[inline]
    fn etf_read_atom_str<'a>(buf: &'a [u8], pos: &mut usize) -> Option<&'a str> {
        match *buf.get(*pos)? {
            119 | 115 => {
                let len = *buf.get(*pos + 1)? as usize;
                let s = buf.get(*pos + 2..*pos + 2 + len)?;
                *pos += 2 + len;
                core::str::from_utf8(s).ok()
            }
            118 | 100 => {
                let hdr = buf.get(*pos + 1..*pos + 3)?;
                let len = u16::from_be_bytes([hdr[0], hdr[1]]) as usize;
                let s = buf.get(*pos + 3..*pos + 3 + len)?;
                *pos += 3 + len;
                core::str::from_utf8(s).ok()
            }
            _ => None,
        }
    }

    fn etf_skip_term(buf: &[u8], pos: &mut usize) -> Option<()> {
        let mut todo: usize = 1;
        while todo > 0 {
            todo -= 1;
            let tag = *buf.get(*pos)?;
            *pos += 1;
            match tag {
                106 => {}
                97 => *pos = pos.checked_add(1)?,
                98 => *pos = pos.checked_add(4)?,
                70 => *pos = pos.checked_add(8)?,
                99 => *pos = pos.checked_add(31)?,
                119 | 115 => {
                    let n = *buf.get(*pos)? as usize;
                    *pos = pos.checked_add(1 + n)?;
                }
                118 | 100 | 107 => {
                    let h = buf.get(*pos..*pos + 2)?;
                    let n = u16::from_be_bytes([h[0], h[1]]) as usize;
                    *pos = pos.checked_add(2 + n)?;
                }
                109 => {
                    let h = buf.get(*pos..*pos + 4)?;
                    let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
                    *pos = pos.checked_add(4 + n)?;
                }
                77 => {
                    let h = buf.get(*pos..*pos + 4)?;
                    let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
                    *pos = pos.checked_add(5 + n)?;
                }
                110 => {
                    let n = *buf.get(*pos)? as usize;
                    *pos = pos.checked_add(2 + n)?;
                }
                111 => {
                    let h = buf.get(*pos..*pos + 4)?;
                    let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
                    *pos = pos.checked_add(5 + n)?;
                }
                104 => {
                    let ar = *buf.get(*pos)? as usize;
                    *pos += 1;
                    todo = todo.checked_add(ar)?;
                }
                105 => {
                    let h = buf.get(*pos..*pos + 4)?;
                    let ar = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
                    *pos += 4;
                    todo = todo.checked_add(ar)?;
                }
                108 => {
                    let h = buf.get(*pos..*pos + 4)?;
                    let len = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
                    *pos += 4;
                    todo = todo.checked_add(len)?.checked_add(1)?;
                }
                113 => {
                    todo = todo.checked_add(3)?;
                }
                116 => {
                    let h = buf.get(*pos..*pos + 4)?;
                    let pairs = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
                    *pos += 4;
                    todo = todo.checked_add(pairs.checked_mul(2)?)?;
                }
                _ => return None,
            }
            if *pos > buf.len() {
                return None;
            }
        }
        Some(())
    }

    #[inline]
    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack.len() >= needle.len()
            && haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// Extracts ONLY `defstruct` sorted field names from an Elixir `"Dbgi"` chunk (skipping both
    /// `:definitions` and `SpecsTerm` at the raw ETF byte level so `SPACE_LITERAL` struct key tuples
    /// are interned in `< 15 µs` without running `@spec` / `erly-types` BDD distillation at boot!).
    fn extract_elixir_struct_field_names_slim(raw: &[u8]) -> Option<Vec<String>> {
        use std::io::Read;

        if raw.len() < 2 || raw[0] != 131 {
            return None;
        }
        const MAX_DBGI_UNCOMPRESSED: usize = 32 * 1024 * 1024;
        let decompressed_buf: Vec<u8>;
        let body: &[u8] = if raw[1] == 80 {
            if raw.len() < 6 {
                return None;
            }
            let uncomp_len = u32::from_be_bytes([raw[2], raw[3], raw[4], raw[5]]) as usize;
            if uncomp_len > MAX_DBGI_UNCOMPRESSED {
                return None;
            }
            let init_cap = uncomp_len.min(raw.len().saturating_mul(8)).min(1024 * 1024);
            let mut out = Vec::with_capacity(init_cap);
            let z = flate2::read::ZlibDecoder::new(&raw[6..]);
            if z.take((MAX_DBGI_UNCOMPRESSED + 1) as u64)
                .read_to_end(&mut out)
                .is_err()
                || out.len() != uncomp_len
            {
                return None;
            }
            decompressed_buf = out;
            &decompressed_buf
        } else {
            &raw[1..]
        };
        let mut pos = 0usize;
        if etf_read_small_tuple_arity(body, &mut pos)? != 3 {
            return None;
        }
        if etf_read_atom_str(body, &mut pos)? != "debug_info_v1" {
            return None;
        }
        if etf_read_atom_str(body, &mut pos)? != "elixir_erl" {
            return None;
        }
        if etf_read_small_tuple_arity(body, &mut pos)? != 3 {
            return None;
        }
        let ver_str = etf_read_atom_str(body, &mut pos)?;
        if ver_str != "elixir_v1" {
            return None;
        }
        if *body.get(pos)? != 116 || pos + 5 > body.len() {
            return None;
        }
        let map_len =
            u32::from_be_bytes([body[pos + 1], body[pos + 2], body[pos + 3], body[pos + 4]])
                as usize;
        pos += 5;
        for _ in 0..map_len {
            let mut k_peek = pos;
            let key_atom = etf_read_atom_str(body, &mut k_peek);
            etf_skip_term(body, &mut pos)?;
            let v_start = pos;
            etf_skip_term(body, &mut pos)?;
            let v_end = pos;
            if matches!(key_atom, Some("struct")) {
                let mut raw_val = Vec::with_capacity(1 + (v_end - v_start));
                raw_val.push(131);
                raw_val.extend_from_slice(&body[v_start..v_end]);
                let decoded = erly_etf::decode_with_prefix(&raw_val).ok()?;
                let Term::List { elements, .. } = &decoded else {
                    return None;
                };
                let mut key_names = Vec::with_capacity(1 + elements.len());
                key_names.push("__struct__".to_owned());
                for entry in elements {
                    if let Term::Map(pairs) = entry {
                        for (k, v) in pairs {
                            if matches!(k, Term::Atom(ka) if ka.as_str() == "field")
                                && let Term::Atom(fa) = v
                            {
                                key_names.push(fa.as_str().to_owned());
                            }
                        }
                    }
                }
                key_names.sort();
                key_names.dedup();
                return Some(key_names);
            }
        }
        None
    }

    #[inline]
    fn fnv1a_synthetic_atom_id(s: &str) -> u32 {
        let mut h: u32 = 0x811c_9dc5;
        for &b in s.as_bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        0x8000_0000 | (h & 0x7FFF_FFFF)
    }

    /// Builds a [`LazyTypeTable`] at `.beam` load time:
    /// 1. Eagerly distills only the binary `"Type"` chunk, `"Attr"` behaviour/import attributes,
    ///    optional `"DrmT"` chunk, and (when `"__struct__"` is present in `AtU8`) Elixir `defstruct`
    ///    `SPACE_LITERAL` key tuples.
    /// 2. Defers Erlang `-spec` / Elixir `@spec` AST/BDD lowering until first dereference. The
    ///    eager Elixir struct route still decompresses `"Dbgi"` to read the `defstruct` field
    ///    names when `"__struct__"` is an atom of the module.
    #[allow(clippy::too_many_arguments)]
    pub fn build_lazy_beam_type_table(
        mod_atom: u32,
        mod_name: &str,
        atoms: &AtomTable,
        beam_atoms: &[Atom],
        raw_dbgi: Option<&[u8]>,
        attributes_etf: Option<&Term>,
        drmt_chunk: Option<&[u8]>,
        exports_raw: &[Export],
        disasm_functions: &[DisasmFunction],
        intern_struct_key_tuple: &mut dyn FnMut(&[u32]) -> Option<u32>,
    ) -> LazyTypeTable {
        let mut builder = TableBuilder::new(mod_name.to_owned());
        let export_set: HashSet<(u32, u8)> = exports_raw
            .iter()
            .filter_map(|e| {
                u8::try_from(e.arity)
                    .ok()
                    .map(|ar| (atoms.intern(e.name.as_str()), ar))
            })
            .collect();

        // 1. Source 1: OTP 29 `.beam` `"Type"` chunk (`0` extra parse).
        distill_otp_type_chunk(&mut builder, disasm_functions, &export_set, atoms);

        // 2. `"Attr"` chunk (`-behaviour` / `-dreamvm_spec_verified` / `-dreamvm_import_spec`).
        let mut module_spec_verified = false;
        if let Some(attrs) = attributes_etf {
            extract_attributes_chunk(
                &mut builder,
                mod_name,
                attrs,
                &|s| atoms.intern(s),
                &mut module_spec_verified,
            );
        }
        let has_explicit_import_specs = !builder.typed_imports.is_empty();

        // 3. If `"__struct__"` is in `AtU8`, pre-intern the `defstruct` key tuple into `SPACE_LITERAL`
        //    in `< 15 µs` without parsing `@spec`s!
        let mut extra_interned_atoms: Vec<(String, u32)> = Vec::new();
        if let Some(dbgi_bytes) = raw_dbgi
            && beam_atoms.iter().any(|a| a.as_str() == "__struct__")
            && let Some(key_names) = extract_elixir_struct_field_names_slim(dbgi_bytes)
        {
            let mut sorted_atoms: Vec<u32> = Vec::with_capacity(key_names.len());
            for s in &key_names {
                let aid = atoms.intern(s);
                sorted_atoms.push(aid);
                extra_interned_atoms.push((s.clone(), aid));
            }
            if let Some(shape_idx) =
                builder.upsert_struct_shape(mod_atom, sorted_atoms, intern_struct_key_tuple)
            {
                let mut ret_struct = ParamTypeSummary::from_tags(TypeTagBits::FLAT_MAP);
                ret_struct.source = TypeSourceFlags::ELIXIR_STRUCT | TypeSourceFlags::SPEC_VERIFIED;
                ret_struct.struct_shape_idx = shape_idx;
                for arity in [0u8, 1u8] {
                    let fn_atom = atoms.intern("__struct__");
                    if export_set.contains(&(fn_atom, arity)) {
                        let params = if arity == 1 {
                            vec![ParamTypeSummary::any()]
                        } else {
                            Vec::new()
                        };
                        builder.merge_func(PendingFunc {
                            fun_atom: fn_atom,
                            fun_name: "__struct__".to_owned(),
                            arity,
                            is_exported: true,
                            source: TypeSourceFlags::ELIXIR_STRUCT | TypeSourceFlags::SPEC_VERIFIED,
                            params,
                            ret: ret_struct,
                            sig_fingerprint: UNTYPED_SIG_FINGERPRINT,
                            spec_text: None,
                        });
                    }
                }
            }
        }

        // 4. Optional ancillary `"DrmT"` (`DreamType`) `.beam` IFF chunk.
        if let Some(drmt_bytes) = drmt_chunk {
            distill_drmt_chunk(
                &mut builder,
                mod_name,
                drmt_bytes,
                &export_set,
                atoms,
                intern_struct_key_tuple,
            );
        }

        let has_declared_behaviours = !builder.declared_behaviours.is_empty();
        if has_declared_behaviours {
            builder.behaviour_exports = exports_raw
                .iter()
                .map(|e| (e.name.as_str().to_owned(), e.arity))
                .collect();
        }
        let base_table = builder.finish();

        let Some(dbgi_bytes) = raw_dbgi.filter(|b| !b.is_empty()) else {
            return LazyTypeTable {
                module_spec_verified: Some(module_spec_verified),
                ..LazyTypeTable::ready(base_table)
            };
        };

        let mut atom_pairs: Vec<(&[u8], u32)> = beam_atoms
            .iter()
            .map(|a| (a.as_str().as_bytes(), atoms.intern(a.as_str())))
            .chain(
                extra_interned_atoms
                    .iter()
                    .map(|(s, id)| (s.as_bytes(), *id)),
            )
            .collect();
        atom_pairs.sort_unstable_by_key(|&(b, _)| b);
        atom_pairs.dedup_by_key(|p| p.0);
        let sorted_mod_atoms = alloc_code_vec_with(atom_pairs.len(), |i| {
            (alloc_code_slice(atom_pairs[i].0), atom_pairs[i].1)
        });
        let exports_meta = alloc_code_vec_with(exports_raw.len(), |i| {
            (
                alloc_code_slice(exports_raw[i].name.as_str().as_bytes()),
                exports_raw[i].arity,
            )
        });
        let module_name = alloc_code_slice(mod_name.as_bytes());
        let seed = LazyDbgiSeed {
            mod_atom,
            raw_dbgi: alloc_code_slice(dbgi_bytes),
            sorted_mod_atoms,
            exports_meta,
        };
        LazyTypeTable {
            module_name,
            has_declared_behaviours,
            has_explicit_import_specs,
            module_spec_verified: Some(module_spec_verified),
            eager_base: base_table,
            cell: std::sync::OnceLock::new(),
            seed: std::sync::Mutex::new(Some(Box::new_in(seed, OriginAlloc::new()))),
        }
    }

    pub(super) fn distill_from_lazy_seed(
        seed: LazyDbgiSeed,
        base_table: &ModuleTypeTable,
        module_spec_verified: bool,
        live_atoms: Option<&AtomTable>,
    ) -> ModuleTypeTable {
        let Some(dbgi) = decode_slim_dbgi(&seed.raw_dbgi) else {
            return base_table.clone();
        };
        if matches!(dbgi, DebugInfo::Empty | DebugInfo::Encrypted { .. }) {
            return base_table.clone();
        }
        let resolve_atom = |s: &str| -> u32 {
            if let Some(at) = live_atoms {
                return at.intern(s);
            }
            if let Ok(idx) = seed
                .sorted_mod_atoms
                .binary_search_by_key(&s.as_bytes(), |(b, _)| b.as_ref())
            {
                return seed.sorted_mod_atoms[idx].1;
            }
            if let Some(fid) = dreamvm_core_word::FrozenAtomBase::bootstrap().lookup(s) {
                return fid;
            }
            fnv1a_synthetic_atom_id(s)
        };
        let mut builder = TableBuilder::from_existing(base_table);
        let mod_name = builder.module_name.clone();
        let mut exports_raw_rebuilt: Vec<Export> = Vec::with_capacity(seed.exports_meta.len());
        let mut export_set: HashSet<(u32, u8)> = HashSet::with_capacity(seed.exports_meta.len());
        for (name_bytes, arity) in &seed.exports_meta {
            if let Ok(name_str) = core::str::from_utf8(name_bytes) {
                if let Ok(ar_u8) = u8::try_from(*arity) {
                    export_set.insert((resolve_atom(name_str), ar_u8));
                }
                if let Ok(sym) = name_str.parse::<Atom>() {
                    exports_raw_rebuilt.push(Export {
                        name: sym,
                        arity: *arity,
                        label: 0,
                    });
                }
            }
        }
        let mut no_lit_intern = |_: &[u32]| -> Option<u32> { None };
        match &dbgi {
            DebugInfo::Erlang { abstract_code, .. } => {
                distill_erlang_dbgi(
                    &mut builder,
                    &mod_name,
                    abstract_code,
                    &exports_raw_rebuilt,
                    &export_set,
                    &resolve_atom,
                    module_spec_verified,
                    &mut no_lit_intern,
                );
            }
            DebugInfo::Elixir {
                version,
                metadata,
                specs,
            } => {
                distill_elixir_dbgi(
                    &mut builder,
                    seed.mod_atom,
                    &mod_name,
                    version,
                    metadata,
                    specs,
                    &export_set,
                    &resolve_atom,
                    module_spec_verified,
                    &mut no_lit_intern,
                );
            }
            _ => {}
        }
        if !builder.declared_behaviours.is_empty() && builder.behaviour_exports.is_empty() {
            builder.behaviour_exports = exports_raw_rebuilt
                .iter()
                .map(|e| (e.name.as_str().to_owned(), e.arity))
                .collect();
        }
        builder.finish()
    }

    /// Promotes `"Type"`-chunk `TypedReg` annotations into approximate entry facts: an
    /// entry-block scan with a scoped destination-write inventory (`move`, `get_hd`, ...)
    /// stops tracking a parameter after its first recognized write or call. Untyped
    /// parameters stay approximate; this summary alone is not the JIT's native-check
    /// policy — the JIT entry builder classifies summaries itself and keeps its
    /// open-world guard after spec verification.
    fn distill_otp_type_chunk(
        builder: &mut TableBuilder,
        disasm_functions: &[DisasmFunction],
        export_set: &HashSet<(u32, u8)>,
        atoms: &AtomTable,
    ) {
        for func in disasm_functions {
            let Ok(arity) = u8::try_from(func.arity) else {
                continue;
            };
            if arity == 0 {
                continue;
            }
            let arity_usize = usize::from(arity);
            let mut param_summaries = vec![ParamTypeSummary::any(); arity_usize];
            let mut param_overwritten = vec![false; arity_usize];
            let mut saw_any_type = false;
            let mut past_entry_label = false;

            for insn in &func.instructions {
                if insn.op.name == "label" {
                    if let Some(Operand::U(lbl)) = insn.args.first()
                        && *lbl == u64::from(func.entry)
                    {
                        past_entry_label = true;
                        continue;
                    }
                    if past_entry_label {
                        break;
                    }
                    continue;
                }
                if !past_entry_label {
                    continue;
                }
                for arg in &insn.args {
                    if let Operand::TypedReg { reg, typ, .. } = arg
                        && let Operand::XReg(x_idx) = reg.as_ref()
                    {
                        let xi = *x_idx as usize;
                        if xi < arity_usize && !param_overwritten[xi] {
                            let sum = summarize_beam_type(typ);
                            if sum.tags.is_known() {
                                param_summaries[xi] = param_summaries[xi].refine_with(sum);
                                saw_any_type = true;
                            }
                        }
                    }
                }
                // Stop tracking a parameter once an instruction writes to it or executes a call.
                if matches!(
                    insn.op.name,
                    "call"
                        | "call_only"
                        | "call_last"
                        | "call_ext"
                        | "call_ext_only"
                        | "call_ext_last"
                        | "call_fun"
                        | "call_fun2"
                        | "apply"
                        | "apply_last"
                        | "return"
                ) {
                    break;
                }
                if let Some(dst_idx) = written_x_of_disasm_insn(insn)
                    && dst_idx < arity_usize
                {
                    param_overwritten[dst_idx] = true;
                }
            }

            if saw_any_type {
                let fun_atom = atoms.intern(func.name.as_str());
                builder.merge_func(PendingFunc {
                    fun_atom,
                    fun_name: func.name.as_str().to_owned(),
                    arity,
                    is_exported: export_set.contains(&(fun_atom, arity)),
                    source: TypeSourceFlags::OTP_TYPE_CHUNK,
                    params: param_summaries,
                    ret: ParamTypeSummary::any(),
                    sig_fingerprint: UNTYPED_SIG_FINGERPRINT,
                    spec_text: None,
                });
            }
        }
    }

    fn written_x_of_disasm_insn(insn: &erly_beam::disasm::Instruction) -> Option<usize> {
        let reg_x = |op: Option<&Operand>| -> Option<usize> {
            match op? {
                Operand::XReg(i) => Some(*i as usize),
                Operand::TypedReg { reg, .. } => match reg.as_ref() {
                    Operand::XReg(i) => Some(*i as usize),
                    _ => None,
                },
                _ => None,
            }
        };
        match insn.op.name {
            "move" | "get_hd" | "get_tl" | "put_list" | "put_tuple2" | "fstore" => {
                reg_x(insn.args.last())
            }
            "get_tuple_element" => reg_x(insn.args.get(2)),
            "gc_bif1" | "gc_bif2" | "gc_bif3" | "bif0" | "bif1" | "bif2" => reg_x(insn.args.last()),
            _ => None,
        }
    }

    fn summarize_beam_type(typ: &BeamType) -> ParamTypeSummary {
        let mut tags = TypeTagBits::NONE;
        for kind in &typ.kinds {
            tags |= match kind {
                BeamTypeKind::Integer => TypeTagBits::INTEGER,
                BeamTypeKind::Float => TypeTagBits::FINITE_FLOAT,
                BeamTypeKind::Atom => TypeTagBits::ATOM,
                BeamTypeKind::Cons => TypeTagBits::CONS,
                BeamTypeKind::Nil => TypeTagBits::NIL,
                BeamTypeKind::Tuple => TypeTagBits::ANY_TUPLE,
                BeamTypeKind::Map => TypeTagBits::ANY_MAP,
                BeamTypeKind::Bitstring => {
                    if typ
                        .bitstring_unit
                        .is_some_and(|u| u >= 8 && u.is_multiple_of(8))
                    {
                        TypeTagBits::BINARY
                    } else {
                        TypeTagBits::ANY_BITSTRING
                    }
                }
                BeamTypeKind::Pid => TypeTagBits::PID,
                BeamTypeKind::Port | BeamTypeKind::Reference => TypeTagBits::PORT_OR_REF,
                BeamTypeKind::Fun => TypeTagBits::FUN,
                _ => TypeTagBits::ANY,
            };
        }
        let mut bounds = IntBounds::UNBOUNDED;
        if tags == TypeTagBits::INTEGER
            && let Some(r) = typ.numeric_range
        {
            let mut flags = 0u8;
            let mut low = 0i64;
            let mut high = 0i64;
            if let BeamTypeBound::Value(lo) = r.low {
                flags |= IntBounds::HAS_LOW;
                low = lo;
            }
            if let BeamTypeBound::Value(hi) = r.high {
                flags |= IntBounds::HAS_HIGH;
                high = hi;
            }
            bounds = IntBounds { flags, low, high };
            if bounds.fits_i61() {
                tags = TypeTagBits::SMALL_I61;
            }
        }
        ParamTypeSummary {
            tags: if tags == TypeTagBits::NONE {
                TypeTagBits::ANY
            } else {
                tags
            },
            source: TypeSourceFlags::OTP_TYPE_CHUNK,
            exact_tuple_arity: false,
            min_tuple_arity: 0,
            struct_shape_idx: NO_STRUCT_SHAPE,
            adt_tag_atom: NO_ADT_TAG,
            bounds,
        }
    }

    fn extract_attributes_chunk(
        builder: &mut TableBuilder,
        caller_mod_name: &str,
        attrs: &Term,
        intern_atom: &dyn Fn(&str) -> u32,
        spec_verified: &mut bool,
    ) {
        let Term::List { elements, .. } = attrs else {
            return;
        };
        for item in elements {
            let Term::Tuple(pair) = item else {
                continue;
            };
            if pair.len() != 2 {
                continue;
            }
            let Term::Atom(key) = &pair[0] else {
                continue;
            };
            match key.as_str() {
                "behaviour" | "behavior" => {
                    collect_behaviour_atoms(builder, &pair[1], intern_atom);
                }
                "dreamvm_spec_verified" => {
                    if is_truthy_attr(&pair[1]) {
                        *spec_verified = true;
                    }
                }
                "dreamvm_import_spec" => {
                    collect_import_spec_attr(builder, caller_mod_name, &pair[1], intern_atom);
                }
                _ => {}
            }
        }
    }

    fn collect_behaviour_atoms(
        builder: &mut TableBuilder,
        val: &Term,
        intern_atom: &dyn Fn(&str) -> u32,
    ) {
        match val {
            Term::Atom(b) => {
                let aid = intern_atom(b.as_str());
                builder.add_declared_behaviour(aid, b.as_str().to_owned());
            }
            Term::List { elements, .. } => {
                for el in elements {
                    collect_behaviour_atoms(builder, el, intern_atom);
                }
            }
            _ => {}
        }
    }

    fn is_truthy_attr(val: &Term) -> bool {
        match val {
            Term::Atom(a) => a.as_str() == "true",
            Term::List { elements, .. } => elements.iter().any(is_truthy_attr),
            _ => false,
        }
    }

    fn collect_import_spec_attr(
        builder: &mut TableBuilder,
        caller_mod_name: &str,
        val: &Term,
        intern_atom: &dyn Fn(&str) -> u32,
    ) {
        match val {
            Term::Tuple(elems) if elems.len() == 4 => {
                let (Term::Atom(m), Term::Atom(f), ar_opt, sig_opt) = (
                    &elems[0],
                    &elems[1],
                    term_to_u8(&elems[2]),
                    term_to_utf8(&elems[3]),
                ) else {
                    return;
                };
                let (Some(arity), Some(sig_str)) = (ar_opt, sig_opt) else {
                    return;
                };
                let fp = hash_canonical_sig_bytes(b"explicit-sig:", sig_str.as_bytes());
                builder.typed_imports.push(TypedImportContract {
                    mod_atom: intern_atom(m.as_str()),
                    fun_atom: intern_atom(f.as_str()),
                    arity,
                    caller_fun_atom: intern_atom(caller_mod_name),
                    caller_arity: 0,
                    sig_fingerprint: fp,
                    mod_name: alloc_code_slice(m.as_str().as_bytes()),
                    fun_name: alloc_code_slice(f.as_str().as_bytes()),
                    caller_fun_name: alloc_code_slice(b"*"),
                    expected_sig: alloc_code_slice(sig_str.as_bytes()),
                });
            }
            Term::List { elements, .. } => {
                for el in elements {
                    collect_import_spec_attr(builder, caller_mod_name, el, intern_atom);
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn distill_erlang_dbgi(
        builder: &mut TableBuilder,
        mod_name: &str,
        abstract_code: &Term,
        exports_raw: &[Export],
        export_set: &HashSet<(u32, u8)>,
        intern_atom: &dyn Fn(&str) -> u32,
        module_spec_verified: bool,
        intern_struct_key_tuple: &mut dyn FnMut(&[u32]) -> Option<u32>,
    ) {
        let Term::List { elements, .. } = abstract_code else {
            return;
        };
        // Filter out `{function, ...}` clause ASTs (~98% of `Dbgi` size!) and parse each `{attribute, ...}`
        // form individually via `erly_syntax::erl_ast::parse_form` (normalizing 0-arg `{type, Anno, nonempty_list, []}`
        // to `nonempty_list(any())`) so one unfamiliar attribute never aborts module spec distillation!
        let mut parsed_forms: Vec<Form> = Vec::new();
        let mut parsed_mod_atom: Option<Atom> = None;
        for form in elements {
            if let Term::Tuple(t) = form
                && matches!(t.first(), Some(Term::Atom(tag)) if tag.as_str() == "attribute")
            {
                let norm = normalize_erl_attr_term(form);
                if let Ok(pf) = erly_syntax::erl_ast::parse_form(norm) {
                    if let Form::Module { name, .. } = &pf
                        && parsed_mod_atom.is_none()
                    {
                        parsed_mod_atom = Some(name.clone());
                    }
                    parsed_forms.push(pf);
                }
            }
        }
        let Some(mod_atom_sym) = parsed_mod_atom.or_else(|| mod_name.parse::<Atom>().ok()) else {
            return;
        };
        if parsed_forms.is_empty() {
            return;
        }
        let mut ast_mod = erly_syntax::erl_ast::Module {
            name: mod_atom_sym,
            forms: parsed_forms,
        };
        // Ensure `-export` reflects `.beam` `ExpT` completeness for `erly_syntax::behaviours`.
        if !exports_raw.is_empty() {
            let entries: Vec<AstFunRef> = exports_raw
                .iter()
                .filter_map(|e| {
                    e.name.as_str().parse::<Atom>().ok().map(|name| AstFunRef {
                        name,
                        arity: e.arity,
                    })
                })
                .collect();
            ast_mod.forms.push(Form::Export {
                entries,
                anno: Anno::new(1),
            });
        }

        for decl in erly_syntax::behaviours::discover_behaviours(&ast_mod) {
            let aid = intern_atom(decl.name.as_str());
            builder.add_declared_behaviour(aid, decl.name.as_str().to_owned());
        }
        let cb_surface = erly_syntax::behaviours::extract_callback_surface(&ast_mod);
        let opt_set: HashSet<(&str, u32)> = cb_surface
            .optional
            .iter()
            .map(|f| (f.name.as_str(), f.arity))
            .collect();
        for cb in &cb_surface.callbacks {
            if let Ok(ar_u8) = u8::try_from(cb.arity) {
                let fa = intern_atom(cb.name.as_str());
                let is_opt = opt_set.contains(&(cb.name.as_str(), cb.arity));
                builder.upsert_callback(
                    fa,
                    cb.name.as_str().to_owned(),
                    ar_u8,
                    is_opt,
                    TypeTagBits::ANY,
                );
            }
        }

        let mod_ref = ModuleRef::Erlang(ast_mod.name.clone());
        let Ok(spec_db) = erly_syntax::spec::from_forms(mod_ref.clone(), ast_mod.forms) else {
            return;
        };
        if spec_db.specs.is_empty() && spec_db.callbacks.is_empty() {
            return;
        }

        let mut src_flags = TypeSourceFlags::ERLANG_SPEC;
        if module_spec_verified {
            src_flags |= TypeSourceFlags::SPEC_VERIFIED;
        }
        distill_spec_db(
            builder,
            mod_name,
            &mod_ref,
            &spec_db,
            export_set,
            intern_atom,
            src_flags,
            false,
            intern_struct_key_tuple,
        );
    }

    fn normalize_erl_attr_term(term: &Term) -> Term {
        match term {
            Term::Tuple(elems) => {
                if elems.len() == 4
                    && matches!(&elems[0], Term::Atom(a) if a.as_str() == "type")
                    && matches!(&elems[2], Term::Atom(a) if a.as_str() == "nonempty_list")
                    && matches!(&elems[3], Term::Nil)
                    && let Ok(any_atom) = "any".parse::<Atom>()
                {
                    let anno = elems[1].clone();
                    let any_ty = Term::Tuple(vec![
                        elems[0].clone(),
                        anno,
                        Term::Atom(any_atom),
                        Term::Nil,
                    ]);
                    return Term::Tuple(vec![
                        elems[0].clone(),
                        elems[1].clone(),
                        elems[2].clone(),
                        Term::List {
                            elements: vec![any_ty],
                            tail: Box::new(Term::Nil),
                        },
                    ]);
                }
                Term::Tuple(elems.iter().map(normalize_erl_attr_term).collect())
            }
            Term::List { elements, tail } => Term::List {
                elements: elements.iter().map(normalize_erl_attr_term).collect(),
                tail: Box::new(normalize_erl_attr_term(tail)),
            },
            Term::Map(pairs) => Term::Map(
                pairs
                    .iter()
                    .map(|(k, v)| (normalize_erl_attr_term(k), normalize_erl_attr_term(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn distill_elixir_dbgi(
        builder: &mut TableBuilder,
        mod_atom: u32,
        mod_name: &str,
        version: &Atom,
        metadata: &Term,
        specs: &Term,
        export_set: &HashSet<(u32, u8)>,
        intern_atom: &dyn Fn(&str) -> u32,
        mut module_spec_verified: bool,
        intern_struct_key_tuple: &mut dyn FnMut(&[u32]) -> Option<u32>,
    ) {
        // Strip `:definitions` AST bodies (`Term::Nil`) before `erly_syntax::elixir_dbgi::parse_module`
        // so the parser never sees the per-function clause ASTs, whose size dominates real
        // Elixir `Dbgi` metadata. The remaining rows (`struct_def`, `attributes`, `specs`,
        // `types`, `callbacks`) decode exactly as they would with definitions present,
        // and feed the same `defstruct` shape upsert as the eager scan.
        let slim_metadata = match metadata {
            Term::Map(pairs) => {
                let stripped: Vec<(Term, Term)> = pairs
                    .iter()
                    .map(|(k, v)| {
                        if matches!(k, Term::Atom(a) if a.as_str() == "definitions") {
                            (k.clone(), Term::Nil)
                        } else {
                            (k.clone(), v.clone())
                        }
                    })
                    .collect();
                Term::Map(stripped)
            }
            other => other.clone(),
        };
        let Ok(dbgi) =
            erly_syntax::elixir_dbgi::parse_module(slim_metadata, specs.clone(), version.clone())
        else {
            return;
        };

        for attr in &dbgi.attributes {
            match attr.name.as_str() {
                "behaviour" | "behavior" => {
                    collect_behaviour_atoms(builder, &attr.value, intern_atom);
                }
                "dreamvm_spec_verified" => {
                    if is_truthy_attr(&attr.value) {
                        module_spec_verified = true;
                    }
                }
                "dreamvm_import_spec" => {
                    collect_import_spec_attr(builder, mod_name, &attr.value, intern_atom);
                }
                _ => {}
            }
        }

        // Extract closed `%Struct{}` `ALL_ATOM_KEYS` key tuple shape from `defstruct`!
        if let Some(struct_def) = &dbgi.struct_def {
            let mut key_names: Vec<String> = Vec::with_capacity(1 + struct_def.fields.len());
            key_names.push("__struct__".to_owned());
            for f in &struct_def.fields {
                key_names.push(f.name.as_str().to_owned());
            }
            key_names.sort();
            key_names.dedup();
            let sorted_atoms: Vec<u32> = key_names.iter().map(|s| intern_atom(s)).collect();
            if let Some(shape_idx) =
                builder.upsert_struct_shape(mod_atom, sorted_atoms, intern_struct_key_tuple)
            {
                let mut ret_struct = ParamTypeSummary::from_tags(TypeTagBits::FLAT_MAP);
                ret_struct.source = TypeSourceFlags::ELIXIR_STRUCT | TypeSourceFlags::SPEC_VERIFIED;
                ret_struct.struct_shape_idx = shape_idx;
                for arity in [0u8, 1u8] {
                    let fn_atom = intern_atom("__struct__");
                    if export_set.contains(&(fn_atom, arity)) {
                        let params = if arity == 1 {
                            vec![ParamTypeSummary::any()]
                        } else {
                            Vec::new()
                        };
                        builder.merge_func(PendingFunc {
                            fun_atom: fn_atom,
                            fun_name: "__struct__".to_owned(),
                            arity,
                            is_exported: true,
                            source: TypeSourceFlags::ELIXIR_STRUCT | TypeSourceFlags::SPEC_VERIFIED,
                            params,
                            ret: ret_struct,
                            sig_fingerprint: UNTYPED_SIG_FINGERPRINT,
                            spec_text: None,
                        });
                    }
                }
            }
        }

        for cb in &dbgi.callbacks {
            if let Ok(ar_u8) = u8::try_from(cb.arity) {
                let fa = intern_atom(cb.name.as_str());
                builder.upsert_callback(
                    fa,
                    cb.name.as_str().to_owned(),
                    ar_u8,
                    cb.is_optional,
                    TypeTagBits::ANY,
                );
            }
        }

        if dbgi.specs.is_empty() && dbgi.callbacks.is_empty() {
            return;
        }
        let Ok(spec_db) = erly_syntax::elixir_spec::parse(&dbgi) else {
            return;
        };
        let mut src_flags = TypeSourceFlags::ELIXIR_SPEC;
        if module_spec_verified {
            src_flags |= TypeSourceFlags::SPEC_VERIFIED;
        }
        let mod_ref = spec_db.module.clone();
        distill_spec_db(
            builder,
            mod_name,
            &mod_ref,
            &spec_db,
            export_set,
            intern_atom,
            src_flags,
            true,
            intern_struct_key_tuple,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn distill_spec_db(
        builder: &mut TableBuilder,
        mod_name: &str,
        enclosing_mod: &ModuleRef,
        spec_db: &SpecDb,
        export_set: &HashSet<(u32, u8)>,
        intern_atom: &dyn Fn(&str) -> u32,
        src_flags: TypeSourceFlags,
        is_elixir: bool,
        intern_struct_key_tuple: &mut dyn FnMut(&[u32]) -> Option<u32>,
    ) {
        let ctx = TypeCtx::new();
        let lowered = lower_spec_db(&ctx, spec_db);

        for (fref, lspec) in &lowered.specs {
            if lspec.clauses.is_empty() {
                continue;
            }
            let arity_u8 = fref.arity();
            let arity_usize = usize::from(arity_u8);
            let fp = fingerprint_lowered_spec(&ctx, lspec);
            let (compact_sig, arg_strs, ret_str) =
                render_spec_strings(spec_db.specs.get(fref), &ctx, lspec, arity_usize);

            if fref.module() != enclosing_mod {
                // Remote `-spec Mod:Fun(...) -> ...` records an explicit `TypedImportContract`!
                let Ok(rem_mod_atom) = fref.module().to_atom() else {
                    continue;
                };
                let rem_mod_str = rem_mod_atom.as_str();
                builder.typed_imports.push(TypedImportContract {
                    mod_atom: intern_atom(rem_mod_str),
                    fun_atom: intern_atom(fref.name().as_str()),
                    arity: arity_u8,
                    caller_fun_atom: intern_atom(mod_name),
                    caller_arity: 0,
                    sig_fingerprint: fp,
                    mod_name: alloc_code_slice(rem_mod_str.as_bytes()),
                    fun_name: alloc_code_slice(fref.name().as_str().as_bytes()),
                    caller_fun_name: alloc_code_slice(b"*"),
                    expected_sig: alloc_code_slice(compact_sig.as_bytes()),
                });
                continue;
            }

            let mut joined_params = vec![
                ParamTypeSummary {
                    tags: TypeTagBits::NONE,
                    ..ParamTypeSummary::any()
                };
                arity_usize
            ];
            let mut joined_ret = ParamTypeSummary {
                tags: TypeTagBits::NONE,
                ..ParamTypeSummary::any()
            };

            for clause in &lspec.clauses {
                for (i, &arg_ty) in clause.args.iter().enumerate().take(arity_usize) {
                    let s = summarize_erly_type(
                        &ctx,
                        arg_ty,
                        src_flags,
                        builder,
                        intern_atom,
                        intern_struct_key_tuple,
                        0,
                    );
                    joined_params[i] = joined_params[i].union(s);
                }
                let r = summarize_erly_type(
                    &ctx,
                    clause.ret,
                    src_flags,
                    builder,
                    intern_atom,
                    intern_struct_key_tuple,
                    0,
                );
                joined_ret = joined_ret.union(r);
            }
            for p in &mut joined_params {
                if p.tags == TypeTagBits::NONE {
                    *p = ParamTypeSummary::any();
                }
            }
            if joined_ret.tags == TypeTagBits::NONE {
                joined_ret = ParamTypeSummary::any();
            }

            let full_spec = if !is_elixir && let Some(raw_spec) = spec_db.specs.get(fref) {
                erly_syntax::spec::print_spec(raw_spec).trim().to_owned()
            } else if is_elixir {
                format!(
                    "@spec {}{} :: {}",
                    fref.name().as_str(),
                    format_paren_args(&arg_strs),
                    ret_str
                )
            } else {
                format!(
                    "-spec {}{} -> {}.",
                    fref.name().as_str(),
                    format_paren_args(&arg_strs),
                    ret_str
                )
            };

            let fun_atom = intern_atom(fref.name().as_str());
            builder.merge_func(PendingFunc {
                fun_atom,
                fun_name: fref.name().as_str().to_owned(),
                arity: arity_u8,
                is_exported: export_set.contains(&(fun_atom, arity_u8)),
                source: src_flags,
                params: joined_params,
                ret: joined_ret,
                sig_fingerprint: fp,
                spec_text: Some((full_spec, compact_sig, arg_strs, ret_str)),
            });
        }

        for (fref, lcb) in &lowered.callbacks {
            if lcb.clauses.is_empty() {
                continue;
            }
            let mut ret_union = ParamTypeSummary {
                tags: TypeTagBits::NONE,
                ..ParamTypeSummary::any()
            };
            for cl in &lcb.clauses {
                let r = summarize_erly_type(
                    &ctx,
                    cl.ret,
                    src_flags,
                    builder,
                    intern_atom,
                    intern_struct_key_tuple,
                    0,
                );
                ret_union = ret_union.union(r);
            }
            if ret_union.tags != TypeTagBits::NONE {
                let fa = intern_atom(fref.name().as_str());
                let is_opt = spec_db.optional_callbacks.contains(fref);
                builder.upsert_callback(
                    fa,
                    fref.name().as_str().to_owned(),
                    fref.arity(),
                    is_opt,
                    ret_union.tags,
                );
            }
        }
    }

    fn format_paren_args(args: &[String]) -> String {
        format!("({})", args.join(", "))
    }

    /// Renders the bounded per-argument and return preview strings. Only the first four
    /// raw spec clauses participate; a spec with more clauses appends `" | ..."` to each
    /// preview so the text never claims to be the complete alternative set.
    fn render_spec_strings(
        raw_spec: Option<&erly_syntax::spec::Spec>,
        ctx: &TypeCtx,
        lspec: &LoweredSpec,
        arity: usize,
    ) -> (String, Vec<String>, String) {
        if let Some(spec) = raw_spec
            && let Some(first) = spec.clauses.first()
            && first.args.len() == arity
        {
            let omitted = spec.clauses.len() > 4;
            let mut arg_strs = Vec::with_capacity(arity);
            for i in 0..arity {
                let mut parts: Vec<String> = Vec::with_capacity(spec.clauses.len().min(4));
                for cl in spec.clauses.iter().take(4) {
                    if let Some(a) = cl.args.get(i) {
                        let s = erly_syntax::spec::print_type_expr(a);
                        if !parts.contains(&s) {
                            parts.push(s);
                        }
                    }
                }
                arg_strs.push(if omitted {
                    format!("{} | ...", parts.join(" | "))
                } else {
                    parts.join(" | ")
                });
            }
            let mut ret_parts: Vec<String> = Vec::with_capacity(spec.clauses.len().min(4));
            for cl in spec.clauses.iter().take(4) {
                let s = erly_syntax::spec::print_type_expr(&cl.result);
                if !ret_parts.contains(&s) {
                    ret_parts.push(s);
                }
            }
            let ret_str = if omitted {
                format!("{} | ...", ret_parts.join(" | "))
            } else {
                ret_parts.join(" | ")
            };
            let compact = format!("({}) -> {}", arg_strs.join(", "), ret_str);
            return (compact, arg_strs, ret_str);
        }
        let mut arg_unions: Vec<ErlyType> = (0..arity).map(|_| ctx.none()).collect();
        let mut ret_union = ctx.none();
        for cl in &lspec.clauses {
            for (i, &aty) in cl.args.iter().enumerate().take(arity) {
                arg_unions[i] = erly_types::sup(ctx, arg_unions[i], aty);
            }
            ret_union = erly_types::sup(ctx, ret_union, cl.ret);
        }
        let arg_strs: Vec<String> = arg_unions
            .iter()
            .map(|&t| erly_types::render(ctx, t))
            .collect();
        let ret_str = erly_types::render(ctx, ret_union);
        let compact = format!("({}) -> {}", arg_strs.join(", "), ret_str);
        (compact, arg_strs, ret_str)
    }

    /// Coarse semantic class of a BDD type the exact summary vocabulary cannot
    /// express (key supertype checks first, then `ANY`). The returned `tags`
    /// may be broader than the type itself; `src_flags` stays the provenance
    /// record of which channel supplied the type and makes no precision claim.
    fn classify_bdd_supertype(
        ctx: &TypeCtx,
        ty: ErlyType,
        src_flags: TypeSourceFlags,
    ) -> ParamTypeSummary {
        let tags = if erly_types::is_subtype(ctx, ty, ctx.integer()) {
            TypeTagBits::INTEGER
        } else if erly_types::is_subtype(ctx, ty, ctx.float()) {
            TypeTagBits::FINITE_FLOAT
        } else if erly_types::is_subtype(ctx, ty, ctx.boolean()) {
            TypeTagBits::BOOLEAN
        } else if erly_types::is_subtype(ctx, ty, ctx.atom_any()) {
            TypeTagBits::ATOM
        } else if erly_types::is_subtype(ctx, ty, ctx.binary()) {
            TypeTagBits::BINARY
        } else if erly_types::is_subtype(ctx, ty, ctx.bitstring_any()) {
            TypeTagBits::ANY_BITSTRING
        } else if erly_types::is_subtype(ctx, ty, ctx.nonempty_list(ctx.any())) {
            TypeTagBits::CONS
        } else if erly_types::is_subtype(ctx, ty, ctx.proper_list(ctx.any())) {
            TypeTagBits::LIST
        } else if erly_types::is_subtype(ctx, ty, ctx.tuple_any()) {
            TypeTagBits::ANY_TUPLE
        } else if erly_types::is_subtype(ctx, ty, ctx.map_any()) {
            TypeTagBits::ANY_MAP
        } else {
            TypeTagBits::ANY
        };
        ParamTypeSummary {
            tags,
            source: src_flags,
            ..ParamTypeSummary::any()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn summarize_erly_type(
        ctx: &TypeCtx,
        ty: ErlyType,
        src_flags: TypeSourceFlags,
        builder: &mut TableBuilder,
        intern_atom: &dyn Fn(&str) -> u32,
        intern_struct_key_tuple: &mut dyn FnMut(&[u32]) -> Option<u32>,
        depth: u32,
    ) -> ParamTypeSummary {
        if ty == ctx.any() {
            let mut a = ParamTypeSummary::any();
            a.source = src_flags;
            return a;
        }
        if ty == ctx.none() {
            return ParamTypeSummary {
                tags: TypeTagBits::NONE,
                source: src_flags,
                ..ParamTypeSummary::any()
            };
        }
        if depth > 4 {
            return classify_bdd_supertype(ctx, ty, src_flags);
        }
        match ctx.kind(ty) {
            TypeKind::Any => {
                let mut a = ParamTypeSummary::any();
                a.source = src_flags;
                a
            }
            TypeKind::None => ParamTypeSummary {
                tags: TypeTagBits::NONE,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            TypeKind::Negation(_) | TypeKind::Intersection(_) => {
                // Check key positive supertypes via `erly_types::is_subtype` so `nonempty_list(T)`
                // (`ProperList(T) & ~[]`) and `nonempty_binary()` (`binary() & ~<<>>`) keep exact tags!
                classify_bdd_supertype(ctx, ty, src_flags)
            }
            TypeKind::Union(members) => {
                if members.len() > 8 {
                    return classify_bdd_supertype(ctx, ty, src_flags);
                }
                let mut acc = ParamTypeSummary {
                    tags: TypeTagBits::NONE,
                    source: src_flags,
                    ..ParamTypeSummary::any()
                };
                for m in members {
                    let ms = summarize_erly_type(
                        ctx,
                        m,
                        src_flags,
                        builder,
                        intern_atom,
                        intern_struct_key_tuple,
                        depth + 1,
                    );
                    acc = acc.union(ms);
                }
                if acc.tags == TypeTagBits::NONE {
                    acc.tags = TypeTagBits::ANY;
                }
                acc
            }
            TypeKind::Atom(ak) => summarize_atom_kind(
                ctx,
                &ak,
                src_flags,
                builder,
                intern_atom,
                intern_struct_key_tuple,
                depth,
            ),
        }
    }

    fn summarize_atom_kind(
        ctx: &TypeCtx,
        ak: &AtomKind,
        src_flags: TypeSourceFlags,
        builder: &mut TableBuilder,
        intern_atom: &dyn Fn(&str) -> u32,
        intern_struct_key_tuple: &mut dyn FnMut(&[u32]) -> Option<u32>,
        depth: u32,
    ) -> ParamTypeSummary {
        match ak {
            AtomKind::AtomLit(a) => {
                let is_bool = a.as_str() == "true" || a.as_str() == "false";
                let aid = intern_atom(a.as_str());
                ParamTypeSummary {
                    tags: if is_bool {
                        TypeTagBits::BOOLEAN
                    } else {
                        TypeTagBits::ATOM
                    },
                    source: src_flags,
                    exact_tuple_arity: false,
                    min_tuple_arity: 0,
                    struct_shape_idx: NO_STRUCT_SHAPE,
                    adt_tag_atom: aid,
                    bounds: IntBounds::UNBOUNDED,
                }
            }
            AtomKind::AtomAny => ParamTypeSummary {
                tags: TypeTagBits::ATOM | TypeTagBits::BOOLEAN,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::IntRange(r) => {
                let mut flags = 0u8;
                let mut low = 0i64;
                let mut high = 0i64;
                if let IntBound::Value(lo) = r.low
                    && let Ok(lo64) = i64::try_from(lo)
                {
                    flags |= IntBounds::HAS_LOW;
                    low = lo64;
                }
                if let IntBound::Value(hi) = r.high
                    && let Ok(hi64) = i64::try_from(hi)
                {
                    flags |= IntBounds::HAS_HIGH;
                    high = hi64;
                }
                let bounds = IntBounds { flags, low, high };
                let tags = if bounds.fits_i61() {
                    TypeTagBits::SMALL_I61
                } else {
                    TypeTagBits::INTEGER
                };
                ParamTypeSummary {
                    tags,
                    source: src_flags,
                    exact_tuple_arity: false,
                    min_tuple_arity: 0,
                    struct_shape_idx: NO_STRUCT_SHAPE,
                    adt_tag_atom: NO_ADT_TAG,
                    bounds,
                }
            }
            AtomKind::Float | AtomKind::FloatLit(_) => ParamTypeSummary {
                tags: TypeTagBits::FINITE_FLOAT,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::Bitstring { unit, base } => ParamTypeSummary {
                // Byte classification requires the base prefix and every
                // permitted increment to stay byte-sized: `<<_:16>>` (fixed,
                // unit 0) and `<<_:16, _:_*8>>` are binaries, while
                // `<<_:2, _:_*8>>` and `bitstring()` are not.
                tags: if base.is_multiple_of(8) && unit.is_multiple_of(8) {
                    TypeTagBits::BINARY
                } else {
                    TypeTagBits::ANY_BITSTRING
                },
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::Tuple(elems) => {
                if elems.is_empty() {
                    return ParamTypeSummary {
                        tags: TypeTagBits::EMPTY_TUPLE,
                        source: src_flags,
                        exact_tuple_arity: true,
                        min_tuple_arity: 0,
                        struct_shape_idx: NO_STRUCT_SHAPE,
                        adt_tag_atom: NO_ADT_TAG,
                        bounds: IntBounds::UNBOUNDED,
                    };
                }
                let ar = u16::try_from(elems.len()).unwrap_or(u16::MAX);
                let tag_atom = match ctx.kind(elems[0]) {
                    TypeKind::Atom(AtomKind::AtomLit(a)) => intern_atom(a.as_str()),
                    _ => NO_ADT_TAG,
                };
                ParamTypeSummary {
                    tags: TypeTagBits::TUPLE,
                    source: src_flags,
                    exact_tuple_arity: true,
                    min_tuple_arity: ar,
                    struct_shape_idx: NO_STRUCT_SHAPE,
                    adt_tag_atom: tag_atom,
                    bounds: IntBounds::UNBOUNDED,
                }
            }
            AtomKind::TupleAny => ParamTypeSummary {
                tags: TypeTagBits::ANY_TUPLE,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::EmptyList => ParamTypeSummary {
                tags: TypeTagBits::NIL,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::Cons(_, _) => ParamTypeSummary {
                tags: TypeTagBits::CONS,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::ProperList(_) => ParamTypeSummary {
                tags: TypeTagBits::LIST,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::ImproperList(_) => ParamTypeSummary {
                tags: TypeTagBits::LIST,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::Map(shape) => {
                // Closed atom-keyed map / Elixir `%Struct{}` (`<= 32` keys, no optional/rest keys)
                // is guaranteed to be `HDR_FLATMAP` with known sorted atom keys!
                if shape.optional.is_empty()
                    && shape.rest.is_none()
                    && !shape.required.is_empty()
                    && shape.required.len() <= 32
                {
                    let mut key_names: Vec<String> = Vec::with_capacity(shape.required.len());
                    let mut struct_name_atom: u32 = 0;
                    let mut all_atom_lits = true;
                    for (k_ty, v_ty) in &shape.required {
                        match ctx.kind(*k_ty) {
                            TypeKind::Atom(AtomKind::AtomLit(ka)) => {
                                if ka.as_str() == "__struct__"
                                    && let TypeKind::Atom(AtomKind::AtomLit(va)) = ctx.kind(*v_ty)
                                {
                                    struct_name_atom = intern_atom(va.as_str());
                                }
                                key_names.push(ka.as_str().to_owned());
                            }
                            _ => {
                                all_atom_lits = false;
                                break;
                            }
                        }
                    }
                    if all_atom_lits {
                        key_names.sort();
                        key_names.dedup();
                        let sorted_atoms: Vec<u32> =
                            key_names.iter().map(|s| intern_atom(s)).collect();
                        let shape_idx = builder
                            .upsert_struct_shape(
                                struct_name_atom,
                                sorted_atoms,
                                intern_struct_key_tuple,
                            )
                            .unwrap_or(NO_STRUCT_SHAPE);
                        return ParamTypeSummary {
                            tags: TypeTagBits::FLAT_MAP,
                            source: src_flags,
                            exact_tuple_arity: false,
                            min_tuple_arity: 0,
                            struct_shape_idx: shape_idx,
                            adt_tag_atom: NO_ADT_TAG,
                            bounds: IntBounds::UNBOUNDED,
                        };
                    }
                }
                ParamTypeSummary {
                    tags: TypeTagBits::ANY_MAP,
                    source: src_flags,
                    ..ParamTypeSummary::any()
                }
            }
            AtomKind::Function(_, _) | AtomKind::FunctionAny | AtomKind::FunctionAnyArity(_) => {
                ParamTypeSummary {
                    tags: TypeTagBits::FUN,
                    source: src_flags,
                    ..ParamTypeSummary::any()
                }
            }
            AtomKind::Pid => ParamTypeSummary {
                tags: TypeTagBits::PID,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::Port | AtomKind::Reference => ParamTypeSummary {
                tags: TypeTagBits::PORT_OR_REF,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
            AtomKind::UserType(tref, args) => {
                if let Some(body) = ctx.resolve_user_type_body(tref, args.len()) {
                    let instantiated = if args.is_empty() {
                        body
                    } else {
                        let subst: HashMap<ParamId, ErlyType> = args
                            .iter()
                            .enumerate()
                            .map(|(i, &t)| (ParamId(i as u32), t))
                            .collect();
                        erly_types::substitute_params(ctx, body, &subst)
                    };
                    return summarize_erly_type(
                        ctx,
                        instantiated,
                        src_flags,
                        builder,
                        intern_atom,
                        intern_struct_key_tuple,
                        depth + 1,
                    );
                }
                ParamTypeSummary {
                    tags: TypeTagBits::ANY,
                    source: src_flags,
                    ..ParamTypeSummary::any()
                }
            }
            AtomKind::Param(_) | AtomKind::Opaque(_, _) => ParamTypeSummary {
                tags: TypeTagBits::ANY,
                source: src_flags,
                ..ParamTypeSummary::any()
            },
        }
    }

    // ============================================================================
    // Canonical 64-Bit Structural Signature Fingerprinting (Cross-Language)
    // ============================================================================

    fn hash_canonical_sig_bytes(prefix: &[u8], payload: &[u8]) -> u64 {
        let mut h = Sha256::new();
        h.update(b"DREAM_SIG_V1:");
        h.update(prefix);
        h.update(payload);
        let digest = h.finalize();
        let fp = u64::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]);
        if fp == UNTYPED_SIG_FINGERPRINT { 1 } else { fp }
    }

    fn fingerprint_lowered_spec(ctx: &TypeCtx, spec: &LoweredSpec) -> u64 {
        let mut buf = Vec::with_capacity(128);
        buf.push(spec.clauses.len().min(255) as u8);
        for clause in &spec.clauses {
            write_canonical_clause(ctx, clause, &mut buf);
        }
        hash_canonical_sig_bytes(b"fn:", &buf)
    }

    fn write_canonical_clause(ctx: &TypeCtx, clause: &LoweredClause, out: &mut Vec<u8>) {
        let mut param_map: HashMap<ParamId, u32> = HashMap::new();
        let mut budget: u32 = 256;
        out.push(clause.args.len().min(255) as u8);
        for &arg in &clause.args {
            write_canonical_erly_type(ctx, arg, &mut param_map, &mut budget, out, 0);
        }
        out.push(b'>');
        write_canonical_erly_type(ctx, clause.ret, &mut param_map, &mut budget, out, 0);
    }

    fn write_canonical_erly_type(
        ctx: &TypeCtx,
        ty: ErlyType,
        param_map: &mut HashMap<ParamId, u32>,
        budget: &mut u32,
        out: &mut Vec<u8>,
        depth: u32,
    ) {
        if *budget == 0 || depth > 6 {
            out.push(b'*');
            return;
        }
        *budget -= 1;
        if ty == ctx.any() {
            out.push(b'*');
            return;
        }
        if ty == ctx.none() {
            out.push(b'!');
            return;
        }
        match ctx.kind(ty) {
            TypeKind::Any => out.push(b'*'),
            TypeKind::None => out.push(b'!'),
            TypeKind::Negation(inner) => {
                out.push(b'~');
                write_canonical_erly_type(ctx, inner, param_map, budget, out, depth + 1);
            }
            TypeKind::Union(members) => {
                if members.len() > 12 {
                    out.push(b'|');
                    out.push(0xFF);
                    let s = classify_bdd_supertype(ctx, ty, TypeSourceFlags::NONE);
                    out.extend_from_slice(&s.tags.0.to_le_bytes());
                    return;
                }
                let mut parts: Vec<Vec<u8>> = members
                    .into_iter()
                    .map(|m| {
                        let mut sub = Vec::new();
                        let mut sub_map = param_map.clone();
                        write_canonical_erly_type(
                            ctx,
                            m,
                            &mut sub_map,
                            budget,
                            &mut sub,
                            depth + 1,
                        );
                        sub
                    })
                    .collect();
                parts.sort();
                parts.dedup();
                if parts.len() == 1 {
                    out.extend_from_slice(&parts[0]);
                } else {
                    out.push(b'|');
                    out.push(parts.len().min(255) as u8);
                    for p in parts {
                        out.extend_from_slice(&p);
                    }
                }
            }
            TypeKind::Intersection(members) => {
                if members.len() > 12 {
                    out.push(b'&');
                    out.push(0xFF);
                    let s = classify_bdd_supertype(ctx, ty, TypeSourceFlags::NONE);
                    out.extend_from_slice(&s.tags.0.to_le_bytes());
                    return;
                }
                let mut parts: Vec<Vec<u8>> = members
                    .into_iter()
                    .map(|m| {
                        let mut sub = Vec::new();
                        let mut sub_map = param_map.clone();
                        write_canonical_erly_type(
                            ctx,
                            m,
                            &mut sub_map,
                            budget,
                            &mut sub,
                            depth + 1,
                        );
                        sub
                    })
                    .collect();
                parts.sort();
                parts.dedup();
                out.push(b'&');
                out.push(parts.len().min(255) as u8);
                for p in parts {
                    out.extend_from_slice(&p);
                }
            }
            TypeKind::Atom(ak) => match ak {
                AtomKind::AtomLit(a) => {
                    out.push(b'a');
                    let b = a.as_str().as_bytes();
                    out.extend_from_slice(&(b.len() as u16).to_le_bytes());
                    out.extend_from_slice(b);
                }
                AtomKind::AtomAny => out.extend_from_slice(b"A"),
                AtomKind::IntRange(r) => {
                    if r.low == IntBound::NegInf && r.high == IntBound::PosInf {
                        out.push(b'I');
                    } else {
                        out.push(b'i');
                        write_int_bound(r.low, out);
                        write_int_bound(r.high, out);
                    }
                }
                AtomKind::Float | AtomKind::FloatLit(_) => out.push(b'F'),
                AtomKind::Bitstring { unit, base } => {
                    if unit == 8 && base == 0 {
                        out.push(b'B');
                    } else {
                        out.push(b'b');
                        out.extend_from_slice(&unit.to_le_bytes());
                        out.extend_from_slice(&base.to_le_bytes());
                    }
                }
                AtomKind::Tuple(elems) => {
                    out.push(b't');
                    out.extend_from_slice(&(elems.len() as u16).to_le_bytes());
                    for e in elems {
                        write_canonical_erly_type(ctx, e, param_map, budget, out, depth + 1);
                    }
                }
                AtomKind::TupleAny => out.push(b'T'),
                AtomKind::EmptyList => out.push(b'0'),
                AtomKind::Cons(h, t) => {
                    out.push(b'c');
                    write_canonical_erly_type(ctx, h, param_map, budget, out, depth + 1);
                    write_canonical_erly_type(ctx, t, param_map, budget, out, depth + 1);
                }
                AtomKind::ProperList(el) => {
                    out.push(b'L');
                    write_canonical_erly_type(ctx, el, param_map, budget, out, depth + 1);
                }
                AtomKind::ImproperList(imp) => {
                    out.push(b'J');
                    write_canonical_erly_type(ctx, imp.head(), param_map, budget, out, depth + 1);
                    write_canonical_erly_type(ctx, imp.term(), param_map, budget, out, depth + 1);
                }
                AtomKind::Map(shape) => {
                    out.push(b'M');
                    out.extend_from_slice(&(shape.required.len() as u16).to_le_bytes());
                    for (k, v) in shape.required {
                        write_canonical_erly_type(ctx, k, param_map, budget, out, depth + 1);
                        write_canonical_erly_type(ctx, v, param_map, budget, out, depth + 1);
                    }
                    out.extend_from_slice(&(shape.optional.len() as u16).to_le_bytes());
                    for (k, v) in shape.optional {
                        write_canonical_erly_type(ctx, k, param_map, budget, out, depth + 1);
                        write_canonical_erly_type(ctx, v, param_map, budget, out, depth + 1);
                    }
                    match shape.rest {
                        Some((rk, rv)) => {
                            out.push(1);
                            write_canonical_erly_type(ctx, rk, param_map, budget, out, depth + 1);
                            write_canonical_erly_type(ctx, rv, param_map, budget, out, depth + 1);
                        }
                        None => out.push(0),
                    }
                }
                AtomKind::Function(args, ret) => {
                    out.push(b'f');
                    out.push(args.len().min(255) as u8);
                    for a in args {
                        write_canonical_erly_type(ctx, a, param_map, budget, out, depth + 1);
                    }
                    write_canonical_erly_type(ctx, ret, param_map, budget, out, depth + 1);
                }
                AtomKind::FunctionAny => out.extend_from_slice(b"FA"),
                AtomKind::FunctionAnyArity(ret) => {
                    out.extend_from_slice(b"FR");
                    write_canonical_erly_type(ctx, ret, param_map, budget, out, depth + 1);
                }
                AtomKind::Pid => out.push(b'P'),
                AtomKind::Port => out.push(b'O'),
                AtomKind::Reference => out.push(b'R'),
                AtomKind::Param(pid) => {
                    let next_idx = param_map.len() as u32;
                    let idx = *param_map.entry(pid).or_insert(next_idx);
                    out.push(b'V');
                    out.extend_from_slice(&idx.to_le_bytes());
                }
                AtomKind::UserType(tref, args) => {
                    if let Some(body) = ctx.resolve_user_type_body(&tref, args.len()) {
                        let instantiated = if args.is_empty() {
                            body
                        } else {
                            let subst: HashMap<ParamId, ErlyType> = args
                                .iter()
                                .enumerate()
                                .map(|(i, &t)| (ParamId(i as u32), t))
                                .collect();
                            erly_types::substitute_params(ctx, body, &subst)
                        };
                        write_canonical_erly_type(
                            ctx,
                            instantiated,
                            param_map,
                            budget,
                            out,
                            depth + 1,
                        );
                    } else {
                        out.push(b'U');
                        let m_atom = tref.module().to_atom().ok();
                        let m = m_atom.as_ref().map_or(&b""[..], |a| a.as_str().as_bytes());
                        let n = tref.name().as_str().as_bytes();
                        out.extend_from_slice(&(m.len() as u16).to_le_bytes());
                        out.extend_from_slice(m);
                        out.extend_from_slice(&(n.len() as u16).to_le_bytes());
                        out.extend_from_slice(n);
                        out.push(args.len().min(255) as u8);
                        for &a in args.as_slice() {
                            write_canonical_erly_type(ctx, a, param_map, budget, out, depth + 1);
                        }
                    }
                }
                AtomKind::Opaque(tref, args) => {
                    out.push(b'Q');
                    let m_atom = tref.module().to_atom().ok();
                    let m = m_atom.as_ref().map_or(&b""[..], |a| a.as_str().as_bytes());
                    let n = tref.name().as_str().as_bytes();
                    out.extend_from_slice(&(m.len() as u16).to_le_bytes());
                    out.extend_from_slice(m);
                    out.extend_from_slice(&(n.len() as u16).to_le_bytes());
                    out.extend_from_slice(n);
                    out.push(args.len().min(255) as u8);
                    for &a in args.as_slice() {
                        write_canonical_erly_type(ctx, a, param_map, budget, out, depth + 1);
                    }
                }
            },
        }
    }

    fn write_int_bound(b: IntBound, out: &mut Vec<u8>) {
        match b {
            IntBound::NegInf => out.push(0),
            IntBound::PosInf => out.push(2),
            IntBound::Value(v) => {
                out.push(1);
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }

    // ============================================================================
    // Source 4a: Gleam `1.19.2` `.cache` (`erly-gleam-cache` `ModuleInterface`)
    // ============================================================================

    pub(super) fn apply_gleam_interface(
        builder: &mut TableBuilder,
        iface: &ModuleInterface,
        dep_interfaces: &[&ModuleInterface],
        exports_map: &HashMap<(u32, u8), u32>,
        atoms: &AtomTable,
    ) {
        let beam_mod = gleam_module_to_beam_name(&iface.name);
        if builder.module_name.is_empty() {
            builder.module_name = beam_mod.clone();
        }

        // 1. Custom-type variant arities (`types_value_constructors`).
        for (type_name, ctors) in &iface.types_value_constructors {
            let type_atom = atoms.intern(&gleam_constructor_to_erlang_atom(type_name));
            for variant in &ctors.variants {
                let tag_str = gleam_constructor_to_erlang_atom(&variant.name);
                let tag_atom = atoms.intern(&tag_str);
                let field_types: Vec<ParamTypeSummary> = variant
                    .parameters
                    .iter()
                    .map(|p| summarize_gleam_type(&p.type_, iface, atoms, 0))
                    .collect();
                if !builder
                    .adt_variants
                    .iter()
                    .any(|(ta, va, _)| *ta == type_atom && *va == tag_atom)
                {
                    builder
                        .adt_variants
                        .push((type_atom, tag_atom, field_types));
                }
            }
        }

        // 2. Module functions (`values` with `ValueConstructorVariant::ModuleFn`).
        for (val_name, vc) in &iface.values {
            let ValueConstructorVariant::ModuleFn { arity, .. } = &vc.variant else {
                continue;
            };
            let Ok(arity_u8) = u8::try_from(*arity) else {
                continue;
            };
            let Some((args_g, ret_g)) = unwrap_gleam_fn_type(&vc.type_) else {
                continue;
            };
            if args_g.len() != usize::from(arity_u8) {
                continue;
            }
            let params: Vec<ParamTypeSummary> = args_g
                .iter()
                .map(|t| summarize_gleam_type(t, iface, atoms, 0))
                .collect();
            let ret = summarize_gleam_type(ret_g, iface, atoms, 0);
            let fp = fingerprint_gleam_fn(args_g, ret_g);
            let arg_strs: Vec<String> = args_g.iter().map(|t| render_gleam_type(t, 0)).collect();
            let ret_str = render_gleam_type(ret_g, 0);
            let compact_sig = format!("({}) -> {ret_str}", arg_strs.join(", "));
            // A type synopsis, not source text: Gleam export publicity is derived
            // separately from the BEAM export table and the sidecar below, so the
            // text deliberately carries no visibility marker.
            let full_spec = format!("fn {val_name}({}) -> {ret_str}", arg_strs.join(", "));
            let fun_atom = atoms.intern(val_name);
            let is_exported = exports_map.contains_key(&(fun_atom, arity_u8))
                || matches!(
                    vc.publicity,
                    erly_syntax::gleam_cache::types::Publicity::Public
                );

            builder.merge_func(PendingFunc {
                fun_atom,
                fun_name: val_name.clone(),
                arity: arity_u8,
                is_exported,
                source: TypeSourceFlags::GLEAM_CACHE,
                params,
                ret,
                sig_fingerprint: fp,
                spec_text: Some((full_spec, compact_sig, arg_strs, ret_str)),
            });
        }

        // 3. Cross-module `references.value_references` resolved against `dep_interfaces`!
        if !dep_interfaces.is_empty() {
            let dep_by_name: HashMap<&str, &ModuleInterface> = dep_interfaces
                .iter()
                .map(|d| (d.name.as_str(), *d))
                .collect();
            for (ref_mod, ref_val) in iface.references.value_references.keys() {
                if ref_mod == &iface.name {
                    continue;
                }
                let Some(&dep) = dep_by_name.get(ref_mod.as_str()) else {
                    continue;
                };
                let Some(vc) = dep.values.get(ref_val) else {
                    continue;
                };
                let ValueConstructorVariant::ModuleFn { arity, .. } = &vc.variant else {
                    continue;
                };
                let Ok(arity_u8) = u8::try_from(*arity) else {
                    continue;
                };
                let Some((args_g, ret_g)) = unwrap_gleam_fn_type(&vc.type_) else {
                    continue;
                };
                // Same arity symmetry the local function path checks: a
                // descriptor whose advertised arity disagrees with its type's
                // argument count is not imported.
                if args_g.len() != usize::from(arity_u8) {
                    continue;
                }
                let fp = fingerprint_gleam_fn(args_g, ret_g);
                let arg_strs: Vec<String> =
                    args_g.iter().map(|t| render_gleam_type(t, 0)).collect();
                let ret_str = render_gleam_type(ret_g, 0);
                let expected_sig = format!("({}) -> {ret_str}", arg_strs.join(", "));
                let dep_beam = gleam_module_to_beam_name(ref_mod);
                builder.typed_imports.push(TypedImportContract {
                    mod_atom: atoms.intern(&dep_beam),
                    fun_atom: atoms.intern(ref_val),
                    arity: arity_u8,
                    caller_fun_atom: atoms.intern(&beam_mod),
                    caller_arity: 0,
                    sig_fingerprint: fp,
                    mod_name: alloc_code_slice(dep_beam.as_bytes()),
                    fun_name: alloc_code_slice(ref_val.as_bytes()),
                    caller_fun_name: alloc_code_slice(b"*"),
                    expected_sig: alloc_code_slice(expected_sig.as_bytes()),
                });
            }
        }
    }

    /// Resolution cap for `Var::Link` chains in Gleam sidecar types, shared by
    /// summary, fingerprint, and rendering walks. Real compiler output resolves
    /// links within a handful of steps; the cap only bounds a pathological
    /// sidecar so no consumer can recurse without limit.
    const GLEAM_LINK_DEPTH_CAP: u32 = 64;

    fn unwrap_gleam_type(t: &GleamType) -> &GleamType {
        unwrap_gleam_type_bounded(t, GLEAM_LINK_DEPTH_CAP)
    }

    fn unwrap_gleam_type_bounded(t: &GleamType, depth: u32) -> &GleamType {
        if depth == 0 {
            return t;
        }
        match t {
            GleamType::Var { type_ } => match type_.as_ref() {
                GleamTypeVar::Link { type_: inner } => unwrap_gleam_type_bounded(inner, depth - 1),
                _ => t,
            },
            _ => t,
        }
    }

    fn unwrap_gleam_fn_type(t: &GleamType) -> Option<(&[GleamType], &GleamType)> {
        match unwrap_gleam_type(t) {
            GleamType::Fn { arguments, return_ } => Some((arguments, return_)),
            _ => None,
        }
    }

    fn summarize_gleam_type(
        raw: &GleamType,
        iface: &ModuleInterface,
        atoms: &AtomTable,
        depth: u32,
    ) -> ParamTypeSummary {
        let src = TypeSourceFlags::GLEAM_CACHE;
        if depth > 10 {
            let mut a = ParamTypeSummary::any();
            a.source = src;
            return a;
        }
        match unwrap_gleam_type(raw) {
            GleamType::Named {
                module,
                name,
                inferred_variant,
                ..
            } => {
                if module == "gleam" {
                    match name.as_str() {
                        "Int" => {
                            return ParamTypeSummary {
                                tags: TypeTagBits::INTEGER,
                                source: src,
                                ..ParamTypeSummary::any()
                            };
                        }
                        "Float" => {
                            return ParamTypeSummary {
                                tags: TypeTagBits::FINITE_FLOAT,
                                source: src,
                                ..ParamTypeSummary::any()
                            };
                        }
                        "Bool" => {
                            return ParamTypeSummary {
                                tags: TypeTagBits::BOOLEAN,
                                source: src,
                                ..ParamTypeSummary::any()
                            };
                        }
                        "String" => {
                            return ParamTypeSummary {
                                tags: TypeTagBits::BINARY,
                                source: src,
                                ..ParamTypeSummary::any()
                            };
                        }
                        "BitArray" => {
                            return ParamTypeSummary {
                                tags: TypeTagBits::ANY_BITSTRING,
                                source: src,
                                ..ParamTypeSummary::any()
                            };
                        }
                        "Nil" => {
                            return ParamTypeSummary {
                                tags: TypeTagBits::ATOM,
                                source: src,
                                adt_tag_atom: atoms.intern("nil"),
                                ..ParamTypeSummary::any()
                            };
                        }
                        "List" => {
                            return ParamTypeSummary {
                                tags: TypeTagBits::LIST,
                                source: src,
                                ..ParamTypeSummary::any()
                            };
                        }
                        "Result" => {
                            // Gleam `Result(Ok, Err)` is `{ok, Ok} | {error, Err}`: always a 2-tuple!
                            return ParamTypeSummary {
                                tags: TypeTagBits::TUPLE,
                                source: src,
                                exact_tuple_arity: true,
                                min_tuple_arity: 2,
                                struct_shape_idx: NO_STRUCT_SHAPE,
                                adt_tag_atom: NO_ADT_TAG,
                                bounds: IntBounds::UNBOUNDED,
                            };
                        }
                        _ => {}
                    }
                }
                // Local custom type: inspect `types_value_constructors`!
                if module == &iface.name
                    && let Some(ctors) = iface.types_value_constructors.get(name)
                    && !ctors.variants.is_empty()
                {
                    let variants_slice: &[erly_syntax::gleam_cache::types::TypeValueConstructor] =
                        if let Some(vidx) = inferred_variant
                            && let Some(single) = ctors.variants.get(*vidx as usize)
                        {
                            core::slice::from_ref(single)
                        } else {
                            &ctors.variants
                        };
                    let mut union = ParamTypeSummary {
                        tags: TypeTagBits::NONE,
                        source: src,
                        ..ParamTypeSummary::any()
                    };
                    for v in variants_slice {
                        let tag_atom = atoms.intern(&gleam_constructor_to_erlang_atom(&v.name));
                        let vs = if v.parameters.is_empty() {
                            ParamTypeSummary {
                                tags: TypeTagBits::ATOM,
                                source: src,
                                adt_tag_atom: tag_atom,
                                ..ParamTypeSummary::any()
                            }
                        } else {
                            let tup_ar = u16::try_from(v.parameters.len() + 1).unwrap_or(u16::MAX);
                            ParamTypeSummary {
                                tags: TypeTagBits::TUPLE,
                                source: src,
                                exact_tuple_arity: true,
                                min_tuple_arity: tup_ar,
                                struct_shape_idx: NO_STRUCT_SHAPE,
                                adt_tag_atom: tag_atom,
                                bounds: IntBounds::UNBOUNDED,
                            }
                        };
                        union = union.union(vs);
                    }
                    if union.tags != TypeTagBits::NONE {
                        return union;
                    }
                }
                ParamTypeSummary {
                    tags: TypeTagBits::ANY,
                    source: src,
                    ..ParamTypeSummary::any()
                }
            }
            GleamType::Tuple { elements } => {
                if elements.is_empty() {
                    ParamTypeSummary {
                        tags: TypeTagBits::EMPTY_TUPLE,
                        source: src,
                        exact_tuple_arity: true,
                        min_tuple_arity: 0,
                        ..ParamTypeSummary::any()
                    }
                } else {
                    ParamTypeSummary {
                        tags: TypeTagBits::TUPLE,
                        source: src,
                        exact_tuple_arity: true,
                        min_tuple_arity: u16::try_from(elements.len()).unwrap_or(u16::MAX),
                        ..ParamTypeSummary::any()
                    }
                }
            }
            GleamType::Fn { .. } => ParamTypeSummary {
                tags: TypeTagBits::FUN,
                source: src,
                ..ParamTypeSummary::any()
            },
            GleamType::Var { .. } => ParamTypeSummary {
                tags: TypeTagBits::ANY,
                source: src,
                ..ParamTypeSummary::any()
            },
        }
    }

    fn fingerprint_gleam_fn(args: &[GleamType], ret: &GleamType) -> u64 {
        // Emit the EXACT same canonical byte tags as `fingerprint_lowered_spec` (`1` clause, `args`,
        // `'>'`, `ret`) so Gleam `fn(Int, Float) -> Float` and Erlang `-spec(integer(), float()) -> float()`
        // produce identical 64-bit structural fingerprints!
        let mut buf = Vec::with_capacity(64);
        buf.push(1u8); // 1 clause
        buf.push(args.len().min(255) as u8);
        let mut var_map: HashMap<u64, u32> = HashMap::new();
        for a in args {
            write_canonical_gleam_type(a, &mut var_map, &mut buf, 0);
        }
        buf.push(b'>');
        write_canonical_gleam_type(ret, &mut var_map, &mut buf, 0);
        hash_canonical_sig_bytes(b"fn:", &buf)
    }

    fn write_canonical_gleam_type(
        raw: &GleamType,
        var_map: &mut HashMap<u64, u32>,
        out: &mut Vec<u8>,
        depth: u32,
    ) {
        if depth > 10 {
            out.push(b'*');
            return;
        }
        match unwrap_gleam_type(raw) {
            GleamType::Named {
                module,
                name,
                arguments,
                ..
            } => {
                if module == "gleam" {
                    match name.as_str() {
                        "Int" => {
                            out.push(b'I');
                            return;
                        }
                        "Float" => {
                            out.push(b'F');
                            return;
                        }
                        "String" => {
                            out.push(b'B');
                            return;
                        }
                        "BitArray" => {
                            out.push(b'b');
                            out.extend_from_slice(&1u32.to_le_bytes());
                            out.extend_from_slice(&0u32.to_le_bytes());
                            return;
                        }
                        "Bool" => {
                            // The canonical union encoding of `boolean()`: member encodings
                            // sort by bytes, and `a\x04\x00true` sorts before
                            // `a\x05\x00false`, matching `write_canonical_erly_type`'s
                            // sorted-union output for `false | true`.
                            out.push(b'|');
                            out.push(2);
                            out.push(b'a');
                            out.extend_from_slice(&4u16.to_le_bytes());
                            out.extend_from_slice(b"true");
                            out.push(b'a');
                            out.extend_from_slice(&5u16.to_le_bytes());
                            out.extend_from_slice(b"false");
                            return;
                        }
                        "Nil" => {
                            out.push(b'a');
                            out.extend_from_slice(&3u16.to_le_bytes());
                            out.extend_from_slice(b"nil");
                            return;
                        }
                        "List" if arguments.len() == 1 => {
                            out.push(b'L');
                            write_canonical_gleam_type(&arguments[0], var_map, out, depth + 1);
                            return;
                        }
                        _ => {}
                    }
                }
                out.push(b'U');
                let m_str = gleam_module_to_beam_name(module);
                let m = m_str.as_bytes();
                let n = name.as_bytes();
                out.extend_from_slice(&(m.len() as u16).to_le_bytes());
                out.extend_from_slice(m);
                out.extend_from_slice(&(n.len() as u16).to_le_bytes());
                out.extend_from_slice(n);
                out.push(arguments.len().min(255) as u8);
                for a in arguments {
                    write_canonical_gleam_type(a, var_map, out, depth + 1);
                }
            }
            GleamType::Tuple { elements } => {
                out.push(b't');
                out.extend_from_slice(&(elements.len() as u16).to_le_bytes());
                for e in elements {
                    write_canonical_gleam_type(e, var_map, out, depth + 1);
                }
            }
            GleamType::Fn { arguments, return_ } => {
                out.push(b'f');
                out.push(arguments.len().min(255) as u8);
                for a in arguments {
                    write_canonical_gleam_type(a, var_map, out, depth + 1);
                }
                write_canonical_gleam_type(return_, var_map, out, depth + 1);
            }
            GleamType::Var { type_ } => match type_.as_ref() {
                GleamTypeVar::Generic { id } | GleamTypeVar::Unbound { id } => {
                    let next_idx = var_map.len() as u32;
                    let idx = *var_map.entry(*id).or_insert(next_idx);
                    out.push(b'V');
                    out.extend_from_slice(&idx.to_le_bytes());
                }
                GleamTypeVar::Link { .. } => {
                    // This arm is only reached once `unwrap_gleam_type` has
                    // spent the shared link-resolution cap, so following the
                    // chain further would let a fingerprint recover a type
                    // the summary and rendering already declined. Stop at the
                    // same cap and encode an unresolved variable.
                    out.push(b'*');
                }
            },
        }
    }

    /// Renders a Gleam type as an Erlang-style synopsis. The depth stop
    /// matches the fingerprint walk's budget: nested named arguments, tuple
    /// members, and function parts beyond it render as `...` instead of
    /// recursing without bound.
    fn render_gleam_type(raw: &GleamType, depth: u32) -> String {
        if depth > 10 {
            return "...".to_owned();
        }
        match unwrap_gleam_type(raw) {
            GleamType::Named {
                module,
                name,
                arguments,
                ..
            } => {
                let head = if module == "gleam" {
                    match name.as_str() {
                        "Int" => "integer()".to_owned(),
                        "Float" => "float()".to_owned(),
                        "Bool" => "boolean()".to_owned(),
                        "String" => "binary()".to_owned(),
                        "BitArray" => "bitstring()".to_owned(),
                        "Nil" => "nil".to_owned(),
                        "List" if arguments.len() == 1 => {
                            return format!("[{}]", render_gleam_type(&arguments[0], depth + 1));
                        }
                        other => other.to_owned(),
                    }
                } else {
                    format!("{}.{}", gleam_module_to_beam_name(module), name)
                };
                if arguments.is_empty()
                    || module == "gleam"
                        && matches!(
                            name.as_str(),
                            "Int" | "Float" | "Bool" | "String" | "BitArray" | "Nil"
                        )
                {
                    head
                } else {
                    let rendered: Vec<String> = arguments
                        .iter()
                        .map(|t| render_gleam_type(t, depth + 1))
                        .collect();
                    format!("{head}({})", rendered.join(", "))
                }
            }
            GleamType::Tuple { elements } => {
                let rendered: Vec<String> = elements
                    .iter()
                    .map(|t| render_gleam_type(t, depth + 1))
                    .collect();
                format!("{{{}}}", rendered.join(", "))
            }
            GleamType::Fn { arguments, return_ } => {
                let rendered: Vec<String> = arguments
                    .iter()
                    .map(|t| render_gleam_type(t, depth + 1))
                    .collect();
                format!(
                    "fun(({}) -> {})",
                    rendered.join(", "),
                    render_gleam_type(return_, depth + 1)
                )
            }
            GleamType::Var { .. } => "term()".to_owned(),
        }
    }

    // ============================================================================
    // Source 4b: Ancillary `.beam` `"DrmT"` (`DreamType`) IFF Chunk Codec
    // ============================================================================

    /// High-level descriptor for encoding an ancillary `"DrmT"` v1 `.beam` chunk (`encode_drmt_v1`).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum DrmtTypeDesc {
        Any,
        Int,
        IntRange(i64, i64),
        Float,
        Bool,
        Atom,
        Binary,
        Bitstring,
        List,
        Tuple(u16),
        Adt { tag: String, field_arity: u16 },
        Struct(Vec<String>),
    }

    /// Function entry inside a `"DrmT"` v1 chunk.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct DrmtFunctionEntry {
        pub name: String,
        pub arity: u8,
        pub params: Vec<DrmtTypeDesc>,
        pub ret: DrmtTypeDesc,
    }

    /// Cross-module import signature entry inside a `"DrmT"` v1 chunk.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct DrmtImportEntry {
        pub module: String,
        pub name: String,
        pub arity: u8,
        pub params: Vec<DrmtTypeDesc>,
        pub ret: DrmtTypeDesc,
    }

    /// Encodes a `"DrmT"` v1 ETF payload (`{dream_type_v1, [{functions, ...}, {imports, ...}, {structs, ...}]}`).
    #[must_use]
    pub fn encode_drmt_v1(
        functions: &[DrmtFunctionEntry],
        imports: &[DrmtImportEntry],
        structs: &[(String, Vec<String>)],
    ) -> Vec<u8> {
        let atom = |s: &str| {
            Term::Atom(
                s.parse::<Atom>()
                    .unwrap_or_else(|_| Atom::known("undefined")),
            )
        };
        let int_term = |v: i64| {
            if let Ok(b) = u8::try_from(v) {
                Term::SmallInteger(b)
            } else if let Ok(i32_v) = i32::try_from(v) {
                Term::Integer(i32_v)
            } else {
                let sign = if v < 0 {
                    erly_etf::Sign::Negative
                } else {
                    erly_etf::Sign::Positive
                };
                let mut mag = v.unsigned_abs();
                let mut digits = Vec::new();
                while mag > 0 {
                    digits.push((mag & 0xFF) as u8);
                    mag >>= 8;
                }
                Term::BigInt(erly_etf::BigInt { sign, digits })
            }
        };
        let list = |items: Vec<Term>| Term::List {
            elements: items,
            tail: Box::new(Term::Nil),
        };
        let encode_ty = |d: &DrmtTypeDesc| -> Term {
            match d {
                DrmtTypeDesc::Any => atom("any"),
                DrmtTypeDesc::Int => atom("int"),
                DrmtTypeDesc::IntRange(lo, hi) => {
                    Term::Tuple(vec![atom("int_range"), int_term(*lo), int_term(*hi)])
                }
                DrmtTypeDesc::Float => atom("float"),
                DrmtTypeDesc::Bool => atom("bool"),
                DrmtTypeDesc::Atom => atom("atom"),
                DrmtTypeDesc::Binary => atom("binary"),
                DrmtTypeDesc::Bitstring => atom("bitstring"),
                DrmtTypeDesc::List => atom("list"),
                DrmtTypeDesc::Tuple(ar) => {
                    Term::Tuple(vec![atom("tuple"), int_term(i64::from(*ar))])
                }
                DrmtTypeDesc::Adt { tag, field_arity } => Term::Tuple(vec![
                    atom("adt"),
                    atom(tag),
                    int_term(i64::from(*field_arity)),
                ]),
                DrmtTypeDesc::Struct(keys) => Term::Tuple(vec![
                    atom("struct"),
                    list(keys.iter().map(|k| atom(k)).collect()),
                ]),
            }
        };

        let fn_terms: Vec<Term> = functions
            .iter()
            .map(|f| {
                Term::Tuple(vec![
                    atom(&f.name),
                    Term::SmallInteger(f.arity),
                    list(f.params.iter().map(encode_ty).collect()),
                    encode_ty(&f.ret),
                ])
            })
            .collect();

        let imp_terms: Vec<Term> = imports
            .iter()
            .map(|imp| {
                Term::Tuple(vec![
                    atom(&imp.module),
                    atom(&imp.name),
                    Term::SmallInteger(imp.arity),
                    list(imp.params.iter().map(encode_ty).collect()),
                    encode_ty(&imp.ret),
                ])
            })
            .collect();

        let st_terms: Vec<Term> = structs
            .iter()
            .map(|(sname, keys)| {
                Term::Tuple(vec![
                    atom(sname),
                    list(keys.iter().map(|k| atom(k)).collect()),
                ])
            })
            .collect();

        let root = Term::Tuple(vec![
            atom("dream_type_v1"),
            list(vec![
                Term::Tuple(vec![atom("functions"), list(fn_terms)]),
                Term::Tuple(vec![atom("imports"), list(imp_terms)]),
                Term::Tuple(vec![atom("structs"), list(st_terms)]),
            ]),
        ]);
        erly_etf::encode_with_prefix(&root)
    }

    /// Appends an ancillary `"DrmT"` IFF chunk into an uncompressed `.beam` (`FOR1...BEAM`) container
    /// without altering `beam_lib:md5/1`.
    pub fn append_drmt_chunk(beam_bytes: &[u8], drmt_payload: &[u8]) -> Result<Vec<u8>, BeamError> {
        if beam_bytes.len() < 12 || &beam_bytes[0..4] != b"FOR1" || &beam_bytes[8..12] != b"BEAM" {
            return Err(BeamError::InvalidMagic);
        }
        let padded_payload_len = (drmt_payload.len() + 3) & !3;
        let chunk_total = 8 + padded_payload_len;
        let mut out = Vec::with_capacity(beam_bytes.len() + chunk_total);
        out.extend_from_slice(beam_bytes);
        out.extend_from_slice(DRMT_CHUNK_ID);
        out.extend_from_slice(&(drmt_payload.len() as u32).to_be_bytes());
        out.extend_from_slice(drmt_payload);
        let pad = padded_payload_len - drmt_payload.len();
        out.resize(out.len() + pad, 0);
        let form_body_len = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&form_body_len.to_be_bytes());
        Ok(out)
    }

    fn distill_drmt_chunk(
        builder: &mut TableBuilder,
        mod_name: &str,
        drmt_bytes: &[u8],
        export_set: &HashSet<(u32, u8)>,
        atoms: &AtomTable,
        intern_struct_key_tuple: &mut dyn FnMut(&[u32]) -> Option<u32>,
    ) {
        // Malformed or unknown-version `DrmT` chunks degrade gracefully to Tier-1 (`§3.4`).
        let Ok(decoded) = erly_etf::decode_with_prefix(drmt_bytes) else {
            return;
        };
        let Term::Tuple(ref root) = decoded else {
            return;
        };
        if root.len() != 2 || !matches!(&root[0], Term::Atom(v) if v.as_str() == "dream_type_v1") {
            return;
        }
        let Term::List {
            elements: sections, ..
        } = &root[1]
        else {
            return;
        };
        for sec in sections {
            let Term::Tuple(pair) = sec else {
                continue;
            };
            if pair.len() != 2 {
                continue;
            }
            let Term::Atom(sec_name) = &pair[0] else {
                continue;
            };
            let Term::List {
                elements: items, ..
            } = &pair[1]
            else {
                continue;
            };
            match sec_name.as_str() {
                "structs" => {
                    for item in items {
                        let Term::Tuple(st) = item else {
                            continue;
                        };
                        if st.len() == 2
                            && let Term::Atom(sname) = &st[0]
                            && let Some(keys) = atom_list_sorted(&st[1], atoms)
                        {
                            let s_atom = atoms.intern(sname.as_str());
                            let _ =
                                builder.upsert_struct_shape(s_atom, keys, intern_struct_key_tuple);
                        }
                    }
                }
                "functions" => {
                    for item in items {
                        let Term::Tuple(ft) = item else {
                            continue;
                        };
                        if ft.len() != 4 {
                            continue;
                        }
                        let (
                            Term::Atom(fname),
                            Some(arity),
                            Term::List {
                                elements: pterms, ..
                            },
                        ) = (&ft[0], term_to_u8(&ft[1]), &ft[2])
                        else {
                            continue;
                        };
                        if pterms.len() != usize::from(arity) {
                            continue;
                        }
                        let mut params = Vec::with_capacity(pterms.len());
                        let mut arg_strs = Vec::with_capacity(pterms.len());
                        let mut fp_buf = Vec::new();
                        fp_buf.push(1u8);
                        fp_buf.push(arity);
                        for pt in pterms {
                            let (ps, label) = decode_drmt_type_term(
                                pt,
                                builder,
                                atoms,
                                intern_struct_key_tuple,
                                &mut fp_buf,
                            );
                            params.push(ps);
                            arg_strs.push(label);
                        }
                        fp_buf.push(b'>');
                        let (ret, ret_str) = decode_drmt_type_term(
                            &ft[3],
                            builder,
                            atoms,
                            intern_struct_key_tuple,
                            &mut fp_buf,
                        );
                        let fp = hash_canonical_sig_bytes(b"fn:", &fp_buf);
                        let compact_sig = format!("({}) -> {ret_str}", arg_strs.join(", "));
                        let full_spec = format!(
                            "-spec {}({}) -> {ret_str}.",
                            fname.as_str(),
                            arg_strs.join(", ")
                        );
                        let fun_atom = atoms.intern(fname.as_str());
                        builder.merge_func(PendingFunc {
                            fun_atom,
                            fun_name: fname.as_str().to_owned(),
                            arity,
                            is_exported: export_set.contains(&(fun_atom, arity)),
                            source: TypeSourceFlags::DRMT_CHUNK,
                            params,
                            ret,
                            sig_fingerprint: fp,
                            spec_text: Some((full_spec, compact_sig, arg_strs, ret_str)),
                        });
                    }
                }
                "imports" => {
                    for item in items {
                        let Term::Tuple(it) = item else {
                            continue;
                        };
                        if it.len() != 5 {
                            continue;
                        }
                        let (
                            Term::Atom(im_mod),
                            Term::Atom(im_fun),
                            Some(arity),
                            Term::List {
                                elements: pterms, ..
                            },
                        ) = (&it[0], &it[1], term_to_u8(&it[2]), &it[3])
                        else {
                            continue;
                        };
                        if pterms.len() != usize::from(arity) {
                            continue;
                        }
                        let mut arg_strs = Vec::with_capacity(pterms.len());
                        let mut fp_buf = Vec::new();
                        fp_buf.push(1u8);
                        fp_buf.push(arity);
                        for pt in pterms {
                            let (_, label) = decode_drmt_type_term(
                                pt,
                                builder,
                                atoms,
                                intern_struct_key_tuple,
                                &mut fp_buf,
                            );
                            arg_strs.push(label);
                        }
                        fp_buf.push(b'>');
                        let (_, ret_str) = decode_drmt_type_term(
                            &it[4],
                            builder,
                            atoms,
                            intern_struct_key_tuple,
                            &mut fp_buf,
                        );
                        let fp = hash_canonical_sig_bytes(b"fn:", &fp_buf);
                        let expected_sig = format!("({}) -> {ret_str}", arg_strs.join(", "));
                        builder.typed_imports.push(TypedImportContract {
                            mod_atom: atoms.intern(im_mod.as_str()),
                            fun_atom: atoms.intern(im_fun.as_str()),
                            arity,
                            caller_fun_atom: atoms.intern(mod_name),
                            caller_arity: 0,
                            sig_fingerprint: fp,
                            mod_name: alloc_code_slice(im_mod.as_str().as_bytes()),
                            fun_name: alloc_code_slice(im_fun.as_str().as_bytes()),
                            caller_fun_name: alloc_code_slice(b"*"),
                            expected_sig: alloc_code_slice(expected_sig.as_bytes()),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    fn decode_drmt_type_term(
        t: &Term,
        builder: &mut TableBuilder,
        atoms: &AtomTable,
        intern_struct_key_tuple: &mut dyn FnMut(&[u32]) -> Option<u32>,
        fp_out: &mut Vec<u8>,
    ) -> (ParamTypeSummary, String) {
        let src = TypeSourceFlags::DRMT_CHUNK;
        match t {
            Term::Atom(a) => match a.as_str() {
                "int" | "integer" => {
                    fp_out.push(b'I');
                    (
                        ParamTypeSummary {
                            tags: TypeTagBits::INTEGER,
                            source: src,
                            ..ParamTypeSummary::any()
                        },
                        "integer()".to_owned(),
                    )
                }
                "float" => {
                    fp_out.push(b'F');
                    (
                        ParamTypeSummary {
                            tags: TypeTagBits::FINITE_FLOAT,
                            source: src,
                            ..ParamTypeSummary::any()
                        },
                        "float()".to_owned(),
                    )
                }
                "bool" | "boolean" => {
                    // Canonical `boolean()` union encoding in the same sorted
                    // member order `write_canonical_erly_type` produces
                    // (`true` sorts before `false`).
                    fp_out.push(b'|');
                    fp_out.push(2);
                    fp_out.extend_from_slice(b"a\x04\x00truea\x05\x00false");
                    (
                        ParamTypeSummary {
                            tags: TypeTagBits::BOOLEAN,
                            source: src,
                            ..ParamTypeSummary::any()
                        },
                        "boolean()".to_owned(),
                    )
                }
                "atom" => {
                    fp_out.push(b'A');
                    (
                        ParamTypeSummary {
                            tags: TypeTagBits::ATOM | TypeTagBits::BOOLEAN,
                            source: src,
                            ..ParamTypeSummary::any()
                        },
                        "atom()".to_owned(),
                    )
                }
                "binary" => {
                    fp_out.push(b'B');
                    (
                        ParamTypeSummary {
                            tags: TypeTagBits::BINARY,
                            source: src,
                            ..ParamTypeSummary::any()
                        },
                        "binary()".to_owned(),
                    )
                }
                "bitstring" => {
                    fp_out.push(b'b');
                    fp_out.extend_from_slice(&1u32.to_le_bytes());
                    fp_out.extend_from_slice(&0u32.to_le_bytes());
                    (
                        ParamTypeSummary {
                            tags: TypeTagBits::ANY_BITSTRING,
                            source: src,
                            ..ParamTypeSummary::any()
                        },
                        "bitstring()".to_owned(),
                    )
                }
                "list" => {
                    fp_out.extend_from_slice(b"L*");
                    (
                        ParamTypeSummary {
                            tags: TypeTagBits::LIST,
                            source: src,
                            ..ParamTypeSummary::any()
                        },
                        "list()".to_owned(),
                    )
                }
                _ => {
                    fp_out.push(b'*');
                    (
                        ParamTypeSummary {
                            tags: TypeTagBits::ANY,
                            source: src,
                            ..ParamTypeSummary::any()
                        },
                        "term()".to_owned(),
                    )
                }
            },
            Term::Tuple(elems) if elems.len() == 3 => {
                if matches!(&elems[0], Term::Atom(a) if a.as_str() == "int_range")
                    && let (Some(lo), Some(hi)) = (term_to_i64(&elems[1]), term_to_i64(&elems[2]))
                {
                    fp_out.push(b'i');
                    write_int_bound(IntBound::Value(i128::from(lo)), fp_out);
                    write_int_bound(IntBound::Value(i128::from(hi)), fp_out);
                    let bounds = IntBounds::bounded(lo, hi);
                    let tags = if bounds.fits_i61() {
                        TypeTagBits::SMALL_I61
                    } else {
                        TypeTagBits::INTEGER
                    };
                    return (
                        ParamTypeSummary {
                            tags,
                            source: src,
                            bounds,
                            ..ParamTypeSummary::any()
                        },
                        format!("{lo}..{hi}"),
                    );
                }
                if matches!(&elems[0], Term::Atom(a) if a.as_str() == "adt")
                    && let (Term::Atom(tag), Some(far)) = (&elems[1], term_to_i64(&elems[2]))
                    && let Ok(far_u16) = u16::try_from(far)
                {
                    let tag_atom = atoms.intern(tag.as_str());
                    if far_u16 == 0 {
                        fp_out.push(b'a');
                        let tb = tag.as_str().as_bytes();
                        fp_out.extend_from_slice(&(tb.len() as u16).to_le_bytes());
                        fp_out.extend_from_slice(tb);
                        return (
                            ParamTypeSummary {
                                tags: TypeTagBits::ATOM,
                                source: src,
                                adt_tag_atom: tag_atom,
                                ..ParamTypeSummary::any()
                            },
                            tag.as_str().to_owned(),
                        );
                    }
                    let tot = far_u16.saturating_add(1);
                    fp_out.push(b't');
                    fp_out.extend_from_slice(&tot.to_le_bytes());
                    fp_out.push(b'a');
                    let tb = tag.as_str().as_bytes();
                    fp_out.extend_from_slice(&(tb.len() as u16).to_le_bytes());
                    fp_out.extend_from_slice(tb);
                    for _ in 0..far_u16 {
                        fp_out.push(b'*');
                    }
                    return (
                        ParamTypeSummary {
                            tags: TypeTagBits::TUPLE,
                            source: src,
                            exact_tuple_arity: true,
                            min_tuple_arity: tot,
                            adt_tag_atom: tag_atom,
                            ..ParamTypeSummary::any()
                        },
                        format!("{{{}, ...}}/{tot}", tag.as_str()),
                    );
                }
                fp_out.push(b'*');
                (
                    ParamTypeSummary {
                        tags: TypeTagBits::ANY,
                        source: src,
                        ..ParamTypeSummary::any()
                    },
                    "term()".to_owned(),
                )
            }
            Term::Tuple(elems) if elems.len() == 2 => {
                if matches!(&elems[0], Term::Atom(a) if a.as_str() == "tuple")
                    && let Some(ar) = term_to_i64(&elems[1])
                    && let Ok(ar_u16) = u16::try_from(ar)
                {
                    fp_out.push(b't');
                    fp_out.extend_from_slice(&ar_u16.to_le_bytes());
                    for _ in 0..ar_u16 {
                        fp_out.push(b'*');
                    }
                    return (
                        ParamTypeSummary {
                            tags: if ar_u16 == 0 {
                                TypeTagBits::EMPTY_TUPLE
                            } else {
                                TypeTagBits::TUPLE
                            },
                            source: src,
                            exact_tuple_arity: true,
                            min_tuple_arity: ar_u16,
                            ..ParamTypeSummary::any()
                        },
                        format!("tuple/{ar_u16}"),
                    );
                }
                if matches!(&elems[0], Term::Atom(a) if a.as_str() == "struct")
                    && let Some(keys) = atom_list_sorted(&elems[1], atoms)
                {
                    // The fingerprint carries the admitted sorted key layout,
                    // not just its size: distinct equal-size key sets must not
                    // share a shape contribution in strict comparison.
                    fp_out.push(b'M');
                    fp_out.extend_from_slice(&(keys.len() as u16).to_le_bytes());
                    for key in &keys {
                        fp_out.push(b'a');
                        match atoms.resolve(*key) {
                            Some(name) => {
                                let kb = name.as_bytes();
                                fp_out.extend_from_slice(&(kb.len() as u16).to_le_bytes());
                                fp_out.extend_from_slice(kb);
                            }
                            None => fp_out.extend_from_slice(&0u16.to_le_bytes()),
                        }
                    }
                    let shape_idx = builder
                        .upsert_struct_shape(0, keys, intern_struct_key_tuple)
                        .unwrap_or(NO_STRUCT_SHAPE);
                    return (
                        ParamTypeSummary {
                            tags: TypeTagBits::FLAT_MAP,
                            source: src,
                            struct_shape_idx: shape_idx,
                            ..ParamTypeSummary::any()
                        },
                        "map()".to_owned(),
                    );
                }
                fp_out.push(b'*');
                (
                    ParamTypeSummary {
                        tags: TypeTagBits::ANY,
                        source: src,
                        ..ParamTypeSummary::any()
                    },
                    "term()".to_owned(),
                )
            }
            _ => {
                fp_out.push(b'*');
                (
                    ParamTypeSummary {
                        tags: TypeTagBits::ANY,
                        source: src,
                        ..ParamTypeSummary::any()
                    },
                    "term()".to_owned(),
                )
            }
        }
    }

    fn atom_list_sorted(t: &Term, atoms: &AtomTable) -> Option<Vec<u32>> {
        let Term::List { elements, tail } = t else {
            return None;
        };
        if !matches!(**tail, Term::Nil) {
            return None;
        }
        let mut names = Vec::with_capacity(elements.len());
        for el in elements {
            let Term::Atom(a) = el else {
                return None;
            };
            names.push(a.as_str().to_owned());
        }
        names.sort();
        names.dedup();
        Some(names.iter().map(|s| atoms.intern(s)).collect())
    }

    fn term_to_u8(t: &Term) -> Option<u8> {
        match t {
            Term::SmallInteger(b) => Some(*b),
            Term::Integer(i) => u8::try_from(*i).ok(),
            _ => None,
        }
    }

    fn term_to_i64(t: &Term) -> Option<i64> {
        match t {
            Term::SmallInteger(b) => Some(i64::from(*b)),
            Term::Integer(i) => Some(i64::from(*i)),
            Term::BigInt(bi) => {
                if bi.digits.len() > 8 {
                    return None;
                }
                let mut acc = 0u64;
                for (shift, &d) in bi.digits.iter().enumerate() {
                    acc |= u64::from(d) << (shift * 8);
                }
                if bi.sign == erly_etf::Sign::Negative {
                    if acc == (1u64 << 63) {
                        Some(i64::MIN)
                    } else {
                        i64::try_from(acc).ok().map(|v| -v)
                    }
                } else {
                    i64::try_from(acc).ok()
                }
            }
            _ => None,
        }
    }

    fn term_to_utf8(t: &Term) -> Option<String> {
        match t {
            Term::Binary(b) => String::from_utf8(b.clone()).ok(),
            Term::Atom(a) => Some(a.as_str().to_owned()),
            _ => None,
        }
    }

    // ============================================================================
    // Load-Time Narrow `-callback` Verification (`erly_syntax::behaviours`)
    // ============================================================================

    /// Validates `module`'s declared `-behaviour` / `@behaviour` attributes against loaded custom
    /// behaviour surfaces (or built-in OTP 29 / Elixir `1.20.5` standard surfaces when the behaviour
    /// module itself is not yet loaded in `CodeServer`).
    ///
    /// This is advisory export/return-tag inspection, not a callback-contract proof: callback
    /// names are checked for membership among the module's visible exports, and known return
    /// tags only warn when they are semantically disjoint from the implementation's summary.
    /// Forcing lazy type metadata for the implementation or the loaded behaviour happens here,
    /// so the first validation pays the distillation cost and later calls reuse the table.
    pub fn validate_module_behaviours<'a>(
        module: &crate::CodeModule,
        lookup_loaded_behaviour: impl Fn(u32) -> Option<&'a crate::CodeModule>,
        atoms: Option<&AtomTable>,
    ) -> Vec<BehaviourCheckWarning> {
        if module.type_table.declared_behaviours.is_empty() {
            return Vec::new();
        }
        let impl_mod_name = module
            .type_table
            .module_name_str()
            .map(str::to_owned)
            .or_else(|| atoms.and_then(|a| a.resolve(module.name_atom)))
            .unwrap_or_else(|| "<module>".to_owned());
        let Ok(impl_atom) = impl_mod_name.parse::<Atom>() else {
            return Vec::new();
        };

        // Build minimal `erly_syntax::erl_ast::Module` with `-export` entries for `erly_syntax::behaviours::validate`.
        let mut export_refs: Vec<AstFunRef> = Vec::with_capacity(module.exports_table.len());
        if !module.type_table.behaviour_exports.is_empty() {
            for &(name_idx, arity) in &module.type_table.behaviour_exports {
                if let Some(fname) = module.type_table.string_at(name_idx)
                    && let Ok(fatom) = fname.parse::<Atom>()
                {
                    export_refs.push(AstFunRef { name: fatom, arity });
                }
            }
        } else {
            for exp in &module.exports_table {
                let fname_opt = module
                    .type_table
                    .find_function(exp.fun_atom, u8::try_from(exp.arity).unwrap_or(u8::MAX))
                    .and_then(|fs| {
                        module
                            .type_table
                            .string_at(fs.fun_name_idx)
                            .map(str::to_owned)
                    })
                    .or_else(|| atoms.and_then(|a| a.resolve(exp.fun_atom)));
                if let Some(fname) = fname_opt
                    && let Ok(fatom) = fname.parse::<Atom>()
                {
                    export_refs.push(AstFunRef {
                        name: fatom,
                        arity: exp.arity,
                    });
                }
            }
        }
        let impl_ast = AstModule {
            name: impl_atom,
            forms: vec![Form::Export {
                entries: export_refs,
                anno: Anno::new(1),
            }],
        };

        let mut warnings = Vec::new();
        for (beh_atom_id, beh_name_bytes) in &module.type_table.declared_behaviours {
            let Ok(beh_name) = core::str::from_utf8(beh_name_bytes) else {
                continue;
            };
            let Ok(beh_sym) = beh_name.parse::<Atom>() else {
                continue;
            };

            let mut return_expectations: Vec<(Option<u32>, String, u8, TypeTagBits)> = Vec::new();
            let surface_opt: Option<CallbackSurface> = if let Some(loaded_beh) =
                lookup_loaded_behaviour(*beh_atom_id)
                && !loaded_beh.type_table.callbacks.is_empty()
            {
                let mut callbacks = Vec::with_capacity(loaded_beh.type_table.callbacks.len());
                let mut optional = Vec::new();
                for cb in &loaded_beh.type_table.callbacks {
                    let Some(cb_name) = loaded_beh
                        .type_table
                        .string_at(cb.fun_name_idx)
                        .map(str::to_owned)
                        .or_else(|| atoms.and_then(|a| a.resolve(cb.fun_atom)))
                    else {
                        continue;
                    };
                    let Ok(cb_atom) = cb_name.parse::<Atom>() else {
                        continue;
                    };
                    callbacks.push(CallbackDecl {
                        name: cb_atom.clone(),
                        arity: u32::from(cb.arity),
                        clauses: Vec::new(),
                    });
                    if cb.is_optional {
                        optional.push(AstFunRef {
                            name: cb_atom,
                            arity: u32::from(cb.arity),
                        });
                    }
                    if cb.ret_tags.is_known() {
                        return_expectations.push((
                            Some(cb.fun_atom),
                            cb_name,
                            cb.arity,
                            cb.ret_tags,
                        ));
                    }
                }
                Some(CallbackSurface {
                    behaviour: beh_sym,
                    callbacks,
                    optional,
                })
            } else {
                builtin_standard_behaviour_surface(beh_name, beh_sym, &mut return_expectations)
            };

            let Some(surface) = surface_opt else {
                continue;
            };

            let validation = validate(&impl_ast, &surface);
            let mut missing_required: Vec<(String, u32)> = validation
                .missing_required
                .into_iter()
                .filter(|m| {
                    if let Ok(ar_u8) = u8::try_from(m.arity) {
                        if let Some(at) = atoms
                            && let Some(fa) = at.lookup(m.name.as_str())
                            && module.exports.contains_key(&(fa, ar_u8))
                        {
                            return false;
                        }
                        if let Some(loaded_beh) = lookup_loaded_behaviour(*beh_atom_id)
                            && let Some(cb_e) = loaded_beh.type_table.callbacks.iter().find(|c| {
                                c.arity == ar_u8
                                    && loaded_beh.type_table.string_at(c.fun_name_idx)
                                        == Some(m.name.as_str())
                            })
                            && module.exports.contains_key(&(cb_e.fun_atom, ar_u8))
                        {
                            return false;
                        }
                    }
                    true
                })
                .map(|f| (f.name.as_str().to_owned(), f.arity))
                .collect();
            missing_required.sort();

            let mut incompatible_returns: Vec<(String, u8, String, String)> = Vec::new();
            for (cb_fun_atom_opt, cb_name, cb_arity, expected_ret_tags) in return_expectations {
                let impl_fn_opt = cb_fun_atom_opt
                    .and_then(|fa| module.type_table.find_function(fa, cb_arity))
                    .or_else(|| {
                        module.type_table.functions.iter().find(|f| {
                            f.arity == cb_arity
                                && module.type_table.string_at(f.fun_name_idx)
                                    == Some(cb_name.as_str())
                        })
                    });
                if let Some(impl_fn) = impl_fn_opt
                    && impl_fn.ret.tags.is_known()
                    && expected_ret_tags.semantic_disjoint(impl_fn.ret.tags)
                {
                    let exp_p = ParamTypeSummary::from_tags(expected_ret_tags);
                    incompatible_returns.push((
                        cb_name,
                        cb_arity,
                        exp_p.expected_type_label(),
                        impl_fn.ret.expected_type_label(),
                    ));
                }
            }

            if !missing_required.is_empty() || !incompatible_returns.is_empty() {
                warnings.push(BehaviourCheckWarning {
                    module: impl_mod_name.clone(),
                    behaviour: beh_name.to_owned(),
                    missing_required,
                    incompatible_returns,
                });
            }
        }
        warnings
    }

    /// Verified against OTP `29.1.2` and Elixir `1.20.5-otp-29` `M:behaviour_info(callbacks|optional_callbacks)`.
    fn builtin_standard_behaviour_surface(
        name: &str,
        beh_atom: Atom,
        return_expectations: &mut Vec<(Option<u32>, String, u8, TypeTagBits)>,
    ) -> Option<CallbackSurface> {
        let build = |req: &[(&str, u32)], opt: &[(&str, u32)]| -> CallbackSurface {
            let mut callbacks = Vec::with_capacity(req.len() + opt.len());
            let mut optional = Vec::with_capacity(opt.len());
            for &(n, a) in req {
                if let Ok(na) = n.parse::<Atom>() {
                    callbacks.push(CallbackDecl {
                        name: na,
                        arity: a,
                        clauses: Vec::new(),
                    });
                }
            }
            for &(n, a) in opt {
                if let Ok(na) = n.parse::<Atom>() {
                    callbacks.push(CallbackDecl {
                        name: na.clone(),
                        arity: a,
                        clauses: Vec::new(),
                    });
                    optional.push(AstFunRef { name: na, arity: a });
                }
            }
            CallbackSurface {
                behaviour: beh_atom,
                callbacks,
                optional,
            }
        };

        let tuple_or_atom = TypeTagBits::TUPLE | TypeTagBits::ATOM | TypeTagBits::BOOLEAN;
        match name {
            "gen_server" => {
                return_expectations.push((None, "init".to_owned(), 1, tuple_or_atom));
                return_expectations.push((None, "handle_call".to_owned(), 3, TypeTagBits::TUPLE));
                return_expectations.push((None, "handle_cast".to_owned(), 2, TypeTagBits::TUPLE));
                Some(build(
                    &[("init", 1), ("handle_call", 3), ("handle_cast", 2)],
                    &[
                        ("handle_info", 2),
                        ("handle_continue", 2),
                        ("terminate", 2),
                        ("code_change", 3),
                        ("format_status", 1),
                        ("format_status", 2),
                    ],
                ))
            }
            "Elixir.GenServer" => {
                return_expectations.push((None, "init".to_owned(), 1, tuple_or_atom));
                return_expectations.push((None, "handle_call".to_owned(), 3, TypeTagBits::TUPLE));
                return_expectations.push((None, "handle_cast".to_owned(), 2, TypeTagBits::TUPLE));
                Some(build(
                    &[("init", 1)],
                    &[
                        ("handle_call", 3),
                        ("handle_cast", 2),
                        ("handle_info", 2),
                        ("handle_continue", 2),
                        ("terminate", 2),
                        ("code_change", 3),
                        ("format_status", 1),
                        ("format_status", 2),
                    ],
                ))
            }
            "supervisor" | "Elixir.Supervisor" | "Elixir.DynamicSupervisor" => {
                return_expectations.push((None, "init".to_owned(), 1, tuple_or_atom));
                Some(build(&[("init", 1)], &[]))
            }
            "gen_statem" => {
                return_expectations.push((None, "init".to_owned(), 1, tuple_or_atom));
                Some(build(
                    &[("init", 1), ("callback_mode", 0)],
                    &[
                        ("handle_event", 4),
                        ("StateName", 3),
                        ("terminate", 3),
                        ("code_change", 4),
                        ("format_status", 1),
                        ("format_status", 2),
                    ],
                ))
            }
            "gen_event" => {
                return_expectations.push((None, "init".to_owned(), 1, tuple_or_atom));
                Some(build(
                    &[("init", 1), ("handle_event", 2), ("handle_call", 2)],
                    &[
                        ("handle_info", 2),
                        ("terminate", 2),
                        ("code_change", 3),
                        ("format_status", 1),
                        ("format_status", 2),
                    ],
                ))
            }
            "application" | "Elixir.Application" => {
                return_expectations.push((None, "start".to_owned(), 2, TypeTagBits::TUPLE));
                Some(build(
                    &[("start", 2), ("stop", 1)],
                    &[("config_change", 3), ("prep_stop", 1), ("start_phase", 3)],
                ))
            }
            _ => None,
        }
    }

    #[cfg(test)]
    mod summary_invariants {
        use super::*;
        use erly_syntax::gleam_cache::types::ValueConstructor;
        use erly_syntax::gleam_cache::version::Version;

        fn noop_builder() -> TableBuilder {
            TableBuilder::new("test_mod".to_owned())
        }

        fn summarize_bitstring(unit: u32, base: u32) -> TypeTagBits {
            let ctx = TypeCtx::new();
            let mut builder = noop_builder();
            let no_intern = &mut |_: &[u32]| -> Option<u32> { None };
            let summary = summarize_erly_type(
                &ctx,
                ctx.bitstring(unit, base),
                TypeSourceFlags::NONE,
                &mut builder,
                &|s| unreachable!("unexpected atom interning of {s}"),
                no_intern,
                0,
            );
            summary.tags
        }

        /// Byte classification needs the base prefix and the stride to both
        /// stay byte-sized: fixed-size binaries are binaries, and a non-byte
        /// base prefix is not, whatever the stride says.
        #[test]
        fn bitstring_summaries_classify_byte_alignment_with_the_base() {
            assert_eq!(summarize_bitstring(8, 0), TypeTagBits::BINARY);
            assert_eq!(summarize_bitstring(0, 16), TypeTagBits::BINARY);
            assert_eq!(summarize_bitstring(8, 16), TypeTagBits::BINARY);
            assert_eq!(summarize_bitstring(1, 0), TypeTagBits::ANY_BITSTRING);
            assert_eq!(summarize_bitstring(7, 0), TypeTagBits::ANY_BITSTRING);
            assert_eq!(summarize_bitstring(8, 2), TypeTagBits::ANY_BITSTRING);
        }

        fn canonical_erly_bytes(ctx: &TypeCtx, ty: ErlyType) -> Vec<u8> {
            let mut buf = Vec::new();
            let mut param_map = HashMap::new();
            let mut budget = 256u32;
            write_canonical_erly_type(ctx, ty, &mut param_map, &mut budget, &mut buf, 0);
            buf
        }

        fn gleam_bool_bytes() -> Vec<u8> {
            let mut out = Vec::new();
            write_canonical_gleam_type(
                &GleamType::Named {
                    publicity: erly_syntax::gleam_cache::types::Publicity::Public,
                    package: String::new(),
                    module: "gleam".to_owned(),
                    name: "Bool".to_owned(),
                    arguments: Vec::new(),
                    inferred_variant: None,
                },
                &mut HashMap::new(),
                &mut out,
                0,
            );
            out
        }

        fn drmt_bool_bytes() -> Vec<u8> {
            let atoms = AtomTable::with_bootstrap();
            let mut builder = noop_builder();
            let no_intern = &mut |_: &[u32]| -> Option<u32> { None };
            let mut fp = Vec::new();
            let _ = decode_drmt_type_term(
                &Term::Atom("bool".parse::<Atom>().unwrap()),
                &mut builder,
                &atoms,
                no_intern,
                &mut fp,
            );
            fp
        }

        /// `boolean()`, Gleam `Bool`, and the `DrmT` `bool` descriptor all
        /// describe the same two-atom union, so their canonical fingerprint
        /// bytes must be identical, in the sorted member order
        /// `write_canonical_erly_type` produces.
        #[test]
        fn boolean_fingerprints_agree_across_sources() {
            let ctx = TypeCtx::new();
            let canonical = canonical_erly_bytes(&ctx, ctx.boolean());
            assert_eq!(gleam_bool_bytes(), canonical);
            assert_eq!(drmt_bool_bytes(), canonical);
        }

        fn drmt_struct_bytes(keys: &[&str], atoms: &AtomTable) -> Vec<u8> {
            let mut builder = noop_builder();
            let no_intern = &mut |_: &[u32]| -> Option<u32> { None };
            let elements: Vec<Term> = keys
                .iter()
                .map(|k| Term::Atom(k.parse::<Atom>().unwrap()))
                .collect();
            let term = Term::Tuple(vec![
                Term::Atom("struct".parse::<Atom>().unwrap()),
                Term::List {
                    elements,
                    tail: Box::new(Term::Nil),
                },
            ]);
            let mut fp = Vec::new();
            let _ = decode_drmt_type_term(&term, &mut builder, atoms, no_intern, &mut fp);
            fp
        }

        /// The closed-struct fingerprint carries the admitted key layout, not
        /// just its size: equal-size distinct key sets must not share a shape
        /// contribution.
        #[test]
        fn drmt_struct_fingerprints_carry_the_admitted_key_layout() {
            let atoms = AtomTable::with_bootstrap();
            let ab = drmt_struct_bytes(&["aa", "bb"], &atoms);
            let ac = drmt_struct_bytes(&["aa", "cc"], &atoms);
            let ab_again = drmt_struct_bytes(&["bb", "aa"], &atoms);
            assert_ne!(ab, ac);
            assert_eq!(ab, ab_again, "key order must not matter after sorting");
        }

        /// Shape admission refuses to hand out the `NO_STRUCT_SHAPE` absence
        /// sentinel as a real shape index.
        #[test]
        fn struct_shape_admission_refuses_the_absence_sentinel_index() {
            let mut builder = noop_builder();
            builder.struct_shapes = (0..usize::from(NO_STRUCT_SHAPE))
                .map(|_| (0, Vec::new(), NO_ROOT_LIT_IDX))
                .collect();
            let no_intern = &mut |_: &[u32]| -> Option<u32> { None };
            assert_eq!(
                builder.upsert_struct_shape(0, vec![1, 2], no_intern),
                None,
                "an admitted index of u16::MAX would read as no shape"
            );
        }

        fn gleam_int() -> GleamType {
            GleamType::Named {
                publicity: erly_syntax::gleam_cache::types::Publicity::Public,
                package: String::new(),
                module: "gleam".to_owned(),
                name: "Int".to_owned(),
                arguments: Vec::new(),
                inferred_variant: None,
            }
        }

        fn gleam_fn(arguments: Vec<GleamType>) -> GleamType {
            GleamType::Fn {
                arguments,
                return_: Box::new(gleam_int()),
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn module_fn(
            iface_module: &str,
            name: &str,
            arity: u64,
            type_: GleamType,
        ) -> ValueConstructor {
            ValueConstructor {
                publicity: erly_syntax::gleam_cache::types::Publicity::Public,
                deprecation: erly_syntax::gleam_cache::types::Deprecation::NotDeprecated,
                variant: ValueConstructorVariant::ModuleFn {
                    name: name.to_owned(),
                    field_map: None,
                    module: iface_module.to_owned(),
                    arity,
                    location: erly_syntax::gleam_cache::types::SrcSpan { start: 0, end: 0 },
                    documentation: None,
                    implementations: erly_syntax::gleam_cache::types::Implementations {
                        gleam: true,
                        can_run_on_erlang: true,
                        can_run_on_javascript: false,
                        uses_erlang_externals: false,
                        uses_javascript_externals: false,
                    },
                    external_erlang: None,
                    external_javascript: None,
                    purity: erly_syntax::gleam_cache::types::Purity::Pure,
                },
                type_,
            }
        }

        fn iface(
            name: &str,
            values: BTreeMap<String, ValueConstructor>,
            references: erly_syntax::gleam_cache::types::References,
        ) -> ModuleInterface {
            use erly_syntax::gleam_cache::types::{LineNumbers, Origin};
            ModuleInterface {
                name: name.to_owned(),
                origin: Origin::Src,
                package: "test_pkg".to_owned(),
                types: BTreeMap::new(),
                types_value_constructors: BTreeMap::new(),
                values,
                accessors: BTreeMap::new(),
                line_numbers: LineNumbers {
                    line_starts: Vec::new(),
                    length: 0,
                    mapping: BTreeMap::new(),
                },
                src_path: String::new(),
                is_internal: false,
                warnings: Vec::new(),
                minimum_required_version: Version::new(1, 0, 0),
                type_aliases: BTreeMap::new(),
                documentation: Vec::new(),
                contains_echo: false,
                references,
            }
        }

        /// A dependency descriptor whose advertised arity disagrees with its
        /// type's argument count is not imported, matching the local function
        /// path's symmetry check.
        #[test]
        fn gleam_dependency_arity_mismatch_is_not_imported() {
            use erly_syntax::gleam_cache::types::References;
            let atoms = AtomTable::with_bootstrap();

            let dep_values = BTreeMap::from([(
                "combine".to_owned(),
                module_fn(
                    "gdep",
                    "combine",
                    2,
                    gleam_fn(vec![gleam_int(), gleam_int(), gleam_int()]),
                ),
            )]);
            let dep = iface("gdep", dep_values, References::default());

            let main_values = BTreeMap::new();
            let mut references = References::default();
            references
                .value_references
                .insert(("gdep".to_owned(), "combine".to_owned()), Vec::new());
            let main = iface("gmain", main_values, references);

            let mut builder = TableBuilder::new("gmain@side".to_owned());
            let exports_map: HashMap<(u32, u8), u32> = HashMap::new();
            apply_gleam_interface(&mut builder, &main, &[&dep], &exports_map, &atoms);
            assert!(
                builder.typed_imports.is_empty(),
                "an arity/type mismatch must not become an import contract"
            );

            let dep_values = BTreeMap::from([(
                "combine".to_owned(),
                module_fn(
                    "gdep",
                    "combine",
                    2,
                    gleam_fn(vec![gleam_int(), gleam_int()]),
                ),
            )]);
            let dep = iface("gdep", dep_values, References::default());
            let mut builder = TableBuilder::new("gmain@side".to_owned());
            apply_gleam_interface(&mut builder, &main, &[&dep], &exports_map, &atoms);
            assert_eq!(builder.typed_imports.len(), 1);
            assert_eq!(builder.typed_imports[0].arity, 2);
        }

        /// A `Var::Link` chain longer than the shared resolution cap resolves
        /// to the innermost reachable value instead of recursing without
        /// bound; summary, fingerprint, and rendering all decline the same
        /// chain instead of peeking past the cap.
        #[test]
        fn long_gleam_link_chains_resolve_within_the_shared_cap() {
            let mut ty = gleam_int();
            for _ in 0..(GLEAM_LINK_DEPTH_CAP + 8) {
                ty = GleamType::Var {
                    type_: Box::new(GleamTypeVar::Link {
                        type_: Box::new(ty),
                    }),
                };
            }
            let resolved = unwrap_gleam_type(&ty);
            assert!(
                matches!(resolved, GleamType::Var { .. }),
                "the walk stops at the cap on the outermost unresolvable var"
            );
            // Rendering the capped var is bounded output, not a hang.
            let rendered = render_gleam_type(&ty, 0);
            assert_eq!(rendered, "term()");
            // The fingerprint walk stops at the same cap: the unresolved
            // chain encodes as a variable, never as the `Int` it links to.
            let mut out = Vec::new();
            write_canonical_gleam_type(&ty, &mut HashMap::new(), &mut out, 0);
            assert_eq!(out, b"*");

            // A chain within the cap still resolves through to `Int` in all
            // three walks.
            let mut short = gleam_int();
            for _ in 0..3 {
                short = GleamType::Var {
                    type_: Box::new(GleamTypeVar::Link {
                        type_: Box::new(short),
                    }),
                };
            }
            let mut out = Vec::new();
            write_canonical_gleam_type(&short, &mut HashMap::new(), &mut out, 0);
            assert_eq!(out, b"I");
        }

        /// Named-argument, tuple-member, and function-part rendering stops at
        /// the same structural depth as the fingerprint walk: deep nesting
        /// produces bounded `...` output instead of unbounded recursion.
        #[test]
        fn gleam_render_stops_at_the_structural_depth_cap() {
            let mut ty = gleam_int();
            for _ in 0..12 {
                ty = GleamType::Tuple { elements: vec![ty] };
            }
            let rendered = render_gleam_type(&ty, 0);
            assert!(
                rendered.contains("..."),
                "deep nesting must truncate: {rendered}"
            );
            assert!(rendered.len() < 128, "bounded output, got {rendered}");
        }

        /// A compressed `"Dbgi"` payload whose declared uncompressed size
        /// disagrees with the inflated bytes is declined as
        /// [`DebugInfo::Empty`] before any parse, matching the generic ETF
        /// reader's envelope policy; the same stream with the exact declared
        /// size parses to the Erlang backend.
        #[test]
        fn slim_dbgi_declared_size_mismatch_returns_empty() {
            use std::io::Write as _;

            // `{debug_info_v1, erl_abstract_code, {[{spec, nil}], nil}}`:
            // the `spec` needle passes the interest gate, and the reader
            // keeps zero attribute forms from the forms list.
            let mut body = Vec::new();
            body.extend_from_slice(&[104, 3]);
            body.extend_from_slice(&[
                119, 13, b'd', b'e', b'b', b'u', b'g', b'_', b'i', b'n', b'f', b'o', b'_', b'v',
                b'1',
            ]);
            body.extend_from_slice(&[
                119, 17, b'e', b'r', b'l', b'_', b'a', b'b', b's', b't', b'r', b'a', b'c', b't',
                b'_', b'c', b'o', b'd', b'e',
            ]);
            body.extend_from_slice(&[
                104, 2, 108, 0, 0, 0, 1, 104, 2, 119, 4, b's', b'p', b'e', b'c', 106, 106, 106,
            ]);
            body.push(106);
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(&body).unwrap();
            let compressed = enc.finish().unwrap();

            let mut raw = vec![131, 80];
            raw.extend_from_slice(&(body.len() as u32).to_be_bytes());
            raw.extend_from_slice(&compressed);
            assert!(matches!(
                decode_slim_dbgi(&raw),
                Some(DebugInfo::Erlang { .. })
            ));

            // One byte over the declared size: the inflated stream is valid,
            // so only the envelope equality check can decline it.
            raw[2..6].copy_from_slice(&((body.len() as u32) + 1).to_be_bytes());
            assert!(matches!(decode_slim_dbgi(&raw), Some(DebugInfo::Empty)));
        }

        /// The eager Elixir struct scan enforces the same declared-size
        /// equality as the lazy decoder: a compressed envelope whose size is
        /// one byte off declines before any parse, while the exact size
        /// yields the struct keys.
        #[test]
        fn eager_elixir_struct_scan_enforces_declared_size() {
            use std::io::Write as _;

            // `{debug_info_v1, elixir_erl,
            //   {elixir_v1, #{struct => [#{field => size}]}, nil}}`.
            let mut term = Vec::new();
            term.extend_from_slice(&[104, 3]);
            term.extend_from_slice(&[
                119, 13, b'd', b'e', b'b', b'u', b'g', b'_', b'i', b'n', b'f', b'o', b'_', b'v',
                b'1',
            ]);
            term.extend_from_slice(&[
                119, 10, b'e', b'l', b'i', b'x', b'i', b'r', b'_', b'e', b'r', b'l',
            ]);
            term.extend_from_slice(&[104, 3]);
            term.extend_from_slice(&[119, 9, b'e', b'l', b'i', b'x', b'i', b'r', b'_', b'v', b'1']);
            term.extend_from_slice(&[
                116, 0, 0, 0, 1, 119, 6, b's', b't', b'r', b'u', b'c', b't', 108, 0, 0, 0, 1, 116,
                0, 0, 0, 1, 119, 5, b'f', b'i', b'e', b'l', b'd', 119, 4, b's', b'i', b'z', b'e',
                106, 106,
            ]);
            term.push(106);

            let keys = Some(vec!["__struct__".to_owned(), "size".to_owned()]);
            let mut exact = vec![131];
            exact.extend_from_slice(&term);
            assert_eq!(extract_elixir_struct_field_names_slim(&exact), keys);

            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(&term).unwrap();
            let compressed = enc.finish().unwrap();

            let mut exact_compressed = vec![131, 80];
            exact_compressed.extend_from_slice(&(term.len() as u32).to_be_bytes());
            exact_compressed.extend_from_slice(&compressed);
            assert_eq!(
                extract_elixir_struct_field_names_slim(&exact_compressed),
                keys
            );

            let mut wrong_size = vec![131, 80];
            wrong_size.extend_from_slice(&((term.len() as u32) + 1).to_be_bytes());
            wrong_size.extend_from_slice(&compressed);
            assert_eq!(extract_elixir_struct_field_names_slim(&wrong_size), None);
        }
    }
}

#[cfg(feature = "loader")]
pub use loader_distill::*;
