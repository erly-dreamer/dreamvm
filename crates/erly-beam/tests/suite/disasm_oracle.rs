//! ADR 0008 differential oracle for erly-beam.
//!
//! For each committed fixture the test does two things and compares
//! them structurally:
//!   1. parses the `.beam` and runs our `disassemble`;
//!   2. decodes the committed oracle hex (`term_to_binary` of
//!      `beam_disasm:file/1`) into a `erly_etf::Term`.
//!
//! The oracle is hand-maintained alongside its fixtures; see the header
//! of `tests/fixtures/beam_disasm_oracle.toml` for the regeneration
//! recipe.
//!
//! ## Why an adapter, and what it bridges
//!
//! `beam_disasm` and erly-beam decode the same bytes into two
//! deliberately different operand models (scope doc, "Notes on design
//! choices"):
//!
//!   - erly keeps operands in faithful wire order in a flat
//!     `Vec<Operand>`. `Instruction { op, args }`.
//!   - `beam_disasm`'s `resolve_inst` reshapes a *bounded* set of
//!     instruction families into per-family tuples: it pulls out fail
//!     labels (`{test,Name,Fail,Args}`), live counts
//!     (`{gc_bif,Name,Fail,Live,Args,Dst}`), decodes field-flag
//!     bitmasks to atom lists, drops the `bs_put_string` offset, and
//!     wraps z=1 lists as `{list,L}`. Everything else is emitted as
//!     `{Name, Arg1..ArgN}` already in wire order.
//!
//! The adapter projects BOTH models onto a neutral [`Cmp`] value and
//! compares them. For unreshaped instructions the projection is a
//! straight per-operand map. For each reshaped family the adapter has
//! an explicit handler that recovers the wire-order operands from
//! `beam_disasm`'s tuple (or, where the reshape is genuinely lossy --
//! decoded field flags, the dropped string offset, the resolved type
//! index -- compares the recoverable subset and documents the
//! exclusion). Every reshape handler cites the `resolve_inst` clause it
//! reverses (line numbers are for the pinned OTP source,
//! `lib/compiler/src/beam_disasm.erl`, OTP 29).
//!
//! For `z=5` typed registers, both sides resolve the Type-table summary:
//! `beam_disasm` emits `{tr,Reg,TypeTerm}`, while erly keeps the raw type
//! index plus the decoded summary in `TypedReg`. The adapter compares the
//! register operand and the decoded summary; the raw type index has no
//! reference counterpart and is deliberately not compared.
//! See `resolve_arg(#tr{r=Reg})` ~1426.
//!
//! Note on `line` instructions: OTP 29 `beam_disasm:file/1` emits
//! `{line,[{location,File,Line}]}` for real locations and `{line,[]}`
//! for the no-location sentinel. Erly keeps the raw line-table index in
//! `args` and exposes the resolved `SourceLocation` separately, so the
//! adapter compares that side channel for `line`.

use erly_beam::ParsedBeam;
use erly_beam::disasm::{
    Alloc, AllocKind, Atom, BeamType, BeamTypeBound, BeamTypeKind, BeamTypeRange, Instruction,
    Lambda, Operand, SourceLocation, disassemble,
};
use erly_etf::{Term, decode_with_prefix};

const ORACLE_TOML: &str = include_str!("../fixtures/beam_disasm_oracle.toml");

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    path: String,
    disasm_hex: String,
}

fn read_fixture(rel_path: &str) -> Vec<u8> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let mut full = std::path::PathBuf::from(manifest_dir);
    // Pop "crates/erly-beam" -> workspace root.
    full.pop();
    full.pop();
    full.push(rel_path);
    std::fs::read(&full).unwrap_or_else(|e| panic!("failed to read fixture {rel_path}: {e}"))
}

fn hex_decode(fixture: &str, s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        panic!(
            "{fixture}: oracle hex has odd length {} (need hex digit pairs)",
            bytes.len()
        );
    }
    fn digit(fixture: &str, byte_offset: usize, b: u8) -> u8 {
        match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => panic!(
                "{fixture}: oracle hex byte {byte_offset} is not a hex digit ({:#04x})",
                b
            ),
        }
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let byte_offset = 2 * i;
        let hi = digit(fixture, byte_offset, pair[0]);
        let lo = digit(fixture, byte_offset + 1, pair[1]);
        out.push((hi << 4) | lo);
    }
    out
}

// ---------------------------------------------------------------------
// Neutral comparison value
// ---------------------------------------------------------------------

/// A single operand projected to a representation both models can
/// produce. The granularity is deliberate: it captures everything the
/// two decoders genuinely agree on (register kind + number, atom
/// string, integer / float value, resolved external-function MFA,
/// resolved string bytes, literal term, alloc-list, list contents,
/// lambda MFA + old_uniq) and nothing they cannot (field flags decoded
/// only on one side, the type index resolved only on the other).
#[derive(Debug, Clone, PartialEq)]
enum Cmp {
    X(u32),
    Y(u32),
    Fr(u32),
    Label(u32),
    /// Atom string, or the nil atom (`None`).
    Atom(Option<String>),
    Int(i64),
    /// An inline integer beyond `i64`: our `Operand::BigInteger` and
    /// `beam_disasm`'s `{integer, BigInt}` (or a bare `BigInt` in a
    /// resolved-`u` position). Compared on the normalized
    /// `(sign, little-endian magnitude)` so the two wire-derived shapes
    /// agree. Sign is dropped for a zero magnitude (canonical zero is
    /// `+0`).
    Big(erly_etf::Sign, Vec<u8>),
    /// Float compared by bit pattern (both sides come from the same
    /// 8 wire bytes).
    Float(u64),
    /// A literal term, compared by its ETF byte encoding: both sides
    /// decode to `erly_etf::Term` graphs built through different paths
    /// (our literal table vs `term_to_binary` of the reference side),
    /// so equality is asserted on the re-encoded bytes rather than on
    /// graph construction.
    Literal(Vec<u8>),
    /// Resolved `bs_put_string` / `bs_match_string` / `bs_create_bin`
    /// string-table bytes.
    Str(Vec<u8>),
    /// Resolved external-function reference `{module, function, arity}`.
    ExtFunc(String, String, u32),
    /// A nested z=1 list of operands.
    List(Vec<Cmp>),
    /// A z=3 allocation list: `(kind, value)` pairs, kind 0/1/2.
    Alloc(Vec<(u8, u64)>),
    /// A resolved lambda: `(module, function, arity, old_uniq)`, the
    /// fields the generic projection carries. The per-opcode
    /// make_fun comparators check more: `cmp_lambda_mfa` additionally
    /// compares the reference `OldIndex` (the legacy fun ordinal the
    /// tuple carries; distinct from the FunT row's current `index`
    /// field, which `beam_disasm` drops) and `OldUniq` against the
    /// resolved lambda, `cmp_make_fun2` also checks `NumFree` (present
    /// in the reference `{make_fun2,{M,F,A},OldIndex,OldUniq,NumFree}`
    /// tuple), and `cmp_make_fun3` checks the destination and
    /// environment instead. The smoke/unit tests cover FunT decode of
    /// the remaining fields.
    Lambda(String, String, u32, u32),
    /// A character (`h` tag). Rare; kept for completeness.
    Char(u32),
    /// A typed register: resolved register plus decoded Type-table summary.
    TypedReg(Box<Cmp>, BeamType),
    /// Decoded binary-syntax field flags from `decode_field_flags/1`
    /// (beam_disasm.erl:1496-1505). The sorted flag list: a subset of
    /// `["little","native","signed"]`. Compared on both sides after
    /// decoding the `{u,N}` wire integer or the `{field_flags,[...]}` term.
    FieldFlags(Vec<String>),
}

// ---------------------------------------------------------------------
// Project our Operand onto Cmp
// ---------------------------------------------------------------------

fn our_operand(op: &Operand) -> Cmp {
    match op {
        // `u` is unsigned, so it outruns `Cmp::Int`'s i64 at 2^63 while
        // still fitting a word; beam_disasm.erl hands back a bignum
        // there, so project to the same shape rather than wrapping.
        Operand::U(n) => match i64::try_from(*n) {
            Ok(v) => Cmp::Int(v),
            Err(_) => Cmp::Big(
                erly_etf::Sign::Positive,
                trim_le_digits(n.to_le_bytes().to_vec()),
            ),
        },
        // beam_disasm.erl keeps an out-of-word `u` as a plain Erlang
        // bignum (a `bs_match` bit size past u64, e.g.
        // `{ensure_exactly,18446744073709551624}`), so it lands on the
        // same projection as an `i`-tag bignum.
        Operand::UOverflow(b) => normalize_bigint(b),
        Operand::Integer(n) => Cmp::Int(*n),
        Operand::BigInteger(b) => normalize_bigint(b),
        Operand::Atom(Some(a)) => Cmp::Atom(Some(a.as_str().to_string())),
        Operand::Atom(None) => Cmp::Atom(None),
        Operand::XReg(n) => Cmp::X(*n),
        Operand::YReg(n) => Cmp::Y(*n),
        Operand::Label(n) => Cmp::Label(*n),
        Operand::Char(n) => Cmp::Char(*n),
        Operand::Float(f) => Cmp::Float(f.to_bits()),
        Operand::List(items) => Cmp::List(items.iter().map(our_operand).collect()),
        Operand::FloatReg(n) => Cmp::Fr(*n),
        Operand::AllocList(allocs) => Cmp::Alloc(allocs.iter().map(our_alloc).collect()),
        // beam_disasm renders a z=4 literal whose value is a float as
        // `{float,F}`, NOT `{literal,F}` (decode_z_tagged ~698-704). Our
        // decoder keeps it as Literal(Term::Float). Normalise a
        // float-valued literal to Cmp::Float so the two views agree;
        // every other literal compares by ETF encoding.
        Operand::Literal {
            value: Term::Float(f),
            ..
        } => Cmp::Float(f.value().to_bits()),
        Operand::Literal { value, .. } => Cmp::Literal(encode_term(value)),
        Operand::TypedReg { reg, typ, .. } => {
            Cmp::TypedReg(Box::new(our_operand(reg)), typ.clone())
        }
        Operand::ExtFunc {
            module,
            function,
            arity,
        } => Cmp::ExtFunc(
            module.as_str().to_string(),
            function.as_str().to_string(),
            *arity,
        ),
        Operand::String(bytes) => Cmp::Str(bytes.clone()),
        Operand::Lambda(l) => our_lambda(l),
    }
}

fn our_alloc(a: &Alloc) -> (u8, u64) {
    let kind = match a.kind {
        AllocKind::Words => 0,
        AllocKind::Floats => 1,
        AllocKind::Funs => 2,
    };
    (kind, a.value)
}

fn our_lambda(l: &Lambda) -> Cmp {
    Cmp::Lambda(
        l.module.as_str().to_string(),
        l.function.as_str().to_string(),
        l.arity,
        l.old_uniq,
    )
}

/// Extract an `i64` from a `BigInt` for positions that are structurally
/// `i64`-bounded (function arity, Type-table numeric bound), panicking
/// if a value somehow does not fit. Unlike an inline operand, these
/// positions never legitimately carry a beyond-`i64` value, so a panic
/// here is the correct fail-loud on an unexpected oracle shape.
fn bigint_to_i64(b: &erly_etf::BigInt) -> i64 {
    match normalize_bigint(b) {
        Cmp::Int(v) => v,
        other => panic!("BigInt out of i64 range in an i64-bounded position: {other:?}"),
    }
}

fn encode_term(t: &Term) -> Vec<u8> {
    let mut out = Vec::new();
    erly_etf::encode_term(t, &mut out);
    out
}

/// Project an `erly_etf::BigInt` (sign + little-endian base-256 digits)
/// onto a neutral [`Cmp`], normalizing so the two wire-derived shapes
/// compare equal regardless of trailing-zero digit padding.
///
/// A `BigInt` whose magnitude fits `i64` is mapped to [`Cmp::Int`] so it
/// compares equal to a `{u,N}` / small `{integer,N}` from the other
/// side; only a genuine beyond-`i64` magnitude becomes [`Cmp::Big`].
/// This matters because `beam_disasm` resolves some small `{u,N}`
/// counts to bare integers that arrive here as `SmallInteger`, while a
/// real bignum operand arrives as `Term::BigInt` -- both must line up
/// against our side.
fn normalize_bigint(b: &erly_etf::BigInt) -> Cmp {
    // Trim trailing-zero (most-significant) digits to canonical form.
    let digits = trim_le_digits(b.digits.clone());
    // A magnitude needing more than 8 digits cannot fit i64; compare it
    // as a true bignum without risking i128 overflow on huge values.
    if digits.len() > 8 {
        return Cmp::Big(b.sign, digits);
    }
    let magnitude: i128 = digits
        .iter()
        .enumerate()
        .map(|(i, &d)| (d as i128) << (8 * i))
        .sum();
    let signed = match b.sign {
        erly_etf::Sign::Negative => -magnitude,
        _ => magnitude,
    };
    match i64::try_from(signed) {
        Ok(v) => Cmp::Int(v),
        // 8-digit magnitude that still overflows i64 (e.g. 2^63..2^64).
        // Zero fits i64, so sign is real here.
        Err(_) => Cmp::Big(b.sign, digits),
    }
}

/// Drop trailing-zero (most-significant) digits from a little-endian
/// base-256 magnitude so two encodings of the same value compare equal.
fn trim_le_digits(mut digits: Vec<u8>) -> Vec<u8> {
    while digits.last() == Some(&0) {
        digits.pop();
    }
    digits
}

// ---------------------------------------------------------------------
// Project a beam_disasm operand Term onto Cmp
// ---------------------------------------------------------------------

/// Map one `beam_disasm` resolved-argument term to [`Cmp`].
///
/// `resolve_arg` (~1424) leaves `{x,N}`, `{y,N}`, `{fr,N}`, `{f,N}`,
/// `{atom,A}`, `{float,F}`, `{literal,T}`, `nil` as-is; turns `{u,N}`
/// into the bare integer `N` and `{i,N}` into `{integer,N}`. A typed
/// register stays `{tr,Reg,Type}` (here a 3-tuple `#tr` record
/// flattened by term_to_binary).
fn ref_operand(t: &Term) -> Cmp {
    match t {
        // Bare integer: a resolved {u,N} (or, in a list position, a
        // count). Compared as an integer; our side carries U(n).
        Term::SmallInteger(n) => Cmp::Int(*n as i64),
        Term::Integer(n) => Cmp::Int(*n as i64),
        Term::BigInt(b) => normalize_bigint(b),
        Term::Atom(a) => Cmp::Atom(Some(a.as_str().to_string())),
        // beam_disasm uses the bare atom `nil` for {a,0}; our decoder
        // produces Atom(None). term_to_binary encodes `nil` as an atom,
        // so it arrives here as Atom("nil") -- normalise to Atom(None)
        // so the two nil spellings compare equal.
        Term::Float(f) => Cmp::Float(f.value().to_bits()),
        Term::Nil => Cmp::List(Vec::new()),
        Term::Tuple(elems) => ref_tuple_operand(elems),
        Term::List { elements, tail } => {
            assert!(matches!(**tail, Term::Nil), "improper operand list: {t:?}");
            Cmp::List(elements.iter().map(ref_operand).collect())
        }
        Term::Binary(bytes) => Cmp::Str(bytes.clone()),
        other => panic!("unexpected beam_disasm operand term: {other:?}"),
    }
}

/// A tuple-shaped `beam_disasm` operand: one of the tagged forms
/// `{x|y|fr|f|atom|float|literal,...}`, `{extfunc,M,F,A}`,
/// `{string,Bin}`, `{list,L}`, `{integer,N}`, `{alloc,L}`, or a `#tr`
/// typed-register record.
/// Narrow a reference signed integer to `u32`, rejecting values outside
/// the target domain instead of letting a cast fabricate another value.
fn narrow_ref_u32(t: &Term, what: &str) -> u32 {
    let value = int_of(t);
    u32::try_from(value).unwrap_or_else(|_| panic!("{what} {value} outside the u32 domain"))
}

fn ref_tuple_operand(elems: &[Term]) -> Cmp {
    let tag = match elems.first() {
        Some(Term::Atom(a)) => a.as_str(),
        _ => panic!("operand tuple without an atom tag: {elems:?}"),
    };
    match (tag, &elems[1..]) {
        ("x", [n]) => Cmp::X(narrow_ref_u32(n, "{x,..} register")),
        ("y", [n]) => Cmp::Y(narrow_ref_u32(n, "{y,..} register")),
        ("fr", [n]) => Cmp::Fr(narrow_ref_u32(n, "{fr,..} register")),
        ("f", [n]) => Cmp::Label(narrow_ref_u32(n, "{f,..} label")),
        ("atom", [Term::Atom(a)]) => Cmp::Atom(Some(a.as_str().to_string())),
        ("integer", [Term::SmallInteger(n)]) => Cmp::Int(*n as i64),
        ("integer", [Term::Integer(n)]) => Cmp::Int(*n as i64),
        ("integer", [Term::BigInt(b)]) => normalize_bigint(b),
        ("float", [Term::Float(f)]) => Cmp::Float(f.value().to_bits()),
        ("char", [n]) => Cmp::Char(narrow_ref_u32(n, "{char,..} codepoint")),
        // {literal,T}: compare by ETF-encoding T (matches our side,
        // which encodes its resolved literal term).
        ("literal", [t]) => Cmp::Literal(encode_term(t)),
        // {string,Bin}: resolved string-table bytes. beam_disasm's
        // resolve_inst emits `binary_to_list` output, so a nonempty
        // string may also arrive as a charlist.
        ("string", [Term::Binary(bytes)]) => Cmp::Str(bytes.clone()),
        ("string", [Term::List { elements, tail }]) if matches!(**tail, Term::Nil) => {
            let mut bytes = Vec::with_capacity(elements.len());
            for element in elements {
                let value = int_of(element);
                let byte = u8::try_from(value).unwrap_or_else(|_| {
                    panic!("{{string,..}} element {value} outside the u8 domain")
                });
                bytes.push(byte);
            }
            Cmp::Str(bytes)
        }
        ("string", [Term::Nil]) => Cmp::Str(Vec::new()),
        ("extfunc", [Term::Atom(m), Term::Atom(f), arity]) => Cmp::ExtFunc(
            m.as_str().to_string(),
            f.as_str().to_string(),
            narrow_ref_u32(arity, "{extfunc,..} arity"),
        ),
        // {list,L}: a z=1 list wrapped by beam_disasm.
        ("list", [Term::List { elements, tail }]) => {
            assert!(matches!(**tail, Term::Nil), "improper {{list,..}}");
            Cmp::List(elements.iter().map(ref_operand).collect())
        }
        ("list", [Term::Nil]) => Cmp::List(Vec::new()),
        ("tr", [reg, ty]) => Cmp::TypedReg(Box::new(ref_operand(reg)), ref_beam_type(ty)),
        // {alloc,[{words,W},{floats,F},{funs,Fu}]}: z=3 alloc-list as it
        // appears in test_heap / allocate_heap.
        ("alloc", [Term::List { elements, tail }]) => {
            assert!(matches!(**tail, Term::Nil), "improper {{alloc,..}}");
            Cmp::Alloc(elements.iter().map(ref_alloc_entry).collect())
        }
        // {field_flags,[Flag...]}: decoded bit-syntax flags from
        // decode_field_flags/1 (beam_disasm.erl:1496-1505). The flag
        // atoms are a subset of [little, signed, native].
        ("field_flags", [Term::List { elements, tail }]) => {
            assert!(matches!(**tail, Term::Nil), "improper {{field_flags,..}}");
            let mut flags: Vec<String> = elements
                .iter()
                .map(|t| match t {
                    Term::Atom(a) => a.as_str().to_string(),
                    other => panic!("field_flags element not atom: {other:?}"),
                })
                .collect();
            flags.sort();
            Cmp::FieldFlags(flags)
        }
        ("field_flags", [Term::Nil]) => Cmp::FieldFlags(Vec::new()),
        other => panic!("unrecognised beam_disasm operand tuple {tag:?}: {other:?}"),
    }
}

fn ref_alloc_entry(t: &Term) -> (u8, u64) {
    match t {
        Term::Tuple(pair) if pair.len() == 2 => {
            let kind = match &pair[0] {
                Term::Atom(a) => match a.as_str() {
                    "words" => 0,
                    "floats" => 1,
                    "funs" => 2,
                    other => panic!("unknown alloc kind {other}"),
                },
                other => panic!("alloc entry tag not an atom: {other:?}"),
            };
            let value = int_of(&pair[1]);
            let count = u64::try_from(value)
                .unwrap_or_else(|_| panic!("alloc entry count {value} is negative"));
            (kind, count)
        }
        other => panic!("alloc entry not a pair: {other:?}"),
    }
}

fn int_of(t: &Term) -> i64 {
    match t {
        Term::SmallInteger(n) => *n as i64,
        Term::Integer(n) => *n as i64,
        Term::BigInt(b) => bigint_to_i64(b),
        other => panic!("expected integer, got {other:?}"),
    }
}

/// Normalise the two nil spellings: beam_disasm's bare `nil` atom (and
/// our `Atom(None)`) both mean the nil atom operand.
fn normalise_nil(c: Cmp) -> Cmp {
    match c {
        Cmp::Atom(Some(s)) if s == "nil" => Cmp::Atom(None),
        Cmp::List(items) => Cmp::List(items.into_iter().map(normalise_nil).collect()),
        Cmp::TypedReg(reg, typ) => Cmp::TypedReg(Box::new(normalise_nil(*reg)), typ),
        other => other,
    }
}

fn ref_beam_type(t: &Term) -> BeamType {
    match t {
        Term::Atom(a) if a.as_str() == "any" => BeamType {
            // The any type admits every kind, listed in the same
            // canonical order [`type_kind_order`] ranks unions by.
            kinds: TYPE_KIND_ORDER.to_vec(),
            numeric_range: None,
            bitstring_unit: Some(1),
        },
        Term::Atom(a) => match a.as_str() {
            "pid" => beam_type(vec![BeamTypeKind::Pid], None, None),
            "port" => beam_type(vec![BeamTypeKind::Port], None, None),
            "reference" => beam_type(vec![BeamTypeKind::Reference], None, None),
            "nil" => beam_type(vec![BeamTypeKind::Nil], None, None),
            other => panic!("unsupported bare type atom {other}"),
        },
        Term::Tuple(elems) => ref_beam_type_tuple(elems),
        other => panic!("unexpected beam_disasm type term: {other:?}"),
    }
}

fn ref_beam_type_tuple(elems: &[Term]) -> BeamType {
    let tag = match elems.first() {
        Some(Term::Atom(a)) => a.as_str(),
        _ => panic!("type tuple without an atom tag: {elems:?}"),
    };
    match (tag, &elems[1..]) {
        ("t_atom", [_]) => beam_type(vec![BeamTypeKind::Atom], None, None),
        ("t_bs_matchable" | "t_bitstring", [unit]) => {
            let value = int_of(unit);
            let unit16 = u16::try_from(value)
                .unwrap_or_else(|_| panic!("bitstring unit {value} outside the u16 domain"));
            beam_type(vec![BeamTypeKind::Bitstring], None, Some(unit16))
        }
        ("t_cons", [_, _]) => beam_type(vec![BeamTypeKind::Cons], None, None),
        ("t_float", [_]) => beam_type(vec![BeamTypeKind::Float], None, None),
        ("t_fun", [_, _, _]) => beam_type(vec![BeamTypeKind::Fun], None, None),
        ("t_integer", [range]) => {
            beam_type(vec![BeamTypeKind::Integer], ref_numeric_range(range), None)
        }
        ("t_number", [range]) => beam_type(
            vec![BeamTypeKind::Float, BeamTypeKind::Integer],
            ref_numeric_range(range),
            None,
        ),
        ("t_map", [_, _]) => beam_type(vec![BeamTypeKind::Map], None, None),
        ("t_tuple", [_, _, _]) => beam_type(vec![BeamTypeKind::Tuple], None, None),
        ("t_record", [_, _]) => beam_type(vec![BeamTypeKind::NativeRecord], None, None),
        ("t_union", [atom, list, number, tuple_set, native_record_set, other]) => {
            ref_union_type([atom, list, number, tuple_set, native_record_set, other])
        }
        other => panic!("unrecognised beam_disasm type tuple {tag:?}: {other:?}"),
    }
}

fn ref_union_type(parts: [&Term; 6]) -> BeamType {
    let mut kinds = Vec::new();
    let mut numeric_range = None;
    let mut bitstring_unit = None;
    for part in parts {
        if is_none_type(part) {
            continue;
        }
        let part_type = ref_beam_type(part);
        for kind in part_type.kinds {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        if part_type.numeric_range.is_some() {
            numeric_range = part_type.numeric_range;
        }
        if part_type.bitstring_unit.is_some() {
            bitstring_unit = part_type.bitstring_unit;
        }
    }
    kinds.sort_by_key(type_kind_order);
    beam_type(kinds, numeric_range, bitstring_unit)
}

fn is_none_type(t: &Term) -> bool {
    matches!(t, Term::Atom(a) if a.as_str() == "none")
}

/// The single ordering authority for reference type kinds: the
/// canonical sequence the any-type projection lists and the sort key
/// `ref_union_type` ranks merged kinds by.
const TYPE_KIND_ORDER: [BeamTypeKind; 13] = [
    BeamTypeKind::Atom,
    BeamTypeKind::Bitstring,
    BeamTypeKind::Cons,
    BeamTypeKind::Float,
    BeamTypeKind::Fun,
    BeamTypeKind::Integer,
    BeamTypeKind::Map,
    BeamTypeKind::Nil,
    BeamTypeKind::Pid,
    BeamTypeKind::Port,
    BeamTypeKind::Reference,
    BeamTypeKind::Tuple,
    BeamTypeKind::NativeRecord,
];

fn type_kind_order(kind: &BeamTypeKind) -> u8 {
    TYPE_KIND_ORDER
        .iter()
        .position(|ordered| ordered == kind)
        .expect("every BeamTypeKind has an order") as u8
}

fn ref_numeric_range(t: &Term) -> Option<BeamTypeRange> {
    match t {
        Term::Atom(a) if a.as_str() == "any" => None,
        Term::Tuple(bounds) if bounds.len() == 2 => Some(BeamTypeRange {
            low: ref_bound(&bounds[0]),
            high: ref_bound(&bounds[1]),
        }),
        other => panic!("unexpected numeric range term: {other:?}"),
    }
}

fn ref_bound(t: &Term) -> BeamTypeBound {
    match t {
        Term::Atom(a) if a.as_str() == "-inf" => BeamTypeBound::NegInf,
        Term::Atom(a) if a.as_str() == "+inf" => BeamTypeBound::PosInf,
        Term::SmallInteger(n) => BeamTypeBound::Value(i64::from(*n)),
        Term::Integer(n) => BeamTypeBound::Value(i64::from(*n)),
        Term::BigInt(b) => BeamTypeBound::Value(bigint_to_i64(b)),
        other => panic!("unexpected type bound term: {other:?}"),
    }
}

fn beam_type(
    kinds: Vec<BeamTypeKind>,
    numeric_range: Option<BeamTypeRange>,
    bitstring_unit: Option<u16>,
) -> BeamType {
    BeamType {
        kinds,
        numeric_range,
        bitstring_unit,
    }
}

// ---------------------------------------------------------------------
// Per-instruction comparison
// ---------------------------------------------------------------------

/// A `beam_disasm` instruction is either a bare atom (e.g. `return`,
/// `send`) or a tuple `{Name, ...}`. Returns `(name, rest_terms)`.
fn ref_inst_parts(t: &Term) -> (&str, &[Term]) {
    match t {
        Term::Atom(a) => (a.as_str(), &[]),
        Term::Tuple(elems) => match elems.first() {
            Some(Term::Atom(a)) => (a.as_str(), &elems[1..]),
            _ => panic!("instruction tuple without an atom name: {t:?}"),
        },
        other => panic!("instruction is neither atom nor tuple: {other:?}"),
    }
}

/// Project our instruction's operands onto [`Cmp`], nil-normalised.
/// Only the comparison branches that consume the projected list call
/// this; reshaped-family handlers read the raw `Operand`s instead.
fn project_our_args(ours: &Instruction) -> Vec<Cmp> {
    ours.args
        .iter()
        .map(|o| normalise_nil(our_operand(o)))
        .collect()
}

/// Compare one instruction. Returns `Ok(())` on agreement, or an
/// `Err(String)` locating the divergence. `ours` is our decoded
/// instruction; `their_inst` is the matching `beam_disasm` term.
///
/// The opcode name is the join key. For unreshaped opcodes the operand
/// lists are compared directly. Reshaped families have explicit
/// handlers below, each citing the `resolve_inst` clause it reverses.
fn compare_inst(
    ours: &Instruction,
    their_inst: &Term,
    our_module: &str,
    label_to_mfa: &std::collections::HashMap<u32, (String, u32)>,
    where_: &str,
) -> Result<(), String> {
    let (their_name, their_rest) = ref_inst_parts(their_inst);
    let our_name = ours.op.name;

    // bif* / gc_bif* / float-arith / raise reshape into {bif,..} /
    // {gc_bif,..}; the opcode names differ. Dispatch on OUR opcode name
    // and assert the reshaped tag matches.
    match our_name {
        // ---- Reshaped: external-call families keep their own name but
        // pull the import out as {extfunc,..}. Our side already upgraded
        // the import operand to ExtFunc, and beam_disasm keeps the wire
        // operand order {call_ext,N,Ext} (N, MFAix), the same order as
        // ours, so a straight compare works. resolve_inst ~880/882/1029.
        // The reference opcode name must match ours: cmp_lists only uses
        // the name in its error text.
        "call_ext" | "call_ext_last" | "call_ext_only" => {
            if our_name != their_name {
                return Err(format!(
                    "{where_}: opcode name mismatch: ours={our_name:?} theirs={their_name:?}"
                ));
            }
            let our = project_our_args(ours);
            cmp_lists(&our, their_name, their_rest, where_)
        }

        // ---- Reshaped: bif0/1/2/3 -> {bif,Name,Fail,Args,Dst}. Our
        // wire order is bif0:[Bif,Reg]; bif1:[F,Bif,A1,Reg];
        // bif2:[F,Bif,A1,A2,Reg]; bif3:[F,Bif,A1,A2,A3,Reg]. We upgraded
        // Bif to ExtFunc, so our operands hold the resolved MFA where
        // beam_disasm holds the bare BifName atom. resolve_inst ~884-899.
        "bif0" | "bif1" | "bif2" | "bif3" => {
            cmp_bif(our_name, &ours.args, their_name, their_rest, where_)
        }

        // ---- Reshaped: gc_bif1/2/3 -> {gc_bif,Name,Fail,Live,Args,Dst}.
        // Our wire order gc_bifN: [F,Live,Bif,A1..,Reg]. resolve_inst
        // ~1157/1161/1169.
        "gc_bif1" | "gc_bif2" | "gc_bif3" => {
            cmp_gc_bif(our_name, &ours.args, their_rest, their_name, where_)
        }

        "line" => cmp_line(ours.location.as_ref(), their_name, their_rest, where_),

        // ---- Float arithmetic fadd/fsub/fmul/fdiv/fnegate ->
        // {bif,Op,Fail,[Args],Dst}. These carry no import (the op name is
        // the opcode name itself), so our operands are plain registers /
        // labels. resolve_inst ~1058-1075.
        "fadd" | "fsub" | "fmul" | "fdiv" | "fnegate" => {
            let our = project_our_args(ours);
            cmp_float_bif(our_name, &our, their_name, their_rest, where_)
        }

        // ---- Reshaped: the test family. Comparison /
        // type-test / bit-syntax-test opcodes reshape to
        // {test, Name, Fail, [Args]} (4-tuple) -- the opcode name moves
        // into position 1 and the fail label is pulled out.
        // resolve_inst ~930-1014 (is_*), ~1014 (test_arity), and
        // is_map at ~1280 (same {test,I,FLbl,Args} shape). has_map_fields
        // is NOT part of this family: its reference shape is the
        // 5-tuple {test,has_map_fields,FLbl,Src,{list,List}}
        // (resolve_inst ~1283-1286), so it has no 4-tuple handler here.
        // Our wire order is
        // [Fail, Args...]. The bs_start_match3 reshape is a 6-tuple
        // {test, Name, Fail, Live, [Args], Dst}; resolve_inst ~1311.
        name if is_test_4tuple(name) => {
            cmp_test_4tuple(our_name, &ours.args, their_name, their_rest, where_)
        }
        "is_any_native_record" => {
            cmp_is_any_native_record(&ours.args, their_name, their_rest, where_)
        }
        "is_native_record" => cmp_is_native_record(&ours.args, their_name, their_rest, where_),
        "is_record_accessible" => {
            cmp_is_record_accessible(&ours.args, their_name, their_rest, where_)
        }
        "get_record_field" => cmp_get_record_field(&ours.args, their_name, their_rest, where_),
        "bs_start_match3" => cmp_bs_start_match3(&ours.args, their_name, their_rest, where_),

        // ---- bs_create_bin falls through to the generic element-wise
        // path: our resolve pass now upgrades {atom,string} segment
        // offsets in the op-list to the resolved bytes (Operand::String),
        // matching beam_disasm's {string,Bin}, so every operand -- the
        // five scalars and the {list, segments} -- compares exactly with
        // no tolerance.

        // ---- bs_match: {bs_match, Fail, Ctx, {commands, Cmds}}. The z=1
        // command list is REGROUPED by resolve_bs_match_commands
        // (beam_disasm.erl ~1465) into per-command tuples
        // ({ensure_at_least,Size,Unit}, {integer,Live,Flags,Size,Unit,Dst},
        // {get_tail,Live,Src,Dst}, ...) and nil flags are decoded to
        // {literal,[]} (resolve_bs_match_flags ~1490). We keep the flat
        // wire-order command list. The adapter FLATTENS beam_disasm's
        // command tuples back to the flat sequence -- tag atom followed
        // by its fields -- and compares against ours, normalising the
        // {literal,[]} <-> nil flags spelling. Nothing is dropped; the
        // regrouping is fully reversible here.
        "bs_match" => cmp_bs_match(&ours.args, their_name, their_rest, where_),

        // Native-record op-list reshapes. beam_disasm unwraps the
        // z=1 list as `{list,List}` and, for put_record, drops the Live
        // operand. The dropped Live count is heap/register bookkeeping;
        // the semantic record operation is still checked operand-for-
        // operand. resolve_inst ~1398-1405.
        "get_record_elements" => {
            cmp_get_record_elements(&ours.args, their_name, their_rest, where_)
        }
        "put_record" => cmp_put_record(&ours.args, their_name, their_rest, where_),

        // ---- make_fun2 -> {make_fun2,{M,F,A},OldIndex,OldUniq,NumFree}.
        //      make_fun3 -> {make_fun3,{M,F,A},OldIndex,OldUniq,Dst,{list,Env}}.
        // resolve_inst ~834/839. Our wire: make_fun2 [Lambda];
        // make_fun3 [Lambda, Dst, EnvList]. The Lambda carries M/F/A,
        // OldIndex, and OldUniq, which we check against the reshaped tuple.
        "make_fun2" => cmp_make_fun2(&ours.args, their_name, their_rest, where_),
        "make_fun3" => cmp_make_fun3(&ours.args, their_name, their_rest, where_),

        // ---- raise (op 108) -> {bif,raise,{f,0},[Reg1,Reg2],{x,0}}.
        // resolve_inst line 1089-1090. Emitted by try-after blocks;
        // our wire has no fail label or destination (they are hardcoded
        // by beam_disasm).
        "raise" => cmp_raise(&ours.args, their_name, their_rest, where_),

        // ---- bs_get_integer2 / bs_get_float2 / bs_get_binary2 ->
        // {test, I, Fail, Live, [Ms,Size,Unit,decode_field_flags(Flags)], Dst}.
        // 6-element tuple. resolve_inst lines 1129-1137.
        "bs_get_integer2" | "bs_get_float2" | "bs_get_binary2" => {
            cmp_bs_get_n(our_name, &ours.args, their_name, their_rest, where_)
        }

        // ---- bs_skip_bits2 -> {test, I, Lbl, [Ms,Arg2,N,flags]}.
        // resolve_inst line 1138-1140.
        "bs_skip_bits2" => cmp_bs_skip_bits2(&ours.args, their_name, their_rest, where_),

        // ---- bs_test_tail2 / bs_test_unit -> {test, I, F, [Ms, N]}.
        // resolve_inst lines 1141-1142, 1187-1188. No flags decoding.
        "bs_test_tail2" | "bs_test_unit" => {
            cmp_bs_test_2(our_name, &ours.args, their_name, their_rest, where_)
        }

        // ---- bs_match_string -> {test, I, F, [Ms, Bits, {string, Bytes}]}.
        // resolve_inst lines 1189-1197. The string bytes are already
        // resolved on our side by the resolve pass.
        "bs_match_string" => cmp_bs_match_string(&ours.args, their_name, their_rest, where_),

        // ---- bs_get_utf8/16/32 -> {test, I, Lbl, [A2,A3,flags,A4]}.
        // resolve_inst lines 1215-1229.
        "bs_get_utf8" | "bs_get_utf16" | "bs_get_utf32" => {
            cmp_bs_get_utf(our_name, &ours.args, their_name, their_rest, where_)
        }

        // ---- bs_skip_utf8/16/32 -> {test, I, Lbl, [A2,A3,flags]}.
        // resolve_inst lines 1218-1231.
        "bs_skip_utf8" | "bs_skip_utf16" | "bs_skip_utf32" => {
            cmp_bs_skip_utf(our_name, &ours.args, their_name, their_rest, where_)
        }

        // ---- call_fun2 with integer lambda-index tag ->
        // {call_fun2, {f,Label}, Arity, Func}.
        // resolve_inst lines 845-854. Our resolve pass upgrades the u
        // integer to Operand::Lambda; beam_disasm replaces it with
        // {f,Label}. Distinguished from the {atom,safe} form by checking
        // whether our first operand is a Lambda.
        "call_fun2" if matches!(ours.args.first(), Some(Operand::Lambda(_))) => {
            cmp_call_fun2_lambda(&ours.args, their_name, their_rest, where_)
        }

        // ---- Local-call families. beam_disasm resolves the target
        // LABEL to its callee MFA via lookup(L,Lbls): {call,N,{M,F,A}},
        // {call_only,N,{M,F,A}}, {call_last,N,{M,F,A},Dealloc}.
        // resolve_inst ~874/876/878. Our decoder keeps the raw fail/target
        // `Label` (the scope doc's resolve-pass does not cover
        // label->MFA local-call resolution). We verify our Label resolves
        // -- via the label->MFA map built from beam_disasm's own function
        // entries -- to the MFA beam_disasm reports, so this is a real
        // differential, not a dropped operand.
        "call" | "call_only" => cmp_local_call(
            ours,
            their_name,
            their_rest,
            our_module,
            label_to_mfa,
            false,
            where_,
        ),
        "call_last" => cmp_local_call(
            ours,
            their_name,
            their_rest,
            our_module,
            label_to_mfa,
            true,
            where_,
        ),

        _ => {
            // Unreshaped (the majority): names must match and operand
            // lists compare element-for-element after projecting both to
            // Cmp. beam_disasm has already applied resolve_arg to each.
            if our_name != their_name {
                return Err(format!(
                    "{where_}: opcode name mismatch: ours={our_name:?} theirs={their_name:?}"
                ));
            }
            let our = project_our_args(ours);
            cmp_lists(&our, their_name, their_rest, where_)
        }
    }
}

/// Compare our projected operand list against beam_disasm's rest-terms
/// (each mapped to Cmp + nil-normalised).
fn cmp_lists(
    our: &[Cmp],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    let theirs: Vec<Cmp> = their_rest
        .iter()
        .map(|t| normalise_nil(ref_operand(t)))
        .collect();
    if our != theirs.as_slice() {
        return Err(format!(
            "{where_}: operand mismatch for {their_name}\n  ours:   {our:?}\n  theirs: {theirs:?}"
        ));
    }
    Ok(())
}

/// bifN comparison. beam_disasm: {bif,BifName,Fail,[Args],Dst}.
/// Our wire order: bif0 [Bif,Reg]; bifN [Fail,Bif,A1..,Reg]. We
/// upgraded the Bif operand to ExtFunc{m,bifname,arity}.
///
/// Comparison scope: the reference tuple carries only the bif *name*
/// atom (`resolve_inst` matches `{extfunc,_Mod,BifName,_Arity}` and
/// drops Mod/Arity), so the name is the compared field. The module and
/// arity it drops are fixed for a BIF import by the opcode family
/// itself (bifN calls an arity-N `erlang` BIF) and are checked here.
/// The fail label, argument list, and destination compare as usual.
fn cmp_bif(
    our_name: &str,
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "bif" {
        return Err(format!(
            "{where_}: {our_name} expected {{bif,..}}, got {their_name}"
        ));
    }
    // their_rest: [Name, Fail, ArgsList, Dst]
    let [their_bifname, their_fail, their_args, their_dst] = their_rest else {
        return Err(format!("{where_}: {{bif,..}} arity {}", their_rest.len()));
    };
    let bifname = atom_str(their_bifname, where_)?;

    // Exact wire shapes: bif0 is [Bif, Dst] with no fail slot, and a
    // fail-carrying bifN has at least one argument. Anything else is a
    // decoder divergence reported as-is.
    let (our_fail, our_bif, our_inner, our_dst) = match (our_name, our_args) {
        ("bif0", [bif, dst]) => (None, bif, &our_args[0..0], dst),
        (name, [fail, bif, inner @ .., dst]) if name.starts_with("bif") && !inner.is_empty() => {
            (Some(fail), bif, inner, dst)
        }
        (name, args) => {
            return Err(format!(
                "{where_}: {name} wire shape {args:?}: expected bif0 [Bif, Dst] or bifN [Fail, Bif, A1.., Dst]"
            ));
        }
    };

    // Bif operand: we upgraded it to ExtFunc; its function name must be
    // the bif name beam_disasm reports, and the fields the reference
    // drops must satisfy the BIF-import invariants.
    let (module, function, arity) = match our_bif {
        Operand::ExtFunc {
            module,
            function,
            arity,
        } => (module, function, *arity),
        other => {
            return Err(format!(
                "{where_}: {our_name} bif operand {other:?} is not a resolved import"
            ));
        }
    };
    if function.as_str() != bifname {
        return Err(format!(
            "{where_}: {our_name} bif operand {function:?} != bif name {bifname:?}"
        ));
    }
    if module.as_str() != "erlang" {
        return Err(format!(
            "{where_}: {our_name} bif import is {module:?}, not erlang"
        ));
    }
    if arity as usize != our_inner.len() {
        return Err(format!(
            "{where_}: {our_name} bif import arity {arity} does not match {} argument(s)",
            our_inner.len()
        ));
    }

    // Fail label.
    match our_fail {
        None => {
            // beam_disasm shows the atom `nofail` for bif0. A fail to
            // read the reference fail operand as an atom is its own
            // shape error, distinct from a non-nofail label.
            match atom_str(their_fail, where_) {
                Ok(name) if name == "nofail" => {}
                Ok(name) => {
                    return Err(format!(
                        "{where_}: bif0 fail expected nofail, got atom {name:?}"
                    ));
                }
                Err(shape) => return Err(shape),
            }
        }
        Some(f) => cmp_one(f, their_fail, where_, "bif fail")?,
    }

    // Argument list + destination.
    cmp_one_to_list(our_inner, their_args, where_, "bif args")?;
    cmp_one(our_dst, their_dst, where_, "bif dst")
}

/// gc_bifN comparison. beam_disasm: {gc_bif,Name,Fail,Live,[Args],Dst}.
/// Our wire order: [F, Live, Bif, A1.., Reg]. resolve_inst ~1157+.
fn cmp_gc_bif(
    our_name: &str,
    our_args: &[Operand],
    their_rest: &[Term],
    their_name: &str,
    where_: &str,
) -> Result<(), String> {
    if their_name != "gc_bif" {
        return Err(format!(
            "{where_}: {our_name} expected {{gc_bif,..}}, got {their_name}"
        ));
    }
    let [
        their_name_atom,
        their_fail,
        their_live,
        their_args,
        their_dst,
    ] = their_rest
    else {
        return Err(format!(
            "{where_}: {{gc_bif,..}} arity {}",
            their_rest.len()
        ));
    };
    let bifname = atom_str(their_name_atom, where_)?;
    // Exact wire shape: gc_bifN is [Fail, Live, Bif, A1.., Dst] with at
    // least one argument (there is no gc_bif0).
    let [our_fail, our_live, our_bif, our_inner @ .., our_dst] = our_args else {
        return Err(format!(
            "{where_}: {our_name} wire shape {our_args:?}: expected [Fail, Live, Bif, A1.., Dst]"
        ));
    };
    if our_inner.is_empty() {
        return Err(format!(
            "{where_}: {our_name} wire shape {our_args:?} carries no argument"
        ));
    }

    // Same import invariants as cmp_bif: the reference tuple drops the
    // module and arity, which must be erlang and the argument count.
    let (module, function, arity) = match our_bif {
        Operand::ExtFunc {
            module,
            function,
            arity,
        } => (module, function, *arity),
        other => {
            return Err(format!(
                "{where_}: {our_name} bif operand {other:?} is not a resolved import"
            ));
        }
    };
    if function.as_str() != bifname {
        return Err(format!(
            "{where_}: {our_name} bif operand {function:?} != bif name {bifname:?}"
        ));
    }
    if module.as_str() != "erlang" {
        return Err(format!(
            "{where_}: {our_name} bif import is {module:?}, not erlang"
        ));
    }
    if arity as usize != our_inner.len() {
        return Err(format!(
            "{where_}: {our_name} bif import arity {arity} does not match {} argument(s)",
            our_inner.len()
        ));
    }
    cmp_one(our_fail, their_fail, where_, "gc_bif fail")?;
    cmp_one(our_live, their_live, where_, "gc_bif live")?;
    cmp_one_to_list(our_inner, their_args, where_, "gc_bif args")?;
    cmp_one(our_dst, their_dst, where_, "gc_bif dst")
}

/// Float-arith reshape: {bif,Op,Fail,[Args],Dst}. Our wire order:
/// fadd/fsub/fmul/fdiv [F,A1,A2,Reg]; fnegate [F,Arg,Reg].
fn cmp_float_bif(
    our_name: &str,
    our: &[Cmp],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "bif" {
        return Err(format!(
            "{where_}: {our_name} expected {{bif,..}}, got {their_name}"
        ));
    }
    let [their_op, their_fail, their_args, their_dst] = their_rest else {
        return Err(format!(
            "{where_}: float {{bif,..}} arity {}",
            their_rest.len()
        ));
    };
    let op = atom_str(their_op, where_)?;
    if op != our_name {
        return Err(format!(
            "{where_}: float bif op {op:?} != opcode {our_name:?}"
        ));
    }
    // ours: [Fail, A1.., Reg]
    let our_fail = &our[0];
    let our_inner = &our[1..our.len() - 1];
    let our_dst = &our[our.len() - 1];

    let their_fail_c = normalise_nil(ref_operand(their_fail));
    if *our_fail != their_fail_c {
        return Err(format!(
            "{where_}: float bif fail {our_fail:?} != {their_fail_c:?}"
        ));
    }
    let their_args_c = ref_args_list(their_args, where_)?;
    if our_inner != their_args_c.as_slice() {
        return Err(format!(
            "{where_}: float bif args\n  ours:   {our_inner:?}\n  theirs: {their_args_c:?}"
        ));
    }
    let their_dst_c = normalise_nil(ref_operand(their_dst));
    if *our_dst != their_dst_c {
        return Err(format!(
            "{where_}: float bif dst {our_dst:?} != {their_dst_c:?}"
        ));
    }
    Ok(())
}

/// line -> {line,[{location,File,Line}]} or {line,[]}.
fn cmp_line(
    our_location: Option<&SourceLocation>,
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "line" {
        return Err(format!("{where_}: expected line, got {their_name}"));
    }
    let [their_locations] = their_rest else {
        return Err(format!("{where_}: line arity {}", their_rest.len()));
    };
    let their_location = ref_line_location(their_locations, where_)?;
    match (our_location, their_location) {
        (None, None) => Ok(()),
        (Some(ours), Some((their_file, their_line))) => {
            let our_file = line_file_key(&ours.file);
            let their_file_key = line_file_key(&their_file);
            if our_file == their_file_key && ours.line == their_line {
                Ok(())
            } else {
                Err(format!(
                    "{where_}: line location mismatch ours=({}, {}) theirs=({}, {})",
                    our_file, ours.line, their_file_key, their_line
                ))
            }
        }
        (ours, theirs) => Err(format!(
            "{where_}: line location presence mismatch ours={ours:?} theirs={theirs:?}"
        )),
    }
}

fn ref_line_location(t: &Term, where_: &str) -> Result<Option<(String, u32)>, String> {
    match t {
        Term::Nil => Ok(None),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) && elements.is_empty() => {
            Ok(None)
        }
        Term::List { elements, tail } if matches!(**tail, Term::Nil) && elements.len() == 1 => {
            let Term::Tuple(tuple) = &elements[0] else {
                return Err(format!("{where_}: line location entry not tuple: {t:?}"));
            };
            let [Term::Atom(tag), file, line] = tuple.as_slice() else {
                return Err(format!("{where_}: line location shape: {tuple:?}"));
            };
            if tag.as_str() != "location" {
                return Err(format!("{where_}: line location tag is {}", tag.as_str()));
            }
            Ok(Some((
                charlist_to_string(file, where_)?,
                u32::try_from(int_of(line)).map_err(|_| {
                    format!("{where_}: line location {} out of u32 range", int_of(line))
                })?,
            )))
        }
        other => Err(format!("{where_}: line location list shape: {other:?}")),
    }
}

fn charlist_to_string(t: &Term, where_: &str) -> Result<String, String> {
    let Term::List { elements, tail } = t else {
        return Err(format!("{where_}: expected charlist, got {t:?}"));
    };
    if !matches!(**tail, Term::Nil) {
        return Err(format!("{where_}: improper charlist: {t:?}"));
    }
    let mut out = String::new();
    for element in elements {
        let value = int_of(element);
        let ch = u32::try_from(value)
            .ok()
            .and_then(char::from_u32)
            .ok_or_else(|| format!("{where_}: invalid charlist codepoint {value}"))?;
        out.push(ch);
    }
    Ok(out)
}

fn line_file_key(file: &str) -> String {
    // Older committed fixtures were compiled from an absolute source
    // path, while OTP 29 beam_disasm reports the Line chunk basename.
    // The source-line identity this oracle can compare portably is
    // therefore filename plus line number.
    std::path::Path::new(file)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(file)
        .to_string()
}

/// Local-call comparison. Our wire: [N, Label] (call/call_only) or
/// [N, Label, Dealloc] (call_last). beam_disasm: {Name, N, {M,F,A}}
/// (+ Dealloc). Verify the opcode names match, the wire operand count is
/// exact, N, and the target Label resolves via the label->MFA map to
/// beam_disasm's MFA (module included: a local call targets this same
/// module), and (for call_last) the dealloc count.
fn cmp_local_call(
    ours: &Instruction,
    their_name: &str,
    their_rest: &[Term],
    our_module: &str,
    label_to_mfa: &std::collections::HashMap<u32, (String, u32)>,
    has_dealloc: bool,
    where_: &str,
) -> Result<(), String> {
    let our_name = ours.op.name;
    let our_args: &[Operand] = &ours.args;
    if our_name != their_name {
        return Err(format!(
            "{where_}: opcode name mismatch: ours={our_name:?} theirs={their_name:?}"
        ));
    }
    let expected_wire_args = if has_dealloc { 3 } else { 2 };
    if our_args.len() != expected_wire_args {
        return Err(format!(
            "{where_}: {our_name} wire arity {}: expected {expected_wire_args}",
            our_args.len()
        ));
    }
    let (their_n, their_mfa, their_dealloc) = if has_dealloc {
        let [n, mfa, d] = their_rest else {
            return Err(format!("{where_}: {their_name} arity {}", their_rest.len()));
        };
        (n, mfa, Some(d))
    } else {
        let [n, mfa] = their_rest else {
            return Err(format!("{where_}: {their_name} arity {}", their_rest.len()));
        };
        (n, mfa, None)
    };

    // N (the call arity) is a bare integer on both sides.
    let our_n = our_args
        .first()
        .ok_or_else(|| format!("{where_}: no N operand"))?;
    cmp_one(our_n, their_n, where_, "call N")?;

    // Our target operand is a Label; resolve it through the map.
    let our_label = match our_args.get(1) {
        Some(Operand::Label(l)) => *l,
        other => return Err(format!("{where_}: call target not a Label: {other:?}")),
    };
    let resolved = label_to_mfa
        .get(&our_label)
        .ok_or_else(|| format!("{where_}: our target label {our_label} has no MFA in the map"))?;
    let Term::Tuple(mfa) = their_mfa else {
        return Err(format!("{where_}: call MFA not a tuple: {their_mfa:?}"));
    };
    let [Term::Atom(m), Term::Atom(f), a] = mfa.as_slice() else {
        return Err(format!("{where_}: call MFA shape: {mfa:?}"));
    };
    let their_arity = u32::try_from(int_of(a))
        .map_err(|_| format!("{where_}: call MFA arity {} out of u32 range", int_of(a)))?;
    if m.as_str() != our_module || resolved.0 != f.as_str() || resolved.1 != their_arity {
        return Err(format!(
            "{where_}: call target ours-label {our_label}->({},{}) theirs=({}, {}, {})",
            resolved.0,
            resolved.1,
            m.as_str(),
            f.as_str(),
            their_arity
        ));
    }

    if let Some(d) = their_dealloc {
        let our_d = our_args
            .get(2)
            .ok_or_else(|| format!("{where_}: call_last missing dealloc"))?;
        cmp_one(our_d, d, where_, "call_last dealloc")?;
    }
    Ok(())
}

/// Compare our resolved `Lambda` operand against beam_disasm's
/// `{M,F,A}` MFA tuple plus its separate `OldIndex` and `OldUniq` fields.
fn cmp_lambda_mfa(
    our_lambda_op: &Operand,
    their_mfa: &Term,
    their_old_index: &Term,
    their_old_uniq: &Term,
    where_: &str,
) -> Result<(), String> {
    let Operand::Lambda(l) = our_lambda_op else {
        return Err(format!(
            "{where_}: make_fun operand is not a resolved Lambda: {our_lambda_op:?}"
        ));
    };
    let Term::Tuple(mfa) = their_mfa else {
        return Err(format!(
            "{where_}: make_fun MFA is not a tuple: {their_mfa:?}"
        ));
    };
    let [Term::Atom(m), Term::Atom(f), a] = mfa.as_slice() else {
        return Err(format!("{where_}: make_fun MFA shape: {mfa:?}"));
    };
    if l.module.as_str() != m.as_str()
        || l.function.as_str() != f.as_str()
        || l.arity as i64 != int_of(a)
    {
        return Err(format!(
            "{where_}: make_fun MFA mismatch ours=({},{},{}) theirs=({},{},{})",
            l.module.as_str(),
            l.function.as_str(),
            l.arity,
            m.as_str(),
            f.as_str(),
            int_of(a)
        ));
    }
    if l.old_uniq as i64 != int_of(their_old_uniq) {
        return Err(format!(
            "{where_}: make_fun OldUniq mismatch ours={} theirs={}",
            l.old_uniq,
            int_of(their_old_uniq)
        ));
    }
    if l.old_index as i64 != int_of(their_old_index) {
        return Err(format!(
            "{where_}: make_fun OldIndex mismatch ours={} theirs={}",
            l.old_index,
            int_of(their_old_index)
        ));
    }
    Ok(())
}

fn cmp_make_fun2(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "make_fun2" {
        return Err(format!("{where_}: expected make_fun2, got {their_name}"));
    }
    // {make_fun2, MFA, OldIndex, OldUniq, NumFree}
    let [their_mfa, their_old_index, their_old_uniq, their_num_free] = their_rest else {
        return Err(format!("{where_}: make_fun2 arity {}", their_rest.len()));
    };
    let [our_lambda] = our_args else {
        return Err(format!("{where_}: make_fun2 wire arity {}", our_args.len()));
    };
    cmp_lambda_mfa(
        our_lambda,
        their_mfa,
        their_old_index,
        their_old_uniq,
        where_,
    )?;
    // The lambda resolution carries the free-variable count; compare it
    // too, not just the MFA and the Old* fields.
    let Operand::Lambda(lambda) = our_lambda else {
        return Err(format!(
            "{where_}: make_fun operand is not a resolved Lambda: {our_lambda:?}"
        ));
    };
    if lambda.num_free as i64 != int_of(their_num_free) {
        return Err(format!(
            "{where_}: make_fun2 NumFree mismatch ours={} theirs={}",
            lambda.num_free,
            int_of(their_num_free)
        ));
    }
    Ok(())
}

fn cmp_make_fun3(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "make_fun3" {
        return Err(format!("{where_}: expected make_fun3, got {their_name}"));
    }
    // {make_fun3, MFA, OldIndex, OldUniq, Dst, {list,Env}}
    let [
        their_mfa,
        their_old_index,
        their_old_uniq,
        their_dst,
        their_env,
    ] = their_rest
    else {
        return Err(format!("{where_}: make_fun3 arity {}", their_rest.len()));
    };
    // Our wire: [Lambda, Dst, EnvList]
    let [our_lambda, our_dst, Operand::List(our_env)] = our_args else {
        return Err(format!("{where_}: make_fun3 wire shape: {our_args:?}"));
    };
    cmp_lambda_mfa(
        our_lambda,
        their_mfa,
        their_old_index,
        their_old_uniq,
        where_,
    )?;
    cmp_one(our_dst, their_dst, where_, "make_fun3 dst")?;
    // {list, Env}: borrow the reference elements rather than cloning
    // them; the projection below reads each element once.
    let their_env_list: &[Term] = match their_env {
        Term::Tuple(t) if t.len() == 2 => match (&t[0], &t[1]) {
            (Term::Atom(a), Term::List { elements, tail })
                if a.as_str() == "list" && matches!(**tail, Term::Nil) =>
            {
                elements
            }
            (Term::Atom(a), Term::Nil) if a.as_str() == "list" => &[],
            _ => return Err(format!("{where_}: make_fun3 env shape: {their_env:?}")),
        },
        _ => {
            return Err(format!(
                "{where_}: make_fun3 env not a {{list,..}}: {their_env:?}"
            ));
        }
    };
    let ours: Vec<Cmp> = our_env
        .iter()
        .map(|o| normalise_nil(our_operand(o)))
        .collect();
    let theirs: Vec<Cmp> = their_env_list
        .iter()
        .map(|t| normalise_nil(ref_operand(t)))
        .collect();
    if ours != theirs {
        return Err(format!(
            "{where_}: make_fun3 env\n  ours:   {ours:?}\n  theirs: {theirs:?}"
        ));
    }
    Ok(())
}

/// bs_match comparison. {bs_match, Fail, Ctx, {commands, [Cmd...]}}.
/// Our wire order: [Fail, Ctx, List([flat command sequence])]. Flatten
/// beam_disasm's command tuples (tag atom + fields) and compare against
/// our flat list, normalising the {literal,[]} <-> nil flags spelling.
fn cmp_bs_match(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "bs_match" {
        return Err(format!("{where_}: expected bs_match, got {their_name}"));
    }
    let [their_fail, their_ctx, their_commands] = their_rest else {
        return Err(format!("{where_}: bs_match arity {}", their_rest.len()));
    };
    let [our_fail, our_ctx, Operand::List(our_cmds)] = our_args else {
        return Err(format!(
            "{where_}: bs_match wire shape unexpected: {our_args:?}"
        ));
    };
    cmp_one(our_fail, their_fail, where_, "bs_match fail")?;
    cmp_one(our_ctx, their_ctx, where_, "bs_match ctx")?;

    // {commands, [Cmd...]} -> flatten each Cmd tuple to (tag atom + fields).
    let cmds = match their_commands {
        Term::Tuple(t) if t.len() == 2 => match (&t[0], &t[1]) {
            (Term::Atom(a), Term::List { elements, tail })
                if a.as_str() == "commands" && matches!(**tail, Term::Nil) =>
            {
                elements.clone()
            }
            (Term::Atom(a), Term::Nil) if a.as_str() == "commands" => Vec::new(),
            _ => {
                return Err(format!(
                    "{where_}: bs_match commands shape: {their_commands:?}"
                ));
            }
        },
        _ => {
            return Err(format!(
                "{where_}: bs_match commands not a tuple: {their_commands:?}"
            ));
        }
    };

    let mut their_flat: Vec<Cmp> = Vec::new();
    // Command shapes from `resolve_bs_match_commands`
    // (beam_disasm.erl): each command is a tuple led by its tag atom
    // with an exact arity. Checking both before flattening keeps two
    // merged commands from comparing as one.
    const COMMAND_ARITIES: &[(&str, usize)] = &[
        ("ensure_at_least", 3),
        ("ensure_exactly", 2),
        ("integer", 6),
        ("binary", 6),
        ("=:=", 4),
        ("skip", 2),
        ("get_tail", 4),
    ];
    for cmd in &cmds {
        let Term::Tuple(fields) = cmd else {
            return Err(format!("{where_}: bs_match command not a tuple: {cmd:?}"));
        };
        let Some(Term::Atom(tag)) = fields.first() else {
            return Err(format!(
                "{where_}: bs_match command without an atom tag: {cmd:?}"
            ));
        };
        let Some(&arity) = COMMAND_ARITIES
            .iter()
            .find(|(name, _)| *name == tag.as_str())
            .map(|(_, arity)| arity)
        else {
            return Err(format!(
                "{where_}: unknown bs_match command tag {tag:?}: {cmd:?}"
            ));
        };
        if fields.len() != arity {
            return Err(format!(
                "{where_}: bs_match command {tag:?} arity {} != {arity}: {cmd:?}",
                fields.len()
            ));
        }
        for (i, field) in fields.iter().enumerate() {
            // field 0 is the command tag atom; the rest are operands.
            if i == 0 {
                their_flat.push(normalise_nil(ref_operand(field)));
            } else {
                their_flat.push(normalise_bs_flags(normalise_nil(ref_operand(field))));
            }
        }
    }

    let ours: Vec<Cmp> = our_cmds
        .iter()
        .map(|o| normalise_bs_flags(normalise_nil(our_operand(o))))
        .collect();
    if ours != their_flat {
        return Err(format!(
            "{where_}: bs_match command stream\n  ours:   {ours:?}\n  theirs: {their_flat:?}"
        ));
    }
    Ok(())
}

/// Normalise the bs_match flags spelling: beam_disasm's
/// `resolve_bs_match_flags(nil) -> {literal,[]}` turns a nil flags
/// operand into an empty-list literal. Our wire keeps it as nil
/// (`Atom(None)`). Treat an empty-list literal as nil so the two agree.
fn normalise_bs_flags(c: Cmp) -> Cmp {
    match &c {
        // Literal of the empty list: Term::Nil encodes to a single
        // NIL_EXT byte (106).
        Cmp::Literal(bytes) if bytes.as_slice() == [106] => Cmp::Atom(None),
        _ => c,
    }
}

/// Decode a `{u,N}` wire integer to a `FieldFlags` value, mirroring
/// `decode_field_flags/1` (beam_disasm.erl:1496-1505).
/// Bits: 0x02 = little, 0x04 = signed, 0x10 = native. The returned
/// list is sorted so both sides compare in a canonical order.
fn decode_field_flags_u(n: u64) -> Cmp {
    let mut flags = Vec::new();
    if n & 0x02 != 0 {
        flags.push("little".to_string());
    }
    if n & 0x10 != 0 {
        flags.push("native".to_string());
    }
    if n & 0x04 != 0 {
        flags.push("signed".to_string());
    }
    // Already sorted: little < native < signed in lexicographic order.
    Cmp::FieldFlags(flags)
}

/// raise reshape: {bif,raise,{f,0},[Reg1,Reg2],{x,0}}.
/// Our wire: [Reg1, Reg2]. beam_disasm.erl:1089-1090.
///
/// raise/2 is emitted by the compiler from try-after blocks
/// (v3_core.erl:after_block/2, beam_ssa_codegen.erl:cg_instr(resume)).
/// Unlike bif0/1/2/3, the bif name and fail label are hardcoded by
/// beam_disasm (not from the import table), and the destination is
/// always {x,0}.
fn cmp_raise(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "bif" {
        return Err(format!(
            "{where_}: raise expected {{bif,..}}, got {their_name}"
        ));
    }
    // their_rest: [raise_atom, {f,0}, [Reg1,Reg2], {x,0}]
    let [their_bif_name, their_fail, their_args_list, their_dst] = their_rest else {
        return Err(format!(
            "{where_}: raise {{bif,..}} arity {}",
            their_rest.len()
        ));
    };
    let bif_name = atom_str(their_bif_name, where_)?;
    if bif_name != "raise" {
        return Err(format!(
            "{where_}: raise bif-name is {bif_name:?}, expected 'raise'"
        ));
    }
    // Fail must be {f,0}.
    let their_fail_c = normalise_nil(ref_operand(their_fail));
    if their_fail_c != Cmp::Label(0) {
        return Err(format!("{where_}: raise fail {their_fail_c:?} != Label(0)"));
    }
    // Our operands [Reg1, Reg2] must match beam_disasm's [Reg1, Reg2] list.
    cmp_one_to_list(our_args, their_args_list, where_, "raise args")?;
    // Destination is hardcoded {x,0} by beam_disasm; our side has no dst
    // operand. Verify they match {x,0}.
    let their_dst_c = normalise_nil(ref_operand(their_dst));
    if their_dst_c != Cmp::X(0) {
        return Err(format!("{where_}: raise dst {their_dst_c:?} != X(0)"));
    }
    Ok(())
}

/// bs_get_integer2 / bs_get_float2 / bs_get_binary2 reshape:
/// {test, I, Fail, Live, [Ms, Size, Unit, decode_field_flags(Flags)], Dst}.
/// Our wire: [Fail, Ms, Live(u), Size, Unit(u), Flags(u), Dst].
/// beam_disasm.erl:1129-1137.
fn cmp_bs_get_n(
    our_name: &str,
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: {our_name} expected {{test,..}}, got {their_name}"
        ));
    }
    // their_rest: [Name, Fail, Live, [Ms,Size,Unit,Flags], Dst]
    let [
        their_test_name,
        their_fail,
        their_live,
        their_args_list,
        their_dst,
    ] = their_rest
    else {
        return Err(format!(
            "{where_}: {our_name} {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    let test_name = atom_str(their_test_name, where_)?;
    if test_name != our_name {
        return Err(format!(
            "{where_}: test name {test_name:?} != opcode {our_name:?}"
        ));
    }
    // Our wire: [Fail, Ms, Live(u), Size, Unit(u), Flags(u), Dst]
    let [
        our_fail,
        our_ms,
        our_live,
        our_size,
        our_unit,
        our_flags,
        our_dst,
    ] = our_args
    else {
        return Err(format!(
            "{where_}: {our_name} wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, &format!("{our_name} fail"))?;
    cmp_one(our_live, their_live, where_, &format!("{our_name} live"))?;
    // Args list: [Ms, Size, Unit, decode_field_flags(Flags)]
    let their_list = ref_args_list(their_args_list, where_)?;
    let [their_ms, their_size, their_unit, their_flags_cmp] = their_list.as_slice() else {
        return Err(format!(
            "{where_}: {our_name} args list len {}",
            their_list.len()
        ));
    };
    let ours_ms = normalise_nil(our_operand(our_ms));
    if ours_ms != *their_ms {
        return Err(format!(
            "{where_}: {our_name} Ms {ours_ms:?} != {their_ms:?}"
        ));
    }
    let ours_size = normalise_nil(our_operand(our_size));
    if ours_size != *their_size {
        return Err(format!(
            "{where_}: {our_name} Size {ours_size:?} != {their_size:?}"
        ));
    }
    let ours_unit = normalise_nil(our_operand(our_unit));
    if ours_unit != *their_unit {
        return Err(format!(
            "{where_}: {our_name} Unit {ours_unit:?} != {their_unit:?}"
        ));
    }
    // Flags: our side is a raw u integer; their side is decode_field_flags.
    let ours_flags = match our_flags {
        Operand::U(n) => decode_field_flags_u(*n),
        other => {
            return Err(format!(
                "{where_}: {our_name} Flags operand not U: {other:?}"
            ));
        }
    };
    if ours_flags != *their_flags_cmp {
        return Err(format!(
            "{where_}: {our_name} Flags {ours_flags:?} != {their_flags_cmp:?}"
        ));
    }
    cmp_one(our_dst, their_dst, where_, &format!("{our_name} dst"))
}

/// bs_skip_bits2 reshape:
/// {test, I, Lbl, [Ms, Arg2, N, decode_field_flags(U)]}.
/// Our wire: [Lbl, Ms, Arg2, N(u), U(u)].
/// beam_disasm.erl:1138-1140.
fn cmp_bs_skip_bits2(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: bs_skip_bits2 expected {{test,..}}, got {their_name}"
        ));
    }
    let [their_test_name, their_fail, their_args_list] = their_rest else {
        return Err(format!(
            "{where_}: bs_skip_bits2 {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    if atom_str(their_test_name, where_)? != "bs_skip_bits2" {
        return Err(format!("{where_}: test name != bs_skip_bits2"));
    }
    let [our_fail, our_ms, our_arg2, our_n, our_u] = our_args else {
        return Err(format!(
            "{where_}: bs_skip_bits2 wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, "bs_skip_bits2 fail")?;
    let their_list = ref_args_list(their_args_list, where_)?;
    let [their_ms, their_arg2, their_n, their_flags] = their_list.as_slice() else {
        return Err(format!(
            "{where_}: bs_skip_bits2 args list len {}",
            their_list.len()
        ));
    };
    let ours_ms = normalise_nil(our_operand(our_ms));
    if ours_ms != *their_ms {
        return Err(format!(
            "{where_}: bs_skip_bits2 Ms {ours_ms:?} != {their_ms:?}"
        ));
    }
    let ours_arg2 = normalise_nil(our_operand(our_arg2));
    if ours_arg2 != *their_arg2 {
        return Err(format!(
            "{where_}: bs_skip_bits2 Arg2 {ours_arg2:?} != {their_arg2:?}"
        ));
    }
    let ours_n = normalise_nil(our_operand(our_n));
    if ours_n != *their_n {
        return Err(format!(
            "{where_}: bs_skip_bits2 N {ours_n:?} != {their_n:?}"
        ));
    }
    let ours_flags = match our_u {
        Operand::U(n) => decode_field_flags_u(*n),
        other => return Err(format!("{where_}: bs_skip_bits2 U not U: {other:?}")),
    };
    if ours_flags != *their_flags {
        return Err(format!(
            "{where_}: bs_skip_bits2 flags {ours_flags:?} != {their_flags:?}"
        ));
    }
    Ok(())
}

/// bs_test_tail2 / bs_test_unit reshape:
/// {test, I, F, [Ms, N]}.
/// Our wire: [F, Ms, N(u)].
/// beam_disasm.erl:1141-1142, 1187-1188.
/// The N operand is already a bare U in both models; no flags decoding.
fn cmp_bs_test_2(
    our_name: &str,
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: {our_name} expected {{test,..}}, got {their_name}"
        ));
    }
    let [their_test_name, their_fail, their_args_list] = their_rest else {
        return Err(format!(
            "{where_}: {our_name} {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    let test_name = atom_str(their_test_name, where_)?;
    if test_name != our_name {
        return Err(format!("{where_}: test name {test_name:?} != {our_name:?}"));
    }
    let [our_fail, our_ms, our_n] = our_args else {
        return Err(format!(
            "{where_}: {our_name} wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, &format!("{our_name} fail"))?;
    cmp_one_to_list(
        &[our_ms.clone(), our_n.clone()],
        their_args_list,
        where_,
        &format!("{our_name} args"),
    )
}

/// bs_match_string reshape:
/// {test, I, F, [Ms, Bits, {string, Bytes}]}.
/// Our wire: [F, Ms, Bits(u), Off(u)] but our resolve pass upgrades Off
/// to Operand::String(bytes), so our args are [F, Ms, Bits, String].
/// beam_disasm.erl:1189-1197.
fn cmp_bs_match_string(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: bs_match_string expected {{test,..}}, got {their_name}"
        ));
    }
    let [their_test_name, their_fail, their_args_list] = their_rest else {
        return Err(format!(
            "{where_}: bs_match_string {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    if atom_str(their_test_name, where_)? != "bs_match_string" {
        return Err(format!("{where_}: test name != bs_match_string"));
    }
    // Our wire after resolve: [F, Ms, Bits(u), String(bytes)]
    let [our_fail, our_ms, our_bits, our_string] = our_args else {
        return Err(format!(
            "{where_}: bs_match_string wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, "bs_match_string fail")?;
    let their_list = ref_args_list(their_args_list, where_)?;
    let [their_ms, their_bits, their_string] = their_list.as_slice() else {
        return Err(format!(
            "{where_}: bs_match_string args list len {}",
            their_list.len()
        ));
    };
    let ours_ms = normalise_nil(our_operand(our_ms));
    if ours_ms != *their_ms {
        return Err(format!(
            "{where_}: bs_match_string Ms {ours_ms:?} != {their_ms:?}"
        ));
    }
    let ours_bits = normalise_nil(our_operand(our_bits));
    if ours_bits != *their_bits {
        return Err(format!(
            "{where_}: bs_match_string Bits {ours_bits:?} != {their_bits:?}"
        ));
    }
    let ours_string = normalise_nil(our_operand(our_string));
    if ours_string != *their_string {
        return Err(format!(
            "{where_}: bs_match_string string {ours_string:?} != {their_string:?}"
        ));
    }
    Ok(())
}

/// bs_get_utf8/16/32 reshape:
/// {test, I, Lbl, [A2, A3, decode_field_flags(U), A4]}.
/// Our wire: [Lbl, Arg2, Arg3, U(u), Arg4].
/// beam_disasm.erl:1215-1229.
fn cmp_bs_get_utf(
    our_name: &str,
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: {our_name} expected {{test,..}}, got {their_name}"
        ));
    }
    let [their_test_name, their_fail, their_args_list] = their_rest else {
        return Err(format!(
            "{where_}: {our_name} {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    let test_name = atom_str(their_test_name, where_)?;
    if test_name != our_name {
        return Err(format!("{where_}: test name {test_name:?} != {our_name:?}"));
    }
    // Our wire: [Lbl, A2, A3, U(flags), A4]
    let [our_fail, our_a2, our_a3, our_u, our_a4] = our_args else {
        return Err(format!(
            "{where_}: {our_name} wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, &format!("{our_name} fail"))?;
    let their_list = ref_args_list(their_args_list, where_)?;
    let [their_a2, their_a3, their_flags, their_a4] = their_list.as_slice() else {
        return Err(format!(
            "{where_}: {our_name} args list len {}",
            their_list.len()
        ));
    };
    let ours_a2 = normalise_nil(our_operand(our_a2));
    if ours_a2 != *their_a2 {
        return Err(format!(
            "{where_}: {our_name} A2 {ours_a2:?} != {their_a2:?}"
        ));
    }
    let ours_a3 = normalise_nil(our_operand(our_a3));
    if ours_a3 != *their_a3 {
        return Err(format!(
            "{where_}: {our_name} A3 {ours_a3:?} != {their_a3:?}"
        ));
    }
    let ours_flags = match our_u {
        Operand::U(n) => decode_field_flags_u(*n),
        other => return Err(format!("{where_}: {our_name} U not U: {other:?}")),
    };
    if ours_flags != *their_flags {
        return Err(format!(
            "{where_}: {our_name} flags {ours_flags:?} != {their_flags:?}"
        ));
    }
    let ours_a4 = normalise_nil(our_operand(our_a4));
    if ours_a4 != *their_a4 {
        return Err(format!(
            "{where_}: {our_name} A4 {ours_a4:?} != {their_a4:?}"
        ));
    }
    Ok(())
}

/// bs_skip_utf8/16/32 reshape:
/// {test, I, Lbl, [A2, A3, decode_field_flags(U)]}.
/// Our wire: [Lbl, Arg2, Arg3, U(u)].
/// beam_disasm.erl:1218-1231.
fn cmp_bs_skip_utf(
    our_name: &str,
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: {our_name} expected {{test,..}}, got {their_name}"
        ));
    }
    let [their_test_name, their_fail, their_args_list] = their_rest else {
        return Err(format!(
            "{where_}: {our_name} {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    let test_name = atom_str(their_test_name, where_)?;
    if test_name != our_name {
        return Err(format!("{where_}: test name {test_name:?} != {our_name:?}"));
    }
    // Our wire: [Lbl, A2, A3, U(flags)]
    let [our_fail, our_a2, our_a3, our_u] = our_args else {
        return Err(format!(
            "{where_}: {our_name} wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, &format!("{our_name} fail"))?;
    let their_list = ref_args_list(their_args_list, where_)?;
    let [their_a2, their_a3, their_flags] = their_list.as_slice() else {
        return Err(format!(
            "{where_}: {our_name} args list len {}",
            their_list.len()
        ));
    };
    let ours_a2 = normalise_nil(our_operand(our_a2));
    if ours_a2 != *their_a2 {
        return Err(format!(
            "{where_}: {our_name} A2 {ours_a2:?} != {their_a2:?}"
        ));
    }
    let ours_a3 = normalise_nil(our_operand(our_a3));
    if ours_a3 != *their_a3 {
        return Err(format!(
            "{where_}: {our_name} A3 {ours_a3:?} != {their_a3:?}"
        ));
    }
    let ours_flags = match our_u {
        Operand::U(n) => decode_field_flags_u(*n),
        other => return Err(format!("{where_}: {our_name} U not U: {other:?}")),
    };
    if ours_flags != *their_flags {
        return Err(format!(
            "{where_}: {our_name} flags {ours_flags:?} != {their_flags:?}"
        ));
    }
    Ok(())
}

/// call_fun2 with integer lambda-index tag reshape:
/// {call_fun2, {f,Label}, Arity, Func}.
/// Our side upgrades the integer tag to Operand::Lambda; beam_disasm
/// replaces it with {f,Label} from the lambda table.
/// beam_disasm.erl:845-854. Our wire: [Lambda, Arity, Func].
fn cmp_call_fun2_lambda(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "call_fun2" {
        return Err(format!(
            "{where_}: call_fun2 (lambda) expected call_fun2, got {their_name}"
        ));
    }
    // their_rest: [{f,Label}, Arity, Func]
    let [their_tag, their_arity, their_func] = their_rest else {
        return Err(format!("{where_}: call_fun2 arity {}", their_rest.len()));
    };
    // Our wire: [Lambda, Arity, Func]
    let [our_lambda, our_arity, our_func] = our_args else {
        return Err(format!("{where_}: call_fun2 wire arity {}", our_args.len()));
    };
    // The tag: our side is Lambda with a label; their side is {f,Label}.
    let Operand::Lambda(l) = our_lambda else {
        return Err(format!(
            "{where_}: call_fun2 tag operand is not Lambda: {our_lambda:?}"
        ));
    };
    let their_tag_c = normalise_nil(ref_operand(their_tag));
    let ours_tag_c = Cmp::Label(l.label);
    if ours_tag_c != their_tag_c {
        return Err(format!(
            "{where_}: call_fun2 tag {ours_tag_c:?} != {their_tag_c:?}"
        ));
    }
    cmp_one(our_arity, their_arity, where_, "call_fun2 arity")?;
    cmp_one(our_func, their_func, where_, "call_fun2 func")
}

/// The set of opcodes `beam_disasm` reshapes to the 4-tuple
/// `{test, Name, Fail, [Args]}`. Each reverses a `resolve_inst` clause
/// of the form `{Op=I, Args0} -> [L|Args] = resolve_args(Args0),
/// {test,I,L,Args}` (the `is_*` / `test_arity` / `is_tagged_tuple`
/// family, beam_disasm.erl ~930-1014; is_map shares the shape at
/// ~1280). Only the opcodes the
/// corpus exercises plus the obvious siblings are listed; an unlisted
/// test opcode falls through to the generic path and fails loudly
/// (better than silently mis-handling a shape we have not verified).
fn is_test_4tuple(name: &str) -> bool {
    matches!(
        name,
        "is_lt"
            | "is_ge"
            | "is_eq"
            | "is_ne"
            | "is_eq_exact"
            | "is_ne_exact"
            | "is_integer"
            | "is_float"
            | "is_number"
            | "is_atom"
            | "is_pid"
            | "is_reference"
            | "is_port"
            | "is_nil"
            | "is_binary"
            | "is_list"
            | "is_nonempty_list"
            | "is_tuple"
            | "test_arity"
            | "is_tagged_tuple"
            | "is_boolean"
            | "is_function"
            | "is_function2"
            | "is_bitstr"
            | "is_map"
    )
}

/// {test, Name, Fail, [Args]}. Our wire order: [Fail, Args...]. The
/// reshaped Name must equal our opcode name.
fn cmp_test_4tuple(
    our_name: &str,
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: {our_name} expected {{test,..}}, got {their_name}"
        ));
    }
    let [their_test_name, their_fail, their_args] = their_rest else {
        return Err(format!(
            "{where_}: {{test,..}} 4-tuple arity {}",
            their_rest.len()
        ));
    };
    let test_name = atom_str(their_test_name, where_)?;
    if test_name != our_name {
        return Err(format!(
            "{where_}: test name {test_name:?} != opcode {our_name:?}"
        ));
    }
    if our_args.is_empty() {
        return Err(format!("{where_}: {our_name} has no fail operand"));
    }
    cmp_one(&our_args[0], their_fail, where_, "test fail")?;
    cmp_one_to_list(&our_args[1..], their_args, where_, "test args")
}

/// {test, bs_start_match3, Fail, Live, [Bin], Dst}. Our wire order:
/// [Fail, Bin, Live, Dst]. resolve_inst ~1311.
fn cmp_bs_start_match3(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: bs_start_match3 expected {{test,..}}, got {their_name}"
        ));
    }
    let [
        their_test_name,
        their_fail,
        their_live,
        their_args,
        their_dst,
    ] = their_rest
    else {
        return Err(format!(
            "{where_}: bs_start_match3 {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    if atom_str(their_test_name, where_)? != "bs_start_match3" {
        return Err(format!("{where_}: test name != bs_start_match3"));
    }
    let [our_fail, our_bin, our_live, our_dst] = our_args else {
        return Err(format!(
            "{where_}: bs_start_match3 wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, "bs_start_match3 fail")?;
    cmp_one(our_live, their_live, where_, "bs_start_match3 live")?;
    cmp_one_to_list(
        std::slice::from_ref(our_bin),
        their_args,
        where_,
        "bs_start_match3 args",
    )?;
    cmp_one(our_dst, their_dst, where_, "bs_start_match3 dst")
}

/// is_any_native_record -> {test,is_record,Fail,Src}.
fn cmp_is_any_native_record(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: is_any_native_record expected {{test,..}}, got {their_name}"
        ));
    }
    let [their_test_name, their_fail, their_src] = their_rest else {
        return Err(format!(
            "{where_}: is_any_native_record {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    if atom_str(their_test_name, where_)? != "is_record" {
        return Err(format!("{where_}: test name != is_record"));
    }
    let [our_fail, our_src] = our_args else {
        return Err(format!(
            "{where_}: is_any_native_record wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, "is_any_native_record fail")?;
    cmp_one(our_src, their_src, where_, "is_any_native_record src")
}

/// is_native_record -> {test,is_record,Fail,Src,Mod,Name}.
fn cmp_is_native_record(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: is_native_record expected {{test,..}}, got {their_name}"
        ));
    }
    let [
        their_test_name,
        their_fail,
        their_src,
        their_mod,
        their_rec_name,
    ] = their_rest
    else {
        return Err(format!(
            "{where_}: is_native_record {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    if atom_str(their_test_name, where_)? != "is_record" {
        return Err(format!("{where_}: test name != is_record"));
    }
    let [our_fail, our_src, our_mod, our_rec_name] = our_args else {
        return Err(format!(
            "{where_}: is_native_record wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, "is_native_record fail")?;
    cmp_one(our_src, their_src, where_, "is_native_record src")?;
    cmp_one(our_mod, their_mod, where_, "is_native_record module")?;
    cmp_one(
        our_rec_name,
        their_rec_name,
        where_,
        "is_native_record name",
    )
}

/// is_record_accessible -> {test,is_record_accessible,Fail,Src,Scope}.
fn cmp_is_record_accessible(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: is_record_accessible expected {{test,..}}, got {their_name}"
        ));
    }
    let [their_test_name, their_fail, their_src, their_scope] = their_rest else {
        return Err(format!(
            "{where_}: is_record_accessible {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    if atom_str(their_test_name, where_)? != "is_record_accessible" {
        return Err(format!("{where_}: test name != is_record_accessible"));
    }
    let [our_fail, our_src, our_scope] = our_args else {
        return Err(format!(
            "{where_}: is_record_accessible wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, "is_record_accessible fail")?;
    cmp_one(our_src, their_src, where_, "is_record_accessible src")?;
    cmp_one(our_scope, their_scope, where_, "is_record_accessible scope")
}

/// get_record_field -> {test,get_record_field,Fail,Src,Id,Name,Dst}.
fn cmp_get_record_field(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "test" {
        return Err(format!(
            "{where_}: get_record_field expected {{test,..}}, got {their_name}"
        ));
    }
    let [
        their_test_name,
        their_fail,
        their_src,
        their_id,
        their_field,
        their_dst,
    ] = their_rest
    else {
        return Err(format!(
            "{where_}: get_record_field {{test,..}} arity {}",
            their_rest.len()
        ));
    };
    if atom_str(their_test_name, where_)? != "get_record_field" {
        return Err(format!("{where_}: test name != get_record_field"));
    }
    let [our_fail, our_src, our_id, our_field, our_dst] = our_args else {
        return Err(format!(
            "{where_}: get_record_field wire arity {}",
            our_args.len()
        ));
    };
    cmp_one(our_fail, their_fail, where_, "get_record_field fail")?;
    cmp_one(our_src, their_src, where_, "get_record_field src")?;
    cmp_one(our_id, their_id, where_, "get_record_field id")?;
    cmp_one(our_field, their_field, where_, "get_record_field field")?;
    cmp_one(our_dst, their_dst, where_, "get_record_field dst")
}

/// get_record_elements -> {get_record_elements,Fail,Src,{list,List}}.
fn cmp_get_record_elements(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "get_record_elements" {
        return Err(format!(
            "{where_}: expected get_record_elements, got {their_name}"
        ));
    }
    let [their_fail, their_src, their_list] = their_rest else {
        return Err(format!(
            "{where_}: get_record_elements arity {}",
            their_rest.len()
        ));
    };
    let [our_fail, our_src, Operand::List(our_list)] = our_args else {
        return Err(format!(
            "{where_}: get_record_elements wire shape: {our_args:?}"
        ));
    };
    cmp_one(our_fail, their_fail, where_, "get_record_elements fail")?;
    cmp_one(our_src, their_src, where_, "get_record_elements src")?;
    cmp_list_wrapper(our_list, their_list, where_, "get_record_elements list")
}

/// put_record -> {put_record,Fail,Id,Src,Dst,{list,List}}.
fn cmp_put_record(
    our_args: &[Operand],
    their_name: &str,
    their_rest: &[Term],
    where_: &str,
) -> Result<(), String> {
    if their_name != "put_record" {
        return Err(format!("{where_}: expected put_record, got {their_name}"));
    }
    let [their_fail, their_id, their_src, their_dst, their_list] = their_rest else {
        return Err(format!("{where_}: put_record arity {}", their_rest.len()));
    };
    let [
        our_fail,
        our_id,
        our_src,
        our_dst,
        our_live,
        Operand::List(our_list),
    ] = our_args
    else {
        return Err(format!("{where_}: put_record wire shape: {our_args:?}"));
    };
    // beam_disasm matches the live count as a plain `{u,_}` operand
    // before dropping it (resolve_inst ~1402-1405); assert that class
    // even though the value itself has no reference counterpart.
    match our_live {
        Operand::U(_) => {}
        other => {
            return Err(format!(
                "{where_}: put_record live operand is not a u operand: {other:?}"
            ));
        }
    }
    cmp_one(our_fail, their_fail, where_, "put_record fail")?;
    cmp_one(our_id, their_id, where_, "put_record id")?;
    cmp_one(our_src, their_src, where_, "put_record src")?;
    cmp_one(our_dst, their_dst, where_, "put_record dst")?;
    cmp_list_wrapper(our_list, their_list, where_, "put_record list")
}

// ---- small helpers shared by the reshape handlers --------------------

fn atom_str(t: &Term, where_: &str) -> Result<String, String> {
    match t {
        Term::Atom(a) => Ok(a.as_str().to_string()),
        other => Err(format!("{where_}: expected atom, got {other:?}")),
    }
}

fn cmp_one(ours: &Operand, theirs: &Term, where_: &str, what: &str) -> Result<(), String> {
    let o = normalise_nil(our_operand(ours));
    let t = normalise_nil(ref_operand(theirs));
    if o != t {
        return Err(format!("{where_}: {what} mismatch ours={o:?} theirs={t:?}"));
    }
    Ok(())
}

fn ref_args_list(t: &Term, where_: &str) -> Result<Vec<Cmp>, String> {
    match t {
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => Ok(elements
            .iter()
            .map(|e| normalise_nil(ref_operand(e)))
            .collect()),
        Term::Nil => Ok(Vec::new()),
        other => Err(format!("{where_}: expected an args list, got {other:?}")),
    }
}

fn cmp_one_to_list(
    our_inner: &[Operand],
    their_args: &Term,
    where_: &str,
    what: &str,
) -> Result<(), String> {
    let ours: Vec<Cmp> = our_inner
        .iter()
        .map(|o| normalise_nil(our_operand(o)))
        .collect();
    let theirs = ref_args_list(their_args, where_)?;
    if ours != theirs {
        return Err(format!(
            "{where_}: {what}\n  ours:   {ours:?}\n  theirs: {theirs:?}"
        ));
    }
    Ok(())
}

fn cmp_list_wrapper(
    our_items: &[Operand],
    their_list: &Term,
    where_: &str,
    what: &str,
) -> Result<(), String> {
    let ours: Vec<Cmp> = our_items
        .iter()
        .map(|o| normalise_nil(our_operand(o)))
        .collect();
    let theirs = match ref_operand(their_list) {
        Cmp::List(items) => items,
        other => {
            return Err(format!(
                "{where_}: {what} expected list wrapper, got {other:?}"
            ));
        }
    };
    if ours != theirs {
        return Err(format!(
            "{where_}: {what}\n  ours:   {ours:?}\n  theirs: {theirs:?}"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------
// beam_file term decomposition
// ---------------------------------------------------------------------

/// `{beam_file, Module, LabeledExports, Attrs, CompileInfo, [#function{}]}`.
/// Returns the function list terms.
fn beam_file_functions(t: &Term) -> Vec<Term> {
    match t {
        Term::Tuple(elems) if elems.len() == 6 => match elems.first() {
            Some(Term::Atom(a)) if a.as_str() == "beam_file" => match &elems[5] {
                Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.clone(),
                Term::Nil => Vec::new(),
                other => panic!("beam_file functions not a list: {other:?}"),
            },
            _ => panic!("not a beam_file tuple: {t:?}"),
        },
        other => panic!("oracle term is not a 6-tuple beam_file: {other:?}"),
    }
}

/// `{function, Name, Arity, Entry, [Instr]}`.
struct RefFunction {
    name: String,
    arity: u32,
    code: Vec<Term>,
}

/// Extract `(name, arity, entry_label)` from a `{function,...}` term.
fn ref_function_entry(t: &Term) -> (String, u32, u32) {
    match t {
        Term::Tuple(elems) if elems.len() == 5 => match elems.first() {
            Some(Term::Atom(a)) if a.as_str() == "function" => {
                let name = match &elems[1] {
                    Term::Atom(a) => a.as_str().to_string(),
                    other => panic!("function name not atom: {other:?}"),
                };
                let arity = narrow_ref_u32(&elems[2], "function arity");
                let entry = narrow_ref_u32(&elems[3], "function entry label");
                (name, arity, entry)
            }
            other => panic!("not a {{function,..}} 5-tuple: first element {other:?}"),
        },
        other => panic!("not a 5-tuple function: {other:?}"),
    }
}

fn ref_function(t: &Term) -> RefFunction {
    match t {
        Term::Tuple(elems) if elems.len() == 5 => match elems.first() {
            Some(Term::Atom(a)) if a.as_str() == "function" => {
                let name = match &elems[1] {
                    Term::Atom(a) => a.as_str().to_string(),
                    other => panic!("function name not atom: {other:?}"),
                };
                let arity = narrow_ref_u32(&elems[2], "function arity");
                let code = match &elems[4] {
                    Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                        elements.clone()
                    }
                    Term::Nil => Vec::new(),
                    other => panic!("function code not a list: {other:?}"),
                };
                RefFunction { name, arity, code }
            }
            other => panic!("not a {{function,..}} 5-tuple: first element {other:?}"),
        },
        other => panic!("not a 5-tuple function: {other:?}"),
    }
}

// ---------------------------------------------------------------------
// Leading-run handling (beam_disasm reverses it for non-first funcs)
// ---------------------------------------------------------------------

/// Number of instructions before `func_info` in our model.
fn leading_run_len(insts: &[Instruction]) -> usize {
    insts
        .iter()
        .position(|i| i.op.name == "func_info")
        .unwrap_or(insts.len())
}

/// Number of terms before `func_info` in beam_disasm's code list.
fn leading_run_len_terms(terms: &[Term]) -> usize {
    terms
        .iter()
        .position(|t| matches!(ref_inst_parts(t).0, "func_info"))
        .unwrap_or(terms.len())
}

/// A projected instruction for order-insensitive leading-run comparison:
/// opcode name + projected (nil-normalised) operands.
type ProjInst = (String, Vec<Cmp>);

fn project_insts(insts: &[Instruction]) -> Vec<ProjInst> {
    insts.iter().map(project_inst).collect()
}

fn project_terms(terms: &[Term]) -> Vec<ProjInst> {
    terms.iter().map(project_term).collect()
}

fn project_inst(inst: &Instruction) -> ProjInst {
    if inst.op.name == "line" {
        return (
            "line".to_string(),
            project_source_location(inst.location.as_ref()),
        );
    }
    (
        inst.op.name.to_string(),
        inst.args
            .iter()
            .map(|o| normalise_nil(our_operand(o)))
            .collect(),
    )
}

fn project_term(t: &Term) -> ProjInst {
    let (name, rest) = ref_inst_parts(t);
    if name == "line" {
        let [locations] = rest else {
            panic!("line projection arity {}", rest.len());
        };
        let location = ref_line_location(locations, "leading-run projection")
            .unwrap_or_else(|e| panic!("{e}"));
        return ("line".to_string(), project_ref_location(location));
    }
    (
        name.to_string(),
        rest.iter().map(|r| normalise_nil(ref_operand(r))).collect(),
    )
}

fn project_source_location(location: Option<&SourceLocation>) -> Vec<Cmp> {
    match location {
        Some(location) => vec![
            Cmp::Str(line_file_key(&location.file).into_bytes()),
            Cmp::Int(location.line as i64),
        ],
        None => Vec::new(),
    }
}

fn project_ref_location(location: Option<(String, u32)>) -> Vec<Cmp> {
    match location {
        Some((file, line)) => vec![
            Cmp::Str(line_file_key(&file).into_bytes()),
            Cmp::Int(line as i64),
        ],
        None => Vec::new(),
    }
}

// ---------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------

#[test]
fn beam_disasm_oracle_matches_our_decoder() {
    let oracle: Oracle = toml::from_str(ORACLE_TOML).expect("oracle.toml parses");
    assert!(!oracle.entry.is_empty(), "oracle should have entries");

    let mut instructions_compared = 0usize;

    for entry in &oracle.entry {
        let desc = &entry.description;
        let bytes = read_fixture(&entry.path);
        let beam = ParsedBeam::parse(&bytes).unwrap_or_else(|e| panic!("{desc}: parse: {e}"));
        let ours = disassemble(&beam).unwrap_or_else(|e| panic!("{desc}: disassemble: {e}"));

        let etf = hex_decode(desc, &entry.disasm_hex);
        let term = decode_with_prefix(&etf).unwrap_or_else(|e| panic!("{desc}: ETF: {e}"));

        let their_funcs = beam_file_functions(&term);
        assert_eq!(
            ours.functions.len(),
            their_funcs.len(),
            "{desc}: function count mismatch"
        );

        // Build a label->MFA map from beam_disasm's own function entries
        // so the local-call adapter can verify our raw target labels
        // resolve to the MFAs beam_disasm reports.
        let mut label_to_mfa: std::collections::HashMap<u32, (String, u32)> =
            std::collections::HashMap::new();
        for tf in &their_funcs {
            let (name, arity, entry) = ref_function_entry(tf);
            label_to_mfa.insert(entry, (name, arity));
        }

        for (our_fn, their_fn_term) in ours.functions.iter().zip(&their_funcs) {
            let their_fn = ref_function(their_fn_term);
            // Identity includes the entry label: ref_function_entry has
            // already validated the reference tuple's shape for the
            // label map above, and our decoder derives the same entry
            // from the label following func_info.
            let (_, their_arity, their_entry) = ref_function_entry(their_fn_term);
            assert_eq!(
                (our_fn.name.as_str(), our_fn.arity, our_fn.entry),
                (their_fn.name.as_str(), their_arity, their_entry),
                "{desc}: function identity mismatch"
            );
            assert_eq!(
                our_fn.instructions.len(),
                their_fn.code.len(),
                "{desc}: {}/{} instruction-count mismatch\n  ours:   {:?}\n  theirs: {:?}",
                their_fn.name,
                their_fn.arity,
                our_fn
                    .instructions
                    .iter()
                    .map(|i| i.op.name)
                    .collect::<Vec<_>>(),
                their_fn.code,
            );

            // The leading label/line run before func_info is compared
            // in sequence: beam_disasm's get_function_chunks /
            // labels_r walk peels each function's leading run off the
            // previous body without reordering it (`get_fun` returns
            // the peeled run as `Ls` in wire order, beam_disasm.erl
            // ~387-411), and our decoder keeps wire order, so both
            // sides put `label` before `line` exactly as the committed
            // Code bytes do. The func_info-onward body below is
            // compared in order as well.
            let our_lead_end = leading_run_len(&our_fn.instructions);
            let their_lead_end = leading_run_len_terms(&their_fn.code);
            assert_eq!(
                our_lead_end, their_lead_end,
                "{desc}: {}/{} leading-run length differs ours={our_lead_end} theirs={their_lead_end}",
                their_fn.name, their_fn.arity
            );

            // Leading run: element-for-element, in sequence.
            let our_lead = project_insts(&our_fn.instructions[..our_lead_end]);
            let their_lead = project_terms(&their_fn.code[..their_lead_end]);
            assert!(
                our_lead == their_lead,
                "{desc}: {}/{} leading-run mismatch\n  ours:   {our_lead:?}\n  theirs: {their_lead:?}",
                their_fn.name,
                their_fn.arity
            );
            instructions_compared += our_lead_end;

            // Body: func_info onward, compared in order through the adapter.
            for (idx, (our_inst, their_inst)) in our_fn.instructions[our_lead_end..]
                .iter()
                .zip(&their_fn.code[their_lead_end..])
                .enumerate()
            {
                let where_ = format!(
                    "{desc} :: {}/{} [{}] {}",
                    their_fn.name,
                    their_fn.arity,
                    our_lead_end + idx,
                    our_inst.op.name
                );
                if let Err(msg) = compare_inst(
                    our_inst,
                    their_inst,
                    ours.module.as_str(),
                    &label_to_mfa,
                    &where_,
                ) {
                    panic!("DIFFERENTIAL MISMATCH\n{msg}");
                }
                instructions_compared += 1;
            }
        }
    }

    assert!(
        instructions_compared > 0,
        "the oracle compared zero instructions -- corpus or adapter is broken"
    );
    eprintln!("beam-disasm differential: compared {instructions_compared} instructions");
}

#[test]
fn otp29_opcode_tail_fixture_exercises_every_new_opcode() {
    let bytes = read_fixture("crates/erly-beam/tests/fixtures/disasm_corpus_records.beam");
    let beam = ParsedBeam::parse(&bytes).expect("record fixture parses");
    let disasm = disassemble(&beam).expect("record fixture disassembles");
    let opcodes: std::collections::BTreeSet<&str> = disasm
        .functions
        .iter()
        .flat_map(|function| function.instructions.iter())
        .map(|instruction| instruction.op.name)
        .collect();

    for expected in [
        "bif3",
        "is_any_native_record",
        "is_native_record",
        "get_record_elements",
        "put_record",
        "is_record_accessible",
        "get_record_field",
    ] {
        assert!(
            opcodes.contains(expected),
            "record fixture must exercise OTP 29 opcode {expected}"
        );
    }
}

#[test]
fn make_fun2_adapter_compares_old_index() {
    let our_args = [Operand::Lambda(Lambda {
        module: Atom::known("old_index_probe"),
        function: Atom::known("-make/0-fun-0-"),
        arity: 0,
        label: 7,
        index: 99,
        old_index: 17,
        num_free: 0,
        old_uniq: 23,
    })];
    let mfa = Term::Tuple(vec![
        Term::Atom(Atom::known("old_index_probe")),
        Term::Atom(Atom::known("-make/0-fun-0-")),
        Term::Integer(0),
    ]);
    let matching = [
        mfa.clone(),
        Term::Integer(17),
        Term::Integer(23),
        Term::Integer(0),
    ];
    cmp_make_fun2(&our_args, "make_fun2", &matching, "constructed make_fun2")
        .expect("the adapter accepts the exact OldIndex independently of Index");

    let mismatched = [mfa, Term::Integer(18), Term::Integer(23), Term::Integer(0)];
    let error = cmp_make_fun2(&our_args, "make_fun2", &mismatched, "constructed make_fun2")
        .expect_err("a different beam_disasm OldIndex must be rejected");
    assert!(
        error.contains("OldIndex mismatch ours=17 theirs=18"),
        "unexpected comparison failure: {error}"
    );
}
