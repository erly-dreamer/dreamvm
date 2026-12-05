//! Public data types on the erly_syntax::beam_diff surface.
//!
//! Identity types (`Atom`, `ModuleRef`, `FunctionRef`) come from
//! `erly-symbols`; this crate does not redefine them.

use std::collections::{BTreeMap, BTreeSet};

use erly_etf::Term;
use erly_symbols::{Atom, FunctionRef, ModuleRef};

/// Owned, decoded view of a single compiled BEAM module.
///
/// Constructed via [`crate::beam_diff::from_parsed_beam`] from a borrowed
/// [`erly_beam::ParsedBeam`]. Ownership decoupling lets
/// callers diff modules whose underlying byte buffers have different
/// lifetimes without fighting the borrow checker.
///
/// The struct also has public fields, so it can be built directly in
/// tests or tooling. `from_parsed_beam` populates the projected fields
/// (`behaviours`, `compiler_version`, `source`) from `attributes` /
/// `compile_info` and validates their shapes; a hand-built value must
/// keep those projections consistent with the raw proplists itself: the
/// diff reads the projections and does not re-derive them.
///
/// `attributes` and `compile_info` carry decoded proplist entries:
/// each `(Atom, Term)` pair is one element of the OTP proplist. Order
/// is the compiler-emitted order from the `Attr` chunk (OTP allows
/// duplicate keys, e.g. multiple `-vsn` attributes; the diff groups
/// entries by key and compares each key's values as an ordered
/// sequence).
///
/// `abstract_form` is `Some` only when the source `Dbgi` chunk
/// contained `DebugInfo::Erlang` and `parse_forms` succeeded; for
/// stripped binaries or non-Erlang debug-info backends it is `None`,
/// and the absform-side diff degrades gracefully to no-op.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledModule {
    /// The module identity. Classified into Erlang / Elixir / Gleam
    /// via [`ModuleRef::from_atom`] from the leading atom-table entry.
    pub module: ModuleRef,
    /// Decoded `ExpT` chunk: every exported function's `(name, arity,
    /// label)` triple.
    pub exports: Vec<erly_beam::Export>,
    /// Decoded `ImpT` chunk: every imported function's `(module,
    /// name, arity)` triple.
    pub imports: Vec<erly_beam::Import>,
    /// Decoded `Attr` proplist. Key-value pairs in source order.
    pub attributes: Vec<(Atom, Term)>,
    /// Decoded `CInf` proplist. Key-value pairs in source order.
    pub compile_info: Vec<(Atom, Term)>,
    /// Pre-extracted set of declared behaviour modules.
    ///
    /// Populated at construction time from `behaviour` / `behavior`
    /// attribute entries (OTP accepts both spellings, collapsed here
    /// into a single set). Each entry's value is validated as either
    /// `Term::Atom(M)` or a proper list `[M]` of atoms; non-conforming
    /// shapes surface as [`crate::beam_diff::BeamDiffError::MalformedBehaviour`]
    /// from `from_parsed_beam` -- by the time the diff sees the set,
    /// shape correctness is a build-time guarantee.
    pub behaviours: BTreeSet<Atom>,
    /// Pre-extracted `version` compile-info string, when present.
    ///
    /// This is the compiler version (`?COMPILER_VSN`) that OTP emits as
    /// `{version, ?COMPILER_VSN}` in the `CInf` chunk per
    /// `beam_asm.erl::build_attributes`. `None` means the key is absent
    /// from `CInf`; a key present with a non-charlist value fails
    /// build-time validation with
    /// [`crate::beam_diff::BeamDiffError::MalformedCompileInfoString`] rather than
    /// flowing through the diff as `other`. Duplicate `version` entries
    /// (rare; not emitted by current OTP) are all validated; the field
    /// carries the first value's decoded form.
    pub compiler_version: Option<String>,
    /// Pre-extracted `source` compile-info string, when present.
    ///
    /// Same shape contract as [`Self::compiler_version`]: `None` for an
    /// absent key, typed error at build time for a malformed value,
    /// first-occurrence value when multiple entries exist.
    pub source: Option<String>,
    /// Form list extracted from the `Dbgi` chunk's
    /// `DebugInfo::Erlang { abstract_code }`. `None` for stripped
    /// binaries or non-Erlang debug-info backends.
    pub abstract_form: Option<Vec<crate::erl_ast::Form>>,
}

/// The combined diff between two [`CompiledModule`] values. Produced
/// by [`crate::beam_diff::diff_modules`].
///
/// Each diff sub-type's "empty" shape signals "no differences on this
/// axis"; callers can check [`ModuleDiff::is_empty`] for the overall
/// verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleDiff {
    /// Module name comparison. [`ModuleNameDiff::Changed`] is the
    /// caller's signal to question its inputs (the diff is rarely
    /// meaningful across genuinely unrelated modules).
    pub module_name: ModuleNameDiff,
    /// Set-difference over [`erly_beam::Export`] entries.
    pub exports: ExportsDiff,
    /// Set-difference over [`erly_beam::Import`] entries.
    pub imports: ImportsDiff,
    /// Grouped diff over the `Attr` proplist: entries are grouped by
    /// key and each key's value list is compared as an ordered
    /// sequence in stored chunk order.
    pub attributes: AttributesDiff,
    /// Set-difference over the `behaviour` / `behavior` attribute
    /// values. Both spellings flow into the same set.
    pub behaviours: BehavioursDiff,
    /// Compile-info diff with three first-class fields and a catch-all.
    pub compile_info: CompileInfoDiff,
    /// Absform-derived presence diff. Only populated when both sides
    /// have `Some(abstract_form)`.
    pub absform: Option<AbsformDiff>,
}

impl ModuleDiff {
    /// Returns `true` when no differences were found on any axis.
    ///
    /// Callers that only care about "is anything different?" can
    /// short-circuit on this rather than walking each sub-type.
    pub fn is_empty(&self) -> bool {
        matches!(self.module_name, ModuleNameDiff::Same(_))
            && self.exports.is_empty()
            && self.imports.is_empty()
            && self.attributes.is_empty()
            && self.behaviours.is_empty()
            && self.compile_info.is_empty()
            && self.absform.as_ref().is_none_or(AbsformDiff::is_empty)
    }
}

/// Module-name comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleNameDiff {
    /// Both sides reference the same module identity.
    Same(ModuleRef),
    /// The two sides reference different module identities.
    Changed {
        /// Left-hand side's module.
        left: ModuleRef,
        /// Right-hand side's module.
        right: ModuleRef,
    },
}

/// Export-table diff.
///
/// Entries are keyed on [`FunctionRef`]; an arity-changed export
/// (`f/1` -> `f/2`) appears as one entry in `removed` and one in
/// `added` rather than a synthetic "arity_changed" variant. `f/1`
/// and `f/2` are distinct functions in OTP's model.
///
/// Exports whose arity does not fit in `u8` (the [`FunctionRef`]
/// arity bound, matching OTP's documented 255 limit) are silently
/// dropped at conversion time. BEAM exports rarely exceed `u8::MAX`
/// in practice; the input `Vec<Export>` carries `u32` arities only
/// because the wire format does.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExportsDiff {
    /// Functions exported on the right but not on the left.
    pub added: BTreeSet<FunctionRef>,
    /// Functions exported on the left but not on the right.
    pub removed: BTreeSet<FunctionRef>,
}

impl ExportsDiff {
    /// Returns `true` when both sets are empty.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

/// Import-table diff. See [`ExportsDiff`] for the modelling rationale
/// (the same set-difference shape is used).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportsDiff {
    /// Functions imported on the right but not on the left.
    pub added: BTreeSet<FunctionRef>,
    /// Functions imported on the left but not on the right.
    pub removed: BTreeSet<FunctionRef>,
}

impl ImportsDiff {
    /// Returns `true` when both sets are empty.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

/// Attribute-proplist diff. Entries are grouped by key (a key may
/// appear multiple times in the OTP proplist; `-vsn(...)` is the
/// canonical pathological case), and the value list under each key is
/// compared as an ordered sequence in stored chunk order, so a
/// same-key permutation counts as changed.
///
/// Keys unique to one side flow into `added` / `removed`; keys present
/// on both sides whose value lists differ flow into `changed`. The
/// `behaviour` / `behavior` keys remain in the attribute diff *and* are
/// also routed into [`BehavioursDiff`] for ergonomics; callers
/// should not assume they were filtered out here.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AttributesDiff {
    /// Keys present on the right but not on the left, with their
    /// right-side value list.
    pub added: BTreeMap<Atom, Vec<Term>>,
    /// Keys present on the left but not on the right, with their
    /// left-side value list.
    pub removed: BTreeMap<Atom, Vec<Term>>,
    /// Keys present on both sides whose value lists differ.
    pub changed: BTreeMap<Atom, AttributeValueDiff>,
}

impl AttributesDiff {
    /// Returns `true` when every sub-collection is empty.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

/// The value-list pair for a single key whose values differ between
/// the two sides.
///
/// Comparison is structural via `PartialEq` on [`Term`]: the whole
/// value list on the left vs. the whole value list on the right.
/// Per-element structural diff (`-vsn({1,2,3})` decomposed to a
/// tuple-element delta against `-vsn({1,2,4})`) is not modeled here.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AttributeValueDiff {
    /// The left-side value list under this key.
    pub left: Vec<Term>,
    /// The right-side value list under this key.
    pub right: Vec<Term>,
}

/// Behaviour-attribute diff. Both `behaviour` and `behavior` spellings
/// flow into the same set; OTP accepts either and we collapse them at
/// extraction time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BehavioursDiff {
    /// Behaviours declared on the left side: the `removed` names plus
    /// the unchanged overlap.
    pub old_members: BTreeSet<Atom>,
    /// Behaviours declared on the right side.
    pub new_members: BTreeSet<Atom>,
    /// Behaviours declared on the right but not on the left.
    pub added: BTreeSet<Atom>,
    /// Behaviours declared on the left but not on the right.
    pub removed: BTreeSet<Atom>,
}

impl BehavioursDiff {
    /// Returns `true` when no membership change exists between the two
    /// sides. Per-side membership sets may still be non-empty.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

/// Compile-info proplist diff. Three first-class fields named because
/// callers care about them ubiquitously; everything else falls into
/// `other` keyed on the proplist atom.
///
/// Each named field is `Some` only when that key's values differ
/// between the sides; missing-on-one-side surfaces in `other` rather
/// than being inferred via the named fields.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompileInfoDiff {
    /// `(left, right)` compiler `version` strings when they differ.
    ///
    /// This is the `{version, ?COMPILER_VSN}` entry OTP emits in the
    /// `CInf` chunk per `beam_asm.erl::build_attributes`; useful for
    /// cross-OTP-version diffing.
    pub compiler_version_changed: Option<(String, String)>,
    /// `(left, right)` `source` strings when they differ.
    pub source_changed: Option<(String, String)>,
    /// `(left, right)` `options` term lists when they differ.
    pub options_changed: Option<(Vec<Term>, Vec<Term>)>,
    /// Every other compile-info key whose values differ between the
    /// sides, plus keys unique to one side.
    pub other: BTreeMap<Atom, AttributeValueDiff>,
}

impl CompileInfoDiff {
    /// Returns `true` when every named field is `None` and `other` is
    /// empty.
    pub fn is_empty(&self) -> bool {
        self.compiler_version_changed.is_none()
            && self.source_changed.is_none()
            && self.options_changed.is_none()
            && self.other.is_empty()
    }
}

/// Absform-derived presence diff. Surfaces what's *present* on each
/// side, not what changed in the body. Body-level work (specs, types,
/// function clauses) belongs in a higher-layer caller.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AbsformDiff {
    /// Records added, removed, or whose field list changed.
    pub records: RecordsDiff,
    /// Callbacks (`-callback`) added or removed by name+arity.
    pub callbacks_present: CallbacksPresenceDiff,
    /// Functions added or removed by name+arity.
    pub functions_present: FunctionsPresenceDiff,
}

impl AbsformDiff {
    /// Returns `true` when every sub-diff is empty.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
            && self.callbacks_present.is_empty()
            && self.functions_present.is_empty()
    }
}

/// Record-presence diff plus per-record field-list comparison.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RecordsDiff {
    /// Record names declared on the right but not on the left.
    pub added: BTreeSet<Atom>,
    /// Record names declared on the left but not on the right.
    pub removed: BTreeSet<Atom>,
    /// Record names present on both sides whose field lists differ.
    pub changed: BTreeMap<Atom, RecordFieldsDiff>,
}

impl RecordsDiff {
    /// Returns `true` when every sub-collection is empty.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

/// Per-record field-list diff.
///
/// `added` / `removed` are set-differences over field names; the
/// `reordered` flag fires when the surviving overlap of fields
/// appears in a different order between the two sides. OTP records
/// are positionally indexed, so a reorder can break callers of the
/// changed record that use the affected positions; whether a given
/// caller is affected is beyond this comparison.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecordFieldsDiff {
    /// Field names declared on the right but not on the left.
    pub added: BTreeSet<Atom>,
    /// Field names declared on the left but not on the right.
    pub removed: BTreeSet<Atom>,
    /// `true` when the surviving overlap of fields appears in a
    /// different order between the two sides.
    pub reordered: bool,
}

/// Callback-presence diff: which `-callback` declarations exist on
/// each side, by name + arity.
///
/// Signature changes (`-callback f() -> ok.` -> `-callback f() ->
/// {ok, term()}.`) belong to a higher-layer spec-diff caller, not this crate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallbacksPresenceDiff {
    /// Callbacks declared on the right but not on the left.
    pub added: BTreeSet<FunctionRef>,
    /// Callbacks declared on the left but not on the right.
    pub removed: BTreeSet<FunctionRef>,
}

impl CallbacksPresenceDiff {
    /// Returns `true` when both sets are empty.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

/// Function-presence diff: which top-level function definitions exist
/// on each side, by name + arity.
///
/// Function-body changes (clauses, guards, expressions) are out of
/// scope for this crate; only presence is reported.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FunctionsPresenceDiff {
    /// Functions defined on the right but not on the left.
    pub added: BTreeSet<FunctionRef>,
    /// Functions defined on the left but not on the right.
    pub removed: BTreeSet<FunctionRef>,
}

impl FunctionsPresenceDiff {
    /// Returns `true` when both sets are empty.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}
