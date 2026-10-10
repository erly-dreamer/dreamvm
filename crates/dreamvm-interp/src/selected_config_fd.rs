//! Immutable configuration sources and their one canonical cache transaction.

use dreamvm_term::{OwnedTerm, VmIdentityDomain};
use std::{collections::HashMap, sync::Arc};

#[derive(Debug)]
pub(super) struct ConfigFdCache {
    version: u64,
    state: ConfigFdCacheState,
}

#[derive(Debug)]
pub(super) enum ConfigFdCacheState {
    Launch(HashMap<i32, Arc<erly_etf::Term>>),
    Canonical {
        domain: VmIdentityDomain,
        map: OwnedTerm,
    },
}

pub(super) enum ConfigFdSnapshot {
    Launch {
        version: u64,
        entries: Vec<(i32, Arc<erly_etf::Term>)>,
    },
    Canonical {
        version: u64,
        map: OwnedTerm,
    },
}

impl ConfigFdSnapshot {
    pub(super) fn version(&self) -> u64 {
        match self {
            Self::Launch { version, .. } | Self::Canonical { version, .. } => *version,
        }
    }

    pub(super) fn is_launch(&self) -> bool {
        matches!(self, Self::Launch { .. })
    }
}

#[derive(Debug)]
pub(super) enum ConfigFdCacheFailure {
    Capacity,
    ForeignVm,
}

/// One call retains its authored sources across cache-version conflicts.
/// Detached sources and plans carry no process execution roots. Only the
/// existing cohort detach session contributes a temporary resident suffix.
pub(super) struct ConfigFdCall {
    pub(super) init: Arc<super::InitArgs>,
    pub(super) domain: VmIdentityDomain,
    pub(super) set: bool,
    pub(super) snapshot: Option<ConfigFdSnapshot>,
    pub(super) detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    pub(super) sources: Option<ConfigFdSources>,
    pub(super) import: Option<ConfigFdImport>,
    pub(super) map: Option<OwnedTerm>,
    pub(super) lookup: Option<dreamvm_term::OwnedTermExactCompareWorkspace>,
    pub(super) result: Option<OwnedTerm>,
    pub(super) map_ready: bool,
    pub(super) map_install: Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
    pub(super) system_limit: bool,
}

/// Lazily allocated ownership for the sole configuration call in a cohort.
/// The allocation is admitted before the request or any cache effect publishes.
pub(super) struct ConfigFdCallOwner(Box<[ConfigFdCall; 1]>);

impl ConfigFdCallOwner {
    pub(super) fn prepare(
        init: Arc<super::InitArgs>,
        domain: VmIdentityDomain,
        set: bool,
    ) -> Result<Self, super::ResidentStatelessBifFailure> {
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(1)
            .map_err(|_| super::ResidentStatelessBifFailure::HolderAllocation)?;
        if storage.capacity() != 1 {
            return Err(super::ResidentStatelessBifFailure::HolderAllocation);
        }
        storage.push(ConfigFdCall {
            init,
            domain,
            set,
            snapshot: None,
            detach: None,
            sources: None,
            import: None,
            map: None,
            lookup: None,
            result: None,
            map_ready: false,
            map_install: None,
            system_limit: false,
        });
        let storage = storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("configuration storage contains exactly one call"));
        Ok(Self(storage))
    }
}

impl std::ops::Deref for ConfigFdCallOwner {
    type Target = ConfigFdCall;
    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl std::ops::DerefMut for ConfigFdCallOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

pub(super) struct ConfigFdSources {
    pub(super) key: OwnedTerm,
    pub(super) value: Option<OwnedTerm>,
}

pub(super) enum ConfigFdImport {
    Artifacts {
        next: usize,
        recipe: Option<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        session: Option<dreamvm_etf::SelectedEtfPlanSession>,
        values: Vec<OwnedTerm>,
    },
    Map {
        next: usize,
        session: dreamvm_term::SelectedTermBuildSession,
        values: Vec<OwnedTerm>,
    },
    PreparedMap {
        plan: Option<dreamvm_term::PreparedTermBuildPlan>,
        values: Vec<OwnedTerm>,
    },
}

/// One rootless source action for an init configuration cache call.
#[doc(hidden)]
pub enum InitConfigFdSourceAction {
    /// The retained recipe needs another bounded planning slice.
    Service { work_charged: usize },
    /// Import one retained ETF recipe without replaying compilation.
    Artifact {
        plan: dreamvm_term::PreparedTermBuildPlan,
        work_charged: usize,
    },
    /// Install the scalar-key launch map over these exact immutable roles.
    LaunchMap {
        plan: dreamvm_term::PreparedTermBuildPlan,
        values: Vec<OwnedTerm>,
        work_charged: usize,
    },
    /// The call now retains its exact canonical map snapshot.
    Ready,
}

/// The next existing owner operation required by a retained configuration call.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub enum InitConfigFdStatus {
    Snapshot,
    Detach,
    Source,
    Lookup,
    Map,
    UpdatedMapDetach,
    Publish,
    SystemLimit,
}

impl ConfigFdCall {
    pub(super) fn status(&self) -> InitConfigFdStatus {
        if self.system_limit {
            InitConfigFdStatus::SystemLimit
        } else if self.snapshot.is_none() {
            InitConfigFdStatus::Snapshot
        } else if self.sources.is_none() {
            InitConfigFdStatus::Detach
        } else if self.map.is_none() {
            InitConfigFdStatus::Source
        } else if self.set && !self.map_ready {
            InitConfigFdStatus::Map
        } else if self.set && self.result.is_none() {
            InitConfigFdStatus::UpdatedMapDetach
        } else if !self.set && self.result.is_none() {
            InitConfigFdStatus::Lookup
        } else {
            InitConfigFdStatus::Publish
        }
    }
}

fn plan_failure(
    failure: dreamvm_term::RegionSetTermBuildRejection,
) -> super::ResidentStatelessBifFailure {
    match failure {
        dreamvm_term::RegionSetTermBuildRejection::Allocation
        | dreamvm_term::RegionSetTermBuildRejection::Capacity => {
            super::ResidentStatelessBifFailure::HolderAllocation
        }
        _ => super::ResidentStatelessBifFailure::Dispatch,
    }
}

impl ConfigFdCall {
    pub(super) fn advance_lookup(
        &mut self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(bool, usize), (super::ResidentStatelessBifFailure, usize)> {
        use super::ResidentStatelessBifFailure as Failure;
        use dreamvm_term::OwnedTermExactCompareProgress as Progress;
        if self.set || self.detach.is_some() {
            return Err((Failure::StaleRequest, 0));
        }
        if self.result.is_some() {
            return Ok((true, 0));
        }
        if self.lookup.is_none() {
            let map = self.map.as_ref().ok_or((Failure::StaleRequest, 0))?;
            let sources = self.sources.as_ref().ok_or((Failure::StaleRequest, 0))?;
            self.lookup = Some(
                dreamvm_term::OwnedTermExactCompareWorkspace::for_map_lookup(
                    map.clone(),
                    sources.key.clone(),
                    Default::default(),
                ),
            );
        }
        let lookup = self
            .lookup
            .as_mut()
            .expect("the lookup retains its exact sources");
        let progress = lookup.resume_map_lookup(64).map_err(|failure| {
            (
                if failure.is_storage_refusal() {
                    Failure::HolderAllocation
                } else {
                    Failure::Dispatch
                },
                failure.work_charged,
            )
        })?;
        match progress {
            Progress::Pending { work_charged } => Ok((false, work_charged)),
            Progress::Ready { work_charged, .. } => {
                let value = lookup.finish_map_lookup(lease).map_err(|failure| {
                    (
                        if failure.is_storage_refusal() {
                            Failure::HolderAllocation
                        } else {
                            Failure::Dispatch
                        },
                        work_charged,
                    )
                })?;
                self.result = Some(value.unwrap_or_else(|| {
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("none"))
                }));
                self.lookup = None;
                Ok((true, work_charged))
            }
        }
    }

    pub(super) fn restart_artifact_plan(
        &mut self,
    ) -> Result<(), super::ResidentStatelessBifFailure> {
        let Some(ConfigFdImport::Artifacts {
            recipe, session, ..
        }) = self.import.as_mut()
        else {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        };
        if recipe.is_none() {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        }
        *session = None;
        Ok(())
    }

    pub(super) fn complete_artifact(
        &mut self,
        value: OwnedTerm,
    ) -> Result<(), super::ResidentStatelessBifFailure> {
        let Some(ConfigFdImport::Artifacts {
            next,
            recipe,
            session,
            values,
        }) = self.import.as_mut()
        else {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        };
        if recipe.is_none()
            || session.is_none()
            || values.len() != *next
            || values.len() == values.capacity()
        {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        }
        values.push(value);
        *next = next
            .checked_add(1)
            .ok_or(super::ResidentStatelessBifFailure::HolderAllocation)?;
        *recipe = None;
        *session = None;
        Ok(())
    }

    pub(super) fn complete_launch_map(
        &mut self,
        map: OwnedTerm,
    ) -> Result<(), super::ResidentStatelessBifFailure> {
        let Some(ConfigFdImport::PreparedMap { plan, values }) = self.import.as_ref() else {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        };
        if plan.is_some() || !values.is_empty() || self.map.is_some() {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        }
        self.map = Some(map);
        self.import = None;
        Ok(())
    }

    pub(super) fn restore_launch_map(
        &mut self,
        source_plan: dreamvm_term::PreparedTermBuildPlan,
        source_values: Vec<OwnedTerm>,
    ) -> Result<(), super::ResidentStatelessBifFailure> {
        let Some(ConfigFdImport::PreparedMap { plan, values }) = self.import.as_mut() else {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        };
        if plan.is_some() || !values.is_empty() {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        }
        *plan = Some(source_plan);
        *values = source_values;
        Ok(())
    }

    pub(super) fn advance_source(
        &mut self,
    ) -> Result<InitConfigFdSourceAction, super::ResidentStatelessBifFailure> {
        use dreamvm_term::{SelectedTermBuildProgress as Progress, SelectedTermBuildStep as Step};

        if self.sources.is_none() || self.detach.is_some() {
            return Err(super::ResidentStatelessBifFailure::StaleRequest);
        }
        if self.map.is_some() {
            return Ok(InitConfigFdSourceAction::Ready);
        }
        let entries = match self
            .snapshot
            .as_ref()
            .ok_or(super::ResidentStatelessBifFailure::StaleRequest)?
        {
            ConfigFdSnapshot::Canonical { map, .. } => {
                self.map = Some(map.clone());
                return Ok(InitConfigFdSourceAction::Ready);
            }
            ConfigFdSnapshot::Launch { entries, .. } => entries,
        };
        if self.import.is_none() {
            let mut values = Vec::new();
            values
                .try_reserve_exact(entries.len())
                .map_err(|_| super::ResidentStatelessBifFailure::HolderAllocation)?;
            self.import = Some(ConfigFdImport::Artifacts {
                next: 0,
                recipe: None,
                session: None,
                values,
            });
        }
        if let Some(ConfigFdImport::Artifacts { next, values, .. }) = self.import.as_mut()
            && *next == entries.len()
        {
            let values = core::mem::take(values);
            self.import = Some(ConfigFdImport::Map {
                next: 0,
                session: dreamvm_term::SelectedTermBuildSession::with_source_root_count(
                    values.len(),
                ),
                values,
            });
        }
        match self
            .import
            .as_mut()
            .expect("source preparation retains its stage")
        {
            ConfigFdImport::Artifacts {
                next,
                recipe,
                session,
                ..
            } => {
                let mut work = 0usize;
                if recipe.is_none() {
                    let compiled =
                        dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
                            entries
                                .get(*next)
                                .ok_or(super::ResidentStatelessBifFailure::Dispatch)?
                                .1
                                .as_ref(),
                            &self.domain,
                            dreamvm_etf::SelectedEtfTermBuildLimits::new(usize::MAX, usize::MAX),
                        )
                        .map_err(|failure| match failure {
                            dreamvm_etf::SelectedEtfTermBuildRecipeFailure::Allocation => {
                                super::ResidentStatelessBifFailure::HolderAllocation
                            }
                            _ => super::ResidentStatelessBifFailure::ForeignOperand,
                        })?;
                    work = compiled
                        .compilation_work()
                        .map_err(|_| super::ResidentStatelessBifFailure::HolderAllocation)?;
                    *session = Some(compiled.start_plan_session());
                    *recipe = Some(compiled);
                }
                let recipe = recipe
                    .as_ref()
                    .expect("artifact retains its compiled recipe");
                let session = session.get_or_insert_with(|| recipe.start_plan_session());
                let (plan, charged) = recipe
                    .resume_plan_session(session, 64)
                    .map_err(plan_failure)?;
                work = work
                    .checked_add(charged)
                    .ok_or(super::ResidentStatelessBifFailure::HolderAllocation)?;
                Ok(match plan {
                    Some(plan) => InitConfigFdSourceAction::Artifact {
                        plan,
                        work_charged: work,
                    },
                    None => InitConfigFdSourceAction::Service { work_charged: work },
                })
            }
            ConfigFdImport::Map {
                next,
                session,
                values,
            } => {
                let child_count = entries
                    .len()
                    .checked_mul(2)
                    .ok_or(super::ResidentStatelessBifFailure::HolderAllocation)?;
                if *next < child_count {
                    let pair = *next / 2;
                    let work = if *next % 2 == 0 {
                        match session
                            .apply_bounded(Step::Small(i64::from(entries[pair].0)), 64)
                            .map_err(plan_failure)?
                        {
                            Progress::Pending { work } => {
                                return Ok(InitConfigFdSourceAction::Service {
                                    work_charged: work,
                                });
                            }
                            Progress::Complete { work } => work,
                        }
                    } else {
                        session
                            .apply_existing_source_root(pair)
                            .map_err(plan_failure)?;
                        1
                    };
                    *next += 1;
                    return Ok(InitConfigFdSourceAction::Service { work_charged: work });
                }
                if *next == child_count {
                    let progress = session
                        .apply_bounded(
                            Step::Map {
                                pair_count: entries.len(),
                                budget: dreamvm_term::CanonicalMapBuildBudget::new(
                                    usize::MAX,
                                    usize::MAX,
                                    usize::MAX,
                                    usize::MAX,
                                ),
                            },
                            64,
                        )
                        .map_err(plan_failure)?;
                    return Ok(match progress {
                        Progress::Pending { work } => {
                            InitConfigFdSourceAction::Service { work_charged: work }
                        }
                        Progress::Complete { work } => {
                            *next = next
                                .checked_add(1)
                                .ok_or(super::ResidentStatelessBifFailure::HolderAllocation)?;
                            InitConfigFdSourceAction::Service { work_charged: work }
                        }
                    });
                }
                let (plan, work) = session.finish_bounded(64).map_err(plan_failure)?;
                let Some(plan) = plan else {
                    return Ok(InitConfigFdSourceAction::Service { work_charged: work });
                };
                let values = core::mem::take(values);
                self.import = Some(ConfigFdImport::PreparedMap {
                    plan: None,
                    values: Vec::new(),
                });
                Ok(InitConfigFdSourceAction::LaunchMap {
                    plan,
                    values,
                    work_charged: work,
                })
            }
            ConfigFdImport::PreparedMap { plan, values } => {
                Ok(InitConfigFdSourceAction::LaunchMap {
                    plan: plan
                        .take()
                        .ok_or(super::ResidentStatelessBifFailure::StaleRequest)?,
                    values: core::mem::take(values),
                    work_charged: 0,
                })
            }
        }
    }

    pub(super) fn root_count(&self) -> usize {
        self.detach.as_ref().map_or(0, |detach| detach.root_count())
    }

    pub(super) fn visit_roots_mut<'roots>(
        &'roots mut self,
        visit: impl FnMut(&'roots mut dreamvm_term::ExecutionWord),
    ) {
        if let Some(detach) = self.detach.as_mut() {
            detach.visit_roots_mut(visit);
        }
    }
}

/// The caller retains the write lock through terminal and cache publication.
/// This credit performs no allocation, callback, or resource retirement.
pub(super) struct ConfigFdPublicationCredit<'a> {
    cache: &'a mut ConfigFdCache,
    next_version: u64,
    domain: VmIdentityDomain,
}

impl Default for ConfigFdCache {
    fn default() -> Self {
        Self {
            version: 0,
            state: ConfigFdCacheState::Launch(HashMap::new()),
        }
    }
}

impl ConfigFdCache {
    pub(super) fn seed(&mut self, descriptors: impl IntoIterator<Item = (i32, erly_etf::Term)>) {
        let ConfigFdCacheState::Launch(entries) = &mut self.state else {
            panic!("configuration artifacts are seeded before VM cache publication");
        };
        let next_version = self
            .version
            .checked_add(1)
            .expect("configuration launch version remains representable");
        entries.extend(
            descriptors
                .into_iter()
                .map(|(id, term)| (id, Arc::new(term))),
        );
        self.version = next_version;
    }

    pub(super) fn snapshot(
        &self,
        domain: &VmIdentityDomain,
    ) -> Result<ConfigFdSnapshot, ConfigFdCacheFailure> {
        match &self.state {
            ConfigFdCacheState::Launch(entries) => {
                let mut snapshot = Vec::new();
                snapshot
                    .try_reserve_exact(entries.len())
                    .map_err(|_| ConfigFdCacheFailure::Capacity)?;
                snapshot.extend(entries.iter().map(|(id, source)| (*id, Arc::clone(source))));
                // Scalar launch keys have their canonical integer order. No
                // authored key or value graph is traversed while locked.
                snapshot.sort_unstable_by_key(|(id, _)| *id);
                Ok(ConfigFdSnapshot::Launch {
                    version: self.version,
                    entries: snapshot,
                })
            }
            ConfigFdCacheState::Canonical { domain: owner, map } => {
                if !owner.same_vm(domain) {
                    return Err(ConfigFdCacheFailure::ForeignVm);
                }
                Ok(ConfigFdSnapshot::Canonical {
                    version: self.version,
                    map: map.clone(),
                })
            }
        }
    }

    pub(super) fn publication_credit(
        &mut self,
        version: u64,
        domain: &VmIdentityDomain,
        mutating: bool,
    ) -> Result<Option<ConfigFdPublicationCredit<'_>>, ConfigFdCacheFailure> {
        if let ConfigFdCacheState::Canonical { domain: owner, .. } = &self.state
            && !owner.same_vm(domain)
        {
            return Err(ConfigFdCacheFailure::ForeignVm);
        }
        if self.version != version {
            return Ok(None);
        }
        let next_version = if mutating {
            self.version
                .checked_add(1)
                .ok_or(ConfigFdCacheFailure::Capacity)?
        } else {
            self.version
        };
        Ok(Some(ConfigFdPublicationCredit {
            cache: self,
            next_version,
            domain: domain.clone(),
        }))
    }
}

impl ConfigFdPublicationCredit<'_> {
    /// Move displaced ownership out so it can retire after the lock is released.
    pub(super) fn publish(self, map: OwnedTerm) -> ConfigFdCacheState {
        let displaced = core::mem::replace(
            &mut self.cache.state,
            ConfigFdCacheState::Canonical {
                domain: self.domain,
                map,
            },
        );
        self.cache.version = self.next_version;
        displaced
    }
}

/// Immutable cancellation ownership, with no process coordinate or resume API.
/// The originating call drops its scalar seats before this value leaves the lease.
pub(super) struct ConfigFdCancellation {
    init: Arc<super::InitArgs>,
    snapshot: Option<ConfigFdSnapshot>,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    sources: Option<ConfigFdSources>,
    import: Option<ConfigFdImport>,
    map: Option<OwnedTerm>,
    lookup: Option<dreamvm_term::OwnedTermExactCompareWorkspace>,
    result: Option<OwnedTerm>,
    map_install: Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
}

impl ConfigFdCallOwner {
    pub(super) fn into_cancellation(self) -> ConfigFdCancellation {
        let [call] = *self.0;
        let ConfigFdCall {
            init,
            domain: _,
            set: _,
            snapshot,
            detach,
            sources,
            import,
            map,
            lookup,
            result,
            map_ready: _,
            map_install,
            system_limit: _,
        } = call;
        ConfigFdCancellation {
            init,
            snapshot,
            detach: detach.map(dreamvm_gc::ProcessOwnedTermCohortDetachSession::into_cancellation),
            sources,
            import,
            map,
            lookup,
            result,
            map_install,
        }
    }
}

impl ConfigFdCancellation {
    pub(super) fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        macro_rules! retire {
            ($value:expr) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($value)))
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        super::contain_inline_owned_drop(incident);
                    }
                }
            };
        }
        // Each detached role retires even when an earlier owner reports an incident.
        if let Some(detach) = self.detach {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| detach.retire())) {
                Ok(Ok(())) => {}
                Ok(Err(incident)) | Err(incident) => {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        super::contain_inline_owned_drop(incident);
                    }
                }
            }
        }
        if let Some(sources) = self.sources {
            retire!(sources.key);
            retire!(sources.value);
        }
        if let Some(import) = self.import {
            match import {
                ConfigFdImport::Artifacts {
                    next: _,
                    recipe,
                    session,
                    values,
                } => {
                    retire!(recipe);
                    retire!(session);
                    for value in values {
                        retire!(value);
                    }
                }
                ConfigFdImport::Map {
                    next: _,
                    session,
                    values,
                } => {
                    retire!(session);
                    for value in values {
                        retire!(value);
                    }
                }
                ConfigFdImport::PreparedMap { plan, values } => {
                    retire!(plan);
                    for value in values {
                        retire!(value);
                    }
                }
            }
        }
        if let Some((values, plan)) = self.map_install {
            for value in values {
                retire!(value);
            }
            retire!(plan);
        }
        retire!(self.map);
        retire!(self.lookup);
        retire!(self.result);
        // A snapshot may hold the last canonical map owner after cache replacement.
        match self.snapshot {
            Some(ConfigFdSnapshot::Canonical { version: _, map }) => {
                retire!(map);
            }
            other => {
                retire!(other);
            }
        }
        retire!(self.init);
        first.map_or(Ok(()), Err)
    }
}

pub(crate) struct ConfigFdCallOwnerFlight {
    init: Arc<super::InitArgs>,
    domain: VmIdentityDomain,
    set: bool,
    snapshot: Option<ConfigFdSnapshot>,
    detach: crate::resident_owner_transfer::Flight<
        Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    >,
    sources: Option<ConfigFdSources>,
    import: crate::resident_owner_transfer::Flight<Option<ConfigFdImport>>,
    map: Option<OwnedTerm>,
    lookup: Option<dreamvm_term::OwnedTermExactCompareWorkspace>,
    result: Option<OwnedTerm>,
    map_ready: bool,
    map_install: crate::resident_owner_transfer::Flight<
        Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
    >,
    system_limit: bool,
}
impl crate::resident_owner_transfer::Custody for ConfigFdCall {
    type Flight = ConfigFdCallOwnerFlight;
    type Forward = (
        crate::resident_owner_transfer::Forward<
            Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
        >,
        crate::resident_owner_transfer::Forward<Option<ConfigFdImport>>,
        crate::resident_owner_transfer::Forward<
            Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
        >,
    );
    type Inverse = (
        crate::resident_owner_transfer::Inverse<
            Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
        >,
        crate::resident_owner_transfer::Inverse<Option<ConfigFdImport>>,
        crate::resident_owner_transfer::Inverse<
            Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
        >,
    );
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (detach_forward, detach_inverse) = <Option<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.detach, scope, lease
        )?;
        let (import_forward, import_inverse) =
            <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::prepare(
                &self.import,
                scope,
                lease,
            )?;
        let (map_install_forward, map_install_inverse) = <Option<(
            Vec<OwnedTerm>,
            dreamvm_term::PreparedTermBuildPlan,
        )> as crate::resident_owner_transfer::Custody>::prepare(
            &self.map_install, scope, lease
        )?;
        Ok((
            (detach_forward, import_forward, map_install_forward),
            (detach_inverse, import_inverse, map_install_inverse),
        ))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let detach_storage = <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.detach, scope, lease)?;
        let import_storage =
            <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.import,
                scope,
                lease,
            )?;
        let map_install_storage = <Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.map_install, scope, lease)?;
        Ok((detach_storage, import_storage, map_install_storage))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::validate_restore(&source.detach, scope, lease)?;
        <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.import,
            scope,
            lease,
        )?;
        <Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::validate_restore(&source.map_install, scope, lease)?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (detach_storage, import_storage, map_install_storage) = storage;
        let ConfigFdCall {
            init,
            domain,
            set,
            snapshot,
            detach,
            sources,
            import,
            map,
            lookup,
            result,
            map_ready,
            map_install,
            system_limit,
        } = self;
        ConfigFdCallOwnerFlight { init, domain, set, snapshot, detach: <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::withdraw(detach, detach_storage), sources, import: <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::withdraw(import, import_storage), map, lookup, result, map_ready, map_install: <Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::withdraw(map_install, map_install_storage), system_limit }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (detach_storage, import_storage, map_install_storage) = storage;
        let ConfigFdCallOwnerFlight {
            init,
            domain,
            set,
            snapshot,
            detach,
            sources,
            import,
            map,
            lookup,
            result,
            map_ready,
            map_install,
            system_limit,
        } = source;
        ConfigFdCall { init, domain, set, snapshot, detach: <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::restore(detach, detach_storage), sources, import: <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::restore(import, import_storage), map, lookup, result, map_ready, map_install: <Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::restore(map_install, map_install_storage), system_limit }
    }
}

pub(crate) struct ConfigFdCallOwnerOwnerFlight(
    crate::resident_owner_transfer::Flight<Box<[ConfigFdCall; 1]>>,
);
impl crate::resident_owner_transfer::Custody for ConfigFdCallOwner {
    type Flight = ConfigFdCallOwnerOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<Box<[ConfigFdCall; 1]>>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<Box<[ConfigFdCall; 1]>>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (f0_forward, f0_inverse) =
            <Box<[ConfigFdCall; 1]> as crate::resident_owner_transfer::Custody>::prepare(
                &self.0, scope, lease,
            )?;
        Ok(((f0_forward,), (f0_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let f0_storage =
            <Box<[ConfigFdCall; 1]> as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.0, scope, lease,
            )?;
        Ok((f0_storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[ConfigFdCall; 1]> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.0, scope, lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (f0_storage,) = storage;
        let ConfigFdCallOwner(f0) = self;
        ConfigFdCallOwnerOwnerFlight(
            <Box<[ConfigFdCall; 1]> as crate::resident_owner_transfer::Custody>::withdraw(
                f0, f0_storage,
            ),
        )
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (f0_storage,) = storage;
        let ConfigFdCallOwnerOwnerFlight(f0) = source;
        ConfigFdCallOwner(
            <Box<[ConfigFdCall; 1]> as crate::resident_owner_transfer::Custody>::restore(
                f0, f0_storage,
            ),
        )
    }
}

pub(crate) struct ConfigFdCancellationOwnerFlight {
    init: Arc<super::InitArgs>,
    snapshot: Option<ConfigFdSnapshot>,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    sources: Option<ConfigFdSources>,
    import: crate::resident_owner_transfer::Flight<Option<ConfigFdImport>>,
    map: Option<OwnedTerm>,
    lookup: Option<dreamvm_term::OwnedTermExactCompareWorkspace>,
    result: Option<OwnedTerm>,
    map_install: crate::resident_owner_transfer::Flight<
        Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
    >,
}
impl crate::resident_owner_transfer::Custody for ConfigFdCancellation {
    type Flight = ConfigFdCancellationOwnerFlight;
    type Forward = (
        crate::resident_owner_transfer::Forward<Option<ConfigFdImport>>,
        crate::resident_owner_transfer::Forward<
            Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
        >,
    );
    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<ConfigFdImport>>,
        crate::resident_owner_transfer::Inverse<
            Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
        >,
    );
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (import_forward, import_inverse) =
            <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::prepare(
                &self.import,
                scope,
                lease,
            )?;
        let (map_install_forward, map_install_inverse) = <Option<(
            Vec<OwnedTerm>,
            dreamvm_term::PreparedTermBuildPlan,
        )> as crate::resident_owner_transfer::Custody>::prepare(
            &self.map_install, scope, lease
        )?;
        Ok((
            (import_forward, map_install_forward),
            (import_inverse, map_install_inverse),
        ))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let import_storage =
            <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.import,
                scope,
                lease,
            )?;
        let map_install_storage = <Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.map_install, scope, lease)?;
        Ok((import_storage, map_install_storage))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.import,
            scope,
            lease,
        )?;
        <Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::validate_restore(&source.map_install, scope, lease)?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (import_storage, map_install_storage) = storage;
        let ConfigFdCancellation {
            init,
            snapshot,
            detach,
            sources,
            import,
            map,
            lookup,
            result,
            map_install,
        } = self;
        ConfigFdCancellationOwnerFlight { init, snapshot, detach, sources, import: <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::withdraw(import, import_storage), map, lookup, result, map_install: <Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::withdraw(map_install, map_install_storage) }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (import_storage, map_install_storage) = storage;
        let ConfigFdCancellationOwnerFlight {
            init,
            snapshot,
            detach,
            sources,
            import,
            map,
            lookup,
            result,
            map_install,
        } = source;
        ConfigFdCancellation { init, snapshot, detach, sources, import: <Option<ConfigFdImport> as crate::resident_owner_transfer::Custody>::restore(import, import_storage), map, lookup, result, map_install: <Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::restore(map_install, map_install_storage) }
    }
}

pub(crate) enum ConfigFdImportOwnerFlight {
    Artifacts {
        next: usize,
        recipe: Option<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        session: Option<dreamvm_etf::SelectedEtfPlanSession>,
        values: Vec<OwnedTerm>,
    },
    Map {
        next: usize,
        session: crate::resident_owner_transfer::Flight<dreamvm_term::SelectedTermBuildSession>,
        values: Vec<OwnedTerm>,
    },
    PreparedMap {
        plan: crate::resident_owner_transfer::Flight<Option<dreamvm_term::PreparedTermBuildPlan>>,
        values: Vec<OwnedTerm>,
    },
}
pub(crate) enum ConfigFdImportOwnerForwardStorage {
    Artifacts {},
    Map {
        session: crate::resident_owner_transfer::Forward<dreamvm_term::SelectedTermBuildSession>,
    },
    PreparedMap {
        plan: crate::resident_owner_transfer::Forward<Option<dreamvm_term::PreparedTermBuildPlan>>,
    },
}
pub(crate) enum ConfigFdImportOwnerInverseStorage {
    Artifacts {},
    Map {
        session: crate::resident_owner_transfer::Inverse<dreamvm_term::SelectedTermBuildSession>,
    },
    PreparedMap {
        plan: crate::resident_owner_transfer::Inverse<Option<dreamvm_term::PreparedTermBuildPlan>>,
    },
}
impl crate::resident_owner_transfer::Custody for ConfigFdImport {
    type Flight = ConfigFdImportOwnerFlight;
    type Forward = ConfigFdImportOwnerForwardStorage;
    type Inverse = ConfigFdImportOwnerInverseStorage;
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ConfigFdImport::Artifacts { .. } => Ok((
                ConfigFdImportOwnerForwardStorage::Artifacts {},
                ConfigFdImportOwnerInverseStorage::Artifacts {},
            )),
            ConfigFdImport::Map { session, .. } => {
                let (session_forward, session_inverse) = <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare(session, scope, lease)?;
                Ok((
                    ConfigFdImportOwnerForwardStorage::Map {
                        session: session_forward,
                    },
                    ConfigFdImportOwnerInverseStorage::Map {
                        session: session_inverse,
                    },
                ))
            }
            ConfigFdImport::PreparedMap { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<dreamvm_term::PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ConfigFdImportOwnerForwardStorage::PreparedMap { plan: plan_forward },
                    ConfigFdImportOwnerInverseStorage::PreparedMap { plan: plan_inverse },
                ))
            }
        }
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ConfigFdImportOwnerFlight::Artifacts { .. } => {
                Ok(ConfigFdImportOwnerInverseStorage::Artifacts {})
            }
            ConfigFdImportOwnerFlight::Map { session, .. } => {
                let session_storage = <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare_restore(session, scope, lease)?;
                Ok(ConfigFdImportOwnerInverseStorage::Map {
                    session: session_storage,
                })
            }
            ConfigFdImportOwnerFlight::PreparedMap { plan, .. } => {
                let plan_storage = <Option<dreamvm_term::PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ConfigFdImportOwnerInverseStorage::PreparedMap { plan: plan_storage })
            }
        }
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ConfigFdImportOwnerFlight::Artifacts { .. } => Ok(()),
            ConfigFdImportOwnerFlight::Map { session, .. } => {
                <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::validate_restore(session, scope, lease)?;
                Ok(())
            }
            ConfigFdImportOwnerFlight::PreparedMap { plan, .. } => {
                <Option<dreamvm_term::PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
        }
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ConfigFdImport::Artifacts { next, recipe, session, values }, ConfigFdImportOwnerForwardStorage::Artifacts {  }) => {
                ConfigFdImportOwnerFlight::Artifacts { next, recipe, session, values }
            }
            (ConfigFdImport::Map { next, session, values }, ConfigFdImportOwnerForwardStorage::Map { session: session_storage }) => {
                ConfigFdImportOwnerFlight::Map { next, session: <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::withdraw(session, session_storage), values }
            }
            (ConfigFdImport::PreparedMap { plan, values }, ConfigFdImportOwnerForwardStorage::PreparedMap { plan: plan_storage }) => {
                ConfigFdImportOwnerFlight::PreparedMap { plan: <Option<dreamvm_term::PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage), values }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ConfigFdImportOwnerFlight::Artifacts { next, recipe, session, values }, ConfigFdImportOwnerInverseStorage::Artifacts {  }) => {
                ConfigFdImport::Artifacts { next, recipe, session, values }
            }
            (ConfigFdImportOwnerFlight::Map { next, session, values }, ConfigFdImportOwnerInverseStorage::Map { session: session_storage }) => {
                ConfigFdImport::Map { next, session: <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::restore(session, session_storage), values }
            }
            (ConfigFdImportOwnerFlight::PreparedMap { plan, values }, ConfigFdImportOwnerInverseStorage::PreparedMap { plan: plan_storage }) => {
                ConfigFdImport::PreparedMap { plan: <Option<dreamvm_term::PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage), values }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}
