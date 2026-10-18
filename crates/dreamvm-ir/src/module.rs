//! The lowered module: instruction stream, label table, metadata, and
//! the lookup caches built over them.

use std::fmt;
use std::sync::{Arc, OnceLock};

use dreamvm_loader::BeamSourceIdentity;
use erly_symbols::{Atom, Mfa};
use rustc_hash::{FxBuildHasher, FxHashSet};

use crate::{
    BreakpointLineTable, ExtFunc, Instruction, IrError, Label, LabelOffsets, LineMap,
    ModuleAtomIndex, ModuleTermIndex, ModuleValue, OperandTypeFacts, PortableAtomImageBuilder,
    PortableModuleAtomImage, PortableModuleTermImage, ResolvedLocation,
};

// ---------------------------------------------------------------------------
// DreamModule
// ---------------------------------------------------------------------------

/// Process-local identity for a hand-built module generation.
///
/// Synthetic modules have no canonical byte stream, so they cannot use a
/// [`dreamvm_loader::RawBeamSha256`] or enter a persistent artifact key. This
/// token distinguishes independently-built synthetic generations in runtime
/// caches. Cloning a [`DreamModule`] preserves the token because the clone is
/// another owner of the same logical code generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SyntheticModuleGeneration(std::num::NonZeroU64);

impl SyntheticModuleGeneration {
    fn fresh() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(1);
        let value = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
            .expect("synthetic module generation identity exhausted");
        Self(std::num::NonZeroU64::new(value).expect("generation starts at one"))
    }

    /// Choose the runtime discriminator appropriate for the module's source.
    ///
    /// Raw modules use their complete-input digest as generation identity, so
    /// this field is deliberately a stable placeholder for them. Synthetic
    /// modules have no digest and therefore need a fresh process-local value.
    pub(crate) fn for_source_identity(source_identity: BeamSourceIdentity) -> Self {
        match source_identity {
            BeamSourceIdentity::RawBeam(_) => {
                Self(std::num::NonZeroU64::new(1).expect("raw placeholder is non-zero"))
            }
            BeamSourceIdentity::Synthetic => Self::fresh(),
        }
    }
}

/// Per-module cold provenance and reflection metadata.
///
/// Carries the data that `erlang:get_module_info(M, Key)` returns and that
/// nothing on the hot dispatch path touches. It travels with the module
/// wherever the loader places it, providing one source of truth for
/// reflection. Lowering preserves every source value exactly, including a
/// valid empty `FunT` table and an all-zero MD5. Synthetic modules use the
/// defaults for reflection fields they do not supply.
#[derive(Debug, Clone)]
pub struct ModuleMetadata {
    /// Identity of the exact raw `.beam` input, or `Synthetic` for modules
    /// constructed without a loader pass. This is cold artifact provenance;
    /// it is not part of OTP module reflection and remains distinct from MD5.
    pub source_identity: BeamSourceIdentity,
    /// Process-local discriminator used only when `source_identity` is
    /// [`BeamSourceIdentity::Synthetic`].
    ///
    /// Raw modules are identified by their exact complete-input SHA-256 and
    /// ignore this field. This value is runtime cache identity only: it must
    /// never be serialized or substituted for persistent artifact provenance.
    pub synthetic_generation: SyntheticModuleGeneration,
    /// Exported functions (the subset of [`DreamModule::functions`] that
    /// the `.beam` `ExpT` chunk lists). Preserves chunk order, which is
    /// what OTP's `module_info(exports)` returns.
    pub exports: Vec<(ModuleAtomIndex, u32)>,
    /// Module attributes from the `Attr` chunk, named by their exact portable
    /// image root. `None` when the source `.beam` had no `Attr` chunk.
    pub attributes: Option<ModuleTermIndex>,
    /// Compile info from the `CInf` chunk -- the OTP compile-time
    /// proplist returned by `module_info(compile)`. It uses the same portable
    /// image indexing as `attributes`. `None` when the source `.beam` had no `CInf`
    /// chunk (rare; OTP-compiled modules always carry one).
    pub compile: Option<ModuleTermIndex>,
    /// Module identity digest per `beam_lib:md5/1`.
    ///
    /// These bytes are exact, including an all-zero digest. Use
    /// [`Self::source_identity`], never a digest sentinel, to distinguish raw
    /// and synthetic modules.
    pub md5: [u8; 16],
    /// Complete validated local-fun declaration table in source `FunT` order.
    ///
    /// This is cold declaration and wire-resolution metadata. It does not own
    /// callable generations or participate in local-fun value identity.
    pub local_funs: LocalFunDeclarations,
}

impl Default for ModuleMetadata {
    fn default() -> Self {
        Self {
            source_identity: BeamSourceIdentity::Synthetic,
            synthetic_generation: SyntheticModuleGeneration::fresh(),
            exports: Vec::new(),
            attributes: None,
            compile: None,
            md5: [0; 16],
            local_funs: LocalFunDeclarations::default(),
        }
    }
}

/// One validated row from a module's complete ordered `FunT` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalFunDeclaration {
    /// Compiler-generated function atom carried by this source row.
    pub(crate) declared_function: ModuleAtomIndex,
    /// Actual decoded function that owns this row's entry label.
    pub(crate) function: ModuleAtomIndex,
    /// Total target arity, including captured environment values.
    pub(crate) total_arity: u32,
    /// Callable arity, excluding captured environment values.
    pub(crate) callable_arity: u32,
    /// Entry label named by this source row.
    pub(crate) fun_label: u32,
    /// Compiler-assigned canonical entry index.
    pub(crate) index: u32,
    /// Source table ordinal retained in the signed legacy field.
    pub(crate) old_index: i32,
    /// Number of captured environment values for this source row.
    pub(crate) num_free: u32,
    /// Compiler-assigned legacy uniqueness word.
    pub(crate) old_uniq: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CanonicalLocalFunProjection {
    pub(crate) key: (u32, u32),
    pub(crate) first_ordinal: usize,
    pub(crate) last_ordinal: usize,
}

/// Complete local-fun declarations plus their eager canonical projection.
///
/// Rows remain in exact source order, including unused and duplicate rows.
/// Duplicate `(index, callable_arity)` rows share the first row's legacy
/// metadata and the last row's function and label, matching OTP's fun-entry
/// upsert followed by ordered code-address installation.
#[derive(Debug, Clone, Default)]
pub struct LocalFunDeclarations {
    pub(crate) rows: Vec<LocalFunDeclaration>,
    pub(crate) canonical: Vec<CanonicalLocalFunProjection>,
}

/// One complete canonical resolution for a loaded local-fun entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFunResolution {
    /// Function that owns the final installed target label.
    pub function: ModuleAtomIndex,
    /// Final target label installed by source-order duplicate folding.
    pub fun_label: u32,
    /// First declaration's signed legacy table ordinal.
    pub old_index: i32,
    /// First declaration's legacy uniqueness word.
    pub old_uniq: u32,
}

impl LocalFunDeclarations {
    /// Return every declaration in exact source `FunT` order.
    pub(crate) fn rows(&self) -> &[LocalFunDeclaration] {
        &self.rows
    }

    pub(crate) fn canonical_projection(
        &self,
        index: u32,
        callable_arity: u32,
    ) -> Option<(&LocalFunDeclaration, &LocalFunDeclaration)> {
        let key = (index, callable_arity);
        let projection = self
            .canonical
            .binary_search_by_key(&key, |projection| projection.key)
            .ok()
            .map(|position| &self.canonical[position])?;
        Some((
            &self.rows[projection.first_ordinal],
            &self.rows[projection.last_ordinal],
        ))
    }

    pub(crate) fn from_validated_rows_with_storage(
        rows: Vec<LocalFunDeclaration>,
        mut canonical: Vec<CanonicalLocalFunProjection>,
    ) -> Self {
        canonical.clear();
        assert!(
            canonical.capacity() >= rows.len(),
            "validated local-fun canonical storage must be pre-reserved"
        );
        for (ordinal, row) in rows.iter().enumerate() {
            canonical.push(CanonicalLocalFunProjection {
                key: (row.index, row.callable_arity),
                first_ordinal: ordinal,
                last_ordinal: ordinal,
            });
        }
        canonical.sort_unstable_by_key(|projection| (projection.key, projection.first_ordinal));
        let mut write = 0usize;
        for read in 0..canonical.len() {
            let projection = canonical[read];
            if write > 0 && canonical[write - 1].key == projection.key {
                canonical[write - 1].last_ordinal = projection.last_ordinal;
            } else {
                canonical[write] = projection;
                write += 1;
            }
        }
        canonical.truncate(write);
        Self { rows, canonical }
    }

    pub(crate) fn into_storage(
        self,
    ) -> (Vec<LocalFunDeclaration>, Vec<CanonicalLocalFunProjection>) {
        (self.rows, self.canonical)
    }
}

/// Stored function-resolution index.
///
/// `hashbrown` accepts an [`Equivalent`](hashbrown::Equivalent) borrowed query,
/// allowing the hot resolver to hash `&Atom` and `u32` directly while the map
/// continues to own its canonical atom keys.
type FunctionIndex = hashbrown::HashMap<(Atom, u32), usize, FxBuildHasher>;

/// Lowering provenance for one atomic BEAM tail-call opcode that DREAM
/// currently represents as two instructions.
///
/// `call_last` and `call_ext_last` carry their deallocation operand on the
/// call itself. DREAM executes the same operation as an adjacent
/// `Deallocate` plus `CallOnly` or `CallExtOnly`. Keeping the source pairing
/// separate from the executable instructions lets semantic analysis
/// distinguish that intentional split from an arbitrary hand-written pair.
/// Consumers also revalidate the recorded adjacent instruction shapes before
/// treating the deallocation as source-atomic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AtomicTailCallLowering {
    pub(crate) deallocate: usize,
    pub(crate) tail_call: usize,
}

/// Source relationships that are lost when one BEAM opcode expands into
/// multiple executable IR instructions.
#[derive(Debug, Clone, Default)]
pub(crate) struct LoweringProvenance {
    atomic_tail_calls: Vec<AtomicTailCallLowering>,
}

impl LoweringProvenance {
    pub(crate) fn record_atomic_tail_call(&mut self, deallocate: usize, tail_call: usize) {
        debug_assert_eq!(tail_call, deallocate + 1);
        debug_assert!(
            self.atomic_tail_calls
                .last()
                .is_none_or(|prior| prior.deallocate < deallocate)
        );
        self.atomic_tail_calls.push(AtomicTailCallLowering {
            deallocate,
            tail_call,
        });
    }

    #[inline]
    pub(crate) fn atomic_tail_call_at(&self, deallocate: usize) -> Option<AtomicTailCallLowering> {
        self.atomic_tail_calls
            .binary_search_by_key(&deallocate, |site| site.deallocate)
            .ok()
            .map(|index| self.atomic_tail_calls[index])
    }

    pub(crate) fn atomic_tail_calls(&self) -> &[AtomicTailCallLowering] {
        &self.atomic_tail_calls
    }
}

/// Borrowed `(name, arity)` probe for [`FunctionIndex`].
///
/// Its hash stream deliberately matches Rust's tuple hash stream: canonical
/// `Atom` identity followed by arity. Packed VM fields never become identity.
pub(crate) struct FunctionLookup<'a> {
    pub(crate) name: &'a Atom,
    pub(crate) arity: u32,
}

impl std::hash::Hash for FunctionLookup<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(self.name, state);
        std::hash::Hash::hash(&self.arity, state);
    }
}

impl hashbrown::Equivalent<(Atom, u32)> for FunctionLookup<'_> {
    fn equivalent(&self, key: &(Atom, u32)) -> bool {
        self.arity == key.1 && self.name == &key.0
    }
}

/// The post-lowering in-memory module.
///
/// Produced by [`crate::lower`]. Contains all instructions in code order plus
/// the metadata the interpreter needs for label resolution and function
/// dispatch, and the reflection metadata that `erlang:get_module_info`
/// surfaces.
#[derive(Debug)]
pub struct DreamModule {
    /// Complete portable canonical atom image for this module.
    pub atom_image: PortableModuleAtomImage,
    /// Module name locus in [`Self::atom_image`].
    pub name: ModuleAtomIndex,
    /// Complete declared import table from the `.beam` `ImpT` chunk.
    ///
    /// This cold loader-lifecycle data is separate from reflection metadata.
    /// It includes entries no lowered instruction references because OTP
    /// creates an inactive export entry for every declared import.
    pub imports: Vec<(ModuleAtomIndex, ModuleAtomIndex, u32)>,
    /// Per-function metadata in code order.
    pub functions: Vec<FunctionIr>,
    /// Flat instruction vector: all instructions from all functions,
    /// concatenated in code order.
    pub instructions: Vec<Instruction>,
    /// Complete cache-free portable value image for this module generation.
    ///
    /// Runtime code ownership activates this image once for one exact VM and
    /// retains the resulting cohort beside the current or old executable
    /// generation. This image owns no heap or VM-local term index. Other
    /// existing [`DreamModule`] fields still carry VM-local atom indices until
    /// the separate executable-atom activation cut replaces them.
    pub literal_image: PortableModuleTermImage,
    /// Label count declared by the source `Code` header: every label
    /// definition is below it. Hand-built modules declare one past their
    /// highest label.
    pub label_count: u32,
    /// Maps `Label` values to offsets in `instructions`.
    ///
    /// Built during lowering. The interpreter uses this table for `jump`,
    /// guard failure branches, and `call`/`call_only` dispatch. Backed by a
    /// dense array indexed by label number (no per-lookup hashing); see
    /// [`LabelOffsets`].
    pub label_offsets: LabelOffsets,
    /// Reflection metadata returned by `erlang:get_module_info`. Travels
    /// with the module through every store. Default values for hand-
    /// synthesised modules (tests); real values for `.beam`-loaded ones.
    pub metadata: ModuleMetadata,
    /// Sparse instruction-offset -> `{file, line}` index, built from the
    /// `.beam`'s `Line` chunk during lowering. Empty when the module was
    /// compiled without line info (`+slim`) or hand-synthesised. The
    /// interpreter reads this at exception-raise time to populate each
    /// stack frame's source location, producing OTP-faithful
    /// `{M, F, A, [{file, F}, {line, L}]}` stacktraces.
    pub line_map: LineMap,
    /// Source lines at which the line debugger can install a breakpoint, built
    /// from the `.beam`'s `debug_line` markers (`erlc +beam_debug_info`) during
    /// lowering. Empty for every module compiled without that option. This is a
    /// side table: populating it does not change the lowered instruction
    /// stream. `erl_debugger:breakpoints/1,3` enumerate it and
    /// `erl_debugger:breakpoint/3` validates against it. See
    /// [`BreakpointLineTable`].
    pub breakpoint_lines: BreakpointLineTable,
    /// Sparse `(instruction offset, operand role) -> proven type fact`, built
    /// from the `.beam`'s `Type` chunk during lowering. Empty when the module
    /// carries no JIT-actionable typed operands (`+no_type_opt`, hand-synthesised
    /// modules, or operands the compiler could not narrow). This is a side
    /// table: populating it does not change the lowered instruction stream.
    /// The JIT may use trusted facts to omit checks that the compiler already
    /// proved. See [`OperandTypeFacts`].
    pub operand_type_facts: OperandTypeFacts,
    /// Relationships between source BEAM opcodes and their expanded IR.
    ///
    /// This source/lowering provenance is separate from executable instruction
    /// payloads. It is retained across relocatable encoding so semantic
    /// analysis and interpreter physical-slot retirement never have to guess
    /// whether adjacent instructions originated as one atomic opcode.
    pub(crate) lowering_provenance: LoweringProvenance,
    // Runtime-generated process entry coordinates have no BEAM caller frame.
    // Only native_entry_module sets this; catalog images regenerate per VM.
    pub(crate) native_process_entry: bool,
    /// Lazily-built `(name, arity) -> entry_ip` resolution map.
    ///
    /// Cross-module call dispatch (`call_ext`, `call_ext_only`, `apply`,
    /// `apply_last`, the `find_function_entry_ip` / `call_named_function`
    /// helpers) needs to resolve a target MFA to the instruction offset of
    /// its entry. The naive resolution -- `functions.iter().find(name &&
    /// arity)` then `label_offsets.get(entry)` -- is O(n) over the module's
    /// function list on *every* call into the module. A module-load /
    /// cross-module-call storm (rebar3, Elixir/iex boot) pays that scan
    /// once per call; a module with ~200 functions makes it the dominant
    /// per-call cost.
    ///
    /// This cache flattens that to O(1). It is built lazily on the first
    /// resolution (the build itself is O(n), paid once per module) and
    /// derived purely from `functions` + `label_offsets`, both immutable
    /// after lowering -- so it can never go stale and needs no maintenance
    /// at the struct-literal sites. See [`DreamModule::resolve_function`].
    ///
    /// OTP gets this for free: the C BEAM resolves cross-module calls via
    /// the export-table pointer baked into the call site at load time, so
    /// there is no per-call lookup at all. DREAM keeps module-local IPs, so
    /// the first call into a module pays the build, every subsequent call
    /// is a single hash probe.
    pub(crate) function_index: OnceLock<FunctionIndex>,
    /// Per-instruction slots for large `select_val` indexes.
    ///
    /// Small `select_val` tables stay linear because the branch and indexed
    /// lookup overhead can dominate a handful of comparisons. For larger dense
    /// small-integer tables, this maps instruction offset to an entry in
    /// `select_val_indices`. Empty means the module has no indexed select.
    pub(crate) select_val_index_slots: Vec<u32>,
    /// Compact storage for large `select_val` indexes. Each index stores the
    /// first label for a value, preserving the linear scan's first-match
    /// behavior if malformed bytecode repeats a case value.
    pub(crate) select_val_indices: Vec<SelectValIndex>,
    /// Lazily-built export-gated `(name, arity) -> entry_ip` resolution map.
    ///
    /// The cross-module dispatch family (`call_ext`, `call_ext_only`,
    /// `apply`, `apply_last`, `call_fun` on an external fun) must reach only
    /// EXPORTED functions, exactly as the C BEAM resolves a remote call
    /// through the module's export table: a private (non-exported) function
    /// is reachable only via an intra-module `call`/`call_only` (label-based,
    /// never an MFA lookup). [`function_index`](Self::function_index) keys on
    /// every loaded function (it backs `function_at_ip` reflection and the
    /// local helpers), so resolving remote calls against it lets an external
    /// caller reach a private function, which diverges from BEAM semantics.
    /// This map is the export-gated sibling: it holds only the
    /// `metadata.exports` subset. See
    /// [`DreamModule::resolve_exported_function`].
    pub(crate) exported_function_index: OnceLock<FunctionIndex>,
    /// Lazily-built ascending `(entry instruction offset, function index)`
    /// index backing [`DreamModule::function_at_ip`].
    ///
    /// `function_at_ip` answers "which function contains this instruction
    /// offset". Its documented consumer was the exception path, where an O(n)
    /// scan over `functions` (one `label_offsets` probe each) is immaterial.
    /// It is not the only consumer: the JIT's local-call hook resolves the
    /// callee through it on *every* `call` / `call_only` into a non-skipped
    /// target, so the scan runs per local call and a module with ~200
    /// functions pays ~200 probes to answer a question with one right answer.
    ///
    /// This flattens the scan to a binary search. It is built lazily on first
    /// use (O(n log n) once per module) and derived purely from `functions` +
    /// `label_offsets`, both immutable after lowering, so it cannot go stale.
    /// Two functions sharing one entry offset resolve to the earlier of them,
    /// matching the scan's strictly-greater (`entry_off > prev`) update rule.
    pub(crate) entry_ip_index: OnceLock<Vec<(usize, usize)>>,
    /// Per-instruction export-entry cache for static external user calls.
    ///
    /// OTP's external-call path reaches an export entry instead of resolving an
    /// MFA against the module table on every call. DREAM still needs module-
    /// local instruction offsets, so the interpreter records the resolved target
    /// module generation and entry offset on the caller instruction after the
    /// ordered intercept / BIF chain has fallen through to user code.
    ///
    /// Cache hits validate both the VM's code-load epoch and the caller's
    /// module-table snapshot identity. A code load / delete swaps module-table
    /// snapshots and bumps the epoch; either change rejects the old hit. The
    /// target module is held weakly so a stale callsite does not keep purged old
    /// code alive.
    pub(crate) export_call_cache: OnceLock<Arc<[ExportCallCacheSlot]>>,
    /// Per-instruction "the leaf JIT declared this callee-entry / call_ext callsite
    /// `InterpreterOnly`" flags, indexed by offset into `instructions`. Lazily
    /// allocated on the first skip mark (empty/untouched in non-`unsafe-jit` builds).
    /// The interpreter's per-call skip check reads this as an O(1) atomic load
    /// instead of a thread-local + `RefCell` + hashed-`(module_ptr, ip)` set lookup
    /// -- the message-passing dispatch-loop cost the JIT hook adds. A plain data
    /// field (no dependency on the JIT crate); a stale flag after code reload just
    /// denies the JIT to a function (behaviourally safe -- the interpreter runs it).
    pub(crate) jit_skip: OnceLock<Arc<[std::sync::atomic::AtomicBool]>>,
    /// Native-record definitions this module declares (OTP 29 typed records,
    /// the `"Recs"` chunk). Empty for the overwhelming majority of modules.
    /// Consulted by `put_record` *creation* (the only op that needs the full
    /// field set + defaults + export flag); field reads / updates / matches are
    /// answered from the self-describing record instance. See [`RecordDef`].
    pub records: Vec<RecordDef>,
}

/// A native-record definition (OTP 29 typed records), lowered from the
/// `"Recs"` chunk. Owned by the defining [`DreamModule`]; the module name is
/// implicit ([`DreamModule::name`]).
#[derive(Debug, Clone)]
pub struct RecordDef {
    /// The record name.
    pub name: ModuleAtomIndex,
    /// Whether the record is exported (`-export_record`) -- accessible from
    /// other modules and via the external `#Module:Name{}` form.
    pub is_exported: bool,
    /// Fields in the compiler-emitted (definition) order. Field reads are by
    /// atom name (order-independent); creation fills unset fields from the
    /// defaults here.
    pub fields: Vec<RecordFieldDef>,
}

/// One field of a [`RecordDef`].
#[derive(Debug, Clone)]
pub struct RecordFieldDef {
    /// The field name.
    pub name: ModuleAtomIndex,
    /// The portable field default, or `None` for a mandatory field (creating
    /// the record without setting it raises `error:{novalue, _}`).
    pub default: Option<ModuleValue>,
}

#[derive(Debug, Clone)]
pub(crate) enum SelectValIndex {
    DenseInt {
        min: i64,
        labels: Vec<Option<Label>>,
    },
}

const SELECT_VAL_INDEX_NONE: u32 = u32::MAX;

impl SelectValIndex {
    #[inline]
    fn lookup(&self, value: i64) -> Option<Label> {
        match self {
            SelectValIndex::DenseInt { min, labels } => {
                let offset = value.checked_sub(*min)? as usize;
                labels.get(offset).copied().flatten()
            }
        }
    }
}

pub(crate) fn build_select_val_indices(
    instructions: &[Instruction],
) -> (Vec<u32>, Vec<SelectValIndex>) {
    let mut slots = Vec::new();
    let mut indices = Vec::new();
    for (ip, instr) in instructions.iter().enumerate() {
        let Instruction::SelectVal { cases, .. } = instr else {
            continue;
        };
        if cases.len() < DreamModule::SELECT_VAL_INDEX_MIN_CASES {
            continue;
        }

        if let Some(index) = build_dense_int_select_val_index(cases) {
            if slots.is_empty() {
                slots = vec![SELECT_VAL_INDEX_NONE; instructions.len()];
            }
            slots[ip] = indices.len() as u32;
            indices.push(index);
        }
    }
    (slots, indices)
}

fn build_dense_int_select_val_index(cases: &[(ModuleValue, Label)]) -> Option<SelectValIndex> {
    let mut min = i64::MAX;
    let mut max = i64::MIN;
    for (case, _) in cases {
        let n = case.as_small()?;
        min = min.min(n);
        max = max.max(n);
    }

    let span = usize::try_from(i128::from(max) - i128::from(min) + 1).ok()?;
    let max_span = cases.len().saturating_mul(4).min(4096);
    if span > max_span {
        return None;
    }

    let mut labels = vec![None; span];
    for (case, label) in cases {
        let n = case.as_small().expect("checked above");
        let offset = n.checked_sub(min)? as usize;
        let slot = &mut labels[offset];
        if slot.is_none() {
            *slot = Some(*label);
        }
    }

    Some(SelectValIndex::DenseInt { min, labels })
}

impl DreamModule {
    /// Minimum case-table length where `select_val` considers an index.
    pub const SELECT_VAL_INDEX_MIN_CASES: usize = 16;

    /// Resolve one atom locus against this module's exact portable image.
    #[must_use]
    pub fn atom(&self, index: ModuleAtomIndex) -> Option<&Atom> {
        self.atom_image.get(index)
    }

    pub(crate) fn own_atom(&self, index: ModuleAtomIndex) -> &Atom {
        self.atom(index)
            .expect("an executable atom locus belongs to its module image")
    }

    /// Borrow the canonical module name.
    ///
    /// # Panics
    ///
    /// Panics only if an internal constructor violated the atom-image
    /// membership invariant for the module-name locus.
    #[must_use]
    pub fn module_name(&self) -> &Atom {
        self.atom(self.name)
            .expect("a constructed module name belongs to its atom image")
    }

    /// Whether `ip` is the deallocation half of one source BEAM tail call.
    ///
    /// `call_last` and `call_ext_last` each lower to two DREAM instructions,
    /// but their frame deallocation is part of the source call rather than an
    /// independently resumable `deallocate` opcode. This query exposes only
    /// that source provenance; consumers never infer the relationship from an
    /// adjacent `CallOnly` or `CallExtOnly` instruction.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn is_source_atomic_tail_call_deallocation(&self, ip: usize) -> bool {
        let Some(site) = self.lowering_provenance.atomic_tail_call_at(ip) else {
            return false;
        };
        ip.checked_add(1) == Some(site.tail_call)
            && matches!(
                self.instructions.get(ip),
                Some(Instruction::Deallocate { .. })
            )
            && matches!(
                self.instructions.get(site.tail_call),
                Some(Instruction::CallOnly { .. } | Instruction::CallExtOnly { .. })
            )
    }

    /// Project the code-server metadata retained for this lowered generation.
    ///
    /// Lowering preserves the source digest and compiler-emitted `on_load`
    /// marker, so module producers do not need to retain the transient
    /// [`dreamvm_loader::ModuleRepr`] merely to join dispatch publication with
    /// callable-generation admission.
    #[doc(hidden)]
    pub fn loaded_info(&self) -> dreamvm_loader::LoadedModuleInfo {
        let on_load = self
            .functions
            .iter()
            .enumerate()
            .find_map(|(index, function)| {
                let start = self.label_offsets.get(&function.entry).copied()?;
                let end = self
                    .functions
                    .get(index + 1)
                    .and_then(|next| self.label_offsets.get(&next.entry).copied())
                    .unwrap_or(self.instructions.len());
                self.instructions[start..end]
                    .iter()
                    .any(|instruction| matches!(instruction, Instruction::OnLoad))
                    .then(|| {
                        Mfa::new(
                            self.module_name().clone(),
                            self.atom(function.name)
                                .expect("a function name belongs to its module atom image")
                                .clone(),
                            0,
                        )
                    })
            });
        dreamvm_loader::LoadedModuleInfo {
            name: self.module_name().clone(),
            md5: self.metadata.md5,
            on_load,
        }
    }

    /// Build a [`DreamModule`] with default (empty) reflection metadata.
    ///
    /// Convenience constructor for hand-synthesised test modules that do not
    /// need real `.beam`-sourced metadata (source identity, attributes,
    /// compile info, md5, exports). The production loader path goes through
    /// [`crate::lower`], which populates [`ModuleMetadata`] from
    /// `dreamvm_loader::ModuleRepr`.
    ///
    /// # Panics
    ///
    /// Panics when the module, a function, or an executable instruction carries
    /// an atom locus minted by another image.
    pub fn with_defaults(
        atom_image: PortableModuleAtomImage,
        name: ModuleAtomIndex,
        functions: Vec<FunctionIr>,
        instructions: Vec<Instruction>,
        label_offsets: LabelOffsets,
    ) -> Self {
        assert!(
            atom_image.get(name).is_some(),
            "module name locus must come from the module's own atom image"
        );
        assert!(
            functions
                .iter()
                .all(|function| atom_image.get(function.name).is_some()),
            "function name loci must come from the module's own atom image"
        );
        assert!(
            instructions.iter().all(|instruction| match instruction {
                Instruction::FuncInfo {
                    module, function, ..
                } => atom_image.get(*module).is_some() && atom_image.get(*function).is_some(),
                Instruction::IsTaggedTuple { tag, .. } => atom_image.get(*tag).is_some(),
                Instruction::MakeFun3(args) => {
                    atom_image.get(args.module).is_some() && atom_image.get(args.function).is_some()
                }
                Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
                    atom_image.get(dest.module).is_some() && atom_image.get(dest.function).is_some()
                }
                _ => true,
            }),
            "instruction atom loci must come from the module's own atom image"
        );
        let (select_val_index_slots, select_val_indices) = build_select_val_indices(&instructions);
        let label_count = label_offsets
            .iter()
            .map(|(label, _)| label.0 + 1)
            .max()
            .unwrap_or(1);
        DreamModule {
            atom_image,
            name,
            imports: Vec::new(),
            functions,
            instructions,
            literal_image: PortableModuleTermImage::empty(),
            select_val_index_slots,
            select_val_indices,
            label_count,
            label_offsets,
            metadata: ModuleMetadata::default(),
            line_map: LineMap::default(),
            breakpoint_lines: BreakpointLineTable::default(),
            operand_type_facts: OperandTypeFacts::default(),
            lowering_provenance: LoweringProvenance::default(),
            native_process_entry: false,
            function_index: OnceLock::new(),
            exported_function_index: OnceLock::new(),
            entry_ip_index: OnceLock::new(),
            export_call_cache: OnceLock::new(),
            jit_skip: OnceLock::new(),
            records: Vec::new(),
        }
    }

    /// Build one hidden portable entry module for a canonical native MFA set.
    ///
    /// Process entry points normally resolve to an exported label in a loaded
    /// module. A native target has no such label: its loaded BEAM file usually
    /// carries only a `nif_error` stub. Each entry here executes an ordinary
    /// tail `CallExtOnly`, preserving the actual incoming continuation rather
    /// than publishing an internal entry frame as the caller. Native dispatch,
    /// traps, exceptions, and higher-order continuations retain their ordinary
    /// tail-call behavior without creating a public helper module.
    ///
    /// Input order does not affect the image. Exact duplicate MFAs collapse to
    /// one entry after canonical function-and-arity ordering. Every member must
    /// name `module`; mixing modules is rejected instead of silently assigning
    /// an executable body to the wrong identity.
    ///
    /// # Errors
    ///
    /// Returns [`IrError::EmptyNativeEntryModule`] for an empty set,
    /// [`IrError::NativeEntryModuleMismatch`] for a foreign module member, or a
    /// portable-image/index error when the complete grouped module cannot be
    /// represented.
    pub fn native_entry_module(module: &Atom, mut entries: Vec<Mfa>) -> Result<Self, IrError> {
        if entries.is_empty() {
            return Err(IrError::EmptyNativeEntryModule {
                module: module.clone(),
            });
        }
        if let Some(entry) = entries.iter().find(|entry| &entry.module != module) {
            return Err(IrError::NativeEntryModuleMismatch {
                expected: module.clone(),
                actual: entry.module.clone(),
            });
        }
        entries.sort_unstable_by(|left, right| {
            left.function
                .cmp(&right.function)
                .then_with(|| left.arity.cmp(&right.arity))
        });
        entries.dedup();

        let atoms = PortableAtomImageBuilder::new();
        let module_locus = atoms.intern(module)?;
        let instruction_capacity = entries
            .len()
            .checked_mul(2)
            .ok_or(IrError::NativeEntryModuleIndexOverflow)?;
        let mut functions = Vec::new();
        functions
            .try_reserve_exact(entries.len())
            .map_err(|_| IrError::NativeEntryModuleStorage)?;
        let mut instructions = Vec::new();
        instructions
            .try_reserve_exact(instruction_capacity)
            .map_err(|_| IrError::NativeEntryModuleStorage)?;
        let mut label_offsets = LabelOffsets::new();

        for (index, mfa) in entries.into_iter().enumerate() {
            let label_number = u32::try_from(index)
                .ok()
                .and_then(|index| index.checked_add(1))
                .ok_or(IrError::NativeEntryModuleIndexOverflow)?;
            let entry = Label(label_number);
            let function_locus = atoms.intern(&mfa.function)?;
            label_offsets.insert(entry, instructions.len());
            functions.push(FunctionIr {
                name: function_locus,
                arity: mfa.arity,
                entry,
            });
            instructions.extend([
                Instruction::Label { n: label_number },
                Instruction::CallExtOnly {
                    arity: mfa.arity,
                    dest: ExtFunc {
                        module: module_locus,
                        function: function_locus,
                        arity: mfa.arity,
                        bif_slot: None,
                    },
                },
            ]);
        }

        let mut module = Self::with_defaults(
            atoms.finish(),
            module_locus,
            functions,
            instructions,
            label_offsets,
        );
        module.native_process_entry = true;
        Ok(module)
    }

    /// Whether this exact runtime-generated image only supplies process entry.
    ///
    /// Its instruction coordinates support native dispatch and continuation
    /// replay, but do not represent a BEAM caller in an exception trace.
    /// Such per-VM catalog images are regenerated rather than serialized.
    #[doc(hidden)]
    #[must_use]
    pub const fn is_native_process_entry(&self) -> bool {
        self.native_process_entry
    }

    /// Lookup a large `select_val` case table through the lazy per-module index.
    ///
    /// Returns:
    ///
    /// - `Some(Some(label))` when `value` matched a case.
    /// - `Some(None)` when the instruction has an index and `value` missed.
    /// - `None` when `ip` has no index, so the caller should keep the linear
    ///   fallback.
    #[inline]
    pub fn select_val_index_lookup(&self, ip: usize, value: i64) -> Option<Option<Label>> {
        let slot = *self.select_val_index_slots.get(ip)?;
        if slot == SELECT_VAL_INDEX_NONE {
            return None;
        }
        self.select_val_indices
            .get(slot as usize)
            .map(|index| index.lookup(value))
    }

    fn export_call_cache_slots(&self) -> &Arc<[ExportCallCacheSlot]> {
        self.export_call_cache.get_or_init(|| {
            (0..self.instructions.len())
                .map(|_| ExportCallCacheSlot::default())
                .collect()
        })
    }

    /// Resolve a static external user-code call through this module's callsite
    /// cache, returning the cached target entry offset on a hit.
    ///
    /// `ip` is the caller instruction offset. `code_epoch` is the VM-global
    /// code-load epoch observed by the interpreter, and `module_table_id` is the
    /// identity of the module-table snapshot it is dispatching against. Both must
    /// match the cached slot for the offset to be trusted. The caller then
    /// re-derives the target module from the same snapshot.
    #[inline]
    pub fn export_call_cache_get(
        &self,
        ip: usize,
        code_epoch: u64,
        module_table_id: usize,
    ) -> Option<usize> {
        use std::sync::atomic::Ordering;
        let slot = self.export_call_cache.get()?.get(ip)?;
        // Seqlock read: bracket the payload loads with two `seq` observations.
        let s1 = slot.seq.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            return None; // a writer is mid-update -- treat as a miss.
        }
        let cached_epoch = slot.code_epoch.load(Ordering::Relaxed);
        let cached_table_id = slot.module_table_id.load(Ordering::Relaxed);
        let cached_entry_ip = slot.entry_ip.load(Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Acquire);
        if slot.seq.load(Ordering::Relaxed) != s1 {
            return None; // a write raced the payload reads -- discard the triple.
        }
        if cached_epoch != code_epoch || cached_table_id != module_table_id {
            return None;
        }
        Some(cached_entry_ip)
    }

    /// Store a resolved static external user-code call for this caller
    /// instruction.
    ///
    /// Only the resolved entry offset and its `(epoch, module-table)` validation
    /// keys are recorded -- no module reference, so a stale slot can never pin
    /// purged code. Writers are serialised by the seqlock's odd/even guard;
    /// a writer that finds another mid-update simply skips, since racing writers
    /// can only install an equivalent resolution for the same callsite and keys.
    pub fn export_call_cache_put(
        &self,
        ip: usize,
        code_epoch: u64,
        module_table_id: usize,
        entry_ip: usize,
    ) {
        use std::sync::atomic::Ordering;
        let Some(slot) = self.export_call_cache_slots().get(ip) else {
            return;
        };
        let s = slot.seq.load(Ordering::Relaxed);
        if s & 1 != 0 {
            return; // another writer holds the slot; it installs an entry.
        }
        // Claim the slot: even -> odd. A lost race means a peer is installing an
        // equivalent entry, so bail rather than contend.
        if slot
            .seq
            .compare_exchange(s, s.wrapping_add(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        // The odd claim must become visible BEFORE any payload store: without
        // this fence the relaxed payload stores may be reordered above the
        // relaxed CAS, letting a reader observe a half-new triple under a
        // stable even `seq` (both seq reads == old even) and dispatch a stale
        // offset validated by fresh keys. Pairs with the reader's Acquire
        // fence: release-fence -> payload store, read by payload load ->
        // acquire-fence establishes the odd claim happens-before the reader's
        // second seq load, so the torn read is discarded. Free on x86-64
        // (compiler barrier only).
        std::sync::atomic::fence(Ordering::Release);
        slot.code_epoch.store(code_epoch, Ordering::Relaxed);
        slot.module_table_id
            .store(module_table_id, Ordering::Relaxed);
        slot.entry_ip.store(entry_ip, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        slot.seq.store(s.wrapping_add(2), Ordering::Relaxed); // release: even again.
    }

    /// Has the leaf-JIT permanently marked the call site at instruction
    /// offset `ip` as skip (target is `InterpreterOnly`, never worth a
    /// compile attempt)? O(1): a single relaxed atomic load into the
    /// per-module skip bitmap, or `false` before the bitmap is first
    /// allocated.
    ///
    /// Replaces the thread-local `RefCell<FxHashMap>` skip cache the hot
    /// call opcodes used to consult per call: the bitmap is one bit per
    /// instruction, allocated lazily on the first `jit_skip_mark`, and
    /// shared across every scheduler that runs this module. The skip
    /// decision is monotone (a target only becomes `InterpreterOnly`, never
    /// un-becomes it within a module's lifetime), so `Relaxed` ordering is
    /// sufficient -- a racing reader that misses a just-set bit merely pays
    /// one more no-op compile probe, which sets it again.
    pub fn jit_skip_get(&self, ip: usize) -> bool {
        self.jit_skip.get().is_some_and(|b| {
            b.get(ip)
                .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
        })
    }

    /// Mark the call site at instruction offset `ip` as skip (see
    /// [`jit_skip_get`](Self::jit_skip_get)). Lazily allocates the bitmap
    /// (one `AtomicBool` per instruction) on first use.
    pub fn jit_skip_mark(&self, ip: usize) {
        let bitmap = self.jit_skip.get_or_init(|| {
            (0..self.instructions.len())
                .map(|_| std::sync::atomic::AtomicBool::new(false))
                .collect()
        });
        if let Some(flag) = bitmap.get(ip) {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Resolve the `{file, line}` source location active at instruction
    /// offset `ip`, from the module's [`LineMap`].
    ///
    /// `None` when the module carries no line info (compiled `+slim` or
    /// hand-synthesised) or `ip` precedes the first `line` marker. The
    /// stacktrace builder then falls back to the no-location slot.
    pub fn location_at_ip(&self, ip: usize) -> Option<ResolvedLocation> {
        self.line_map.location_at_ip(ip)
    }

    /// Resolve a target `(name, arity)` to its entry instruction offset.
    ///
    /// O(1) after the first call into this module: the first invocation
    /// builds the private `function_index` cache (O(n) over `functions`,
    /// paid once); every later call is a single borrowed hash probe that does
    /// not clone the Arc-backed atom. Returns `None` when no function with that
    /// name/arity exists or its entry label is absent from `label_offsets`.
    ///
    /// This is the single resolution point for all call dispatch in the
    /// interpreter (`call`, `call_only`, `call_ext`, `call_ext_only`,
    /// `apply`, `apply_last`, and the by-name lookup helpers). When more
    /// than one function shares a `(name, arity)`, the first in code order
    /// wins, matching `Iterator::find`.
    ///
    /// # Panics
    ///
    /// Panics only if an internal constructor violated the atom-image
    /// membership invariant for a function-name locus.
    pub fn resolve_function(&self, name: &Atom, arity: u32) -> Option<usize> {
        let index = self.function_index.get_or_init(|| {
            let mut map =
                FunctionIndex::with_capacity_and_hasher(self.functions.len(), FxBuildHasher);
            for func in &self.functions {
                if let Some(&entry_ip) = self.label_offsets.get(&func.entry) {
                    // `entry_or_insert`-style: keep the FIRST function with a
                    // given (name, arity), matching `Iterator::find`'s
                    // first-wins semantics that the prior scan-based callers
                    // relied on.
                    let name = self
                        .atom(func.name)
                        .expect("a function name belongs to its module atom image");
                    map.entry((name.clone(), func.arity)).or_insert(entry_ip);
                }
            }
            map
        });
        index.get(&FunctionLookup { name, arity }).copied()
    }

    /// Resolve a target `(name, arity)` to its entry offset, gated on the
    /// module's export table: the resolver for cross-module dispatch.
    ///
    /// In the C BEAM a remote call (`Mod:Fun(...)` / `apply/3` / the
    /// `call_ext` family) resolves through the module's export table, so it
    /// can reach only EXPORTED functions; a private function is reachable
    /// only via an intra-module `call`/`call_only` (label-based, no MFA
    /// lookup). DREAM mirrors that: the cross-module sites call this method,
    /// not [`resolve_function`](Self::resolve_function) (which keys on every
    /// loaded function and backs reflection / local helpers). Without the
    /// gate an external caller could reach a private function, diverging
    /// from BEAM semantics.
    ///
    /// O(1) after the first cross-module call into the module: the first
    /// invocation builds the export-gated index (O(exports), paid once), and
    /// later calls use the same clone-free borrowed probe as
    /// [`resolve_function`](Self::resolve_function).
    ///
    /// Fallback: a module with an EMPTY `metadata.exports` is treated as
    /// "export metadata not preserved" and resolves against the full table.
    /// Real `.beam` loads always populate exports (every module exports
    /// `module_info/0,1`); only hand-synthesised test modules
    /// ([`DreamModule::with_defaults`]) have empty exports, and those rely on
    /// the unguarded resolution to dispatch across synthesised modules.
    ///
    /// # Panics
    ///
    /// Panics only if an internal constructor violated the atom-image
    /// membership invariant for a function or export-name locus.
    pub fn resolve_exported_function(&self, name: &Atom, arity: u32) -> Option<usize> {
        // Export metadata absent (hand-synthesised module): no gate.
        if self.metadata.exports.is_empty() {
            return self.resolve_function(name, arity);
        }
        let index = self.exported_function_index.get_or_init(|| {
            let exported: FxHashSet<(ModuleAtomIndex, u32)> =
                self.metadata.exports.iter().copied().collect();
            let mut map =
                FunctionIndex::with_capacity_and_hasher(self.metadata.exports.len(), FxBuildHasher);
            for func in &self.functions {
                let locus_key = (func.name, func.arity);
                if exported.contains(&locus_key)
                    && let Some(&entry_ip) = self.label_offsets.get(&func.entry)
                {
                    let function_name = self
                        .atom(func.name)
                        .expect("a function name belongs to its module atom image");
                    // First-wins, matching `resolve_function`.
                    map.entry((function_name.clone(), func.arity))
                        .or_insert(entry_ip);
                }
            }
            map
        });
        index.get(&FunctionLookup { name, arity }).copied()
    }

    /// Does this callable generation own the local fun carrying `fun_digest`?
    ///
    /// OTP interns one logical `ErlFunEntry` per
    /// `(module, index, arity, uniq)`, where `uniq` is the defining module's
    /// `beam_lib:md5/1` digest (`erts/emulator/beam/erl_fun.c` `fun_cmp`). A
    /// reload compiled from different source has a different digest and does
    /// not own that entry. An identical-byte reload shares the entry. The code
    /// server applies lifecycle policy at invocation: current is checked first
    /// and old is consulted only when a distinct current does not own it.
    ///
    /// `fun_digest` is the closure's `new_uniq`. `None` means a synthetic
    /// module's `make_fun3`, a hand-built `FunClosure`, or
    /// `erlang:make_fun/3` carries no digest discriminator, so any resolved
    /// generation owns it.
    /// `#[inline]` because this runs on every local-fun call and the workspace
    /// builds without LTO, so a plain cross-crate `pub fn` would be an
    /// out-of-line call for two field reads and a 16-byte compare.
    #[inline]
    pub fn owns_local_fun(&self, fun_digest: Option<&[u8; 16]>) -> bool {
        let Some(digest) = fun_digest else {
            return true;
        };
        matches!(
            self.metadata.source_identity,
            BeamSourceIdentity::RawBeam(_)
        ) && self.metadata.md5 == *digest
    }

    /// Resolve a wire-decoded local closure to its loaded `(function, fun_label)`.
    ///
    /// A `NEW_FUN_EXT` closure decoded off the wire (or via
    /// `binary_to_term`) carries the defining module, `FunT` `index`, callable
    /// `arity`, and module digest, but its function atom is a placeholder and
    /// its label is the `u32::MAX` "resolve at call time" sentinel. The
    /// complete ordered `FunT` table retained by this module supplies the
    /// first declaration's legacy metadata and the final duplicate row's
    /// target. The exact digest gates the lookup before that projection is
    /// returned.
    ///
    /// Resolution is available only for raw `.beam` provenance and requires
    /// the exact 16-byte module digest carried by `NEW_FUN_EXT`. Synthetic
    /// modules never acquire wire authority, including when their digest bytes
    /// happen to be all zero.
    pub fn resolve_wire_lambda(
        &self,
        index: u32,
        arity: u32,
        new_uniq: [u8; 16],
    ) -> Option<LocalFunResolution> {
        if !matches!(
            self.metadata.source_identity,
            BeamSourceIdentity::RawBeam(_)
        ) || new_uniq != self.metadata.md5
        {
            return None;
        }
        let (first, last) = self
            .metadata
            .local_funs
            .canonical_projection(index, arity)?;
        Some(LocalFunResolution {
            function: last.function,
            fun_label: last.fun_label,
            old_index: first.old_index,
            old_uniq: first.old_uniq,
        })
    }

    /// Return the `FunctionIr` whose body contains instruction offset `ip`.
    ///
    /// Finds the function whose entry label maps to the largest instruction
    /// offset that is still `<= ip`. Returns `None` when:
    /// - `functions` is empty, or
    /// - `ip` is before all function entry points (should not occur in correct
    ///   bytecode; signals a lowering bug).
    ///
    /// Used by the stacktrace capture path in `dreamvm-interp` at exception
    /// raise time, and by the JIT's local-call hook on every `call` /
    /// `call_only` whose target is not in the per-module JIT skip cache. The
    /// second consumer is per-call hot, so the entry search is a binary search
    /// over a lazily-built entry-ip index rather than a scan over `functions`.
    ///
    /// OTP equivalent: `erts_lookup_function_info`, which walks the code index
    /// to map a program counter back to `{Module, Function, Arity}`.
    pub fn function_at_ip(&self, ip: usize) -> Option<&FunctionIr> {
        // FuncInfo fast path: when `ip` lands ON a `FuncInfo` opcode, that
        // opcode IS the function boundary marker -- name it directly via the
        // M:F:A in the operand. Without this, the largest-entry-label-<= ip
        // heuristic below names the *previous* function (whose entry label
        // sits just below the FuncInfo of THIS function), which is a real
        // off-by-one at every function boundary. Surfaces hot when an
        // exception's `process.ip` sits on a FuncInfo (the function-clause
        // sentinel does exactly that), and quietly when a `Return` frame's
        // `return_ip` falls one past the prior function's body just as the
        // next function's FuncInfo begins.
        if let Some(Instruction::FuncInfo {
            function, arity, ..
        }) = self.instructions.get(ip)
            && let Some(func) = self
                .functions
                .iter()
                .find(|f| f.name == *function && f.arity == *arity)
        {
            return Some(func);
        }

        // Pick the function with the highest entry offset that is still <= ip,
        // via one binary search over the ascending entry index.
        let index = self.entry_ip_index.get_or_init(|| {
            let mut entries: Vec<(usize, usize)> = self
                .functions
                .iter()
                .enumerate()
                .filter_map(|(idx, func)| {
                    self.label_offsets.get(&func.entry).map(|&off| (off, idx))
                })
                .collect();
            // Stable sort keeps code order within one entry offset, and the
            // dedup then keeps the earliest such function -- the same choice
            // the strictly-greater scan made.
            entries.sort_by_key(|&(off, _)| off);
            entries.dedup_by_key(|&mut (off, _)| off);
            entries
        });
        let upper = index.partition_point(|&(off, _)| off <= ip);
        index
            .get(upper.checked_sub(1)?)
            .map(|&(_, idx)| &self.functions[idx])
    }
}

// ---------------------------------------------------------------------------
// FunctionIr
// ---------------------------------------------------------------------------

/// Per-function metadata for the lowered IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionIr {
    /// Function name atom.
    pub name: ModuleAtomIndex,
    /// Function arity.
    pub arity: u32,
    /// The label that marks this function's entry point.
    pub entry: Label,
}
// ---------------------------------------------------------------------------
// ExportCallCache
// ---------------------------------------------------------------------------

/// A per-callsite export-resolution cache slot.
///
/// Stores the resolved target *entry offset* plus the `(code-epoch,
/// module-table-snapshot)` pair it was resolved under: all three plain
/// integers, no module reference. On a hit the caller re-derives the target
/// `Arc<DreamModule>` from its own module-table snapshot: a snapshot-identity
/// match guarantees the same table, hence the same target generation and a
/// still-valid entry offset. Holding no module reference means the cache can
/// never pin purged code.
///
/// The three payload words are published together under a seqlock so a reader
/// never validates a fresh `(epoch, module_table_id)` against a stale
/// `entry_ip` (a torn triple would dispatch to the wrong offset). Because the
/// payload is POD, the torn-read hazard a seqlock cannot handle for smart
/// pointers does not arise.
///
/// `seq` even == stable, odd == a writer is mid-update. An untouched slot has
/// `module_table_id == 0`, which never matches a live table's pointer, so it
/// reads as a clean miss.
#[derive(Default)]
pub(crate) struct ExportCallCacheSlot {
    seq: std::sync::atomic::AtomicU64,
    code_epoch: std::sync::atomic::AtomicU64,
    module_table_id: std::sync::atomic::AtomicUsize,
    entry_ip: std::sync::atomic::AtomicUsize,
}

impl fmt::Debug for ExportCallCacheSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExportCallCacheSlot")
    }
}

// ---------------------------------------------------------------------------
