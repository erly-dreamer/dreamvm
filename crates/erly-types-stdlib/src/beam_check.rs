//! Sans-I/O cross-module `.beam` `-spec` / `@spec` and `-behaviour` /
//! `@behaviour` verification over [`erly_types::TypeCtx`].
//!
//! Parses compiled Erlang (`Dbgi` `erl_abstract_code`) and Elixir (`Dbgi`
//! `:elixir_v1`) `.beam` artifacts, seeds [`crate::fresh_ctx`] with OTP
//! stdlib types plus user `-type` / `-opaque` declarations across all modules,
//! checks spec well-formedness and remote type resolution, verifies behaviour
//! callback exports and spec compatibility, and can stamp modules whose debug
//! metadata was decoded and that produced zero diagnostics with
//! `{dreamvm_spec_verified, [true]}`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use erly_beam::stub_synth::{
    extract_beam_behaviours, extract_optional_callbacks_attr, stamp_spec_verified,
};
use erly_beam::{BeamError, CompanionSynthError, DebugInfo, ParsedBeam};
use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};
use erly_syntax::erl_ast::{
    Form, FunctionType, FunctionTypeShape, MapTypeEntry, TypeExpr, parse_forms,
};
use erly_syntax::spec::{SpecDb, from_forms};
use erly_types::kind::{AtomKind, ParamId, TypeKind};
use erly_types::spec_lower::{LoweredClause, LoweredSpec, LoweredSpecs, lower_spec_db};
use erly_types::{Type, TypeCtx, ops, substitute_params};

/// One compiled `.beam` artifact submitted for cross-module spec and behaviour
/// verification.
#[derive(Debug, Clone)]
pub struct BeamModuleInput<'a> {
    /// Expected module atom matching the `.beam` module.
    pub module: Atom,
    /// Raw `.beam` container bytes.
    pub beam_bytes: &'a [u8],
}

impl<'a> BeamModuleInput<'a> {
    /// Construct a [`BeamModuleInput`] from a module atom and `.beam` slice.
    #[must_use]
    pub const fn new(module: Atom, beam_bytes: &'a [u8]) -> Self {
        Self { module, beam_bytes }
    }
}

/// Classification of a static cross-module spec or behaviour diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecDiagnosticKind {
    /// Module declares `-behaviour(B)` / `@behaviour B` but does not export
    /// a required non-optional callback.
    MissingCallback,
    /// Implementation `-spec` / `@spec` is incompatible with the behaviour's
    /// `-callback` / `@callback` spec.
    ///
    /// For overloaded callbacks this may be decided by a union-collapse
    /// approximation: one implementation clause covering several callback
    /// clauses is accepted when its domains overlap each clause and its
    /// return stays within the union of the overlapping clauses' returns.
    /// That approximation cannot prove partition-specific covariance, so an
    /// accepted declaration may admit input/result combinations that each
    /// callback clause alone forbids.
    CallbackSpecMismatch,
    /// Spec references a remote `Module:type(...)` that could not be resolved
    /// against exported `-type`/`-opaque` declarations or OTP stdlib types.
    UnresolvedRemoteType,
    /// Exported function spec has an uninhabited argument domain (`none()`).
    EmptySpecDomain,
}

/// Structured static diagnostic emitted by [`check_beam_modules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecDiagnostic {
    /// Module where the issue was detected.
    pub module: Atom,
    /// Function or callback name (or module name for module-level issues).
    pub function: Atom,
    /// Function/callback arity (or `0` for non-function-specific diagnostics).
    pub arity: u8,
    /// Diagnostic category.
    pub kind: SpecDiagnosticKind,
    /// Human-readable explanation.
    pub message: String,
}

/// Aggregate result of [`check_beam_modules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecCheckSummary {
    /// Number of `.beam` modules inspected.
    pub checked_modules: usize,
    /// Number of exported function specs inspected.
    pub checked_specs: usize,
    /// Number of behaviour-implementation pairs checked.
    pub checked_behaviours: usize,
    /// All diagnostics collected across the module set.
    pub diagnostics: Vec<SpecDiagnostic>,
}

impl SpecCheckSummary {
    /// Returns `true` when zero diagnostics were reported.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Output module produced by [`verify_and_stamp_modules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBeamModule {
    /// Module name.
    pub module: Atom,
    /// Resulting `.beam` bytes. Carries `{dreamvm_spec_verified, [true]}`
    /// exactly when [`Self::spec_verified`] is `true`; a failed module has
    /// any previously stamped marker removed.
    pub beam_bytes: Vec<u8>,
    /// Whether this module passed cleanly with inspected debug metadata and
    /// carries `dreamvm_spec_verified`.
    pub spec_verified: bool,
}

/// Combined summary and per-module stamped `.beam` bytes returned by
/// [`verify_and_stamp_modules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedModulesResult {
    /// Cross-module verification summary.
    pub summary: SpecCheckSummary,
    /// Per-module `.beam` outputs in input order.
    pub modules: Vec<VerifiedBeamModule>,
}

/// Fatal parse/decoding error preventing static verification from completing.
#[derive(Debug)]
pub enum SpecCheckError {
    /// Two inputs in the batch carry the same module atom. A batch cannot
    /// attribute diagnostics or verification to one identity twice.
    DuplicateModule {
        /// Repeated module name.
        module: Atom,
    },
    /// The input label does not match the artifact's module identity. The
    /// artifact identity is the first atom-table entry, the same rule
    /// `beam_lib` uses to read a `.beam` module's name; when debug
    /// metadata is present, its `-module` / metadata module atom must
    /// agree with the label as well.
    ModuleMismatch {
        /// Expected module label supplied by the caller.
        module: Atom,
        /// Module identity read from the artifact's atom table.
        artifact: Atom,
    },
    /// An export entry's arity exceeds the BEAM function-arity range
    /// (max 255), so the container is malformed and the export table
    /// cannot be checked as a whole.
    UnsupportedExportArity {
        /// Module name.
        module: Atom,
        /// Exported function name.
        function: Atom,
        /// Out-of-range wire arity.
        arity: u32,
    },
    /// Failed to parse `.beam` IFF structure.
    BeamParse {
        /// Module name.
        module: Atom,
        /// Underlying parser error.
        source: BeamError,
    },
    /// Failed to stamp `-dreamvm_spec_verified` into `Attr`.
    CompanionSynth {
        /// Module name.
        module: Atom,
        /// Underlying synth error.
        source: CompanionSynthError,
    },
    /// Failed to decode Erlang `Dbgi` abstract forms.
    ErlangAst {
        /// Module name.
        module: Atom,
        /// Underlying AST parse error.
        source: erly_syntax::erl_ast::ParseError,
    },
    /// Failed to index Erlang `-spec` / `-type` / `-callback` forms.
    SpecBuild {
        /// Module name.
        module: Atom,
        /// Underlying spec-build error.
        source: erly_syntax::spec::SpecError,
    },
    /// Failed to decode Elixir `:elixir_v1` `Dbgi` metadata.
    ElixirDbgi {
        /// Module name.
        module: Atom,
        /// Underlying Elixir Dbgi error.
        source: erly_syntax::elixir_dbgi::DbgiError,
    },
    /// Failed to parse Elixir `@spec` / `@type` / `@callback` terms.
    ElixirSpec {
        /// Module name.
        module: Atom,
        /// Underlying Elixir spec error.
        source: erly_syntax::elixir_spec::ElixirSpecError,
    },
}

impl fmt::Display for SpecCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateModule { module } => {
                write!(
                    f,
                    "{}: module listed more than once in the check batch",
                    module.as_str()
                )
            }
            Self::ModuleMismatch { module, artifact } => {
                write!(
                    f,
                    "{}: input label does not match the artifact's module {}",
                    module.as_str(),
                    artifact.as_str()
                )
            }
            Self::UnsupportedExportArity {
                module,
                function,
                arity,
            } => {
                write!(
                    f,
                    "{}: export {}/{} exceeds the BEAM maximum arity of 255",
                    module.as_str(),
                    function.as_str(),
                    arity
                )
            }
            Self::BeamParse { module, source } => {
                write!(f, "{}: failed to parse .beam: {source}", module.as_str())
            }
            Self::CompanionSynth { module, source } => {
                write!(f, "{}: failed to stamp .beam: {source}", module.as_str())
            }
            Self::ErlangAst { module, source } => {
                write!(
                    f,
                    "{}: failed to parse Erlang abstract forms: {source}",
                    module.as_str()
                )
            }
            Self::SpecBuild { module, source } => {
                write!(
                    f,
                    "{}: failed to index Erlang specs: {source}",
                    module.as_str()
                )
            }
            Self::ElixirDbgi { module, source } => {
                write!(
                    f,
                    "{}: failed to decode Elixir Dbgi: {source}",
                    module.as_str()
                )
            }
            Self::ElixirSpec { module, source } => {
                write!(
                    f,
                    "{}: failed to parse Elixir specs: {source}",
                    module.as_str()
                )
            }
        }
    }
}

impl std::error::Error for SpecCheckError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BeamParse { source, .. } => Some(source),
            Self::CompanionSynth { source, .. } => Some(source),
            Self::ErlangAst { source, .. } => Some(source),
            Self::SpecBuild { source, .. } => Some(source),
            Self::ElixirDbgi { source, .. } => Some(source),
            Self::ElixirSpec { source, .. } => Some(source),
            Self::DuplicateModule { .. }
            | Self::ModuleMismatch { .. }
            | Self::UnsupportedExportArity { .. } => None,
        }
    }
}

struct AnalyzedModule {
    module: Atom,
    module_ref: ModuleRef,
    exports: BTreeSet<(Atom, u8)>,
    behaviours: BTreeSet<Atom>,
    spec_db: SpecDb,
    lowered: Option<LoweredSpecs>,
    /// `true` when the artifact's `Dbgi` metadata was decoded and parsed into
    /// `spec_db`. Stripped or encrypted artifacts carry no spec evidence and
    /// must not be stamped as verified.
    debug_evidence: bool,
    /// `true` when the artifact's `Attr` proplist already carries
    /// `{dreamvm_spec_verified, [true]}`. Stamping to the state it already
    /// has would re-encode identical bytes for nothing.
    already_stamped: bool,
}

/// Per-module facts stamping needs on top of the summary.
#[derive(Debug, Clone, Copy)]
struct ModuleEvidence {
    debug_evidence: bool,
    already_stamped: bool,
}

/// Analyze and check every module, returning the summary plus per-module
/// debug-evidence flags so stamping can classify clean-but-uninspected
/// modules correctly.
/// Exported types of the checked modules, plus those of library modules read
/// on their first reference.
struct ExportedTypes<'a> {
    checked: BTreeMap<ModuleRef, BTreeSet<TypeRef>>,
    library: &'a dyn Fn(&Atom) -> Option<Vec<u8>>,
    /// Per-module cache of library `.beam` lookups. `Some(exported_types)` means
    /// the library supplied a decodable `.beam` whose `spec_db` has already been
    /// lowered into `TypeCtx`; `None` means the library could not supply it.
    loaded: RefCell<BTreeMap<Atom, Option<BTreeSet<TypeRef>>>>,
}

impl ExportedTypes<'_> {
    /// Load and lower `module` (plus any transitive remote library modules
    /// referenced by its type bodies) into `ctx` at most once.
    fn ensure_library_module(
        &self,
        ctx: &TypeCtx,
        module: &Atom,
        analyzed_refs: &BTreeSet<ModuleRef>,
    ) {
        let mut queue = vec![module.clone()];
        while let Some(cur) = queue.pop() {
            if analyzed_refs.contains(&ModuleRef::from_atom(&cur)) {
                continue;
            }
            if self.loaded.borrow().contains_key(&cur) {
                continue;
            }
            let info = (self.library)(&cur).and_then(|bytes| {
                extract_module_info(&BeamModuleInput::new(cur.clone(), &bytes)).ok()
            });
            if let Some(info) = info {
                let _ = lower_spec_db(ctx, &info.spec_db);
                let mut transitive = BTreeSet::new();
                for decl in info.spec_db.types.values() {
                    collect_remote_modules_in_type_expr(&decl.body, &mut transitive);
                }
                self.loaded
                    .borrow_mut()
                    .insert(cur, Some(info.spec_db.exported_types));
                for dep in transitive {
                    if !analyzed_refs.contains(&ModuleRef::from_atom(&dep))
                        && !self.loaded.borrow().contains_key(&dep)
                    {
                        queue.push(dep);
                    }
                }
            } else {
                self.loaded.borrow_mut().insert(cur, None);
            }
        }
    }

    /// Check whether library module `module` exports `tref`, loading and
    /// lowering `module` into `ctx` on first access. Returns `Some(true/false)`
    /// when the library supplied a decodable `.beam`, or `None` when absent.
    fn library_exports(
        &self,
        ctx: &TypeCtx,
        module: &Atom,
        tref: &TypeRef,
        analyzed_refs: &BTreeSet<ModuleRef>,
    ) -> Option<bool> {
        self.ensure_library_module(ctx, module, analyzed_refs);
        self.loaded
            .borrow()
            .get(module)
            .and_then(|entry| entry.as_ref().map(|set| set.contains(tref)))
    }
}

fn collect_remote_modules_in_spec_db(spec_db: &SpecDb, out: &mut BTreeSet<Atom>) {
    for spec in spec_db.specs.values() {
        for clause in &spec.clauses {
            collect_remote_modules_in_ft(clause, out);
        }
    }
    for cb in spec_db.callbacks.values() {
        for clause in &cb.clauses {
            collect_remote_modules_in_ft(clause, out);
        }
    }
    for decl in spec_db.types.values() {
        collect_remote_modules_in_type_expr(&decl.body, out);
    }
}

fn collect_remote_modules_in_ft(ft: &FunctionType, out: &mut BTreeSet<Atom>) {
    for arg in &ft.args {
        collect_remote_modules_in_type_expr(arg, out);
    }
    collect_remote_modules_in_type_expr(&ft.result, out);
    for c in &ft.constraints {
        for arg in &c.args {
            collect_remote_modules_in_type_expr(arg, out);
        }
    }
}

fn collect_remote_modules_in_type_expr(expr: &TypeExpr, out: &mut BTreeSet<Atom>) {
    let mut stack = vec![expr];
    while let Some(cur) = stack.pop() {
        match cur {
            TypeExpr::Var { .. }
            | TypeExpr::Atom { .. }
            | TypeExpr::Integer { .. }
            | TypeExpr::Char { .. }
            | TypeExpr::BigInteger { .. } => {}
            TypeExpr::Range { low, high, .. } => {
                stack.push(low);
                stack.push(high);
            }
            TypeExpr::Binary {
                base_size, unit, ..
            } => {
                stack.push(base_size);
                stack.push(unit);
            }
            TypeExpr::Union { variants, .. } => stack.extend(variants.iter()),
            TypeExpr::Annotated { body, .. } | TypeExpr::List { element: body, .. } => {
                stack.push(body);
            }
            TypeExpr::Tuple { elements, .. } => stack.extend(elements.iter()),
            TypeExpr::Map { entries, .. }
            | TypeExpr::Record {
                field_overrides: entries,
                ..
            } => {
                for MapTypeEntry { key, value, .. } in entries {
                    stack.push(key);
                    stack.push(value);
                }
            }
            TypeExpr::Fun { spec, .. } => match spec {
                FunctionTypeShape::Any => {}
                FunctionTypeShape::AnyArity { result } => stack.push(result),
                FunctionTypeShape::Fixed { args, result } => {
                    stack.extend(args.iter());
                    stack.push(result);
                }
            },
            TypeExpr::Call { module, args, .. } => {
                if let Some(remote_mod) = module {
                    out.insert(remote_mod.clone());
                }
                stack.extend(args.iter());
            }
        }
    }
}

fn analyze_and_check(
    modules: &[BeamModuleInput<'_>],
    library: &dyn Fn(&Atom) -> Option<Vec<u8>>,
) -> Result<(SpecCheckSummary, BTreeMap<Atom, ModuleEvidence>), SpecCheckError> {
    let ctx = crate::fresh_ctx();
    let mut analyzed = Vec::with_capacity(modules.len());

    let mut seen_modules = BTreeSet::new();
    for input in modules {
        if !seen_modules.insert(input.module.clone()) {
            return Err(SpecCheckError::DuplicateModule {
                module: input.module.clone(),
            });
        }
        analyzed.push(extract_module_info(input)?);
    }

    // Pass 1: lower every module's SpecDb into the shared TypeCtx so cross-module
    // transparent -type / @type bodies and -opaque declarations are all populated.
    let mut analyzed_refs = BTreeSet::new();
    let mut exported_types_by_mod = ExportedTypes {
        checked: BTreeMap::new(),
        library,
        loaded: RefCell::new(BTreeMap::new()),
    };
    let mut declared_types_by_mod: BTreeMap<ModuleRef, BTreeSet<TypeRef>> = BTreeMap::new();

    for m in &mut analyzed {
        let lowered = lower_spec_db(&ctx, &m.spec_db);
        analyzed_refs.insert(m.module_ref.clone());
        exported_types_by_mod
            .checked
            .insert(m.module_ref.clone(), m.spec_db.exported_types.clone());
        let mut all_declared: BTreeSet<TypeRef> = m.spec_db.types.keys().cloned().collect();
        for tr in &m.spec_db.exported_types {
            all_declared.insert(tr.clone());
        }
        declared_types_by_mod.insert(m.module_ref.clone(), all_declared);
        m.lowered = Some(lowered);
    }

    // Lower any remote library modules referenced by checked specs, callbacks,
    // or local type aliases into `ctx` before Pass 2 emptiness and
    // callback-compatibility checks run.
    let mut remote_lib_mods = BTreeSet::new();
    for m in &analyzed {
        collect_remote_modules_in_spec_db(&m.spec_db, &mut remote_lib_mods);
    }
    for remote_mod in &remote_lib_mods {
        exported_types_by_mod.ensure_library_module(&ctx, remote_mod, &analyzed_refs);
    }

    let mut by_atom: BTreeMap<Atom, usize> = BTreeMap::new();
    for (idx, m) in analyzed.iter().enumerate() {
        by_atom.insert(m.module.clone(), idx);
    }

    let mut diagnostics = Vec::new();
    let mut checked_specs = 0usize;
    let mut checked_behaviours = 0usize;

    // Pass 2: check exported specs (domain non-emptiness + remote type resolution)
    // and cross-module behaviour callback exports & spec compatibility.
    for m in &analyzed {
        let lowered = m.lowered.as_ref().expect("populated in Pass 1");

        // Anchored strictly on exported `-spec` / `@spec` declarations so Elixir 1.20
        // `ExCk` omitting private `defp` call-site types never false-positives.
        for (name, arity) in &m.exports {
            let fref = FunctionRef::new(m.module_ref.clone(), name.clone(), *arity);
            let Some(spec) = m.spec_db.specs.get(&fref) else {
                continue;
            };
            checked_specs += 1;

            for clause in &spec.clauses {
                check_remote_types_in_ft(
                    &ctx,
                    &m.module,
                    &m.module_ref,
                    name,
                    *arity,
                    clause,
                    &analyzed_refs,
                    &exported_types_by_mod,
                    &declared_types_by_mod,
                    &mut diagnostics,
                );
            }

            if let Some(lspec) = lowered.specs.get(&fref) {
                for (clause_idx, clause) in lspec.clauses.iter().enumerate() {
                    for (idx, &arg_ty) in clause.args.iter().enumerate() {
                        if ops::is_empty_in(&ctx, arg_ty, Some(&m.module_ref)) {
                            diagnostics.push(SpecDiagnostic {
                                module: m.module.clone(),
                                function: name.clone(),
                                arity: *arity,
                                kind: SpecDiagnosticKind::EmptySpecDomain,
                                message: format!(
                                    "{}:{}/{} clause {} argument {} has uninhabited spec type",
                                    m.module.as_str(),
                                    name.as_str(),
                                    arity,
                                    clause_idx + 1,
                                    idx + 1
                                ),
                            });
                        }
                    }
                }
            }
        }

        // Also validate remote type references inside declared `-callback` / `@callback` specs.
        for (cb_ref, cb) in &m.spec_db.callbacks {
            for clause in &cb.clauses {
                check_remote_types_in_ft(
                    &ctx,
                    &m.module,
                    &m.module_ref,
                    cb_ref.name(),
                    cb_ref.arity(),
                    clause,
                    &analyzed_refs,
                    &exported_types_by_mod,
                    &declared_types_by_mod,
                    &mut diagnostics,
                );
            }
        }

        // Check declared `-behaviour(B)` / `@behaviour B` against `B` when `B` is in the set.
        // A provider whose debug metadata was unavailable carries no typed
        // callback evidence; it is skipped rather than counted as a checked
        // pair.
        for behaviour_atom in &m.behaviours {
            let Some(&b_idx) = by_atom.get(behaviour_atom) else {
                continue;
            };
            let b_mod = &analyzed[b_idx];
            if !b_mod.debug_evidence {
                continue;
            }
            let Some(b_lowered) = b_mod.lowered.as_ref() else {
                continue;
            };
            checked_behaviours += 1;

            for cb_ref in b_mod.spec_db.callbacks.keys() {
                let cb_name = cb_ref.name();
                let cb_arity = cb_ref.arity();
                let is_optional = b_mod.spec_db.optional_callbacks.contains(cb_ref);

                if !m.exports.contains(&(cb_name.clone(), cb_arity)) {
                    if !is_optional {
                        diagnostics.push(SpecDiagnostic {
                            module: m.module.clone(),
                            function: cb_name.clone(),
                            arity: cb_arity,
                            kind: SpecDiagnosticKind::MissingCallback,
                            message: format!(
                                "module {} declares behaviour {} but does not export required callback {}/{}",
                                m.module.as_str(),
                                behaviour_atom.as_str(),
                                cb_name.as_str(),
                                cb_arity
                            ),
                        });
                    }
                    continue;
                }

                let impl_fref = FunctionRef::new(m.module_ref.clone(), cb_name.clone(), cb_arity);
                if let (Some(cb_spec), Some(impl_spec)) = (
                    b_lowered.callbacks.get(cb_ref),
                    lowered.specs.get(&impl_fref),
                ) && !specs_compatible(&ctx, &m.module_ref, impl_spec, cb_spec)
                {
                    diagnostics.push(SpecDiagnostic {
                        module: m.module.clone(),
                        function: cb_name.clone(),
                        arity: cb_arity,
                        kind: SpecDiagnosticKind::CallbackSpecMismatch,
                        message: format!(
                            "spec for {}:{}/{} is incompatible with callback declared by {}",
                            m.module.as_str(),
                            cb_name.as_str(),
                            cb_arity,
                            behaviour_atom.as_str()
                        ),
                    });
                }
            }
        }
    }

    let evidence: BTreeMap<Atom, ModuleEvidence> = analyzed
        .iter()
        .map(|m| {
            (
                m.module.clone(),
                ModuleEvidence {
                    debug_evidence: m.debug_evidence,
                    already_stamped: m.already_stamped,
                },
            )
        })
        .collect();
    Ok((
        SpecCheckSummary {
            checked_modules: analyzed.len(),
            checked_specs,
            checked_behaviours,
            diagnostics,
        },
        evidence,
    ))
}

/// Run static cross-module spec, remote-type, and behaviour verification across `modules`.
///
/// The batch must carry each module identity at most once; diagnostics and
/// verification results are attributed per module atom, so a repeated identity
/// has no coherent admission rule and is rejected with
/// [`SpecCheckError::DuplicateModule`].
///
/// Each input label must match its artifact's module identity
/// ([`SpecCheckError::ModuleMismatch`]).
///
/// A remote type in a module outside the batch resolves against `library`:
/// it returns the raw `.beam` bytes of such a module (for example an OTP or
/// Elixir standard-library module, so `String.t()` resolves), or `None` to
/// leave the reference to the built-in OTP identities. Library modules are
/// read on their first reference and are not themselves checked.
pub fn check_beam_modules(
    modules: &[BeamModuleInput<'_>],
    library: &dyn Fn(&Atom) -> Option<Vec<u8>>,
) -> Result<SpecCheckSummary, SpecCheckError> {
    analyze_and_check(modules, library).map(|(summary, _)| summary)
}

/// Run [`check_beam_modules`] and stamp `{dreamvm_spec_verified, [true]}` onto
/// every module that produced zero diagnostics (returning updated `.beam` bytes).
///
/// Stamping requires spec evidence: a module whose `Dbgi` metadata was absent
/// (stripped, encrypted, or an unsupported backend) is returned with
/// `spec_verified == false` even when it produced no diagnostics.
///
/// The container is re-encoded only when the stamp state actually changes:
/// a clean re-run over already stamped bytes and a failure of a never
/// stamped module return the input bytes unchanged.
///
/// When a module fails, any previously stamped marker is removed from the
/// returned bytes so a `spec_verified == false` result never carries a stale
/// `dreamvm_spec_verified` attribute.
pub fn verify_and_stamp_modules(
    modules: &[BeamModuleInput<'_>],
    library: &dyn Fn(&Atom) -> Option<Vec<u8>>,
) -> Result<VerifiedModulesResult, SpecCheckError> {
    let (summary, evidence) = analyze_and_check(modules, library)?;
    let failed_modules: BTreeSet<Atom> = summary
        .diagnostics
        .iter()
        .map(|d| d.module.clone())
        .collect();

    let mut out = Vec::with_capacity(modules.len());
    for input in modules {
        let flags = evidence
            .get(&input.module)
            .copied()
            .unwrap_or(ModuleEvidence {
                debug_evidence: false,
                already_stamped: false,
            });
        let ok = !failed_modules.contains(&input.module) && flags.debug_evidence;
        // Re-encode only when the stamp state actually changes: a clean
        // re-run over already stamped bytes and a first failure of a never
        // stamped module are both byte-identical round trips otherwise.
        let bytes = if ok == flags.already_stamped {
            input.beam_bytes.to_vec()
        } else {
            stamp_spec_verified(input.beam_bytes, ok).map_err(|source| {
                SpecCheckError::CompanionSynth {
                    module: input.module.clone(),
                    source,
                }
            })?
        };
        out.push(VerifiedBeamModule {
            module: input.module.clone(),
            beam_bytes: bytes,
            spec_verified: ok,
        });
    }

    Ok(VerifiedModulesResult {
        summary,
        modules: out,
    })
}

fn extract_module_info(input: &BeamModuleInput<'_>) -> Result<AnalyzedModule, SpecCheckError> {
    let parsed =
        ParsedBeam::parse(input.beam_bytes).map_err(|source| SpecCheckError::BeamParse {
            module: input.module.clone(),
            source,
        })?;

    // The artifact's module identity is the first atom-table entry -- the
    // same rule OTP's `beam_lib` uses (`extract_module/2` reads atom 1 as
    // the module name). Validate the caller-supplied label against it so a
    // selection mixup fails instead of misattributing diagnostics and
    // stamps.
    let artifact_module = parsed
        .atoms()
        .first()
        .ok_or(SpecCheckError::BeamParse {
            module: input.module.clone(),
            source: BeamError::AtomTableMissing,
        })?
        .clone();
    if artifact_module != input.module {
        return Err(SpecCheckError::ModuleMismatch {
            module: input.module.clone(),
            artifact: artifact_module,
        });
    }

    let raw_exports = parsed
        .exports()
        .map_err(|source| SpecCheckError::BeamParse {
            module: input.module.clone(),
            source,
        })?;
    let mut exports = BTreeSet::new();
    for exp in raw_exports {
        let Ok(arity_u8) = u8::try_from(exp.arity) else {
            return Err(SpecCheckError::UnsupportedExportArity {
                module: input.module.clone(),
                function: exp.name,
                arity: exp.arity,
            });
        };
        exports.insert((exp.name, arity_u8));
    }

    let mut behaviours: BTreeSet<Atom> = extract_beam_behaviours(&parsed)
        .map_err(|source| SpecCheckError::BeamParse {
            module: input.module.clone(),
            source,
        })?
        .into_iter()
        .collect();

    let already_stamped = attrs_are_spec_verified(&parsed);

    let mod_ref = ModuleRef::from_atom(&input.module);
    let mut spec_db = empty_spec_db(mod_ref.clone());
    let mut debug_evidence = false;

    if let Some(dbgi_res) = parsed.dbgi() {
        let dbgi = dbgi_res.map_err(|source| SpecCheckError::BeamParse {
            module: input.module.clone(),
            source,
        })?;
        match dbgi {
            DebugInfo::Erlang { abstract_code, .. } => {
                // A default OTP compile (no `+debug_info`) writes the
                // `Dbgi` payload `{none, CompileOpts}`: the chunk is
                // present but carries no abstract code (`beam_lib`
                // `no_abstract_code`). That is absent evidence, not a
                // parse failure.
                let has_abstract_code =
                    !matches!(&abstract_code, erly_beam::Term::Atom(a) if a.as_str() == "none");
                if has_abstract_code {
                    let erl_mod =
                        parse_forms(abstract_code).map_err(|source| SpecCheckError::ErlangAst {
                            module: input.module.clone(),
                            source,
                        })?;
                    // The abstract form's `-module` name must agree with the
                    // artifact identity: a rebranded container whose debug
                    // metadata still names the original module would
                    // otherwise silently attribute contracts to the wrong
                    // identity.
                    if erl_mod.name != input.module {
                        return Err(SpecCheckError::ModuleMismatch {
                            module: input.module.clone(),
                            artifact: erl_mod.name.clone(),
                        });
                    }
                    for form in &erl_mod.forms {
                        if let Form::Behaviour { name, .. } = form {
                            behaviours.insert(name.clone());
                        }
                    }
                    spec_db = from_forms(mod_ref.clone(), erl_mod.forms).map_err(|source| {
                        SpecCheckError::SpecBuild {
                            module: input.module.clone(),
                            source,
                        }
                    })?;
                    let opt_cbs = extract_optional_callbacks_attr(&parsed).map_err(|source| {
                        SpecCheckError::BeamParse {
                            module: input.module.clone(),
                            source,
                        }
                    })?;
                    for (name, arity) in opt_cbs {
                        spec_db.optional_callbacks.insert(FunctionRef::new(
                            mod_ref.clone(),
                            name,
                            arity,
                        ));
                    }
                    debug_evidence = true;
                }
            }
            DebugInfo::Elixir {
                version,
                metadata,
                specs,
            } => {
                let ex_dbgi = erly_syntax::elixir_dbgi::parse_module(metadata, specs, version)
                    .map_err(|source| SpecCheckError::ElixirDbgi {
                        module: input.module.clone(),
                        source,
                    })?;
                // Same identity agreement for the Elixir backend: the
                // decoded metadata's module atom must match the label.
                if ex_dbgi.module != input.module {
                    return Err(SpecCheckError::ModuleMismatch {
                        module: input.module.clone(),
                        artifact: ex_dbgi.module.clone(),
                    });
                }
                spec_db = erly_syntax::elixir_spec::parse(&ex_dbgi).map_err(|source| {
                    SpecCheckError::ElixirSpec {
                        module: input.module.clone(),
                        source,
                    }
                })?;
                debug_evidence = true;
            }
            DebugInfo::Empty | DebugInfo::Other { .. } | DebugInfo::Encrypted { .. } => {}
        }
    }

    Ok(AnalyzedModule {
        module: input.module.clone(),
        module_ref: mod_ref,
        exports,
        behaviours,
        spec_db,
        lowered: None,
        debug_evidence,
        already_stamped,
    })
}

/// Whether the parsed `Attr` proplist already carries
/// `{dreamvm_spec_verified, [true]}`.
fn attrs_are_spec_verified(parsed: &ParsedBeam<'_>) -> bool {
    let Some(Ok(attrs)) = parsed.attributes() else {
        return false;
    };
    let erly_beam::Term::List { elements, tail } = &attrs else {
        return false;
    };
    if !matches!(**tail, erly_beam::Term::Nil) {
        return false;
    }
    elements.iter().any(|entry| {
        let erly_beam::Term::Tuple(fields) = entry else {
            return false;
        };
        let [erly_beam::Term::Atom(key), value] = fields.as_slice() else {
            return false;
        };
        if key.as_str() != "dreamvm_spec_verified" {
            return false;
        }
        match value {
            erly_beam::Term::Atom(a) => a.as_str() == "true",
            erly_beam::Term::List {
                elements: vals,
                tail,
            } => {
                matches!(**tail, erly_beam::Term::Nil)
                    && vals
                        .iter()
                        .any(|v| matches!(v, erly_beam::Term::Atom(a) if a.as_str() == "true"))
            }
            _ => false,
        }
    })
}

fn empty_spec_db(module: ModuleRef) -> SpecDb {
    SpecDb {
        module,
        specs: BTreeMap::new(),
        types: BTreeMap::new(),
        callbacks: BTreeMap::new(),
        optional_callbacks: BTreeSet::new(),
        exported_types: BTreeSet::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn check_remote_types_in_ft(
    ctx: &TypeCtx,
    module_atom: &Atom,
    module_ref: &ModuleRef,
    fn_name: &Atom,
    fn_arity: u8,
    ft: &FunctionType,
    analyzed_refs: &BTreeSet<ModuleRef>,
    exported_types_by_mod: &ExportedTypes<'_>,
    declared_types_by_mod: &BTreeMap<ModuleRef, BTreeSet<TypeRef>>,
    diagnostics: &mut Vec<SpecDiagnostic>,
) {
    for arg in &ft.args {
        check_remote_types_in_expr(
            ctx,
            module_atom,
            module_ref,
            fn_name,
            fn_arity,
            arg,
            analyzed_refs,
            exported_types_by_mod,
            declared_types_by_mod,
            diagnostics,
        );
    }
    check_remote_types_in_expr(
        ctx,
        module_atom,
        module_ref,
        fn_name,
        fn_arity,
        &ft.result,
        analyzed_refs,
        exported_types_by_mod,
        declared_types_by_mod,
        diagnostics,
    );
    for c in &ft.constraints {
        for arg in &c.args {
            check_remote_types_in_expr(
                ctx,
                module_atom,
                module_ref,
                fn_name,
                fn_arity,
                arg,
                analyzed_refs,
                exported_types_by_mod,
                declared_types_by_mod,
                diagnostics,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_remote_types_in_expr(
    ctx: &TypeCtx,
    module_atom: &Atom,
    current_mod_ref: &ModuleRef,
    fn_name: &Atom,
    fn_arity: u8,
    expr: &TypeExpr,
    analyzed_refs: &BTreeSet<ModuleRef>,
    exported_types_by_mod: &ExportedTypes<'_>,
    declared_types_by_mod: &BTreeMap<ModuleRef, BTreeSet<TypeRef>>,
    diagnostics: &mut Vec<SpecDiagnostic>,
) {
    match expr {
        TypeExpr::Var { .. }
        | TypeExpr::Atom { .. }
        | TypeExpr::Integer { .. }
        | TypeExpr::Char { .. }
        | TypeExpr::BigInteger { .. } => {}
        TypeExpr::Range { low, high, .. } => {
            check_remote_types_in_expr(
                ctx,
                module_atom,
                current_mod_ref,
                fn_name,
                fn_arity,
                low,
                analyzed_refs,
                exported_types_by_mod,
                declared_types_by_mod,
                diagnostics,
            );
            check_remote_types_in_expr(
                ctx,
                module_atom,
                current_mod_ref,
                fn_name,
                fn_arity,
                high,
                analyzed_refs,
                exported_types_by_mod,
                declared_types_by_mod,
                diagnostics,
            );
        }
        TypeExpr::Binary {
            base_size, unit, ..
        } => {
            check_remote_types_in_expr(
                ctx,
                module_atom,
                current_mod_ref,
                fn_name,
                fn_arity,
                base_size,
                analyzed_refs,
                exported_types_by_mod,
                declared_types_by_mod,
                diagnostics,
            );
            check_remote_types_in_expr(
                ctx,
                module_atom,
                current_mod_ref,
                fn_name,
                fn_arity,
                unit,
                analyzed_refs,
                exported_types_by_mod,
                declared_types_by_mod,
                diagnostics,
            );
        }
        TypeExpr::Union { variants, .. } => {
            for v in variants {
                check_remote_types_in_expr(
                    ctx,
                    module_atom,
                    current_mod_ref,
                    fn_name,
                    fn_arity,
                    v,
                    analyzed_refs,
                    exported_types_by_mod,
                    declared_types_by_mod,
                    diagnostics,
                );
            }
        }
        TypeExpr::Annotated { body, .. } | TypeExpr::List { element: body, .. } => {
            check_remote_types_in_expr(
                ctx,
                module_atom,
                current_mod_ref,
                fn_name,
                fn_arity,
                body,
                analyzed_refs,
                exported_types_by_mod,
                declared_types_by_mod,
                diagnostics,
            );
        }
        TypeExpr::Tuple { elements, .. } => {
            for el in elements {
                check_remote_types_in_expr(
                    ctx,
                    module_atom,
                    current_mod_ref,
                    fn_name,
                    fn_arity,
                    el,
                    analyzed_refs,
                    exported_types_by_mod,
                    declared_types_by_mod,
                    diagnostics,
                );
            }
        }
        TypeExpr::Map { entries, .. }
        | TypeExpr::Record {
            field_overrides: entries,
            ..
        } => {
            for MapTypeEntry { key, value, .. } in entries {
                check_remote_types_in_expr(
                    ctx,
                    module_atom,
                    current_mod_ref,
                    fn_name,
                    fn_arity,
                    key,
                    analyzed_refs,
                    exported_types_by_mod,
                    declared_types_by_mod,
                    diagnostics,
                );
                check_remote_types_in_expr(
                    ctx,
                    module_atom,
                    current_mod_ref,
                    fn_name,
                    fn_arity,
                    value,
                    analyzed_refs,
                    exported_types_by_mod,
                    declared_types_by_mod,
                    diagnostics,
                );
            }
        }
        TypeExpr::Fun { spec, .. } => match spec {
            FunctionTypeShape::Any => {}
            FunctionTypeShape::AnyArity { result } => check_remote_types_in_expr(
                ctx,
                module_atom,
                current_mod_ref,
                fn_name,
                fn_arity,
                result,
                analyzed_refs,
                exported_types_by_mod,
                declared_types_by_mod,
                diagnostics,
            ),
            FunctionTypeShape::Fixed { args, result } => {
                for a in args {
                    check_remote_types_in_expr(
                        ctx,
                        module_atom,
                        current_mod_ref,
                        fn_name,
                        fn_arity,
                        a,
                        analyzed_refs,
                        exported_types_by_mod,
                        declared_types_by_mod,
                        diagnostics,
                    );
                }
                check_remote_types_in_expr(
                    ctx,
                    module_atom,
                    current_mod_ref,
                    fn_name,
                    fn_arity,
                    result,
                    analyzed_refs,
                    exported_types_by_mod,
                    declared_types_by_mod,
                    diagnostics,
                );
            }
        },
        TypeExpr::Call {
            module,
            name,
            args,
            anno,
        } => {
            for a in args {
                check_remote_types_in_expr(
                    ctx,
                    module_atom,
                    current_mod_ref,
                    fn_name,
                    fn_arity,
                    a,
                    analyzed_refs,
                    exported_types_by_mod,
                    declared_types_by_mod,
                    diagnostics,
                );
            }
            if let Some(remote_mod) = module {
                let resolved = if let Ok(type_arity) = u8::try_from(args.len()) {
                    let target_mod_ref = ModuleRef::from_atom(remote_mod);
                    let tref = TypeRef::new(target_mod_ref.clone(), name.clone(), type_arity);
                    if analyzed_refs.contains(&target_mod_ref) {
                        if &target_mod_ref == current_mod_ref {
                            declared_types_by_mod
                                .get(&target_mod_ref)
                                .is_some_and(|set| set.contains(&tref))
                        } else {
                            exported_types_by_mod
                                .checked
                                .get(&target_mod_ref)
                                .is_some_and(|set| set.contains(&tref))
                        }
                    } else {
                        is_known_otp_stdlib_type(remote_mod.as_str(), name.as_str(), args.len())
                            || match exported_types_by_mod.library_exports(
                                ctx,
                                remote_mod,
                                &tref,
                                analyzed_refs,
                            ) {
                                Some(is_exported) => is_exported,
                                None => ctx.resolve_user_type_body(&tref, args.len()).is_some(),
                            }
                    }
                } else {
                    // An application wider than the representable type arity
                    // cannot match any declaration; never substitute a
                    // narrowed identity that a different declaration could
                    // satisfy.
                    false
                };
                if !resolved {
                    let size_note = if args.len() > u8::MAX as usize {
                        format!(
                            " (application width {} exceeds the maximum type arity of 255)",
                            args.len()
                        )
                    } else {
                        String::new()
                    };
                    let pos_note = if anno.line == 0 {
                        String::new()
                    } else if let Some(column) = anno.column {
                        format!(" (line {}, column {})", anno.line, column)
                    } else {
                        format!(" (line {})", anno.line)
                    };
                    diagnostics.push(SpecDiagnostic {
                        module: module_atom.clone(),
                        function: fn_name.clone(),
                        arity: fn_arity,
                        kind: SpecDiagnosticKind::UnresolvedRemoteType,
                        message: format!(
                            "spec for {}:{}/{} references unresolved remote type {}:{}/{}{}{}",
                            module_atom.as_str(),
                            fn_name.as_str(),
                            fn_arity,
                            remote_mod.as_str(),
                            name.as_str(),
                            args.len(),
                            size_note,
                            pos_note
                        ),
                    });
                }
            }
        }
    }
}

/// Identities OTP declares and exports that the registry cannot answer from
/// a stored body: exported `-opaque`s of the covered corpus modules (their
/// representations stay nominal outside the defining module), intrinsic
/// self-referential markers (`erlang:dynamic/0`, `erlang:record/0`), and
/// exported types of OTP providers outside the corpus that generated
/// signatures reference. Exported identity, not a stored body, is what a
/// remote reference must resolve against.
fn is_known_otp_stdlib_type(module: &str, name: &str, arity: usize) -> bool {
    matches!(
        (module, name, arity),
        (
            "erlang",
            "term"
                | "any"
                | "none"
                | "no_return"
                | "pid"
                | "port"
                | "reference"
                | "atom"
                | "boolean"
                | "binary"
                | "bitstring"
                | "float"
                | "integer"
                | "neg_integer"
                | "non_neg_integer"
                | "pos_integer"
                | "number"
                | "string"
                | "nonempty_string"
                | "iodata"
                | "iolist"
                | "map"
                | "tuple"
                | "list"
                | "nil"
                | "fun"
                | "function"
                | "module"
                | "mfa"
                | "arity"
                | "byte"
                | "char"
                | "node"
                | "timeout"
                | "dynamic"
                | "record"
                | "prepared_code"
                | "dist_handle"
                | "nif_resource"
                | "processes_iter_ref",
            0,
        ) | ("erlang", "list" | "nonempty_list", 1)
            | (
                "erlang",
                "maybe_improper_list" | "nonempty_improper_list" | "nonempty_maybe_improper_list",
                2,
            )
            | ("queue", "queue", 0 | 1)
            | ("sets", "set", 0 | 1)
            | ("gb_sets", "set", 0 | 1)
            | ("gb_trees", "tree", 0 | 2)
            | ("dict", "dict", 0 | 2)
            | ("orddict", "orddict", 0 | 2)
            | ("ordsets", "ordset", 1)
            | ("array", "array", 0 | 1)
            | ("ets", "table" | "tid" | "compiled_match_spec", 0)
            | ("maps", "iterator", 2)
            | ("binary", "cp", 0)
            | ("erl_anno", "anno", 0)
            | ("qlc", "query_handle", 0)
            | ("dets", "tab_name", 0)
            | (
                "rand",
                "state"
                    | "exro928_state"
                    | "exrop_state"
                    | "exs1024_state"
                    | "exs64_state"
                    | "exsplus_state",
                0,
            )
            | ("re", "mp", 0)
            | ("unicode", "chardata" | "charlist" | "latin1_chardata", 0)
            | ("code", "prepared_code", 0)
            | ("gb_sets", "iter", 1)
            | ("gb_trees", "iter", 2)
            | ("gen_event", "request_id" | "request_id_collection", 0)
            | (
                "gen_server",
                "reply_tag" | "request_id" | "request_id_collection",
                0,
            )
            | (
                "gen_statem",
                "reply_tag" | "request_id" | "request_id_collection",
                0,
            )
            | ("io_lib", "continuation", 0)
            | ("sys", "dbg_opt", 0)
            | ("timer", "tref", 0)
            | ("erl_eval", "binding_struct", 0)
            | (
                "erl_parse",
                "abstract_expr" | "abstract_form" | "error_info",
                0
            )
            | ("erl_scan", "error_info" | "options" | "tokens_result", 0)
            | (
                "gen_sctp",
                "assoc_id" | "option" | "option_name" | "option_value",
                0,
            )
            | ("gen_tcp", "option" | "option_name" | "pktoptions_value", 0)
            | ("gen_udp", "option" | "option_name", 0)
            | ("logger_handler", "config" | "id" | "olp_config", 0)
            | ("socket", "sockaddr" | "sockaddr_in6" | "socket", 0)
            | ("zstd", "compress_parameters" | "decompress_parameters", 0)
            | ("Elixir.String", "t", 0)
            | ("Elixir.Enum", "t", 0 | 1)
            | ("Elixir.GenServer", "on_start" | "from" | "server", 0)
    )
}

fn specs_compatible(
    ctx: &TypeCtx,
    impl_mod: &ModuleRef,
    impl_spec: &LoweredSpec,
    cb_spec: &LoweredSpec,
) -> bool {
    if impl_spec.clauses.is_empty() || cb_spec.clauses.is_empty() {
        return false;
    }

    // Both directions must hold, judged by the gradual overlap policy of
    // `clauses_compatible` (argument overlap plus covariant returns), not
    // by whole-domain coverage:
    // 1. Every implementation clause must be compatible with at least one
    //    callback clause.
    // 2. Every callback clause must be matched by at least one
    //    implementation clause (catching omitted clauses in overloaded
    //    `-callback` declarations).
    let per_clause_ok = impl_spec.clauses.iter().all(|impl_clause| {
        cb_spec
            .clauses
            .iter()
            .any(|cb_clause| clauses_compatible(ctx, impl_mod, impl_clause, cb_clause))
    }) && cb_spec.clauses.iter().all(|cb_clause| {
        impl_spec
            .clauses
            .iter()
            .any(|impl_clause| clauses_compatible(ctx, impl_mod, impl_clause, cb_clause))
    });
    if per_clause_ok {
        return true;
    }

    // Also allow a single union-collapsed implementation clause such as
    // `-spec parse(integer() | binary()) -> ok | error.` covering an overloaded
    // `-callback parse(integer()) -> ok; (binary()) -> error.`: every callback
    // clause must overlap at least one implementation clause in both args and
    // return, and each implementation clause's return must stay within the
    // union of returns of all callback clauses whose domains overlap it.
    // This is an approximation: it cannot prove partition-specific
    // covariance, so it may accept a collapsed declaration that admits
    // input/result combinations each callback clause alone forbids.
    let cb_covered = cb_spec.clauses.iter().all(|cb_clause| {
        impl_spec.clauses.iter().any(|impl_clause| {
            args_overlap(ctx, impl_mod, impl_clause, cb_clause)
                && returns_overlap(ctx, impl_mod, impl_clause, cb_clause)
        })
    });
    let impl_within_union = impl_spec.clauses.iter().all(|impl_clause| {
        let matching_rets: Vec<Type> = cb_spec
            .clauses
            .iter()
            .filter(|cb_clause| args_overlap(ctx, impl_mod, impl_clause, cb_clause))
            .map(|cb_clause| widen_params_to_any(ctx, cb_clause.ret))
            .collect();
        if matching_rets.is_empty() {
            return false;
        }
        let impl_ret = widen_params_to_any(ctx, impl_clause.ret);
        let union_ret = ctx.union(matching_rets);
        ops::is_subtype_in(ctx, impl_ret, union_ret, Some(impl_mod))
    });
    cb_covered && impl_within_union
}

/// Gradual domain-overlap compatibility check between one implementation `-spec`
/// clause and one behaviour `-callback` clause.
///
/// Argument positions use non-disjointness (`ops::inf(impl_arg, cb_arg) != empty`)
/// rather than strict contravariance (`cb_arg <: impl_arg`) because idiomatic OTP
/// behaviour implementations routinely specialize `term()` callback parameters
/// to concrete local types (for example `-callback init(term()) -> ...` paired
/// with `-spec init(my_opts()) -> ...`), while genuinely incompatible argument
/// types (`integer()` vs `binary()`) remain disjoint and fail. Return types still
/// require covariance (`impl_ret <: cb_ret`) so an implementation cannot return
/// unexpected error or value shapes omitted by the behaviour contract.
fn clauses_compatible(
    ctx: &TypeCtx,
    impl_mod: &ModuleRef,
    impl_clause: &LoweredClause,
    cb_clause: &LoweredClause,
) -> bool {
    if !args_overlap(ctx, impl_mod, impl_clause, cb_clause) {
        return false;
    }
    let impl_ret = widen_params_to_any(ctx, impl_clause.ret);
    let cb_ret = widen_params_to_any(ctx, cb_clause.ret);
    ops::is_subtype_in(ctx, impl_ret, cb_ret, Some(impl_mod))
}

fn args_overlap(
    ctx: &TypeCtx,
    impl_mod: &ModuleRef,
    impl_clause: &LoweredClause,
    cb_clause: &LoweredClause,
) -> bool {
    if impl_clause.args.len() != cb_clause.args.len() {
        return false;
    }
    for (&impl_arg, &cb_arg) in impl_clause.args.iter().zip(&cb_clause.args) {
        let impl_a = widen_params_to_any(ctx, impl_arg);
        let cb_a = widen_params_to_any(ctx, cb_arg);
        if ops::is_empty_in(ctx, ops::inf(ctx, impl_a, cb_a), Some(impl_mod)) {
            return false;
        }
    }
    true
}

fn returns_overlap(
    ctx: &TypeCtx,
    impl_mod: &ModuleRef,
    impl_clause: &LoweredClause,
    cb_clause: &LoweredClause,
) -> bool {
    let impl_ret = widen_params_to_any(ctx, impl_clause.ret);
    let cb_ret = widen_params_to_any(ctx, cb_clause.ret);
    !ops::is_empty_in(ctx, ops::inf(ctx, impl_ret, cb_ret), Some(impl_mod))
}

/// Replace every free [`ParamId`] in `ty` with `any()` so gradual
/// implementation-vs-callback comparisons compare shape, not variable
/// identity.
///
/// The substitution is uniform and syntactic: it applies at every
/// polarity, including beneath [`TypeKind::Negation`]. It is therefore
/// not a set widening: `~param` becomes `~any()` (empty), which is
/// smaller than the original, so callers must treat the result as a
/// gradual shape comparison, not a containment-preserving rewrite.
///
/// Parameter collection is memoized per node handle, so shared subterms
/// are visited once and deep or cyclic-shaped trees cannot blow up. A
/// type with no parameters returns unchanged without rebuilding anything,
/// and concrete facts are preserved at every depth.
fn widen_params_to_any(ctx: &TypeCtx, ty: Type) -> Type {
    let mut params = BTreeSet::new();
    collect_param_ids(ctx, ty, &mut HashSet::new(), &mut params);
    if params.is_empty() {
        return ty;
    }
    let any = ctx.any();
    let subst: HashMap<ParamId, Type> = params.into_iter().map(|p| (p, any)).collect();
    substitute_params(ctx, ty, &subst)
}

fn collect_param_ids(
    ctx: &TypeCtx,
    ty: Type,
    visited: &mut HashSet<Type>,
    params: &mut BTreeSet<ParamId>,
) {
    if !visited.insert(ty) {
        return;
    }
    match ctx.kind(ty) {
        TypeKind::Any | TypeKind::None => {}
        TypeKind::Union(items) | TypeKind::Intersection(items) => {
            for t in items {
                collect_param_ids(ctx, t, visited, params);
            }
        }
        TypeKind::Negation(inner) => collect_param_ids(ctx, inner, visited, params),
        TypeKind::Atom(atom) => match atom {
            AtomKind::Param(p) => {
                params.insert(p);
            }
            AtomKind::Tuple(elems) => {
                for t in elems {
                    collect_param_ids(ctx, t, visited, params);
                }
            }
            AtomKind::ProperList(el) => collect_param_ids(ctx, el, visited, params),
            AtomKind::Cons(h, t) => {
                collect_param_ids(ctx, h, visited, params);
                collect_param_ids(ctx, t, visited, params);
            }
            AtomKind::ImproperList(il) => {
                collect_param_ids(ctx, il.head(), visited, params);
                collect_param_ids(ctx, il.term(), visited, params);
            }
            AtomKind::Map(shape) => {
                for (k, v) in shape.required.iter().chain(shape.optional.iter()) {
                    collect_param_ids(ctx, *k, visited, params);
                    collect_param_ids(ctx, *v, visited, params);
                }
                if let Some((k, v)) = shape.rest {
                    collect_param_ids(ctx, k, visited, params);
                    collect_param_ids(ctx, v, visited, params);
                }
            }
            AtomKind::Function(args, ret) => {
                for t in args {
                    collect_param_ids(ctx, t, visited, params);
                }
                collect_param_ids(ctx, ret, visited, params);
            }
            AtomKind::FunctionAnyArity(ret) => collect_param_ids(ctx, ret, visited, params),
            AtomKind::UserType(_, args) | AtomKind::Opaque(_, args) => {
                for &t in args.as_slice() {
                    collect_param_ids(ctx, t, visited, params);
                }
            }
            _ => {}
        },
    }
}
