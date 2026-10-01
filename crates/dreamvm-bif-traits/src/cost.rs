//! Construction-time metadata for the selected BIF inventory.

use crate::selected::{BifCostModel, ResolvedBifCost};

/// Maximum list cells inspected by one dynamic `len(argN)` cost expression.
///
/// This is the same bound used by the prior descriptor cost model. A longer
/// list receives the DSL's bounded fallback rather than a second full walk.
pub const BIF_COST_LIST_CELL_LIMIT: u32 = 160_000;

/// Whether a BIF is visible to ordinary external MFA lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BifVisibility {
    /// Ordinary exported BIF.
    Public,
    /// Body reachable only from its containing module's NIF stub.
    PrivateNif,
}

/// Whether the author supplied an explicit cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclaredBifCostProvenance {
    /// The author supplied `cost = ...` at the BIF declaration.
    Explicit,
    /// The macro supplied its default cost.
    Default,
}

/// Registration pole used as part of a reviewed cost-overlay key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BifCostPole {
    /// Stateless lexical callback.
    Stateless,
    /// Process-aware callback descriptor.
    Process,
    /// Environment callback descriptor.
    Env,
}

/// An exact construction-time replacement for a macro-defaulted cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EmbeddedBifCost {
    /// Registration pole.
    pub pole: BifCostPole,
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Cargo package that declares the body.
    pub native_impl: &'static str,
    /// Rust module path of the declaration.
    pub origin: &'static str,
    /// Reviewed constant cost.
    pub cost: u32,
}

/// Reviewed rows embedded in the executable, never read during a BIF call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedBifCostOverlay {
    entries: &'static [EmbeddedBifCost],
}

impl EmbeddedBifCostOverlay {
    /// An overlay with no reviewed replacements.
    pub const EMPTY: Self = Self { entries: &[] };

    /// Wrap reviewed executable-embedded rows.
    pub const fn new(entries: &'static [EmbeddedBifCost]) -> Self {
        Self { entries }
    }

    /// Inspect the construction-time rows.
    pub const fn entries(self) -> &'static [EmbeddedBifCost] {
        self.entries
    }

    /// Panic on an ambiguous exact key before the dispatch table is built.
    ///
    /// # Panics
    ///
    /// Panics if two overlay rows share the exact pole, module, function,
    /// arity, implementation, and origin key.
    pub fn validate(self) {
        for (index, row) in self.entries.iter().enumerate() {
            for duplicate in &self.entries[index + 1..] {
                if row.pole == duplicate.pole
                    && row.module == duplicate.module
                    && row.function == duplicate.function
                    && row.arity == duplicate.arity
                    && row.native_impl == duplicate.native_impl
                    && row.origin == duplicate.origin
                {
                    panic!(
                        "duplicate embedded BIF cost for {:?} {}:{}/{} (`{}` at `{}`)",
                        row.pole, row.module, row.function, row.arity, row.native_impl, row.origin,
                    );
                }
            }
        }
    }

    /// Resolve one exact registration during table construction.
    ///
    /// Explicit source costs win. A reviewed row may replace only a normal,
    /// descriptor-owned, macro-defaulted DREAM BIF at the same identity key.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        self,
        pole: BifCostPole,
        module: &'static str,
        function: &'static str,
        arity: u32,
        native_impl: &'static str,
        origin: &'static str,
        source_model: BifCostModel,
        metadata: BifCostMetadata,
    ) -> ResolvedBifCost {
        if metadata.declared_provenance == DeclaredBifCostProvenance::Explicit {
            return ResolvedBifCost {
                model: source_model,
                provenance: ResolvedBifCostProvenance::SourceExplicit,
            };
        }

        let eligible = metadata.authoring_surface == NativeAuthoringSurface::DreamBif
            && metadata.schedule == BifSchedule::Normal
            && metadata.charge_owner == ReductionChargeOwner::DispatchDescriptor;
        if eligible
            && let Some(row) = self.entries.iter().find(|row| {
                row.pole == pole
                    && row.module == module
                    && row.function == function
                    && row.arity == arity
                    && row.native_impl == native_impl
                    && row.origin == origin
            })
        {
            return ResolvedBifCost {
                model: BifCostModel::Constant(row.cost),
                provenance: ResolvedBifCostProvenance::EmbeddedOverlay,
            };
        }

        ResolvedBifCost {
            model: source_model,
            provenance: ResolvedBifCostProvenance::SourceDefault,
        }
    }
}

impl Default for EmbeddedBifCostOverlay {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Why the completed table uses its selected executable cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolvedBifCostProvenance {
    /// The explicit source cost remained authoritative.
    SourceExplicit,
    /// A reviewed embedded row replaced an eligible default.
    EmbeddedOverlay,
    /// The macro-provided default remained authoritative.
    SourceDefault,
}

/// Owner of a BIF's nonbaseline reduction charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReductionChargeOwner {
    /// The dispatch descriptor owns the charge.
    DispatchDescriptor,
    /// The body reports extra work beyond the descriptor.
    DispatchDescriptorAndBody,
    /// A continuation reports extra work beyond the descriptor.
    DispatchDescriptorAndContinuation,
    /// A runtime intercept owns the charge.
    RuntimeIntercept,
}

/// Scheduling class declared for the BIF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BifSchedule {
    /// Normal scheduler.
    Normal,
    /// Dirty CPU worker.
    DirtyCpu,
    /// Dirty I/O worker.
    DirtyIo,
}

/// Authoring surface that generated the inventory row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeAuthoringSurface {
    /// DREAM's canonical BIF macro.
    DreamBif,
    /// Rustler-compatible NIF lowering.
    Rustler,
    /// A hand-written descriptor without complete metadata.
    LegacyManual,
}

/// Shape of the declared cost expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclaredBifCostKind {
    /// No cost spelling was authored.
    Default,
    /// An integer literal.
    Literal,
    /// A Rust constant path.
    ConstPath,
    /// A dynamic cost expression.
    DynamicDsl,
    /// A hand-written descriptor without an authored record.
    LegacyIncomplete,
}

/// Cold metadata carried beside each selected BIF descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BifCostMetadata {
    /// Explicit author cost or macro default.
    pub declared_provenance: DeclaredBifCostProvenance,
    /// Owner of nonbaseline work.
    pub charge_owner: ReductionChargeOwner,
    /// Scheduler class.
    pub schedule: BifSchedule,
    /// Declaring authoring surface.
    pub authoring_surface: NativeAuthoringSurface,
    /// Shape of the authored cost.
    pub declared_cost_kind: DeclaredBifCostKind,
    /// Source spelling for non-callback costs.
    pub declared_cost: Option<&'static str>,
}

impl BifCostMetadata {
    /// Construct conservative hand-written metadata.
    pub const fn new(
        declared_provenance: DeclaredBifCostProvenance,
        charge_owner: ReductionChargeOwner,
        schedule: BifSchedule,
    ) -> Self {
        Self {
            declared_provenance,
            charge_owner,
            schedule,
            authoring_surface: NativeAuthoringSurface::LegacyManual,
            declared_cost_kind: DeclaredBifCostKind::LegacyIncomplete,
            declared_cost: None,
        }
    }

    /// Construct complete declaration metadata.
    pub const fn declared(
        declared_provenance: DeclaredBifCostProvenance,
        charge_owner: ReductionChargeOwner,
        schedule: BifSchedule,
        authoring_surface: NativeAuthoringSurface,
        declared_cost_kind: DeclaredBifCostKind,
        declared_cost: Option<&'static str>,
    ) -> Self {
        Self {
            declared_provenance,
            charge_owner,
            schedule,
            authoring_surface,
            declared_cost_kind,
            declared_cost,
        }
    }

    /// Construct metadata for an explicit source cost.
    pub const fn explicit(charge_owner: ReductionChargeOwner, schedule: BifSchedule) -> Self {
        Self::new(DeclaredBifCostProvenance::Explicit, charge_owner, schedule)
    }

    /// Construct metadata for a macro-defaulted source cost.
    pub const fn defaulted(charge_owner: ReductionChargeOwner, schedule: BifSchedule) -> Self {
        Self::new(DeclaredBifCostProvenance::Default, charge_owner, schedule)
    }

    /// Conservative metadata for a hand-written descriptor.
    pub const fn legacy() -> Self {
        Self::explicit(
            ReductionChargeOwner::DispatchDescriptor,
            BifSchedule::Normal,
        )
    }
}
