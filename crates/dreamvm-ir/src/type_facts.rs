//! Compiler-proven operand types, carried from the BEAM `Type` chunk to the
//! JIT as a sparse per-module side table.
//!
//! OTP 25+ `.beam` files carry a `Type` chunk: the compiler's proven per-operand
//! types (primary kind + numeric range), which `beam_validator` checks at
//! compile time and BeamAsm then TRUSTS to elide tag guards and overflow tests.
//! `erly-beam-disasm` decodes those into [`erly_beam_disasm::BeamType`] on the
//! `z=5` typed-register operands; `dreamvm-ir` lowering STRIPS the annotation
//! from the produced [`crate::Operand`] stream (keeping it byte-identical) and
//! deposits a reduced, JIT-actionable projection HERE instead.
//!
//! This is the side table from Step 1 of the type-chunk plumbing
//! (`docs/perf/ideal/type-chunk-plumbing.md`): a populated, tested table keyed
//! by `(ip, role)`. Step 2 added the version-TRUST gate (the table is populated
//! in `lower` only for Type-chunk versions DREAM trusts -- see
//! `lower::type_chunk_version_trusted`) and its first consumer, the JIT
//! `IsInteger` elision (`compiler.rs`, plumbing Step 2a). The tag-guard and
//! overflow-check consumers (Step 2b/2c) are DEFERRED: they measured a null on
//! every admitted workload because DREAM's unboxed lattice already elides those
//! guards on the hot integer paths (`docs/perf/runs/type-chunk-step2-2026-07-11.md`).
//!
//! ## Trust posture
//!
//! The facts the JIT will consume are all VALUE-affecting, never
//! memory-safety-affecting (eliding a fixnum tag guard turns into an in-bounds
//! `sshr`, a wrong VALUE if the fact lied, never an out-of-bounds access). Under
//! DREAM's single-tenant per-crate-tier trust model the `.beam` came from the
//! user's own `erlc` (which ran `beam_validator`), so the facts are trusted
//! exactly as OTP's own loader trusts them. erly already performs OTP's
//! STRUCTURAL load-time validation (unknown-version rejection, entry-0-ANY
//! sentinel for v3/v4). See section 3 of the design doc.

use erly_beam_disasm::{BeamType, BeamTypeBound, BeamTypeKind};
use rustc_hash::FxHashMap;

/// Which operand of an instruction a fact describes.
///
/// The role plus the instruction's absolute offset into
/// [`crate::DreamModule::instructions`] is the side-table key: a future JIT
/// consumer iterating `module.instructions[s..e]` holds the absolute `ip` and
/// knows, per opcode, which register is `a`/`b`/`c`/`src`/`dst`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperandRole {
    /// First source operand (`a` of a BIF / compare).
    A,
    /// Second source operand (`b`).
    B,
    /// Third source operand (`c`, `gc_bif3` only).
    C,
    /// Move source.
    Src,
    /// Destination register.
    Dst,
}

/// One end of a proven numeric range, preserved INDEPENDENTLY of the other.
///
/// The BEAM `Type` chunk expresses half-open ranges (`1..`, `..=255`) which the
/// JIT consumes asymmetrically: the LOW bound alone seeds the unboxed lattice
/// (region-entry lower bound), the HIGH bound alone enables overflow-check
/// elision. Flattening to `Option<(i64, i64)>` would lose the common half-open
/// case, so each bound keeps its own open/closed state. `Open` is the BEAM
/// `NegInf` for [`OperandTypeFact::low`] and `PosInf` for
/// [`OperandTypeFact::high`] (the field position disambiguates the direction).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FactBound {
    /// Unbounded on this side (BEAM `NegInf` for a low bound, `PosInf` for a
    /// high bound).
    Open,
    /// A finite signed 64-bit bound (inclusive, matching BEAM's `beam_types`).
    Finite(i64),
}

/// The JIT-actionable projection of a proven operand type's primary kind.
///
/// Deliberately reduced to the categories a JIT consumer acts on today; the
/// full [`BeamType::kinds`] set (tuple / map / atom / ...) is not carried
/// because no Step-1/Step-2 consumer reads it (single-kind non-numeric
/// type-test elision -- `is_tuple` / `is_atom` -- is a documented future lever,
/// added to [`project_fact`] when its consumer lands).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeFactKind {
    /// Proven integer whose numeric range is finite AND fully inside the fixnum
    /// window on BOTH bounds: the tag test is statically true and the value is a
    /// small integer (BeamAsm's "simplified test for small operands").
    SmallInteger,
    /// Proven integer that is not provably small (unbounded or bignum-wide
    /// range). Still statically satisfies `is_integer`; range bounds, when
    /// present, are carried in [`OperandTypeFact`] independently.
    Integer,
    /// Proven float.
    Float,
}

/// A compiler-proven type fact for one operand: its JIT-actionable [kind] plus
/// its numeric range bounds, each preserved independently.
///
/// [kind]: TypeFactKind
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OperandTypeFact {
    /// The projected primary kind.
    pub kind: TypeFactKind,
    /// Lower bound of the proven numeric range (BEAM `NegInf` -> [`FactBound::Open`]).
    pub low: FactBound,
    /// Upper bound of the proven numeric range (BEAM `PosInf` -> [`FactBound::Open`]).
    pub high: FactBound,
}

impl OperandTypeFact {
    /// Whether this operand is a PROVEN integer (small or wide). Statically
    /// satisfies `is_integer`, so a JIT `IsInteger` test on it is redundant --
    /// the elision Step 2a performs, mirroring the compile-time `Literal` arm.
    #[inline]
    pub fn proves_integer(&self) -> bool {
        matches!(
            self.kind,
            TypeFactKind::SmallInteger | TypeFactKind::Integer
        )
    }
}

/// Key into [`OperandTypeFacts`]: the operand's instruction offset and role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OperandFactKey {
    /// Absolute offset into [`crate::DreamModule::instructions`]. A `u32` is
    /// ample: no `.beam` module approaches 2^32 instructions.
    pub ip: u32,
    /// Which operand of the instruction at `ip`.
    pub role: OperandRole,
}

/// Sparse per-module side table of compiler-proven operand types.
///
/// Mirrors [`crate::LineMap`]: built during the single forward lowering pass,
/// keyed by instruction offset, empty when the module carries no JIT-actionable
/// typed operands (hand-synthesised modules, `+no_type_opt` builds, or `.beam`s
/// whose operands the compiler could not narrow). A future JIT consumer looks a
/// fact up by `(ip, role)` while iterating the instruction stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperandTypeFacts {
    facts: FxHashMap<OperandFactKey, OperandTypeFact>,
}

impl OperandTypeFacts {
    /// Record a fact for the operand at `(ip, role)`.
    ///
    /// Called only from the lowering pass for JIT-actionable operands; the vast
    /// majority of operands contribute no entry.
    pub fn record(&mut self, ip: usize, role: OperandRole, fact: OperandTypeFact) {
        self.facts.insert(
            OperandFactKey {
                ip: ip as u32,
                role,
            },
            fact,
        );
    }

    /// Look up the proven type fact for the operand at `(ip, role)`.
    ///
    /// The consumer-facing entry point (what Step 2's JIT calls): `ip` is the
    /// absolute offset into [`crate::DreamModule::instructions`] the emitter
    /// already holds.
    #[inline]
    pub fn get(&self, ip: usize, role: OperandRole) -> Option<OperandTypeFact> {
        self.facts
            .get(&OperandFactKey {
                ip: ip as u32,
                role,
            })
            .copied()
    }

    /// Whether the table carries no facts (the pure-overlay / no-type-opt case).
    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }

    /// Number of recorded facts. Used by tests and the side-table footprint note.
    pub fn len(&self) -> usize {
        self.facts.len()
    }
}

/// Project an `erly` [`BeamType`] onto a JIT-actionable [`OperandTypeFact`], or
/// `None` when the type is not something a Step-1/Step-2 consumer acts on.
///
/// Only a SINGLE-kind numeric type is actionable: a union (`integer | float`,
/// i.e. OTP's `t_number`) cannot be assumed fixnum NOR float by the JIT's
/// specialised paths, and the multi-kind "any" sentinel is never actionable.
/// Non-numeric single kinds (tuple / atom / map / ...) are a documented future
/// lever (single-kind type-test elision) with no Step-1 consumer, so they
/// project to `None` today.
pub fn project_fact(typ: &BeamType) -> Option<OperandTypeFact> {
    // Actionable iff exactly one primary kind. `[kind]` binds only a 1-element
    // slice.
    let [kind] = typ.kinds.as_slice() else {
        return None;
    };
    match kind {
        BeamTypeKind::Integer => {
            let (low, high) = project_range(typ);
            // Small-integer derivation: a finite range fully inside the fixnum
            // window proves the tag test always passes.
            let is_small = matches!(
                (low, high),
                (FactBound::Finite(lo), FactBound::Finite(hi))
                    if lo >= dreamvm_term::fixnum::FIXNUM_MIN
                        && hi <= dreamvm_term::fixnum::FIXNUM_MAX
            );
            Some(OperandTypeFact {
                kind: if is_small {
                    TypeFactKind::SmallInteger
                } else {
                    TypeFactKind::Integer
                },
                low,
                high,
            })
        }
        BeamTypeKind::Float => Some(OperandTypeFact {
            kind: TypeFactKind::Float,
            // The external Type chunk's numeric range is integer-valued; a float
            // type carries no integer bounds the fixnum consumers use.
            low: FactBound::Open,
            high: FactBound::Open,
        }),
        // Non-numeric single kinds: future single-kind type-test lever; no
        // Step-1 consumer, so no fact.
        _ => None,
    }
}

/// Project a [`BeamType`]'s optional numeric range to independent [`FactBound`]s.
fn project_range(typ: &BeamType) -> (FactBound, FactBound) {
    match typ.numeric_range {
        None => (FactBound::Open, FactBound::Open),
        Some(range) => (project_bound(range.low), project_bound(range.high)),
    }
}

/// A single BEAM bound -> [`FactBound`]. `NegInf` / `PosInf` both map to
/// [`FactBound::Open`]; the field position (low vs high) records the direction.
fn project_bound(b: BeamTypeBound) -> FactBound {
    match b {
        BeamTypeBound::Value(v) => FactBound::Finite(v),
        BeamTypeBound::NegInf | BeamTypeBound::PosInf => FactBound::Open,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_beam_disasm::BeamTypeRange;

    fn bt(kinds: Vec<BeamTypeKind>, range: Option<BeamTypeRange>) -> BeamType {
        BeamType {
            kinds,
            numeric_range: range,
            bitstring_unit: None,
        }
    }

    fn range(low: BeamTypeBound, high: BeamTypeBound) -> Option<BeamTypeRange> {
        Some(BeamTypeRange { low, high })
    }

    #[test]
    fn integer_without_range_is_open_ended_integer() {
        let f = project_fact(&bt(vec![BeamTypeKind::Integer], None)).unwrap();
        assert_eq!(f.kind, TypeFactKind::Integer);
        assert_eq!(f.low, FactBound::Open);
        assert_eq!(f.high, FactBound::Open);
    }

    #[test]
    fn half_open_low_bound_is_preserved_independently() {
        // `1..` (factorial's accumulator) -- low finite, high open. NOT provably
        // small (could exceed the fixnum window), so kind stays Integer.
        let f = project_fact(&bt(
            vec![BeamTypeKind::Integer],
            range(BeamTypeBound::Value(1), BeamTypeBound::PosInf),
        ))
        .unwrap();
        assert_eq!(f.kind, TypeFactKind::Integer);
        assert_eq!(f.low, FactBound::Finite(1));
        assert_eq!(f.high, FactBound::Open);
    }

    #[test]
    fn half_open_high_bound_is_preserved_independently() {
        // `..=255` -- high finite, low open.
        let f = project_fact(&bt(
            vec![BeamTypeKind::Integer],
            range(BeamTypeBound::NegInf, BeamTypeBound::Value(255)),
        ))
        .unwrap();
        assert_eq!(f.kind, TypeFactKind::Integer);
        assert_eq!(f.low, FactBound::Open);
        assert_eq!(f.high, FactBound::Finite(255));
    }

    #[test]
    fn finite_range_inside_fixnum_window_derives_small_integer() {
        let f = project_fact(&bt(
            vec![BeamTypeKind::Integer],
            range(BeamTypeBound::Value(0), BeamTypeBound::Value(255)),
        ))
        .unwrap();
        assert_eq!(f.kind, TypeFactKind::SmallInteger);
        assert_eq!(f.low, FactBound::Finite(0));
        assert_eq!(f.high, FactBound::Finite(255));
    }

    #[test]
    fn finite_range_wider_than_fixnum_window_stays_integer() {
        // A closed range whose high bound exceeds FIXNUM_MAX is a possible
        // bignum: NOT small.
        let over = dreamvm_term::fixnum::FIXNUM_MAX + 1;
        let f = project_fact(&bt(
            vec![BeamTypeKind::Integer],
            range(BeamTypeBound::Value(0), BeamTypeBound::Value(over)),
        ))
        .unwrap();
        assert_eq!(f.kind, TypeFactKind::Integer);
        assert_eq!(f.high, FactBound::Finite(over));
    }

    #[test]
    fn fixnum_window_edges_are_small() {
        let f = project_fact(&bt(
            vec![BeamTypeKind::Integer],
            range(
                BeamTypeBound::Value(dreamvm_term::fixnum::FIXNUM_MIN),
                BeamTypeBound::Value(dreamvm_term::fixnum::FIXNUM_MAX),
            ),
        ))
        .unwrap();
        assert_eq!(f.kind, TypeFactKind::SmallInteger);
    }

    #[test]
    fn float_projects_to_open_float() {
        let f = project_fact(&bt(vec![BeamTypeKind::Float], None)).unwrap();
        assert_eq!(f.kind, TypeFactKind::Float);
        assert_eq!(f.low, FactBound::Open);
        assert_eq!(f.high, FactBound::Open);
    }

    #[test]
    fn union_number_is_not_actionable() {
        // `t_number` (integer | float): the JIT can assume neither fixnum nor
        // float, so no fact.
        assert!(
            project_fact(&bt(vec![BeamTypeKind::Integer, BeamTypeKind::Float], None)).is_none()
        );
    }

    #[test]
    fn any_sentinel_is_not_actionable() {
        let all = vec![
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
        assert!(project_fact(&bt(all, None)).is_none());
    }

    #[test]
    fn empty_kinds_is_not_actionable() {
        assert!(project_fact(&bt(vec![], None)).is_none());
    }

    #[test]
    fn non_numeric_single_kind_has_no_fact_yet() {
        // Documented future lever (single-kind type-test elision), no consumer.
        assert!(project_fact(&bt(vec![BeamTypeKind::Tuple], None)).is_none());
        assert!(project_fact(&bt(vec![BeamTypeKind::Atom], None)).is_none());
    }

    #[test]
    fn side_table_records_and_reads_by_ip_and_role() {
        let mut facts = OperandTypeFacts::default();
        assert!(facts.is_empty());
        let fact = OperandTypeFact {
            kind: TypeFactKind::Integer,
            low: FactBound::Finite(1),
            high: FactBound::Open,
        };
        facts.record(42, OperandRole::A, fact);
        assert_eq!(facts.len(), 1);
        assert_eq!(facts.get(42, OperandRole::A), Some(fact));
        // Distinct role and distinct ip both miss.
        assert_eq!(facts.get(42, OperandRole::B), None);
        assert_eq!(facts.get(43, OperandRole::A), None);
    }
}
