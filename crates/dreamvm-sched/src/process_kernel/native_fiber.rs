//! Native fiber custody, parking and the BEAM-facing fiber settlements.

use crate::process_kernel::*;

pub(crate) struct NativeFiber {
    pub(crate) requests: Option<Box<[crate::process_kernel::FiberRequestGroup; 1]>>,
    pub(crate) future: FiberFuture,
    pub(crate) resume: Resume,
    pub(crate) park: NativeFiberPark,
    #[cfg(not(feature = "beam"))]
    pub(crate) completed_without_live_roots: bool,
    #[cfg(test)]
    pub(crate) terminal_drop_probe: Option<NativeFiberTerminalDropProbe>,
}

#[cfg(test)]
pub(crate) struct NativeFiberTerminalDropProbe;

#[cfg(test)]
pub(crate) struct NativeFiberTerminalDropObservation {
    home: std::thread::ThreadId,
    exited: Arc<AtomicBool>,
    observed: Arc<AtomicBool>,
    panic: Option<&'static str>,
}

#[cfg(test)]
pub(crate) struct PendingNativeActivationMismatchGuard;

#[cfg(test)]
impl Drop for PendingNativeActivationMismatchGuard {
    fn drop(&mut self) {
        FORCE_PENDING_NATIVE_ACTIVATION_MISMATCH.set(false);
    }
}

#[cfg(test)]
pub(crate) fn force_pending_native_activation_mismatch() -> PendingNativeActivationMismatchGuard {
    FORCE_PENDING_NATIVE_ACTIVATION_MISMATCH.set(true);
    PendingNativeActivationMismatchGuard
}

#[cfg(test)]
pub(crate) fn take_pending_native_activation_mismatch() -> bool {
    FORCE_PENDING_NATIVE_ACTIVATION_MISMATCH.replace(false)
}

#[cfg(test)]
impl Drop for NativeFiberTerminalDropProbe {
    fn drop(&mut self) {
        let observation = NATIVE_FIBER_TERMINAL_DROP.with(|slot| {
            slot.borrow_mut()
                .take()
                .expect("a terminal fiber drop probe retains its observation")
        });
        assert_eq!(
            std::thread::current().id(),
            observation.home,
            "a native fiber is destroyed only on its owner thread"
        );
        assert!(
            observation.exited.load(Ordering::Acquire),
            "the resident reaches Exited before its fiber is destroyed"
        );
        observation.observed.store(true, Ordering::Release);
        if let Some(label) = observation.panic {
            panic!("{label}");
        }
    }
}

#[cfg(test)]
impl NativeFiber {
    pub(crate) fn install_terminal_drop_probe(
        &mut self,
        exited: Arc<AtomicBool>,
        observed: Arc<AtomicBool>,
        panic: Option<&'static str>,
    ) {
        NATIVE_FIBER_TERMINAL_DROP.with(|slot| {
            assert!(
                slot.replace(Some(NativeFiberTerminalDropObservation {
                    home: std::thread::current().id(),
                    exited,
                    observed,
                    panic,
                }))
                .is_none(),
                "one owner thread arms at most one terminal fiber drop probe"
            );
        });
        assert!(
            self.terminal_drop_probe
                .replace(NativeFiberTerminalDropProbe)
                .is_none(),
            "one native fiber carries at most one terminal drop probe"
        );
    }
}

impl NativeFiber {
    #[cfg(not(feature = "beam"))]
    pub(crate) fn assert_selected_gc_field_contract(&self) {
        let Self {
            future,
            resume,
            park,
            requests,
            completed_without_live_roots,
            #[cfg(test)]
                terminal_drop_probe: _,
        } = self;
        let _: &FiberFuture = future;
        let _: &Resume = resume;
        let _: &Option<Box<[FiberRequestGroup; 1]>> = requests;
        let _: &bool = completed_without_live_roots;
        park.assert_gc_field_contract();
    }
}

impl NativeFiber {
    /// Compile-time tripwire for native-fiber execution storage.
    ///
    /// `resume` exposes its ordinary term slots, while the coroutine is opaque
    /// and therefore blocks taskless collection whenever this owner is
    /// resident. No zero-root authority is minted from this record.
    #[cfg(feature = "beam")]
    fn assert_gc_field_contract(&mut self) {
        let Self {
            future: _future,
            requests: _requests,
            resume,
            park: _park,
            #[cfg(test)]
                terminal_drop_probe: _terminal_drop_probe,
        } = self;

        let _: &mut dreamvm_fiber::Resume = resume;
        let _: fn(&NativeFiberPark) = NativeFiberPark::assert_gc_field_contract;
    }
}

pub(crate) struct NativeFiberEntry {
    pid: DreamPid,
    /// Directory generation the resident held when this fiber was installed.
    directory: dreamvm_process::DirectoryGeneration,
    /// Independent attachment generation, so a wire-equal PID replacement
    /// cannot be authorized by a delayed key.
    attachment: FiberAttachmentGeneration,
    pub(crate) fiber: NativeFiber,
}

impl NativeFiberEntry {
    #[cfg(feature = "beam")]
    fn assert_gc_field_contract(&mut self) {
        let Self {
            pid: _pid,
            directory: _directory,
            attachment: _attachment,
            fiber,
        } = self;
        fiber.assert_gc_field_contract();
    }
}

/// One capacity-complete fiber prepared before its resident is published.
///
/// The guard owns the payload while the admission is still fallible; dropping
/// it destroys the fiber under containment, so a rolled-back admission never
/// leaks a coroutine.
pub(crate) struct PreparedNativeFiber {
    pid: DreamPid,
    directory: dreamvm_process::DirectoryGeneration,
    key: FiberAttachmentKey,
    fiber: Option<NativeFiber>,
}

impl PreparedNativeFiber {
    pub(crate) const fn key(&self) -> FiberAttachmentKey {
        self.key
    }
}

impl Drop for PreparedNativeFiber {
    fn drop(&mut self) {
        if let Some(fiber) = self.fiber.take() {
            drop_native_fiber_contained(fiber);
        }
    }
}

/// One installed fiber that stays private until PID publication.
///
/// Drop takes the exact entry back out and destroys the payload, so the
/// rollback order is resident, then attachment, then `+P`.
pub(crate) struct CommittedNativeFiber<'store> {
    registry: Option<&'store mut NativeFiberRegistry>,
    pid: DreamPid,
    directory: dreamvm_process::DirectoryGeneration,
    key: FiberAttachmentKey,
}

impl CommittedNativeFiber<'_> {
    pub(crate) fn commit(mut self) -> FiberAttachmentKey {
        self.registry = None;
        self.key
    }
}

impl Drop for CommittedNativeFiber<'_> {
    fn drop(&mut self) {
        let Some(registry) = self.registry.take() else {
            return;
        };
        let fiber = registry
            .take_exact(&self.pid, self.directory, self.key)
            .expect("an armed private fiber remains installed");
        drop_native_fiber_contained(fiber);
    }
}

/// External execution payload prepared before one resident publication.
///
/// Publication installs this payload under an armed rollback guard before the
/// resident becomes visible. `None` is reserved for execution whose complete
/// payload is already owned by `ResidentBody`, such as a pending BEAM fiber.
pub(crate) enum PreparedResidentAttachment {
    #[cfg(feature = "beam")]
    None,
    PendingRustHost(PreparedHostAttachment),
    ActiveRustHost(PreparedActiveHostAttachment),
    NativeFiber(Box<PreparedNativeFiber>),
}

impl PreparedResidentAttachment {
    pub(crate) fn matches_execution(&self, execution: &ResidentExecution) -> bool {
        match (self, execution.view()) {
            (
                Self::PendingRustHost(prepared),
                crate::resident_store::ResidentExecutionView::PendingSpawn(
                    crate::resident_store::PendingPlan::RustHost { attachment, .. },
                ),
            ) => prepared.key() == *attachment,
            (
                Self::ActiveRustHost(prepared),
                crate::resident_store::ResidentExecutionView::Active(ActiveExecution::RustHost(
                    attachment,
                )),
            ) => prepared.key() == *attachment,
            (
                Self::NativeFiber(prepared),
                crate::resident_store::ResidentExecutionView::PendingSpawn(
                    crate::resident_store::PendingPlan::Fiber { attachment, .. },
                )
                | crate::resident_store::ResidentExecutionView::Active(ActiveExecution::Fiber(
                    attachment,
                )),
            ) => prepared.key() == *attachment,
            #[cfg(feature = "beam")]
            (
                Self::None,
                crate::resident_store::ResidentExecutionView::PendingSpawn(
                    crate::resident_store::PendingPlan::BeamFiber { .. },
                ),
            ) => true,
            _ => false,
        }
    }

    pub(crate) fn install<'kernel>(
        self,
        hosts: &'kernel mut HostAttachmentStore,
        #[cfg_attr(feature = "beam", allow(unused_variables))]
        fibers: &'kernel mut NativeFiberRegistry,
    ) -> CommittedResidentAttachment<'kernel> {
        match self {
            #[cfg(feature = "beam")]
            Self::None => CommittedResidentAttachment::None,
            Self::PendingRustHost(prepared) => CommittedResidentAttachment::PendingRustHost(
                hosts.install_private_pending(prepared),
            ),
            Self::ActiveRustHost(prepared) => {
                CommittedResidentAttachment::ActiveRustHost(hosts.install_private_active(prepared))
            }
            Self::NativeFiber(prepared) => {
                CommittedResidentAttachment::NativeFiber(fibers.install_private(*prepared))
            }
        }
    }
}

/// Armed external half of one private resident publication.
///
/// This guard is declared before the resident rollback guard. An unwind thus
/// removes the resident first, then this exact attachment, before the PID
/// publication returns its process-limit reservation.
pub(crate) enum CommittedResidentAttachment<'kernel> {
    #[cfg(feature = "beam")]
    None,
    PendingRustHost(CommittedPendingHostAttachment<'kernel>),
    ActiveRustHost(CommittedActiveHostAttachment<'kernel>),
    NativeFiber(CommittedNativeFiber<'kernel>),
}

impl CommittedResidentAttachment<'_> {
    pub(crate) fn commit(self) {
        match self {
            #[cfg(feature = "beam")]
            Self::None => {}
            Self::PendingRustHost(attachment) => {
                let _ = attachment.commit();
            }
            Self::ActiveRustHost(attachment) => {
                let _ = attachment.commit();
            }
            Self::NativeFiber(attachment) => {
                let _ = attachment.commit();
            }
        }
    }
}

/// Destroy one fiber payload without letting its destructor panic escape.
pub(crate) fn drop_native_fiber_contained(fiber: NativeFiber) {
    let already_panicking = std::thread::panicking();
    let dropped = drop_native_fiber_result(fiber);
    if !already_panicking && let Err(payload) = dropped {
        std::panic::resume_unwind(payload);
    }
}

pub(crate) fn drop_native_fiber_result(fiber: NativeFiber) -> std::thread::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(fiber)))
}

/// VM-scoped fiber registry keyed only after local provenance validation.
pub(crate) struct NativeFiberRegistry {
    identity_domain: dreamvm_term::VmIdentityDomain,
    entries: HashMap<(u32, u32), NativeFiberEntry>,
    next_attachment: FiberAttachmentGeneration,
}

impl NativeFiberRegistry {
    /// Compile-time tripwire for the registry owner shape.
    #[cfg(feature = "beam")]
    pub(crate) fn assert_gc_field_contract(&mut self) {
        let Self {
            identity_domain: _identity_domain,
            entries: _entries,
            next_attachment: _next_attachment,
        } = self;
        let _: fn(&mut NativeFiberEntry) = NativeFiberEntry::assert_gc_field_contract;
    }
}

impl NativeFiberRegistry {
    pub(crate) fn new(identity_domain: dreamvm_term::VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            entries: HashMap::new(),
            next_attachment: FiberAttachmentGeneration::INITIAL,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn key(&self, pid: &DreamPid) -> Option<(u32, u32)> {
        pid.local_parts(&self.identity_domain)
    }

    /// Allocate the next independent attachment generation, or answer `None`
    /// once the counter is exhausted. An exhausted counter does not advance.
    fn try_allocate_attachment(&mut self) -> Option<FiberAttachmentGeneration> {
        let attachment = self.next_attachment;
        self.next_attachment = attachment.checked_next()?;
        Some(attachment)
    }

    /// Install a direct test fixture while retaining attachment generations.
    #[cfg(test)]
    pub(crate) fn insert(
        &mut self,
        pid: DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        fiber: NativeFiber,
    ) -> Option<NativeFiber> {
        let resident = self
            .key(&pid)
            .expect("a native fiber belongs to this process kernel's VM");
        let attachment = self
            .try_allocate_attachment()
            .expect("one VM cannot exhaust 2^64 fiber attachments");
        self.entries
            .insert(
                resident,
                NativeFiberEntry {
                    pid,
                    directory,
                    attachment,
                    fiber,
                },
            )
            .map(|entry| entry.fiber)
    }

    /// The exact key naming the fiber currently installed for `pid`.
    #[cfg(test)]
    pub(crate) fn exact_key(&self, pid: &DreamPid) -> Option<FiberAttachmentKey> {
        let entry = self.entries.get(&self.key(pid)?)?;
        FiberAttachmentKey::validated(
            &self.identity_domain,
            pid,
            entry.directory,
            entry.attachment,
        )
    }

    /// Whether `key` still names the fiber installed for the current resident.
    ///
    /// `directory` comes from the live resident lease rather than from `key`,
    /// so this joins all three authorities instead of merely proving that the
    /// registry entry agrees with a stale attachment token.
    pub(crate) fn exact_terminal_matches(
        &self,
        pid: &DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        key: FiberAttachmentKey,
    ) -> bool {
        key.matches(&self.identity_domain, pid, directory)
            && self.key(pid).is_some_and(|resident| {
                self.entries.get(&resident).is_some_and(|entry| {
                    entry.pid == *pid
                        && entry.directory == directory
                        && entry.attachment == key.attachment_generation()
                })
            })
    }

    /// Whether any fiber phase remains installed for this exact full PID.
    pub(crate) fn has_terminal_entry(&self, pid: &DreamPid) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        self.key(pid).is_some_and(|resident| {
            self.entries
                .get(&resident)
                .is_some_and(|entry| entry.pid == *pid)
        })
    }

    /// Reserve capacity and one attachment generation for a fiber that is not
    /// installed yet.
    pub(crate) fn prepare(
        &mut self,
        pid: DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        fiber: NativeFiber,
    ) -> Result<PreparedNativeFiber, crate::resident_store::ResidentSeatError> {
        use crate::resident_store::ResidentSeatError;
        let resident = self.key(&pid).ok_or(ResidentSeatError::ForeignPid)?;
        if self.entries.contains_key(&resident) {
            return Err(ResidentSeatError::Duplicate);
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| ResidentSeatError::Allocation)?;
        let attachment = self
            .try_allocate_attachment()
            .ok_or(ResidentSeatError::AttachmentGenerationExhausted)?;
        let key = FiberAttachmentKey::validated(&self.identity_domain, &pid, directory, attachment)
            .ok_or(ResidentSeatError::ProcessIdentity)?;
        Ok(PreparedNativeFiber {
            pid,
            directory,
            key,
            fiber: Some(fiber),
        })
    }

    /// Install a prepared fiber behind an armed private rollback guard.
    pub(crate) fn install_private(
        &mut self,
        mut prepared: PreparedNativeFiber,
    ) -> CommittedNativeFiber<'_> {
        let resident = self
            .key(&prepared.pid)
            .expect("a prepared native fiber belongs to this VM");
        assert!(
            !self.entries.contains_key(&resident),
            "a prepared native fiber cannot replace a live attachment"
        );
        self.entries.insert(
            resident,
            NativeFiberEntry {
                pid: prepared.pid.clone(),
                directory: prepared.directory,
                attachment: prepared.key.attachment_generation(),
                fiber: prepared
                    .fiber
                    .take()
                    .expect("one prepared native fiber owns its payload"),
            },
        );
        CommittedNativeFiber {
            registry: Some(self),
            pid: prepared.pid.clone(),
            directory: prepared.directory,
            key: prepared.key,
        }
    }

    /// Detach the fiber payload named exactly by `key`.
    ///
    /// The composite resident close calls this after its directory close
    /// claim. A stale directory or attachment generation answers `None`
    /// rather than surrendering a live successor's payload.
    #[allow(dead_code)]
    pub(crate) fn take_exact(
        &mut self,
        pid: &DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        key: FiberAttachmentKey,
    ) -> Option<NativeFiber> {
        if !self.exact_terminal_matches(pid, directory, key) {
            return None;
        }
        let resident = self.key(pid)?;
        self.entries.remove(&resident).map(|entry| entry.fiber)
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn get(&self, pid: &DreamPid) -> Option<&NativeFiber> {
        self.entries.get(&self.key(pid)?).map(|entry| &entry.fiber)
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn get_mut(&mut self, pid: &DreamPid) -> Option<&mut NativeFiber> {
        let key = self.key(pid)?;
        self.entries.get_mut(&key).map(|entry| &mut entry.fiber)
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &DreamPid> {
        self.entries.values().map(|entry| &entry.pid)
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn next_wake_delay(
        &self,
        now_ms: u64,
        now: std::time::Instant,
    ) -> Option<std::time::Duration> {
        self.entries
            .values()
            .filter_map(|entry| {
                let fiber = &entry.fiber;
                let request = fiber
                    .requests
                    .as_ref()
                    .and_then(|group| group[0].deadline())
                    .map(|deadline| deadline.saturating_duration_since(now));
                let park = match &fiber.park {
                    NativeFiberPark::Sleep(deadline)
                    | NativeFiberPark::RecvAny(Some(deadline))
                    | NativeFiberPark::RecvRefs {
                        deadline: Some(deadline),
                        ..
                    } => Some(std::time::Duration::from_millis(
                        deadline.saturating_sub(now_ms),
                    )),
                    _ => None,
                };
                request.into_iter().chain(park).min()
            })
            .min()
    }

    pub(crate) fn contains(&self, pid: &DreamPid) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        self.key(pid)
            .is_some_and(|key| self.entries.contains_key(&key))
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn exact_selected_root_authority(
        &self,
        pid: &DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
    ) -> Option<&NativeFiberEntry> {
        let entry = self.entries.get(&self.key(pid)?)?;
        (entry.pid == *pid && entry.directory == directory).then_some(entry)
    }
}

/// Exact external payload detached only after `CloseTransaction` exists.
///
/// The native fiber stays inline deliberately: allocating a box after the
/// one-way directory claim would add a fallible terminal step.
#[allow(clippy::large_enum_variant)]
pub(crate) enum DetachedTerminalAttachment {
    None,
    RustHost(DetachedHostAttachment),
    Fiber(NativeFiber),
}

impl DetachedTerminalAttachment {
    pub(crate) fn drop_contained(self) -> std::thread::Result<()> {
        match self {
            Self::None => Ok(()),
            Self::RustHost(host) => host.drop_contained(),
            Self::Fiber(fiber) => drop_native_fiber_result(fiber),
        }
    }
}

pub(crate) enum NativeFiberPark {
    Ready,
    #[cfg(not(feature = "beam"))]
    Requests,
    #[cfg(not(feature = "beam"))]
    StartupWaiting,
    #[cfg(not(feature = "beam"))]
    StartupReleased,
    #[cfg(not(feature = "beam"))]
    Sleep(u64),
    #[cfg(not(feature = "beam"))]
    RecvAny(Option<u64>),

    #[cfg(not(feature = "beam"))]
    RecvRefs {
        refs: Vec<DreamRef>,
        deadline: Option<u64>,
    },
    #[cfg(not(feature = "beam"))]
    Send(PendingNativeFiberSend),
    #[cfg(not(feature = "beam"))]
    Exit(PendingNativeFiberExit),
    #[cfg(not(feature = "beam"))]
    SelfExitAwaitSignal,
    #[cfg(not(feature = "beam"))]
    RelationshipAck {
        effect: NativeFiberRelationshipEffect,
        receiver: tokio::sync::oneshot::Receiver<Result<ProcessEffectOutcome, ProcessEffectError>>,
    },
    #[cfg(not(feature = "beam"))]
    TimerArm(crate::selected_timer_arm::PendingResidentFiberTimerArm),
}

#[cfg(not(feature = "beam"))]
pub(crate) struct PendingNativeFiberSend {
    dest: dreamvm_messaging::Dest,
    source: Option<PendingNativeFiberSendSource>,
}

#[cfg(not(feature = "beam"))]
pub(crate) struct PendingNativeFiberExit {
    target: DreamPid,
    source: Option<PendingNativeFiberSendSource>,
}

#[cfg(not(feature = "beam"))]
impl Drop for PendingNativeFiberExit {
    fn drop(&mut self) {
        if let Some(incident) = retire_selected_send_values(self.source.take()) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

#[cfg(not(feature = "beam"))]
impl Drop for PendingNativeFiberSend {
    fn drop(&mut self) {
        if let Some(incident) = retire_selected_send_values(self.source.take()) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

#[cfg(not(feature = "beam"))]
pub(crate) enum PendingNativeFiberSendSource {
    Recipe(dreamvm_nif::EncodeRecipe),
    Build {
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    },
    Owned(OwnedTerm),
}

#[cfg(not(feature = "beam"))]
pub(crate) enum NativeFiberRelationshipEffect {
    Link,
    Unlink,
    Monitor,
    Demonitor,
}

#[cfg(not(feature = "beam"))]
#[allow(
    clippy::large_enum_variant,
    reason = "a polled fiber returns its exact pending desire without allocating after coroutine effects"
)]
pub(crate) enum NativeFiberPoll {
    Deferred,
    Pending(Desire),
    Closed,
}

#[cfg(not(feature = "beam"))]
enum NativeFiberSlotOutcome {
    Continue { resume: Resume, cost: u32 },
    Yielded,
}

/// The fiber recipe gets one destination attempt. Its result becomes an exit
/// reason only after the complete native process inventory admits the build.
#[cfg(not(feature = "beam"))]
pub(crate) struct NativeFiberExitResumeDestination<F> {
    pub(crate) install: Option<F>,
    pub(crate) reason: Option<ExitReason>,
    pub(crate) literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
    pub(crate) retirement_incident: bool,
}

#[cfg(not(feature = "beam"))]
#[allow(
    clippy::too_many_arguments,
    reason = "the exact process, heap and independent retained root proofs accompany the once-only exit recipe"
)]
pub(crate) fn build_native_selected_process_exit_reason<'roots, 'owner>(
    process: &'roots mut dreamvm_process::Process,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    atom_table: &AtomTable,
    state: ProcessStateRootAuthorities,
    store: NativeSelectedResidentStoreRootAuthority<'roots>,
    holder: NativeSelectedHolderRootAuthority<'owner>,
    class: Option<dreamvm_error::Class>,
    owned: Vec<OwnedTerm>,
    plan: PreparedTermBuildPlan,
) -> Result<
    (
        ExitReason,
        dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        bool,
    ),
    dreamvm_error::ResumeFailure,
> {
    use dreamvm_error::{ResumeFailure, ResumeFailureKind};
    use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

    if class.is_some_and(|class| class != dreamvm_error::Class::Exit) {
        let incident = retire_selected_send_values((owned, plan)).is_some();
        return Err(ResumeFailure::new(ResumeFailureKind::Build, incident));
    }
    let mut retained_zero_roots = None;
    let commit = if owned.is_empty() {
        let root_map = dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
            process.execution_root_counts().total(),
            Box::new([]),
        )
        .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
        let prepared = heap_scope.prepare_term_build(
            term_lease,
            plan,
            root_map,
            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            |admission| {
                let (mut roots, zero, refresh) = admit_native_selected_process_roots(
                    process,
                    state,
                    store,
                    holder,
                    admission,
                    NativeSelectedRootOrder::ProcessVisit,
                )
                .map_err(|_| ())?;
                roots.retain_post_rewrite(refresh);
                retained_zero_roots = Some(zero);
                Ok::<_, ()>(roots)
            },
        );
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(PreparationFailure::Inventory(_)) => {
                return Err(ResumeFailure::new(ResumeFailureKind::RootInventory, false));
            }
            Err(
                PreparationFailure::TermDomain(_)
                | PreparationFailure::Plan(_)
                | PreparationFailure::Pins(_)
                | PreparationFailure::RootScratchAllocationFailure
                | PreparationFailure::EncodeFenced,
            ) => {
                return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
            }
        };
        prepared
            .build()
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?
    } else {
        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let prepared = heap_scope.prepare_guarded_owned_term_term_build(
            term_lease,
            &mut owned,
            &mut plan,
            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            |admission| {
                let (mut roots, zero, refresh) = admit_native_selected_process_roots(
                    process,
                    state,
                    store,
                    holder,
                    admission,
                    NativeSelectedRootOrder::ProcessVisit,
                )
                .map_err(|_| ())?;
                roots.retain_post_rewrite(refresh);
                retained_zero_roots = Some(zero);
                Ok::<_, ()>(roots)
            },
        );
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(failure) => {
                let kind = match failure {
                    dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(_) => {
                        ResumeFailureKind::RootInventory
                    }
                    _ => ResumeFailureKind::Build,
                };
                let incident = retire_selected_send_values((owned, plan)).is_some();
                return Err(ResumeFailure::new(kind, incident));
            }
        };
        match prepared.install_recoverable() {
            Ok(commit) => commit,
            Err(failure) => {
                let incident = retire_selected_send_values(failure).is_some();
                return Err(ResumeFailure::new(ResumeFailureKind::Install, incident));
            }
        }
    };
    let retained_zero_roots =
        retained_zero_roots.expect("a native exit build admits the complete process inventory");
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    let (reason, literal_area_admissions) = if class == Some(dreamvm_error::Class::Exit) {
        ExitReason::from_selected_process_build(heap_scope, built)
    } else {
        let mut built = built;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        drop(built);
        drop(literal_area_admissions);
        (
            ExitReason::Normal,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
        )
    };
    retained_zero_roots.retain();
    Ok((reason, literal_area_admissions, retirement_incident))
}

impl NativeFiberPark {
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Ready => {}
            #[cfg(not(feature = "beam"))]
            Self::Requests => {}
            #[cfg(not(feature = "beam"))]
            Self::StartupWaiting | Self::StartupReleased => {}

            #[cfg(not(feature = "beam"))]
            Self::RecvRefs { refs, deadline } => {
                let _: &Vec<DreamRef> = refs;
                let _: &Option<u64> = deadline;
            }
            #[cfg(not(feature = "beam"))]
            Self::Send(pending) => {
                let _: &dreamvm_messaging::Dest = &pending.dest;
                let _: &Option<PendingNativeFiberSendSource> = &pending.source;
            }
            #[cfg(not(feature = "beam"))]
            Self::Exit(pending) => {
                let _: &DreamPid = &pending.target;
                let _: &Option<PendingNativeFiberSendSource> = &pending.source;
            }
            #[cfg(not(feature = "beam"))]
            Self::SelfExitAwaitSignal => {}
            #[cfg(not(feature = "beam"))]
            Self::RelationshipAck { effect, receiver } => {
                let _: &NativeFiberRelationshipEffect = effect;
                let _: &tokio::sync::oneshot::Receiver<
                    Result<ProcessEffectOutcome, ProcessEffectError>,
                > = receiver;
            }
            #[cfg(not(feature = "beam"))]
            Self::TimerArm(pending) => {
                let _: &crate::selected_timer_arm::PendingResidentFiberTimerArm = pending;
            }
            #[cfg(not(feature = "beam"))]
            Self::Sleep(_) | Self::RecvAny(_) => {}
        }
    }
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Build at most one selected native-fiber Eval argument.
    ///
    /// The live fiber remains the sole process-heap owner for recipe builds.
    /// A completed pass exports canonical owners only. The private Eval child
    /// is admitted later, after this running scope and its RunLease have ended.
    pub(crate) fn prepare_running_selected_fiber_eval(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: crate::task::PendingResidentFiberEval,
    ) -> RunningResidentFiberEvalSettlement {
        use crate::task::{
            PendingNativeResidentSendSource, PendingResidentFiberEval, PreparedResidentFiberEval,
        };

        let (module, function, deadline_ms, mut remaining, current, mut arguments) =
            pending.into_parts();
        let current =
            current.or_else(|| remaining.pop().map(PendingNativeResidentSendSource::Encode));
        let Some(current) = current else {
            return RunningResidentFiberEvalSettlement::Ready(PreparedResidentFiberEval {
                module,
                function,
                deadline_ms,
                arguments,
            });
        };

        match self.build_running_native_send_source(task, heap_scope, current) {
            RunningNativeEncodeBuild::Ready {
                source,
                retirement_incident: false,
            } => {
                debug_assert!(arguments.len() < arguments.capacity());
                arguments.push(source);
                if remaining.is_empty() {
                    RunningResidentFiberEvalSettlement::Ready(PreparedResidentFiberEval {
                        module,
                        function,
                        deadline_ms,
                        arguments,
                    })
                } else {
                    RunningResidentFiberEvalSettlement::Retry(PendingResidentFiberEval::from_parts(
                        module,
                        function,
                        deadline_ms,
                        remaining,
                        None,
                        arguments,
                    ))
                }
            }
            RunningNativeEncodeBuild::Ready {
                source,
                retirement_incident: true,
            } => {
                Self::retain_failed_native_build(
                    task,
                    Some(PendingNativeResidentSendSource::Owned(source)),
                    crate::task::PendingNativeBuildPurpose::Eval {
                        module,
                        function,
                        deadline_ms,
                        remaining,
                        arguments,
                    },
                );
                RunningResidentFiberEvalSettlement::Fatal
            }
            RunningNativeEncodeBuild::Retry(current) => {
                RunningResidentFiberEvalSettlement::Retry(PendingResidentFiberEval::from_parts(
                    module,
                    function,
                    deadline_ms,
                    remaining,
                    Some(current),
                    arguments,
                ))
            }
            RunningNativeEncodeBuild::Fatal(source) => {
                Self::retain_failed_native_build(
                    task,
                    source,
                    crate::task::PendingNativeBuildPurpose::Eval {
                        module,
                        function,
                        deadline_ms,
                        remaining,
                        arguments,
                    },
                );
                RunningResidentFiberEvalSettlement::Fatal
            }
        }
    }

    /// Build at most one selected native-fiber resolver source.
    ///
    /// The resolver name is completed before the retained send or call payload.
    /// Both builds run under the source fiber's complete root inventory. Only
    /// canonical owners may cross the later postlease child-admission gate.
    pub(crate) fn prepare_running_selected_fiber_resolver(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: crate::task::PendingResidentFiberResolver,
    ) -> RunningResidentFiberResolverSettlement {
        use crate::task::{PendingResidentFiberResolver, PreparedResidentFiberResolver};
        let (module, name) = pending.into_parts();
        match self.build_running_native_send_source(task, heap_scope, name) {
            RunningNativeEncodeBuild::Ready {
                source,
                retirement_incident: false,
            } => RunningResidentFiberResolverSettlement::Ready(PreparedResidentFiberResolver {
                module,
                name: source,
            }),
            RunningNativeEncodeBuild::Ready {
                source,
                retirement_incident: true,
            } => {
                Self::retain_failed_native_build(
                    task,
                    Some(crate::task::PendingNativeResidentSendSource::Owned(source)),
                    crate::task::PendingNativeBuildPurpose::ResolverName { module },
                );
                RunningResidentFiberResolverSettlement::Fatal
            }
            RunningNativeEncodeBuild::Retry(name) => RunningResidentFiberResolverSettlement::Retry(
                PendingResidentFiberResolver::from_parts(module, name),
            ),
            RunningNativeEncodeBuild::Fatal(source) => {
                Self::retain_failed_native_build(
                    task,
                    source,
                    crate::task::PendingNativeBuildPurpose::ResolverName { module },
                );
                RunningResidentFiberResolverSettlement::Fatal
            }
        }
    }

    /// Commit one scalar selected fiber relationship transaction.
    ///
    /// Every fallible route, endpoint, and outbox reservation precedes the
    /// first relationship mutation. Cross-home signals use one stable route;
    /// remote operations reserve their exact FIFO seat. A retry therefore
    /// returns the unchanged pid/ref request, while Ready is safe to expose on
    /// the fiber's later poll.
    pub(crate) fn settle_running_selected_fiber_relationship(
        &mut self,
        pending: crate::task::PendingResidentFiberRelationship,
    ) -> RunningResidentFiberRelationshipSettlement {
        use crate::task::PendingResidentFiberRelationship as Pending;
        use dreamvm_process::{
            DistMonitorTarget, FiberDeliver, OutgoingMonitorTarget, PendingDistDemonitor,
            PendingDistLink, PendingDistMonitor, PendingDistUnlink,
        };

        if !self.process().flags.is_fiber {
            return RunningResidentFiberRelationshipSettlement::Fatal;
        }
        let observer = self.process().pid.clone();
        match pending {
            Pending::Link { target } => {
                let target_is_local = target.local_parts(self.identity_domain()).is_some();
                if !target_is_local {
                    if !self.context.state.has_distribution_identity() {
                        return RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectRemoteUnsupported,
                        );
                    }
                    let target_node =
                        match erly_symbols::NodeName::parse(target.node_atom().as_str()) {
                            Ok(target_node) => target_node,
                            Err(_) => {
                                return RunningResidentFiberRelationshipSettlement::Ready(
                                    FiberDeliver::EffectRemoteUnsupported,
                                );
                            }
                        };
                    if self.process().selected_process_link_state(&target).0 {
                        return RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectDone,
                        );
                    }
                    let admission =
                        match self
                            .context
                            .state
                            .prepare_selected_dist_link(PendingDistLink {
                                target_node,
                                local: observer.clone(),
                                remote: target.clone(),
                            }) {
                            Ok(admission) => admission,
                            Err(_) => {
                                return RunningResidentFiberRelationshipSettlement::Retry(
                                    Pending::Link { target },
                                );
                            }
                        };
                    if self
                        .process_mut()
                        .try_reserve_selected_process_link()
                        .is_err()
                    {
                        drop(admission);
                        return RunningResidentFiberRelationshipSettlement::Retry(Pending::Link {
                            target,
                        });
                    }
                    self.process_mut()
                        .commit_selected_process_link(target.clone());
                    self.context.state.commit_selected_dist_link(admission);
                    return RunningResidentFiberRelationshipSettlement::Ready(
                        FiberDeliver::EffectDone,
                    );
                }

                if observer == target || self.process().selected_process_link_state(&target).0 {
                    return RunningResidentFiberRelationshipSettlement::Ready(
                        FiberDeliver::EffectDone,
                    );
                }
                if dreamvm_process::ResidentOwner::home_is_local(&self.context, &target) {
                    if self
                        .process_mut()
                        .try_reserve_selected_process_link()
                        .is_err()
                    {
                        return RunningResidentFiberRelationshipSettlement::Retry(Pending::Link {
                            target,
                        });
                    }
                    let target_reservation = self.context.write_process(&target, |process| {
                        process.map(|process| process.try_reserve_selected_process_link())
                    });
                    return match target_reservation {
                        Some(Err(_)) => {
                            RunningResidentFiberRelationshipSettlement::Retry(Pending::Link {
                                target,
                            })
                        }
                        Some(Ok(())) => {
                            if ResidentCallbackContext::link(&mut self.context, &observer, &target)
                            {
                                RunningResidentFiberRelationshipSettlement::Ready(
                                    FiberDeliver::EffectDone,
                                )
                            } else {
                                RunningResidentFiberRelationshipSettlement::Ready(
                                    FiberDeliver::EffectNoProcess,
                                )
                            }
                        }
                        None => RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectNoProcess,
                        ),
                    };
                }

                let route = match self.context.state.prepare_resident_delivery_route(&target) {
                    Ok(Some(route)) => route,
                    Ok(None) => {
                        return RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectNoProcess,
                        );
                    }
                    Err(()) => {
                        return RunningResidentFiberRelationshipSettlement::Retry(Pending::Link {
                            target,
                        });
                    }
                };
                let delivery = match route.prepare_dist_link(observer.clone()) {
                    Ok(delivery) => delivery,
                    Err(_) => {
                        return RunningResidentFiberRelationshipSettlement::Retry(Pending::Link {
                            target,
                        });
                    }
                };
                if self
                    .process_mut()
                    .try_reserve_selected_process_link()
                    .is_err()
                {
                    drop(delivery);
                    return RunningResidentFiberRelationshipSettlement::Retry(Pending::Link {
                        target,
                    });
                }
                self.process_mut()
                    .commit_selected_process_link(target.clone());
                match dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut self.context,
                    delivery,
                ) {
                    Ok(true) => {
                        RunningResidentFiberRelationshipSettlement::Ready(FiberDeliver::EffectDone)
                    }
                    Ok(false) => {
                        self.process_mut().take_selected_process_link(&target);
                        RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectNoProcess,
                        )
                    }
                    Err(incident) => {
                        crate::host_attachment::retire_panic_contained(incident);
                        RunningResidentFiberRelationshipSettlement::Fatal
                    }
                }
            }
            Pending::Unlink { target, id } => {
                let target_is_local = target.local_parts(self.identity_domain()).is_some();
                if !target_is_local {
                    if !self.context.state.has_distribution_identity() {
                        return RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectRemoteUnsupported,
                        );
                    }
                    let target_node =
                        match erly_symbols::NodeName::parse(target.node_atom().as_str()) {
                            Ok(target_node) => target_node,
                            Err(_) => {
                                return RunningResidentFiberRelationshipSettlement::Ready(
                                    FiberDeliver::EffectRemoteUnsupported,
                                );
                            }
                        };
                    let (linked, unlinking) = self.process().selected_process_link_state(&target);
                    if !linked || unlinking {
                        return RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectDone,
                        );
                    }
                    let id = id.unwrap_or_else(|| self.process().next_unlink_id());
                    let admission =
                        match self
                            .context
                            .state
                            .prepare_selected_dist_unlink(PendingDistUnlink {
                                target_node,
                                id,
                                local: observer.clone(),
                                remote: target.clone(),
                            }) {
                            Ok(admission) => admission,
                            Err(_) => {
                                return RunningResidentFiberRelationshipSettlement::Retry(
                                    Pending::Unlink {
                                        target,
                                        id: Some(id),
                                    },
                                );
                            }
                        };
                    if self
                        .process_mut()
                        .try_reserve_selected_process_unlink()
                        .is_err()
                    {
                        drop(admission);
                        return RunningResidentFiberRelationshipSettlement::Retry(
                            Pending::Unlink {
                                target,
                                id: Some(id),
                            },
                        );
                    }
                    self.process_mut()
                        .commit_selected_process_unlink(target, id);
                    self.context.state.commit_selected_dist_unlink(admission);
                    return RunningResidentFiberRelationshipSettlement::Ready(
                        FiberDeliver::EffectDone,
                    );
                }

                let (linked, unlinking) = self.process().selected_process_link_state(&target);
                if !linked || unlinking {
                    return RunningResidentFiberRelationshipSettlement::Ready(
                        FiberDeliver::EffectDone,
                    );
                }
                if dreamvm_process::ResidentOwner::home_is_local(&self.context, &target) {
                    let unlinked =
                        ResidentCallbackContext::unlink(&mut self.context, &observer, &target);
                    return if unlinked {
                        RunningResidentFiberRelationshipSettlement::Ready(FiberDeliver::EffectDone)
                    } else {
                        RunningResidentFiberRelationshipSettlement::Fatal
                    };
                }

                let id = id.unwrap_or_else(|| self.process().next_unlink_id());
                let route = match self.context.state.prepare_resident_delivery_route(&target) {
                    Ok(Some(route)) => route,
                    Ok(None) => {
                        self.process_mut().take_selected_process_link(&target);
                        return RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectDone,
                        );
                    }
                    Err(()) => {
                        return RunningResidentFiberRelationshipSettlement::Retry(
                            Pending::Unlink {
                                target,
                                id: Some(id),
                            },
                        );
                    }
                };
                let delivery = match route.prepare_dist_unlink(observer.clone(), id) {
                    Ok(delivery) => delivery,
                    Err(_) => {
                        return RunningResidentFiberRelationshipSettlement::Retry(
                            Pending::Unlink {
                                target,
                                id: Some(id),
                            },
                        );
                    }
                };
                if self
                    .process_mut()
                    .try_reserve_selected_process_unlink()
                    .is_err()
                {
                    drop(delivery);
                    return RunningResidentFiberRelationshipSettlement::Retry(Pending::Unlink {
                        target,
                        id: Some(id),
                    });
                }
                self.process_mut()
                    .commit_selected_process_unlink(target.clone(), id);
                match dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut self.context,
                    delivery,
                ) {
                    Ok(true) => {
                        RunningResidentFiberRelationshipSettlement::Ready(FiberDeliver::EffectDone)
                    }
                    Ok(false) => {
                        self.process_mut().take_selected_process_link(&target);
                        RunningResidentFiberRelationshipSettlement::Ready(FiberDeliver::EffectDone)
                    }
                    Err(incident) => {
                        crate::host_attachment::retire_panic_contained(incident);
                        RunningResidentFiberRelationshipSettlement::Fatal
                    }
                }
            }
            Pending::Monitor { target, reference } => {
                if reference.local_parts(self.identity_domain()).is_none() {
                    return RunningResidentFiberRelationshipSettlement::Fatal;
                }
                if target.local_parts(self.identity_domain()).is_none() {
                    if !self.context.state.has_distribution_identity()
                        || erly_symbols::NodeName::parse(target.node_atom().as_str()).is_err()
                    {
                        return RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::EffectRemoteUnsupported,
                        );
                    }
                    let admission =
                        match self
                            .context
                            .state
                            .prepare_selected_dist_monitor(PendingDistMonitor {
                                connection_epoch: None,
                                watcher: observer.clone(),
                                target: DistMonitorTarget::Pid(target.clone()),
                                ref_: reference.clone(),
                            }) {
                            Ok(admission) => admission,
                            Err(_) => {
                                return RunningResidentFiberRelationshipSettlement::Retry(
                                    Pending::Monitor { target, reference },
                                );
                            }
                        };
                    if self
                        .process_mut()
                        .try_reserve_selected_process_monitor_origin()
                        .is_err()
                    {
                        drop(admission);
                        return RunningResidentFiberRelationshipSettlement::Retry(
                            Pending::Monitor { target, reference },
                        );
                    }
                    self.process_mut()
                        .commit_selected_process_monitor_origin(reference, target);
                    self.context.state.commit_selected_dist_monitor(admission);
                    return RunningResidentFiberRelationshipSettlement::Ready(
                        FiberDeliver::EffectDone,
                    );
                }

                let noproc = match self
                    .prepare_running_selected_fiber_monitor_noproc(&observer, &reference, &target)
                {
                    Ok(noproc) => noproc,
                    Err(SelectedFiberRelationshipPreparationFailure::Retry) => {
                        return RunningResidentFiberRelationshipSettlement::Retry(
                            Pending::Monitor { target, reference },
                        );
                    }
                    Err(SelectedFiberRelationshipPreparationFailure::Fatal) => {
                        return RunningResidentFiberRelationshipSettlement::Fatal;
                    }
                };
                if self
                    .process_mut()
                    .try_reserve_selected_process_monitor_origin()
                    .is_err()
                {
                    return self.retry_selected_fiber_relationship_after_retirement(
                        Pending::Monitor { target, reference },
                        noproc,
                    );
                }
                let target_reservation = self.context.write_process(&target, |process| {
                    process
                        .map(|process| process.try_reserve_selected_process_monitor_target(false))
                });
                match target_reservation {
                    Some(Err(_)) => self.retry_selected_fiber_relationship_after_retirement(
                        Pending::Monitor { target, reference },
                        noproc,
                    ),
                    Some(Ok(())) => {
                        let established = ResidentCallbackContext::monitor(
                            &mut self.context,
                            &observer,
                            &target,
                            reference,
                            None,
                        )
                        .is_some();
                        if established {
                            self.finish_selected_fiber_relationship_after_retirement(
                                FiberDeliver::EffectDone,
                                noproc,
                            )
                        } else {
                            self.commit_running_selected_fiber_monitor_noproc(noproc)
                        }
                    }
                    None => {
                        let route =
                            match self.context.state.prepare_resident_delivery_route(&target) {
                                Ok(Some(route)) => route,
                                Ok(None) => {
                                    return self
                                        .commit_running_selected_fiber_monitor_noproc(noproc);
                                }
                                Err(()) => {
                                    return self
                                        .retry_selected_fiber_relationship_after_retirement(
                                            Pending::Monitor { target, reference },
                                            noproc,
                                        );
                                }
                            };
                        let monitor = match route
                            .prepare_process_monitor(reference.clone(), observer.clone())
                        {
                            Ok(monitor) => monitor,
                            Err(()) => {
                                return self.retry_selected_fiber_relationship_after_retirement(
                                    Pending::Monitor { target, reference },
                                    noproc,
                                );
                            }
                        };
                        self.process_mut().commit_selected_process_monitor_origin(
                            reference.clone(),
                            target.clone(),
                        );
                        match dreamvm_process::commit_prepared_resident_signal_delivery(
                            &mut self.context,
                            monitor,
                        ) {
                            Ok(true) => self.finish_selected_fiber_relationship_after_retirement(
                                FiberDeliver::EffectDone,
                                noproc,
                            ),
                            Ok(false) => {
                                self.process_mut()
                                    .take_selected_process_monitor_origin(&reference);
                                self.commit_running_selected_fiber_monitor_noproc(noproc)
                            }
                            Err(incident) => {
                                crate::host_attachment::retire_panic_contained(incident);
                                if let Some(later) = retire_selected_send_values(noproc) {
                                    crate::host_attachment::retire_panic_contained(later);
                                }
                                RunningResidentFiberRelationshipSettlement::Fatal
                            }
                        }
                    }
                }
            }
            Pending::Demonitor { reference } => {
                if reference.local_parts(self.identity_domain()).is_none() {
                    return RunningResidentFiberRelationshipSettlement::Fatal;
                }
                let target = self
                    .process()
                    .rare_opt()
                    .and_then(|rare| rare.monitors_out.get(&reference).cloned());
                let Some(target) = target else {
                    return RunningResidentFiberRelationshipSettlement::Ready(
                        FiberDeliver::Demonitored(false),
                    );
                };
                match target {
                    OutgoingMonitorTarget::TimeOffset => {
                        let registry = self.context.state.clock_monitor_registry();
                        let mut cohort = registry.lock();
                        match cohort.prepare_remove(&observer, &reference) {
                            Ok(true) => {}
                            Ok(false) | Err(_) => {
                                return RunningResidentFiberRelationshipSettlement::Retry(
                                    Pending::Demonitor { reference },
                                );
                            }
                        }
                        let locator = cohort.remove_prepared(&observer, &reference);
                        let active = ResidentCallbackContext::commit_selected_process_demonitor(
                            &mut self.context,
                            &observer,
                            None,
                            &reference,
                        );
                        drop(cohort);
                        drop(locator);
                        RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::Demonitored(active),
                        )
                    }

                    OutgoingMonitorTarget::Pid(target)
                        if target.local_parts(self.identity_domain()).is_none() =>
                    {
                        if erly_symbols::NodeName::parse(target.node_atom().as_str()).is_err() {
                            return RunningResidentFiberRelationshipSettlement::Fatal;
                        }
                        let admission = match self.context.state.prepare_selected_dist_demonitor(
                            PendingDistDemonitor {
                                watcher: observer.clone(),
                                target: DistMonitorTarget::Pid(target.clone()),
                                ref_: reference.clone(),
                            },
                        ) {
                            Ok(admission) => admission,
                            Err(_) => {
                                return RunningResidentFiberRelationshipSettlement::Retry(
                                    Pending::Demonitor { reference },
                                );
                            }
                        };
                        self.context.state.commit_selected_dist_demonitor(admission);
                        let active = ResidentCallbackContext::commit_selected_process_demonitor(
                            &mut self.context,
                            &observer,
                            None,
                            &reference,
                        );
                        RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::Demonitored(active),
                        )
                    }
                    OutgoingMonitorTarget::Name {
                        name,
                        node,
                        resolved_local_pid: _,
                    } if node.atom() != &self.context.state.local_node() => {
                        let admission = match self.context.state.prepare_selected_dist_demonitor(
                            PendingDistDemonitor {
                                watcher: observer.clone(),
                                target: DistMonitorTarget::Name {
                                    node: node.into(),
                                    name: name.into(),
                                },
                                ref_: reference.clone(),
                            },
                        ) {
                            Ok(admission) => admission,
                            Err(_) => {
                                return RunningResidentFiberRelationshipSettlement::Retry(
                                    Pending::Demonitor { reference },
                                );
                            }
                        };
                        self.context.state.commit_selected_dist_demonitor(admission);
                        let active = ResidentCallbackContext::commit_selected_process_demonitor(
                            &mut self.context,
                            &observer,
                            None,
                            &reference,
                        );
                        RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::Demonitored(active),
                        )
                    }
                    OutgoingMonitorTarget::Pid(target) => {
                        let local_home =
                            dreamvm_process::ResidentOwner::home_is_local(&self.context, &target);
                        if local_home {
                            let active = ResidentCallbackContext::commit_selected_process_demonitor(
                                &mut self.context,
                                &observer,
                                Some(&target),
                                &reference,
                            );
                            return RunningResidentFiberRelationshipSettlement::Ready(
                                FiberDeliver::Demonitored(active),
                            );
                        }
                        let route =
                            match self.context.state.prepare_resident_delivery_route(&target) {
                                Ok(Some(route)) => route,
                                Ok(None) => {
                                    let active =
                                        ResidentCallbackContext::commit_selected_process_demonitor(
                                            &mut self.context,
                                            &observer,
                                            None,
                                            &reference,
                                        );
                                    return RunningResidentFiberRelationshipSettlement::Ready(
                                        FiberDeliver::Demonitored(active),
                                    );
                                }
                                Err(()) => {
                                    return RunningResidentFiberRelationshipSettlement::Retry(
                                        Pending::Demonitor { reference },
                                    );
                                }
                            };
                        let demonitor = match route.prepare_process_demonitor(reference.clone()) {
                            Ok(demonitor) => demonitor,
                            Err(()) => {
                                return RunningResidentFiberRelationshipSettlement::Retry(
                                    Pending::Demonitor { reference },
                                );
                            }
                        };
                        if let Err(incident) =
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                &mut self.context,
                                demonitor,
                            )
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                            return RunningResidentFiberRelationshipSettlement::Fatal;
                        }
                        let active = ResidentCallbackContext::commit_selected_process_demonitor(
                            &mut self.context,
                            &observer,
                            None,
                            &reference,
                        );
                        RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::Demonitored(active),
                        )
                    }
                    OutgoingMonitorTarget::Name { .. } => {
                        let active = ResidentCallbackContext::commit_selected_process_demonitor(
                            &mut self.context,
                            &observer,
                            None,
                            &reference,
                        );
                        RunningResidentFiberRelationshipSettlement::Ready(
                            FiberDeliver::Demonitored(active),
                        )
                    }
                }
            }
        }
    }

    pub(crate) fn prepare_running_selected_fiber_monitor_noproc(
        &mut self,
        observer: &DreamPid,
        reference: &DreamRef,
        target: &DreamPid,
    ) -> Result<
        dreamvm_process::PreparedResidentSignalDelivery,
        SelectedFiberRelationshipPreparationFailure,
    > {
        self.prepare_running_selected_fiber_monitor_down(
            observer,
            reference,
            target,
            erly_symbols::Atom::known("noproc"),
        )
    }

    pub(crate) fn prepare_running_selected_fiber_monitor_down(
        &mut self,
        observer: &DreamPid,
        reference: &DreamRef,
        target: &DreamPid,
        reason: erly_symbols::Atom,
    ) -> Result<
        dreamvm_process::PreparedResidentSignalDelivery,
        SelectedFiberRelationshipPreparationFailure,
    > {
        let route = match self.context.state.prepare_resident_delivery_route(observer) {
            Ok(Some(route)) => route,
            Ok(None) => return Err(SelectedFiberRelationshipPreparationFailure::Fatal),
            Err(()) => return Err(SelectedFiberRelationshipPreparationFailure::Retry),
        };
        let mut roles = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1)
            .map_err(|_| SelectedFiberRelationshipPreparationFailure::Retry)?;
        roles.push(OwnedTerm::portable_atom(reason));
        let roles = dreamvm_term::OwnedTermCohort::from_preallocated(roles)
            .expect("one preallocated DOWN reason forms one exact cohort");
        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
            reference.clone(),
            dreamvm_process::signal_queue::MonitorObject::Pid(target.clone()),
            roles,
        )
        .expect("one monitor DOWN completion retains one exact reason owner");
        match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => Ok(delivery),
            Err((route, recipe)) => {
                if let Some(incident) = retire_selected_send_values((route, recipe)) {
                    crate::host_attachment::retire_panic_contained(incident);
                    Err(SelectedFiberRelationshipPreparationFailure::Fatal)
                } else {
                    Err(SelectedFiberRelationshipPreparationFailure::Retry)
                }
            }
        }
    }

    fn commit_running_selected_fiber_monitor_noproc(
        &mut self,
        delivery: dreamvm_process::PreparedResidentSignalDelivery,
    ) -> RunningResidentFiberRelationshipSettlement {
        match dreamvm_process::commit_prepared_resident_signal_delivery(&mut self.context, delivery)
        {
            Ok(true) => RunningResidentFiberRelationshipSettlement::Ready(
                dreamvm_process::FiberDeliver::EffectDone,
            ),
            Ok(false) => RunningResidentFiberRelationshipSettlement::Fatal,
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                RunningResidentFiberRelationshipSettlement::Fatal
            }
        }
    }

    fn retry_selected_fiber_relationship_after_retirement<T>(
        &mut self,
        pending: crate::task::PendingResidentFiberRelationship,
        value: T,
    ) -> RunningResidentFiberRelationshipSettlement {
        if let Some(incident) = retire_selected_send_values(value) {
            crate::host_attachment::retire_panic_contained(incident);
            RunningResidentFiberRelationshipSettlement::Fatal
        } else {
            RunningResidentFiberRelationshipSettlement::Retry(pending)
        }
    }

    fn finish_selected_fiber_relationship_after_retirement<T>(
        &mut self,
        deliver: dreamvm_process::FiberDeliver,
        value: T,
    ) -> RunningResidentFiberRelationshipSettlement {
        if let Some(incident) = retire_selected_send_values(value) {
            crate::host_attachment::retire_panic_contained(incident);
            RunningResidentFiberRelationshipSettlement::Fatal
        } else {
            RunningResidentFiberRelationshipSettlement::Ready(deliver)
        }
    }

    /// Build and publish one selected native-fiber `exit/2` transaction.
    ///
    /// Destination storage is reserved before the reason recipe enters the
    /// process heap. The complete running inventory then builds the canonical
    /// reason and snapshots the sender's sequential token once. Every
    /// destination batch prepares before publication; commit order is the
    /// sequential SEND event followed by the local signal or remote outbox
    /// entry. A retry therefore retains only move-owned carriers and never
    /// advances the token or publishes the exit twice.
    pub(crate) fn settle_running_selected_fiber_exit(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: crate::task::PendingResidentFiberExit,
    ) -> RunningResidentFiberExitSettlement {
        use crate::task::{
            PendingNativeResidentSendSource, PendingResidentFiberExit,
            PendingResidentFiberExitDestination as Destination,
            PendingResidentFiberExitPayload as Payload, PendingResidentSeqTraceSend,
        };

        let vm = match self.vm_registries {
            Some(vm) => vm,
            None => {
                if let Some(incident) = retire_selected_send_values(pending) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return RunningResidentFiberExitSettlement::Fatal;
            }
        };
        let sender = self.process().pid.clone();
        let pending = match pending {
            PendingResidentFiberExit::Unprepared { target, source } => {
                let trace_target = dreamvm_process::ResidentSendTraceTarget::Pid(target.clone());
                let destination = if target
                    .local_parts(self.context.state.identity_domain())
                    .is_some()
                {
                    let route = match self.context.state.prepare_resident_delivery_route(&target) {
                        Ok(Some(route)) => route,
                        Ok(None) => {
                            if let Some(incident) = retire_selected_send_values(source) {
                                crate::host_attachment::retire_panic_contained(incident);
                                return RunningResidentFiberExitSettlement::Fatal;
                            }
                            return RunningResidentFiberExitSettlement::Ready(
                                dreamvm_process::FiberDeliver::EffectDone,
                            );
                        }
                        Err(()) => {
                            return RunningResidentFiberExitSettlement::Retry(
                                PendingResidentFiberExit::Unprepared { target, source },
                            );
                        }
                    };
                    let mut roots = Vec::new();
                    if roots.try_reserve_exact(2).is_err() || roots.capacity() < 2 {
                        return RunningResidentFiberExitSettlement::Retry(
                            PendingResidentFiberExit::Unprepared { target, source },
                        );
                    }
                    Destination::Local {
                        target,
                        route,
                        roots,
                    }
                } else {
                    if !self.context.state.has_distribution_identity() {
                        if let Some(incident) = retire_selected_send_values(source) {
                            crate::host_attachment::retire_panic_contained(incident);
                            return RunningResidentFiberExitSettlement::Fatal;
                        }
                        return RunningResidentFiberExitSettlement::Ready(
                            dreamvm_process::FiberDeliver::EffectRemoteUnsupported,
                        );
                    }
                    let target_node =
                        match erly_symbols::NodeName::parse(target.node_atom().as_str()) {
                            Ok(node) => node,
                            Err(_) => {
                                if let Some(incident) = retire_selected_send_values(source) {
                                    crate::host_attachment::retire_panic_contained(incident);
                                    return RunningResidentFiberExitSettlement::Fatal;
                                }
                                return RunningResidentFiberExitSettlement::Ready(
                                    dreamvm_process::FiberDeliver::EffectRemoteUnsupported,
                                );
                            }
                        };
                    let admission = match self.context.state_mut().prepare_owned_dist_exit(
                        target_node,
                        sender.clone(),
                        dreamvm_process::DistExitTarget::Pid(target.clone()),
                        false,
                    ) {
                        Ok(admission) => admission,
                        Err(()) => {
                            return RunningResidentFiberExitSettlement::Retry(
                                PendingResidentFiberExit::Unprepared { target, source },
                            );
                        }
                    };
                    Destination::Remote { admission }
                };

                let source = match self.build_running_native_send_source(task, heap_scope, source) {
                    RunningNativeEncodeBuild::Ready {
                        source,
                        retirement_incident: false,
                    } => source,
                    RunningNativeEncodeBuild::Ready {
                        source,
                        retirement_incident: true,
                    } => {
                        Self::retain_failed_native_build(
                            task,
                            Some(crate::task::PendingNativeResidentSendSource::Owned(source)),
                            crate::task::PendingNativeBuildPurpose::Exit {
                                destination,
                                trace_target,
                            },
                        );
                        return RunningResidentFiberExitSettlement::Fatal;
                    }
                    RunningNativeEncodeBuild::Retry(source) => {
                        let target = match destination {
                            Destination::Local { target, .. } => target,
                            Destination::Remote { .. } => match trace_target {
                                dreamvm_process::ResidentSendTraceTarget::Pid(target) => target,
                                _ => unreachable!("a fiber exit targets one pid"),
                            },
                        };
                        return RunningResidentFiberExitSettlement::Retry(
                            PendingResidentFiberExit::Unprepared { target, source },
                        );
                    }
                    RunningNativeEncodeBuild::Fatal(source) => {
                        Self::retain_failed_native_build(
                            task,
                            source,
                            crate::task::PendingNativeBuildPurpose::Exit {
                                destination,
                                trace_target,
                            },
                        );
                        return RunningResidentFiberExitSettlement::Fatal;
                    }
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
                let mut detach_retirement = None;
                let sources = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        inventory.prepare_owned_resident_send_sources(
                            &term_context,
                            term_lease,
                            source,
                            0,
                            &mut detach_retirement,
                        )
                    },
                );
                if let Some(cancellation) = detach_retirement.take() {
                    task.interp.retain_resident_code_mutation_retirement(
                        dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                            cancellation,
                        ),
                    );
                }
                match sources {
                    Ok(step) => match step.result {
                        Ok(sources) => PendingResidentFiberExit::SourcesPrepared {
                            destination,
                            trace_target,
                            sources,
                        },
                        Err(failure) => {
                            let source = PendingNativeResidentSendSource::Owned(failure.source);
                            let target = match destination {
                                Destination::Local { target, .. } => target,
                                Destination::Remote { .. } => match trace_target {
                                    dreamvm_process::ResidentSendTraceTarget::Pid(target) => target,
                                    _ => unreachable!("a fiber exit targets one pid"),
                                },
                            };
                            return match failure.failure {
                            dreamvm_process::ResidentSendSourcePreparationFailure::Storage
                            | dreamvm_process::ResidentSendSourcePreparationFailure::Detach(_) => {
                                RunningResidentFiberExitSettlement::Retry(
                                    PendingResidentFiberExit::Unprepared { target, source },
                                )
                            }
                            dreamvm_process::ResidentSendSourcePreparationFailure::Cohort(_)
                            | dreamvm_process::ResidentSendSourcePreparationFailure::Projection(
                                _,
                            )
                            | dreamvm_process::ResidentSendSourcePreparationFailure::ShapeChanged =>
                            {
                                if let Some(incident) = retire_selected_send_values(source) {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                RunningResidentFiberExitSettlement::Fatal
                            }
                        };
                        }
                    },
                    Err(_) => {
                        if let Some(incident) = retire_selected_send_values(destination) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return RunningResidentFiberExitSettlement::Fatal;
                    }
                }
            }
            prepared => prepared,
        };

        let pending = match pending {
            PendingResidentFiberExit::SourcesPrepared {
                destination,
                trace_target,
                sources,
            } => {
                let (payload, ordinary, seq_source, authored_trace_target, copy_observation) =
                    sources.into_parts();
                assert!(
                    copy_observation.is_empty(),
                    "native fiber exits do not price selected copies"
                );
                assert!(
                    authored_trace_target.is_empty(),
                    "a fiber-exit send has no authored invalid-target source"
                );
                debug_assert!(ordinary.is_empty());
                if !ordinary.is_empty() {
                    if let Some(incident) =
                        retire_selected_send_values((destination, payload, ordinary, seq_source))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return RunningResidentFiberExitSettlement::Fatal;
                }
                let seq_trace = match seq_source {
                    None => None,
                    Some((message, token)) => {
                        match dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
                            vm,
                            match trace_target {
                                dreamvm_process::ResidentSendTraceTarget::Pid(pid) => {
                                    dreamvm_process::ResidentSeqTraceSendReceiver::Pid(pid)
                                }
                                _ => unreachable!("a fiber exit targets one pid"),
                            },
                            message,
                            token,
                        ) {
                            Ok(Some((tracer, recipe))) => {
                                Some(PendingResidentSeqTraceSend::Recipe { tracer, recipe })
                            }
                            Ok(None) => None,
                            Err((message, token)) => {
                                if let Some(incident) = retire_selected_send_values((
                                    destination,
                                    payload,
                                    message,
                                    token,
                                )) {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                return RunningResidentFiberExitSettlement::Fatal;
                            }
                        }
                    }
                };
                let payload = match destination {
                    Destination::Local {
                        target,
                        route,
                        roots,
                    } => Payload::LocalRecipe {
                        route,
                        recipe: payload.into_exit_signal_with_storage(
                            sender.clone(),
                            target == sender,
                            roots,
                        ),
                    },
                    Destination::Remote { admission } => Payload::Remote { admission, payload },
                };
                PendingResidentFiberExit::Prepared { seq_trace, payload }
            }
            prepared @ PendingResidentFiberExit::Prepared { .. } => prepared,
            PendingResidentFiberExit::Unprepared { .. } => {
                unreachable!("a fiber exit normalizes before publication")
            }
        };

        let PendingResidentFiberExit::Prepared {
            mut seq_trace,
            mut payload,
        } = pending
        else {
            unreachable!("a fiber exit prepares before publication")
        };
        if let Some(state) = seq_trace.take() {
            match state {
                PendingResidentSeqTraceSend::Recipe { tracer, recipe } => {
                    let route = match self.context.state.prepare_resident_delivery_route(&tracer) {
                        Ok(Some(route)) => Some(route),
                        Ok(None) => None,
                        Err(()) => {
                            seq_trace =
                                Some(PendingResidentSeqTraceSend::Recipe { tracer, recipe });
                            return RunningResidentFiberExitSettlement::Retry(
                                PendingResidentFiberExit::Prepared { seq_trace, payload },
                            );
                        }
                    };
                    if let Some(route) = route {
                        match route.prepare_seq_trace_send(recipe) {
                            Ok(delivery) => {
                                seq_trace = Some(PendingResidentSeqTraceSend::Ready(delivery));
                            }
                            Err(failure) => {
                                seq_trace = Some(PendingResidentSeqTraceSend::Recipe {
                                    tracer,
                                    recipe: failure.into_recipe(),
                                });
                                return RunningResidentFiberExitSettlement::Retry(
                                    PendingResidentFiberExit::Prepared { seq_trace, payload },
                                );
                            }
                        }
                    }
                }
                ready @ PendingResidentSeqTraceSend::Ready(_) => seq_trace = Some(ready),
            }
        }
        let payload_state = payload;
        payload = match payload_state {
            Payload::LocalRecipe { route, recipe } => {
                match route.prepare_signal_recipe_recover(recipe) {
                    Ok(delivery) => Payload::LocalReady(delivery),
                    Err((route, recipe)) => {
                        return RunningResidentFiberExitSettlement::Retry(
                            PendingResidentFiberExit::Prepared {
                                seq_trace,
                                payload: Payload::LocalRecipe { route, recipe },
                            },
                        );
                    }
                }
            }
            retained => retained,
        };

        let mut incident = None;
        if let Some(event) = seq_trace {
            let delivery = match event {
                PendingResidentSeqTraceSend::Ready(delivery) => Some(delivery),
                PendingResidentSeqTraceSend::Recipe { .. } => {
                    unreachable!("a fiber exit sequential trace prepares before commit")
                }
            };
            if let Some(delivery) = delivery {
                retain_first_panic(
                    dreamvm_process::commit_prepared_resident_signal_delivery(
                        &mut self.context,
                        delivery,
                    )
                    .map(|_| ()),
                    &mut incident,
                );
            }
        }
        match payload {
            Payload::LocalReady(delivery) => retain_first_panic(
                dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut self.context,
                    delivery,
                )
                .map(|_| ()),
                &mut incident,
            ),
            Payload::Remote { admission, payload } => self
                .context
                .state
                .commit_owned_dist_exit(admission, payload),
            Payload::LocalRecipe { .. } => {
                unreachable!("a fiber exit local signal prepares before commit")
            }
        }
        if let Some(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
            RunningResidentFiberExitSettlement::Fatal
        } else {
            RunningResidentFiberExitSettlement::Ready(dreamvm_process::FiberDeliver::EffectDone)
        }
    }

    /// Build and arm one selected native-fiber timer under the running owner.
    ///
    /// A bare timer reserves wheel storage before its sole payload build. A
    /// wrapped timer first builds the application message, then seals the
    /// `{timeout, Ref, Msg}` recipe on a later pass, and reserves wheel storage
    /// before the final envelope build. Every retry therefore performs at most
    /// one process-heap build and leaves the wheel unchanged.
    pub(crate) fn prepare_running_selected_fiber_timer(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: crate::task::PendingResidentFiberTimerArm,
    ) -> RunningResidentFiberTimerSettlement {
        use crate::task::{
            PendingNativeResidentSendSource, PendingResidentFiberTimerArm,
            PendingResidentFiberTimerSource,
        };
        use dreamvm_nif::{EncodeRecipe, EncodeRejection};

        fn retire_contained<T>(source: T) {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }

        let (destination, deadline, timer_ref, kind, source) = pending.into_parts();
        if let PendingResidentFiberTimerSource::Wrap(payload) = source {
            let encoded = EncodeRecipe::try_from_owned((
                erly_symbols::Atom::known("timeout"),
                &timer_ref,
                payload,
            ));
            return match encoded {
                Ok(recipe) => RunningResidentFiberTimerSettlement::Retry(
                    PendingResidentFiberTimerArm::from_parts(
                        destination,
                        deadline,
                        timer_ref,
                        kind,
                        PendingResidentFiberTimerSource::Final(
                            PendingNativeResidentSendSource::Encode(recipe),
                        ),
                    ),
                ),
                Err(failure) => {
                    let dreamvm_nif::EncodeFailure {
                        source: (_, _, payload),
                        owned_roles,
                        rejection,
                    } = failure;
                    retire_contained(owned_roles);
                    if matches!(rejection, EncodeRejection::Storage) {
                        RunningResidentFiberTimerSettlement::Retry(
                            PendingResidentFiberTimerArm::from_parts(
                                destination,
                                deadline,
                                timer_ref,
                                kind,
                                PendingResidentFiberTimerSource::Wrap(payload),
                            ),
                        )
                    } else {
                        retire_contained(payload);
                        RunningResidentFiberTimerSettlement::Fatal
                    }
                }
            };
        }

        let (source, final_payload) = match source {
            PendingResidentFiberTimerSource::Payload(source) => {
                (source, matches!(kind, dreamvm_timer::DeliveryKind::Bare))
            }
            PendingResidentFiberTimerSource::Final(source) => (source, true),
            PendingResidentFiberTimerSource::Wrap(_) => unreachable!("handled above"),
        };
        if final_payload
            && self
                .context
                .state_mut()
                .reserve_selected_timer_insertion()
                .is_err()
        {
            let source = if matches!(kind, dreamvm_timer::DeliveryKind::Bare) {
                PendingResidentFiberTimerSource::Payload(source)
            } else {
                PendingResidentFiberTimerSource::Final(source)
            };
            return RunningResidentFiberTimerSettlement::Retry(
                PendingResidentFiberTimerArm::from_parts(
                    destination,
                    deadline,
                    timer_ref,
                    kind,
                    source,
                ),
            );
        }

        let payload = match self.build_running_native_send_source(task, heap_scope, source) {
            RunningNativeEncodeBuild::Ready {
                source,
                retirement_incident: false,
            } => source,
            RunningNativeEncodeBuild::Ready {
                source,
                retirement_incident: true,
            } => {
                Self::retain_failed_native_build(
                    task,
                    Some(crate::task::PendingNativeResidentSendSource::Owned(source)),
                    crate::task::PendingNativeBuildPurpose::Timer {
                        destination,
                        deadline,
                        timer_ref,
                        kind,
                        final_payload,
                    },
                );
                return RunningResidentFiberTimerSettlement::Fatal;
            }
            RunningNativeEncodeBuild::Retry(source) => {
                let source = if final_payload {
                    if matches!(kind, dreamvm_timer::DeliveryKind::Bare) {
                        PendingResidentFiberTimerSource::Payload(source)
                    } else {
                        PendingResidentFiberTimerSource::Final(source)
                    }
                } else {
                    PendingResidentFiberTimerSource::Payload(source)
                };
                return RunningResidentFiberTimerSettlement::Retry(
                    PendingResidentFiberTimerArm::from_parts(
                        destination,
                        deadline,
                        timer_ref,
                        kind,
                        source,
                    ),
                );
            }
            RunningNativeEncodeBuild::Fatal(source) => {
                Self::retain_failed_native_build(
                    task,
                    source,
                    crate::task::PendingNativeBuildPurpose::Timer {
                        destination,
                        deadline,
                        timer_ref,
                        kind,
                        final_payload,
                    },
                );
                return RunningResidentFiberTimerSettlement::Fatal;
            }
        };

        if !final_payload {
            return RunningResidentFiberTimerSettlement::Retry(
                PendingResidentFiberTimerArm::from_parts(
                    destination,
                    deadline,
                    timer_ref,
                    kind,
                    PendingResidentFiberTimerSource::Wrap(payload),
                ),
            );
        }
        match self.context.state_mut().commit_selected_timer(
            timer_ref.clone(),
            deadline,
            destination,
            payload,
            kind,
        ) {
            Ok(()) => RunningResidentFiberTimerSettlement::Ready(
                dreamvm_process::FiberDeliver::TimerArmed(timer_ref),
            ),
            Err((_timer_ref, _destination, payload)) => {
                retire_contained(payload);
                RunningResidentFiberTimerSettlement::Fatal
            }
        }
    }

    /// Preserve the original wait owner's admission before a send publishes.
    pub(crate) fn commit_selected_native_fiber_send_prepublication(
        &mut self,
        task: &mut crate::Task,
        completion: &mut crate::task::PendingResidentSendCompletion,
    ) -> SelectedNativeFiberPrepublication {
        match completion {
            crate::task::PendingResidentSendCompletion::NativeRequest { reference, .. } => {
                if task
                    .pending_process_requests
                    .as_ref()
                    .expect("one published Fiber request group")[0]
                    .may_publish_send(reference)
                {
                    SelectedNativeFiberPrepublication::Continue
                } else {
                    SelectedNativeFiberPrepublication::Retry
                }
            }
            crate::task::PendingResidentSendCompletion::MailboxAwait(completion, _) => {
                self.commit_selected_mailbox_await_prepublication(task, completion)
            }
            _ => SelectedNativeFiberPrepublication::Continue,
        }
    }

    /// Preadmit the complete cancellation cohort before any terminal effect.
    /// The original interpreter cleanup holder owns source retirement already
    /// when the inbox terminal starts withdrawing builders and tokens.
    pub(crate) fn prepare_running_deferred_monitor_flush(
        &mut self,
        task: &mut crate::Task,
        references: &[DreamRef],
    ) -> Result<dreamvm_process::PreparedDeferredMonitorFlush, ()> {
        self.prepare_running_deferred_monitor_flush_on_interp(&mut task.interp, references)
    }

    pub(crate) fn prepare_running_deferred_monitor_flush_on_interp(
        &mut self,
        interp: &mut dreamvm_interp::ProcessImpl,
        references: &[DreamRef],
    ) -> Result<dreamvm_process::PreparedDeferredMonitorFlush, ()> {
        let (prepared, retirement) = self
            .process_mut()
            .prepare_deferred_monitor_flushes(references)?;
        interp.retain_deferred_monitor_flush_retirement(retirement);
        Ok(prepared)
    }

    pub(crate) fn commit_running_deferred_monitor_flush(
        &mut self,
        task: &mut crate::Task,
        prepared: dreamvm_process::PreparedDeferredMonitorFlush,
    ) {
        self.commit_running_deferred_monitor_flush_on_interp(&mut task.interp, prepared);
    }

    pub(crate) fn commit_running_deferred_monitor_flush_on_interp(
        &mut self,
        interp: &mut dreamvm_interp::ProcessImpl,
        prepared: dreamvm_process::PreparedDeferredMonitorFlush,
    ) {
        interp.with_deferred_monitor_flush_retirement(|retirement| {
            self.process_mut()
                .commit_deferred_monitor_flush(prepared, retirement);
        });
    }

    /// Advance one selected BEAM-fiber receive under this exact run lease.
    ///
    /// Candidate inspection and the one-cohort detach run under the complete
    /// synthetic Task root inventory. The trace recipe is published before the
    /// allocation-free mailbox, token, and fiber-timer commit. A successful
    /// pass installs only a later-poll resume payload; it never calls the fiber
    /// body while this lease remains active.
    pub(crate) fn drive_selected_fiber_receive(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        now_ms: u64,
    ) -> SelectedFiberReceiveStep {
        use crate::task::{
            PendingFiberReceiveMessage, PendingFiberReceiveResume, PendingResidentFiberReceive,
            PendingResidentReceiveTrace,
        };
        use dreamvm_process::ResidentFiberReceivePreparation as Preparation;

        let mut work_performed = 0;
        macro_rules! step {
            ($result:expr) => {
                SelectedFiberReceiveStep {
                    work_performed,
                    result: $result,
                }
            };
        }

        let Some(pending) = task.pending_fiber_receive.take() else {
            return step!(SelectedFiberReceiveDrive::Absent);
        };
        let (pending, shell) = pending.into_parts();
        let (refs, select_any, deadline_abs, removal, message, trace, watched_index, kind) =
            match pending {
                PendingResidentFiberReceive::Ready { resume } => {
                    self.complete_receive_removal_service();
                    return step!(SelectedFiberReceiveDrive::Ready { resume });
                }
                PendingResidentFiberReceive::Waiting {
                    refs,
                    select_any,
                    deadline_abs,
                } => {
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let root_plan = RootCountPlan::running(
                        self.process(),
                        &task.interp,
                        x_extent,
                        y_extent,
                        task.parked_apply_task(),
                    );
                    let identity_domain = self.identity_domain().clone();
                    let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
                    let selection = if select_any {
                        dreamvm_process::ResidentFiberReceiveSelection::Any
                    } else {
                        dreamvm_process::ResidentFiberReceiveSelection::Refs(&refs)
                    };
                    let mut detach_retirement = None;
                    let prepared = self.with_running_root_inventory(
                        task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            inventory.prepare_next_exact_resident_fiber_receive(
                                &term_context,
                                term_lease,
                                selection,
                                &identity_domain,
                                &mut detach_retirement,
                            )
                        },
                    );
                    if let Some(cancellation) = detach_retirement.take() {
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                                cancellation,
                            ),
                        );
                    }
                    let prepared = match prepared {
                        Ok(prepared) => {
                            work_performed = prepared.work_performed;
                            match prepared.result {
                                Ok(prepared) => prepared,
                                Err(
                                    dreamvm_process::ResidentFiberReceivePreparationFailure::ColdState(_),
                                ) => {
                                    task.pending_fiber_receive =
                                        Some(crate::task::ColdTaskBox::from_parts(
                                            PendingResidentFiberReceive::Waiting {
                                                refs,
                                                select_any,
                                                deadline_abs,
                                            },
                                            shell,
                                        ));
                                    return step!(SelectedFiberReceiveDrive::Retry { attempt: 1 });
                                }
                                Err(
                                    dreamvm_process::ResidentFiberReceivePreparationFailure::Candidate(_)
                                    | dreamvm_process::ResidentFiberReceivePreparationFailure::Term(_)
                                    | dreamvm_process::ResidentFiberReceivePreparationFailure::Projection(_)
                                    | dreamvm_process::ResidentFiberReceivePreparationFailure::Detach(_),
                                ) => {
                                    self.complete_receive_removal_service();
                                    return step!(SelectedFiberReceiveDrive::Fatal { incident: None });
                                }
                            }
                        }
                        Err(_) => {
                            self.complete_receive_removal_service();
                            return step!(SelectedFiberReceiveDrive::Fatal { incident: None });
                        }
                    };
                    match prepared {
                        Preparation::Empty => {
                            // Inspect a candidate before the deadline, preserving
                            // ordinary receive-after-zero selection.
                            if deadline_abs.is_some_and(|deadline| now_ms >= deadline) {
                                if let Some(timer) = self.process_mut().take_fiber_wake_timer() {
                                    self.with_resident_ops(heap_scope, |residents| {
                                        residents.cancel_receive_timer_ref(&timer);
                                    });
                                }
                                self.process_mut().trap_wants_mailbox = false;
                                task.pending_fiber_receive =
                                    Some(crate::task::ColdTaskBox::from_parts(
                                        PendingResidentFiberReceive::Ready {
                                            resume: PendingFiberReceiveResume::new(
                                                Resume::TimedOut,
                                            ),
                                        },
                                        shell,
                                    ));
                                self.complete_receive_removal_service();
                                return step!(SelectedFiberReceiveDrive::Installed);
                            }
                            task.pending_fiber_receive =
                                Some(crate::task::ColdTaskBox::from_parts(
                                    PendingResidentFiberReceive::Waiting {
                                        refs,
                                        select_any,
                                        deadline_abs,
                                    },
                                    shell,
                                ));
                            self.complete_receive_removal_service();
                            return step!(SelectedFiberReceiveDrive::Parked);
                        }
                        Preparation::Advanced => {
                            task.pending_fiber_receive =
                                Some(crate::task::ColdTaskBox::from_parts(
                                    PendingResidentFiberReceive::Waiting {
                                        refs,
                                        select_any,
                                        deadline_abs,
                                    },
                                    shell,
                                ));
                            return step!(SelectedFiberReceiveDrive::Retry { attempt: 0 });
                        }
                        Preparation::Matched {
                            removal,
                            message,
                            trace,
                            watched_index,
                            kind,
                        } => {
                            let message = PendingFiberReceiveMessage::new(message);
                            let trace = trace.and_then(|(event_message, token)| {
                                let vm = self.vm_registries.expect(
                                    "an active selected BEAM fiber retains exact VM registries",
                                );
                                dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event(
                                    vm,
                                    &self.process().pid,
                                    event_message,
                                    token,
                                )
                                .map(|(tracer, recipe)| {
                                    PendingResidentReceiveTrace::new(tracer, recipe)
                                })
                            });
                            (
                                refs,
                                select_any,
                                deadline_abs,
                                removal,
                                message,
                                trace,
                                watched_index,
                                kind,
                            )
                        }
                    }
                }
                PendingResidentFiberReceive::Prepared {
                    refs,
                    select_any,
                    deadline_abs,
                    removal,
                    message,
                    trace,
                    watched_index,
                    kind,
                } => (
                    refs,
                    select_any,
                    deadline_abs,
                    removal,
                    message,
                    trace,
                    watched_index,
                    kind,
                ),
            };

        let mut publication_incident = None;
        if let Some(trace) = trace {
            let (tracer, recipe) = trace.into_parts();
            match self.context.state.prepare_resident_delivery_route(&tracer) {
                Ok(Some(route)) => {
                    let delivery = match route.prepare_seq_trace_receive(recipe) {
                        Ok(delivery) => delivery,
                        Err(failure) => {
                            task.pending_fiber_receive =
                                Some(crate::task::ColdTaskBox::from_parts(
                                    PendingResidentFiberReceive::Prepared {
                                        refs,
                                        select_any,
                                        deadline_abs,
                                        removal,
                                        message,
                                        trace: Some(PendingResidentReceiveTrace::new(
                                            tracer,
                                            failure.into_recipe(),
                                        )),
                                        watched_index,
                                        kind,
                                    },
                                    shell,
                                ));
                            return step!(SelectedFiberReceiveDrive::Retry { attempt: 1 });
                        }
                    };
                    publication_incident =
                        dreamvm_process::commit_prepared_resident_signal_delivery(
                            &mut self.context,
                            delivery,
                        )
                        .err();
                }
                Ok(None) => {
                    publication_incident =
                        PendingResidentReceiveTrace::new(tracer, recipe).retire_with_incident();
                }
                Err(()) => {
                    task.pending_fiber_receive = Some(crate::task::ColdTaskBox::from_parts(
                        PendingResidentFiberReceive::Prepared {
                            refs,
                            select_any,
                            deadline_abs,
                            removal,
                            message,
                            trace: Some(PendingResidentReceiveTrace::new(tracer, recipe)),
                            watched_index,
                            kind,
                        },
                        shell,
                    ));
                    return step!(SelectedFiberReceiveDrive::Retry { attempt: 1 });
                }
            }
        }

        let timer = self.with_resident_ops(heap_scope, |residents| {
            residents.commit_exact_current_fiber_receive_removal(removal)
        });
        if let Some(timer) = timer {
            self.context.cancel_receive_timer_ref(&timer);
        }
        let resume = Resume::Message(message.into_inner());
        self.process_mut().trap_wants_mailbox = false;
        task.pending_fiber_receive = Some(crate::task::ColdTaskBox::from_parts(
            PendingResidentFiberReceive::Ready {
                resume: PendingFiberReceiveResume::new(resume),
            },
            shell,
        ));
        self.complete_receive_removal_service();
        match publication_incident {
            Some(incident) => step!(SelectedFiberReceiveDrive::Fatal {
                incident: Some(incident),
            }),
            None => step!(SelectedFiberReceiveDrive::Installed),
        }
    }
}

impl ProcessKernel {
    #[cfg(feature = "beam")]
    pub(crate) fn enter_fiber_apply(
        &mut self,
        pid: &DreamPid,
        task: crate::Task,
        caught: bool,
    ) -> Result<(), dreamvm_messaging::ProcessApplyError> {
        let mut task_storage = Vec::new();
        let mut parent_storage = Vec::new();
        if task_storage.try_reserve_exact(1).is_err()
            || parent_storage.try_reserve_exact(1).is_err()
            || task_storage.capacity() != 1
            || parent_storage.capacity() != 1
        {
            return Err(dreamvm_messaging::ProcessApplyError::Resources);
        }
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Resources)?
        else {
            return Err(dreamvm_messaging::ProcessApplyError::Closed);
        };
        if !lease.process().flags.is_fiber
            || lease.process().pending_trap.is_none()
            || lease.execution_kind() != ResidentExecutionKind::Beam
        {
            lease.finish_parked();
            return Err(dreamvm_messaging::ProcessApplyError::Closed);
        }
        lease.enter_fiber_apply(task, task_storage, parent_storage, caught);
        assert!(lease.finish_queued(false));
        Ok(())
    }

    /// Prepare one exact native-only fiber attachment before resident
    /// publication.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn prepare_pending_native_fiber(
        &mut self,
        pid: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        future: FiberFuture,
    ) -> Result<PreparedNativeFiber, ResidentSeatError> {
        self.fibers.prepare(
            pid,
            generation,
            NativeFiber {
                requests: None,
                future,
                resume: Resume::Start,
                park: NativeFiberPark::Ready,
                completed_without_live_roots: false,
                #[cfg(test)]
                terminal_drop_probe: None,
            },
        )
    }

    pub(crate) fn fiber_drive_gate_matches(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        let Ok(Some(lease)) = self.residents.lease_pid(pid) else {
            return false;
        };
        #[cfg(feature = "beam")]
        let kind = crate::spawn_child::ChildExecutionKind::BeamFiber;
        #[cfg(not(feature = "beam"))]
        let kind = crate::spawn_child::ChildExecutionKind::NativeFiber;
        let matches = lease.pending_child_gate_matches(pid, generation, kind, gate);
        let _ = lease.restore_origin();
        matches
    }

    pub(crate) fn release_fiber_drive_gate(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return false;
        };
        #[cfg(feature = "beam")]
        let kind = crate::spawn_child::ChildExecutionKind::BeamFiber;
        #[cfg(not(feature = "beam"))]
        let kind = crate::spawn_child::ChildExecutionKind::NativeFiber;
        let released = lease.release_pending_child_gate(pid, generation, kind, gate);
        let _ = lease.restore_origin();
        released
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn activate_pending_native_fiber(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        let directory = self.state.pid_directory_handle();
        let Some(mut lease) = self.residents.lease_pid(pid).ok().flatten() else {
            return false;
        };
        let activation = match directory.prepare_pending_spawn_activation(
            lease
                .process_mut()
                .generation_claim_mut()
                .expect("a pending resident owns its generation"),
            pid,
            generation,
        ) {
            Ok(activation) => activation,
            Err(_) => {
                lease.finish_parked();
                return false;
            }
        };
        if !lease.activate_pending_native_child(
            pid,
            generation,
            crate::spawn_child::ChildExecutionKind::NativeFiber,
            gate,
        ) {
            drop(activation);
            lease.finish_parked();
            return false;
        }
        activation.publish();
        lease.finish_parked();
        true
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn fiber_drive_allowed(&self, pid: &DreamPid) -> bool {
        // A completed coroutine is owned by its selected terminal. In
        // particular, an arrival can make initial close preparation retry
        // before the terminal withdraws the Fiber from the registry.
        if self
            .fibers
            .get(pid)
            .is_some_and(|fiber| fiber.completed_without_live_roots)
            || !matches!(
                self.residents.resident_has_pending_owner_exit(pid),
                Ok(false)
            )
        {
            return false;
        }
        self.residents
            .resident_startup_drive_allowed(pid)
            .is_ok_and(|allowed| allowed.unwrap_or(false))
    }

    /// The exact resident PIDs whose execution owner is a native fiber.
    ///
    /// The fiber twin of [`Self::rust_host_pids`], and owned for the same
    /// reason: a diagnostic that needs to know a process's execution owner must
    /// ask this authority for owned values rather than scanning raw resident
    /// storage for the per-process flag.
    #[cfg(feature = "beam")]
    pub(crate) fn fiber_pids(&self) -> Vec<DreamPid> {
        self.fibers
            .keys()
            .filter_map(|pid| self.resident_pid(pid))
            .collect()
    }

    /// Return one joined native-fiber attachment generation for a test.
    ///
    /// The scalar exists only when the ResidentStore execution key and the
    /// native registry entry agree on the exact resident, directory, and
    /// attachment generation. It exposes neither owner.
    #[doc(hidden)]
    pub fn test_native_fiber_attachment_generation(&self, pid: &DreamPid) -> Option<u64> {
        let resident_key = self
            .residents
            .resident_fiber_attachment(pid)
            .ok()
            .flatten()?;
        let directory = self
            .state
            .pid_directory_handle()
            .directory_generation(pid)?;
        self.fibers
            .exact_terminal_matches(pid, directory, resident_key)
            .then(|| resident_key.attachment_generation().get())
    }

    #[cfg_attr(feature = "beam", allow(dead_code))]
    pub(crate) fn spawn_fiber(&mut self, future: FiberFuture, mut opts: SpawnOpts) -> DreamPid {
        let install_identity_domain = future.identity_domain_setter();
        install_identity_domain(self.state().identity_domain().clone());
        opts.message_queue_data_off_heap = Some(true);
        let reserved = self
            .state
            .reserve_direct_process(opts, self.residents.home())
            .expect("native fiber process admission");
        let pid = reserved.pid().clone();
        let directory = reserved.directory_generation();
        let prepared_fiber = self
            .fibers
            .prepare(
                pid.clone(),
                directory,
                NativeFiber {
                    requests: None,
                    future,
                    resume: Resume::Start,
                    park: NativeFiberPark::Ready,
                    #[cfg(not(feature = "beam"))]
                    completed_without_live_roots: false,
                    #[cfg(test)]
                    terminal_drop_probe: None,
                },
            )
            .expect("native fiber attachment capacity");
        let attachment = prepared_fiber.key();
        let (published, _) = self
            .publish_reserved_native_process(
                reserved,
                ResidentExecution::Active(ActiveExecution::Fiber(attachment)),
                PreparedResidentAttachment::NativeFiber(Box::new(prepared_fiber)),
                None,
                || {},
            )
            .expect("native fiber resident capacity");
        assert_eq!(
            published, pid,
            "the native fiber publishes its reserved PID"
        );
        pid
    }

    /// Drain the transient BEAM apply runners abandoned by exiting fibers.
    #[cfg(feature = "beam")]
    pub(crate) fn take_pending_fiber_apply_cancels(&mut self) -> Vec<DreamPid> {
        self.residents.take_pending_fiber_apply_cancels()
    }

    pub(crate) fn settle_selected_fiber_wake(
        &mut self,
        target: &DreamPid,
        timer_ref: &DreamRef,
    ) -> bool {
        if let Some(settled) = self.route_selected_resident_timer_expiry(target, || {
            dreamvm_resources::cross_sched::CrossSchedSignal::SelectedFiberWake {
                target: target.clone(),
                timer_ref: timer_ref.clone(),
            }
        }) {
            return settled;
        }
        let prepared = match self
            .residents
            .prepare_pending_pid(target, PendingResidentKind::Trap)
        {
            Ok(prepared) => prepared,
            Err(ResidentSeatError::StaleDirectory | ResidentSeatError::ForeignPid) => return true,
            Err(_) => return false,
        };
        let present = self.contains_resident(target);
        let publish = self.with_rescheduled_resident_mut(target, |process| {
            if process.fiber_wake_timer() != Some(timer_ref) {
                return false;
            }
            process.take_fiber_wake_timer();
            process.flags.is_fiber && process.pending_trap.is_some()
        });
        match publish {
            Some(true) => {
                self.residents.commit_prepared_pending(prepared);
                true
            }
            Some(false) => true,
            None => !present,
        }
    }

    /// Arm a timer that republishes one resident's fiber trap at `deadline`.
    #[cfg(feature = "beam")]
    pub(crate) fn arm_fiber_wake(&mut self, pid: &DreamPid, deadline: u64) -> Option<DreamRef> {
        self.with_resident_owner(|owner| owner.arm_fiber_wake(pid, deadline))
    }

    /// Disarm one resident's fiber wake.
    ///
    /// A plain resident write, never scheduler-owned: the wheel keeps lazy
    /// tombstones, so expiry observes the missing ref and does nothing.
    #[cfg(feature = "beam")]
    pub(crate) fn clear_fiber_wake(&mut self, pid: &DreamPid) {
        self.with_resident_mut(pid, |process| {
            process.take_fiber_wake_timer();
        });
    }

    /// Install one scalar selected receive-any wait on the exact BEAM-fiber
    /// Task. The caller has already armed any deadline timer. Failure leaves
    /// the process holder untouched so the caller can retire that timer.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_fiber_receive_any_wait(
        &mut self,
        pid: &DreamPid,
        deadline_abs: Option<u64>,
    ) -> bool {
        if self.residents.claim_current_thread().is_err() {
            return false;
        }
        let Some(mut lease) = (match self.residents.lease_pid(pid) {
            Ok(lease) => lease,
            Err(_) => return false,
        }) else {
            return false;
        };
        let installed = lease
            .with_active_beam(|scope| {
                let (task, _heap_scope, _store_roots, mut resident) = scope.into_parts();
                if !resident.process().flags.is_fiber || task.pending_fiber_receive.is_some() {
                    return false;
                }
                task.pending_fiber_receive = Some(crate::task::ColdTaskBox::new_boxed(
                    crate::task::PendingResidentFiberReceive::waiting_any(deadline_abs),
                ));
                resident.process_mut().trap_wants_mailbox = true;
                resident
                    .process_mut()
                    .set_fiber_park(dreamvm_process::FiberPark::RecvAny {
                        deadline_ms: deadline_abs,
                    });
                true
            })
            .unwrap_or(false);
        lease
            .restore_origin()
            .expect("a selected fiber receive-any installation restores its exact origin");
        installed
    }

    /// Install one scalar selected reference wait on the exact BEAM-fiber
    /// Task. The caller has already armed any deadline timer, so failure leaves
    /// the process holder untouched and may retire that timer as a tombstone.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_fiber_receive_wait(
        &mut self,
        pid: &DreamPid,
        refs: Vec<DreamRef>,
        deadline_abs: Option<u64>,
    ) -> bool {
        if self.residents.claim_current_thread().is_err() {
            return false;
        }
        let Some(mut lease) = (match self.residents.lease_pid(pid) {
            Ok(lease) => lease,
            Err(_) => return false,
        }) else {
            return false;
        };
        let installed = lease
            .with_active_beam(|scope| {
                let (task, _heap_scope, _store_roots, mut resident) = scope.into_parts();
                if !resident.process().flags.is_fiber || task.pending_fiber_receive.is_some() {
                    return false;
                }
                task.pending_fiber_receive = Some(crate::task::ColdTaskBox::new_boxed(
                    crate::task::PendingResidentFiberReceive::waiting_message(refs, deadline_abs),
                ));
                resident.process_mut().trap_wants_mailbox = true;
                resident
                    .process_mut()
                    .set_fiber_park(dreamvm_process::FiberPark::RecvRefs);
                true
            })
            .unwrap_or(false);
        lease
            .restore_origin()
            .expect("a selected fiber wait installation restores its exact origin");
        installed
    }

    /// Drive one selected BEAM-fiber receive through its exact active slot.
    ///
    /// This purpose entry never fabricates interpreter registers or taskless
    /// authority. The active synthetic Task, process heap, Store roots, and
    /// native-owner absence remain borrowed until the bounded receive pass
    /// returns a rootless scheduler disposition.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_selected_fiber_receive_for(
        &mut self,
        pid: &DreamPid,
        now_ms: u64,
    ) -> SelectedFiberReceiveStep {
        if self.residents.claim_current_thread().is_err() {
            return SelectedFiberReceiveStep {
                work_performed: 0,
                result: SelectedFiberReceiveDrive::Fatal { incident: None },
            };
        }
        // This outer owner outlives the RunLease on every return and unwind.
        let mut retirement = None;
        let Some(mut lease) = (match self.residents.lease_pid(pid) {
            Ok(lease) => lease,
            Err(_) => {
                return SelectedFiberReceiveStep {
                    work_performed: 0,
                    result: SelectedFiberReceiveDrive::Fatal { incident: None },
                };
            }
        }) else {
            return SelectedFiberReceiveStep {
                work_performed: 0,
                result: SelectedFiberReceiveDrive::Absent,
            };
        };
        let state = &mut self.state;
        let services = &self.services;
        let hosts = &mut self.host_attachments;
        let fibers = &mut self.fibers;
        let vm_registries = self.vm_registries.as_deref();
        let persistent_term_table = self.persistent_term_table.as_deref();
        let query_router = self.query_router.as_ref();
        let query_sender = &self.query_tx;
        let query_wake = &self.external_ingress_notify;
        let mut terminal = None;
        let driven = lease.with_active_beam(|scope| {
            let (task, mut heap_scope, store_roots, resident) = scope.into_parts();
            let slot_requests = resident.slot_requests();
            if !resident.process().flags.is_fiber {
                return SelectedFiberReceiveStep {
                    work_performed: 0,
                    result: SelectedFiberReceiveDrive::Fatal { incident: None },
                };
            }
            let context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            let mut resident = ActiveBeamKernelResidentScope {
                native_executor: None,
                arrival_retirement: None,
                port_birth_trace_head: None,
                native_quiet_pending: None,
                tracer_scheduler_id: None,
                tracer_runtime: None,
                dist_buf_busy_limit: None,
                query_router,
                beam_birth_routes: None,
                beam_birth_cursor: &Cell::new(0),
                online_transitions: None,
                migration_home: None,
                classic_datagram_home: None,
                monitor_ingress_active: None,
                host_op_router: None,
                query_sender,
                query_wake,
                context,
                slot_requests,
                store_roots,
                services,
                hosts,
                fibers,
                vm_registries,
                persistent_term_table,
                code_server: None,
                terminal: &mut terminal,
            };
            let outcome = resident.drive_selected_fiber_receive(task, &mut heap_scope, now_ms);
            retirement = task.interp.take_resident_code_mutation_retirement();
            outcome
        });
        let outcome = match driven {
            Ok(outcome) => outcome,
            Err(_) => SelectedFiberReceiveStep {
                work_performed: 0,
                result: SelectedFiberReceiveDrive::Fatal { incident: None },
            },
        };
        let work_performed = outcome.work_performed;
        let restored = lease.restore_origin().is_ok();
        if let Some(retirement) = retirement
            && let Err(incident) = retirement.retire()
        {
            if let Some(later) = retire_selected_send_values(outcome.result) {
                crate::host_attachment::retire_panic_contained(later);
            }
            return SelectedFiberReceiveStep {
                work_performed,
                result: SelectedFiberReceiveDrive::Fatal {
                    incident: Some(incident),
                },
            };
        }
        if !restored {
            return SelectedFiberReceiveStep {
                work_performed,
                result: SelectedFiberReceiveDrive::Fatal { incident: None },
            };
        }
        outcome
    }

    #[cfg(feature = "beam")]
    pub(crate) fn selected_dist_fiber_receipt_matches(
        &self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        receipt: &DreamRef,
    ) -> bool {
        self.state.pid_directory_handle().directory_generation(pid) == Some(generation)
            && receipt.local_parts(self.state.identity_domain()).is_some()
            && if self.home_is_local(pid) {
                self.resident_is_alive(pid)
                    && self.with_resident(pid, |process| matches!(
                        process.fiber_park(),
                        Some(dreamvm_process::FiberPark::DistSendPending { receipt: actual }) if actual == receipt
                    )) == Some(true)
            } else {
                // The original receipt crosses to its actual Home. Only that
                // owner may inspect the park; its consumer validates the Ref.
                self.state.live_set_handle().contains(pid)
            }
    }

    #[cfg(not(feature = "beam"))]
    const NATIVE_FIBER_SLOT_REDUCTION_BUDGET: u32 = 2_000;

    #[cfg(not(feature = "beam"))]
    pub(crate) fn drive_fibers(&mut self) -> bool {
        let pids: Vec<_> = self.fibers.keys().cloned().collect();
        let mut progressed = false;
        for pid in pids {
            assert!(
                self.local_pid_key(&pid).is_some(),
                "an installed native fiber belongs to this VM"
            );
            if !self.fiber_drive_allowed(&pid) {
                continue;
            }
            let Some(mut next_resume) = self.resolve_fiber_wake(&pid, &mut progressed) else {
                continue;
            };
            let mut reductions_remaining = Self::NATIVE_FIBER_SLOT_REDUCTION_BUDGET;
            let mut first_poll = true;
            loop {
                if !first_poll
                    && (!self.fiber_drive_allowed(&pid)
                        || self.native_fiber_slot_yield_barrier(&pid))
                {
                    if let Some(resume) = next_resume.take()
                        && let Some(fiber) = self.fibers.get_mut(&pid)
                    {
                        fiber.resume = resume;
                        fiber.park = NativeFiberPark::Ready;
                    }
                    break;
                }
                first_poll = false;
                let polled =
                    self.poll_selected_native_fiber_under_exact_lease(&pid, next_resume.take());
                match polled {
                    NativeFiberPoll::Deferred => break,
                    NativeFiberPoll::Closed => {
                        progressed = true;
                        break;
                    }
                    NativeFiberPoll::Pending(desire) => {
                        progressed = true;
                        match self.resolve_native_fiber_desire_in_slot(
                            &pid,
                            desire,
                            &mut progressed,
                        ) {
                            NativeFiberSlotOutcome::Continue { resume, cost } => {
                                let charged = cost.max(1);
                                self.with_resident_mut(&pid, |process| {
                                    process.reductions =
                                        process.reductions.saturating_add(u64::from(charged));
                                });
                                reductions_remaining = reductions_remaining.saturating_sub(charged);
                                if reductions_remaining == 0
                                    || self.native_fiber_slot_yield_barrier(&pid)
                                {
                                    if let Some(fiber) = self.fibers.get_mut(&pid) {
                                        fiber.resume = resume;
                                        fiber.park = NativeFiberPark::Ready;
                                    }
                                    break;
                                }
                                next_resume = Some(resume);
                            }
                            NativeFiberSlotOutcome::Yielded => break,
                        }
                    }
                }
            }
        }
        progressed
    }

    #[cfg(not(feature = "beam"))]
    fn native_fiber_slot_yield_barrier(&self, pid: &DreamPid) -> bool {
        if self.selected_host_op_cutoff_active() {
            return true;
        }
        self.with_resident(pid, |process| {
            process.has_pending_signals()
                || process.has_staged_arrival()
                || process.has_deferred_message_builders()
                || process.flags.effective_trace_flags() != 0
        }) != Some(false)
    }

    #[cfg(not(feature = "beam"))]
    fn resolve_native_fiber_desire_in_slot(
        &mut self,
        pid: &DreamPid,
        desire: Desire,
        progressed: &mut bool,
    ) -> NativeFiberSlotOutcome {
        let now = dreamvm_timer::now_ms();
        match desire {
            Desire::SystemLimit => {
                self.terminate_process(pid, ExitReason::SystemLimit);
                NativeFiberSlotOutcome::Yielded
            }
            Desire::SleepMs(ms) => {
                self.restore_fiber_park(pid, NativeFiberPark::Sleep(now.saturating_add(ms)));
                NativeFiberSlotOutcome::Yielded
            }
            Desire::StartupTerminal => {
                self.restore_fiber_park(pid, NativeFiberPark::StartupWaiting);
                NativeFiberSlotOutcome::Yielded
            }
            Desire::DecodeYield => NativeFiberSlotOutcome::Continue {
                resume: Resume::EffectDone,
                cost: 1,
            },
            Desire::MailboxAny { deadline_ms } => self
                .resolve_native_fiber_recv_any(
                    pid,
                    deadline_ms.map(|ms| now.saturating_add(ms)),
                    now,
                    progressed,
                )
                .map_or(NativeFiberSlotOutcome::Yielded, |resume| {
                    NativeFiberSlotOutcome::Continue { resume, cost: 1 }
                }),
            Desire::MailboxRefs { refs, deadline_ms } => self
                .resolve_native_fiber_recv_refs(
                    pid,
                    refs,
                    deadline_ms.map(|ms| now.saturating_add(ms)),
                    now,
                    progressed,
                )
                .map_or(NativeFiberSlotOutcome::Yielded, |resume| {
                    NativeFiberSlotOutcome::Continue { resume, cost: 1 }
                }),
            Desire::SelfPid => NativeFiberSlotOutcome::Continue {
                resume: Resume::SelfPid(pid.clone()),
                cost: 1,
            },
            Desire::ArmPgMask => {
                self.with_resident_mut(pid, |process| {
                    process.flags.arm_kernel(dreamvm_process::KernelMask::PG);
                });
                NativeFiberSlotOutcome::Continue {
                    resume: Resume::EffectDone,
                    cost: 1,
                }
            }
            Desire::MonitorNodes => {
                self.with_resident_mut(pid, |process| {
                    process
                        .flags
                        .monitor_nodes_subscribe(dreamvm_process::MonitorNodesOpts::NATIVE_FULL);
                    process.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                });
                NativeFiberSlotOutcome::Continue {
                    resume: Resume::NodeSnapshot(Vec::new()),
                    cost: 1,
                }
            }
            Desire::TrapSignal { .. } => NativeFiberSlotOutcome::Continue {
                resume: Resume::EffectSignalUnsupported,
                cost: 1,
            },
            Desire::Apply { .. } => NativeFiberSlotOutcome::Continue {
                resume: Resume::ApplyResult(Err(dreamvm_messaging::ProcessApplyError::Unavailable)),
                cost: 1,
            },
            Desire::Eval { .. } => NativeFiberSlotOutcome::Continue {
                resume: Resume::EvalUnavailable,
                cost: 1,
            },
            Desire::Send { dest, msg } => self
                .advance_selected_native_fiber_send(
                    pid,
                    PendingNativeFiberSend {
                        dest,
                        source: Some(PendingNativeFiberSendSource::Recipe(msg)),
                    },
                    progressed,
                )
                .flatten()
                .map_or(NativeFiberSlotOutcome::Yielded, |resume| {
                    NativeFiberSlotOutcome::Continue { resume, cost: 1 }
                }),
            Desire::Link { target } => {
                let (ack, receiver) = ProcessEffectAck::channel();
                self.apply_host_op(HostOp::Link {
                    from: pid.clone(),
                    to: target,
                    deferred: false,
                    ack: Some(ack),
                });
                self.resolve_native_fiber_relationship_ack(
                    pid,
                    NativeFiberRelationshipEffect::Link,
                    receiver,
                )
                .map_or(NativeFiberSlotOutcome::Yielded, |resume| {
                    NativeFiberSlotOutcome::Continue { resume, cost: 1 }
                })
            }
            Desire::Unlink { target } => {
                let (ack, receiver) = ProcessEffectAck::channel();
                self.apply_host_op(HostOp::Unlink {
                    from: pid.clone(),
                    to: target,
                    ack: Some(ack),
                });
                self.resolve_native_fiber_relationship_ack(
                    pid,
                    NativeFiberRelationshipEffect::Unlink,
                    receiver,
                )
                .map_or(NativeFiberSlotOutcome::Yielded, |resume| {
                    NativeFiberSlotOutcome::Continue { resume, cost: 1 }
                })
            }
            Desire::Exit { target, reason } => {
                if target.local_parts(self.state.identity_domain()).is_none() {
                    NativeFiberSlotOutcome::Continue {
                        resume: Resume::EffectRemoteUnsupported,
                        cost: 1,
                    }
                } else {
                    self.restore_fiber_park(
                        pid,
                        NativeFiberPark::Exit(PendingNativeFiberExit {
                            target,
                            source: Some(PendingNativeFiberSendSource::Recipe(reason)),
                        }),
                    );
                    NativeFiberSlotOutcome::Yielded
                }
            }
            Desire::Monitor { target, ref_ } => {
                let (ack, receiver) = ProcessEffectAck::channel();
                self.apply_host_op(HostOp::Monitor {
                    from: pid.clone(),
                    target: HostMonitorTarget::Pid(target),
                    ref_,
                    deferred: false,
                    ack: Some(ack),
                });
                self.resolve_native_fiber_relationship_ack(
                    pid,
                    NativeFiberRelationshipEffect::Monitor,
                    receiver,
                )
                .map_or(NativeFiberSlotOutcome::Yielded, |resume| {
                    NativeFiberSlotOutcome::Continue { resume, cost: 1 }
                })
            }
            Desire::Demonitor { ref_ } => {
                let (ack, receiver) = ProcessEffectAck::channel();
                self.apply_host_op(HostOp::Demonitor {
                    from: pid.clone(),
                    ref_,
                    ack: Some(ack),
                });
                self.resolve_native_fiber_relationship_ack(
                    pid,
                    NativeFiberRelationshipEffect::Demonitor,
                    receiver,
                )
                .map_or(NativeFiberSlotOutcome::Yielded, |resume| {
                    NativeFiberSlotOutcome::Continue { resume, cost: 1 }
                })
            }
            Desire::ArmTimer {
                dest,
                when,
                msg,
                wrapped,
            } => {
                let park =
                    self.start_selected_native_fiber_timer_arm(pid, now, dest, when, msg, wrapped);
                self.restore_fiber_park(pid, park);
                NativeFiberSlotOutcome::Yielded
            }
            Desire::AccessTimer { ref_, cancel } => {
                let remaining = self.state_mut().access_native_timer(&ref_, cancel);
                if cancel && remaining.is_some() {
                    self.forget_selected_native_timer_owner(&ref_);
                }
                NativeFiberSlotOutcome::Continue {
                    resume: Resume::TimerAccess(remaining),
                    cost: 1,
                }
            }
            Desire::Request {
                server,
                req,
                deadline,
            } => {
                let mut destinations = Vec::new();
                let result = if destinations.try_reserve_exact(1).is_err() {
                    Err(Resume::ProcessRequest(Err(
                        dreamvm_messaging::ProcessCallError::EncodingUnavailable,
                    )))
                } else {
                    destinations.push(server);
                    self.start_fiber_requests(pid, destinations, req, deadline, false)
                };
                match result {
                    Ok(()) => {
                        self.restore_fiber_park(pid, NativeFiberPark::Requests);
                        NativeFiberSlotOutcome::Yielded
                    }
                    Err(resume) => NativeFiberSlotOutcome::Continue { resume, cost: 1 },
                }
            }
            Desire::Requests {
                servers,
                req,
                deadline,
            } => {
                let mut destinations = Vec::new();
                let result = if destinations.try_reserve_exact(servers.len()).is_err() {
                    Err(Resume::ProcessRequestsUnavailable)
                } else {
                    destinations.extend(servers.into_iter().map(dreamvm_messaging::Dest::Pid));
                    self.start_fiber_requests(pid, destinations, req, deadline, true)
                };
                match result {
                    Ok(()) => {
                        self.restore_fiber_park(pid, NativeFiberPark::Requests);
                        NativeFiberSlotOutcome::Yielded
                    }
                    Err(resume) => NativeFiberSlotOutcome::Continue { resume, cost: 1 },
                }
            }
            Desire::ResolveName { .. } => NativeFiberSlotOutcome::Continue {
                resume: Resume::CallUnroutable,
                cost: 1,
            },
        }
    }

    /// Poll a selected native fiber and install its recipe against the exact
    /// leased ProcessHeap. The result reason enters the common selected
    /// owner-exit terminal only after the complete root inventory is held.
    #[cfg(not(feature = "beam"))]
    fn poll_selected_native_fiber_under_exact_lease(
        &mut self,
        pid: &DreamPid,
        resume: Option<Resume>,
    ) -> NativeFiberPoll {
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            reply_scope,
            ..
        } = self;
        let mut lease = residents
            .lease_pid(pid)
            .expect("an installed native fiber has coherent resident authority")
            .expect("an installed native fiber retains its exact resident");
        assert_eq!(
            lease.execution_kind(),
            ResidentExecutionKind::Fiber,
            "only an exact native-fiber resident may drive a native fiber"
        );
        if lease.process().has_deferred_message_builders() {
            lease.finish_parked();
            return NativeFiberPoll::Deferred;
        }
        let (polled, desire) = {
            let fiber = fibers
                .get_mut(pid)
                .expect("the exact fiber remains installed");
            if let Some(resume) = resume {
                fiber.resume = resume;
            }
            dreamvm_fiber::channel::install_scoped_with_pid(
                std::mem::replace(&mut fiber.resume, Resume::Start),
                reply_scope.clone(),
                pid.clone(),
            );
            let mut context = Context::from_waker(noop_waker_ref());
            let polled = Pin::new(&mut fiber.future).poll(&mut context);
            let desire = dreamvm_fiber::channel::take_down();
            if matches!(&polled, Poll::Ready(_)) {
                // A returned or unwound coroutine has no suspended user
                // frames. With no retained request group and with Resume
                // already consumed above, it has no opaque process roots.
                fiber.completed_without_live_roots = desire.is_none()
                    && fiber.requests.is_none()
                    && matches!(&fiber.resume, Resume::Start)
                    && matches!(&fiber.park, NativeFiberPark::Ready);
            }
            (polled, desire)
        };
        let completion = match polled {
            Poll::Pending => {
                let desire = desire.expect("a pending fiber must record a desire");
                lease.finish_parked();
                return NativeFiberPoll::Pending(desire);
            }
            Poll::Ready(completion) => completion,
        };
        let directory = lease.address().directory_generation();
        let holder = native_selected_holder_root_authority(
            ResidentExecutionKind::Fiber,
            pid,
            directory,
            host_attachments,
            fibers,
        )
        .expect("a completed fiber retains its exact holder root proof");
        let term_lease = state.term_domain_lease();
        let atom_table = state.atom_table();
        let state_roots = state.gc_root_authorities();
        let settled = lease.with_native_selected_action_gc_scope(
            |process, mut heap_scope, store_roots, _action| {
                let dreamvm_error::TrapCompletion::Resume(recipe) = completion;
                let mut destination = NativeFiberExitResumeDestination {
                    install: Some(|class, owned, plan| {
                        build_native_selected_process_exit_reason(
                            process,
                            &mut heap_scope,
                            term_lease,
                            atom_table,
                            state_roots,
                            store_roots,
                            holder,
                            class,
                            owned,
                            plan,
                        )
                    }),
                    reason: None,
                    literal_area_admissions:
                        dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
                    retirement_incident: false,
                };
                let mut context = dreamvm_error::ResumeContext::new(&mut destination);
                let resumed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    recipe.resume(&mut context)
                }));
                let reductions = context.take_reductions();
                let terminal = context.into_terminal();
                let (reason, literal_area_admissions) = match terminal {
                    dreamvm_error::ResumeContextTerminal::Returned
                    | dreamvm_error::ResumeContextTerminal::Raised => (
                        destination.reason.take().unwrap_or(ExitReason::SystemLimit),
                        std::mem::take(&mut destination.literal_area_admissions),
                    ),
                    dreamvm_error::ResumeContextTerminal::Failed
                    | dreamvm_error::ResumeContextTerminal::Continued
                    | dreamvm_error::ResumeContextTerminal::Unattempted => {
                        let _ = destination.reason.take();
                        drop(std::mem::take(&mut destination.literal_area_admissions));
                        (
                            ExitReason::SystemLimit,
                            dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
                        )
                    }
                };
                let reason = if destination.retirement_incident {
                    ExitReason::SystemLimit
                } else {
                    reason
                };
                #[allow(
                    clippy::drop_non_drop,
                    reason = "end the resume destination's exclusive process and heap loans before charging completed work"
                )]
                drop(destination);
                // Native fibers charge the canonical reduction count directly.
                // The BEAM latency policy also uses identity cost scaling.
                process.reductions = process.reductions.saturating_add(u64::from(reductions));
                let incident = resumed.err();
                (reason, literal_area_admissions, incident)
            },
        );
        lease.finish_parked();
        let (reason, literal_area_admissions, incident) = settled.unwrap_or((
            ExitReason::SystemLimit,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
            None,
        ));
        let selected = self
            .select_resident_exit_with_mode(pid, reason, ResidentExitMode::Ordinary, incident, None)
            .expect("a completed fiber retains its exact selected exit owner");
        match selected {
            ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_resident_terminal(selected);
                drop(literal_area_admissions);
            }
            ResidentTerminalStart::Prepared(prepared) => {
                self.finish_prepared_selected_resident_terminal(prepared);
                drop(literal_area_admissions);
            }
            ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing => {
                drop(literal_area_admissions);
            }
        }
        NativeFiberPoll::Closed
    }

    /// Detach the next native fiber message while its exact resident and heap
    /// are jointly lent to the selected mailbox terminal.
    #[cfg(not(feature = "beam"))]
    pub(super) fn take_selected_native_fiber_message(
        &mut self,
        pid: &DreamPid,
    ) -> dreamvm_process::ResidentNativeMailboxTakeOutcome<Option<OwnedTerm>> {
        let Self {
            state, residents, ..
        } = self;
        residents
            .claim_current_thread()
            .expect("a native fiber mailbox take runs on its Store home");
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("an installed native fiber retains Store identity")
        else {
            return dreamvm_process::ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Ok(None),
            };
        };
        assert_eq!(lease.execution_kind(), ResidentExecutionKind::Fiber);
        let key = LocalPidKey::validated(state.identity_domain(), pid)
            .expect("a native fiber belongs to this VM");
        let mut detach_retirement = None;
        let taken = lease.with_exact_resident(|resident, mut heap_scope| {
            let (process, metadata) = resident.split();
            let current = CurrentResident::new(pid, &key, state.identity_domain(), process);
            let term_context = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::CurrentMetadata { metadata },
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            ResidentOps::with_callbacks_with_current_heap_and_native_mailbox_detach_retirement(
                &mut context,
                &ResidentCallbackContext::CALLBACKS,
                current,
                &term_context,
                &mut detach_retirement,
                |residents| {
                    dreamvm_rust_process::take_native_message_with_residents(residents, pid)
                },
            )
        });
        lease.finish_parked();
        if let Some(retirement) = detach_retirement
            && let Err(payload) = retirement.retire()
        {
            crate::host_attachment::retire_panic_contained(payload);
        }
        dreamvm_process::ResidentNativeMailboxTakeOutcome {
            work_performed: taken.work_performed,
            result: taken.result.map(|message| {
                message.map(|(message, token)| {
                    if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop(token);
                        }))
                    {
                        crate::host_attachment::retire_panic_contained(payload);
                    }
                    message
                })
            }),
        }
    }

    /// Advance one process-owned independent ref scan. A matching payload and
    /// live trace label detach under the same exact resident/heap lease before
    /// the inbox coordinate is removed; unrelated messages remain in place.
    #[cfg(not(feature = "beam"))]
    fn take_selected_native_fiber_ref_message(
        &mut self,
        pid: &DreamPid,
        refs: &[DreamRef],
    ) -> dreamvm_process::ResidentNativeMailboxTakeOutcome<
        Option<(
            OwnedTerm,
            usize,
            dreamvm_process::ResidentFiberReceiveMatchKind,
        )>,
    > {
        self.residents
            .claim_current_thread()
            .expect("a native fiber ref scan runs on its Store home");
        let term_lease = self.state.term_domain_lease();
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .expect("an installed native fiber retains Store identity")
        else {
            return dreamvm_process::ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Ok(None),
            };
        };
        let mut detach_retirement = None;
        assert_eq!(lease.execution_kind(), ResidentExecutionKind::Fiber);
        let taken = lease.with_exact_resident(|mut resident, mut heap_scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
            terms.take_native_mailbox_matching_owned_with_kind(
                resident.process_mut(),
                term_lease,
                refs,
                super::REQUEST_SERVICE_WORK,
                &mut detach_retirement,
            )
        });
        lease.finish_parked();
        if let Some(retirement) = detach_retirement
            && let Err(payload) = retirement.retire()
        {
            crate::host_attachment::retire_panic_contained(payload);
        }
        dreamvm_process::ResidentNativeMailboxTakeOutcome {
            work_performed: taken.work_performed,
            result: taken.result.map(|message| {
                message.map(|(message, watched_index, kind, token)| {
                    if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop(token);
                        }))
                    {
                        crate::host_attachment::retire_panic_contained(payload);
                    }
                    (message, watched_index, kind)
                })
            }),
        }
    }

    #[cfg(not(feature = "beam"))]
    fn clear_selected_native_fiber_ref_scan(&mut self, pid: &DreamPid) {
        let _ = self.with_resident_mut(
            pid,
            dreamvm_process::Process::clear_selected_native_ref_scan,
        );
    }

    #[cfg(not(feature = "beam"))]
    fn advance_selected_native_fiber_exit(
        &mut self,
        pid: &DreamPid,
        mut pending: PendingNativeFiberExit,
        progressed: &mut bool,
    ) -> Option<Option<Resume>> {
        use dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure;

        let source = pending
            .source
            .take()
            .expect("one parked fiber exit retains its exact source");
        let reason = match source {
            PendingNativeFiberSendSource::Recipe(recipe) => {
                let (owned, plan) = recipe.into_parts();
                pending.source = Some(PendingNativeFiberSendSource::Build { owned, plan });
                *progressed = true;
                self.restore_fiber_park(pid, NativeFiberPark::Exit(pending));
                return None;
            }
            PendingNativeFiberSendSource::Build { owned, plan } => {
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.state.term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
                ) {
                    Ok((reason, false)) => reason,
                    Ok((reason, true)) => {
                        if let Some(incident) = retire_selected_send_values(reason) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        self.terminate_process(pid, ExitReason::SystemLimit);
                        return None;
                    }
                    Err(OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                        pending.source = Some(PendingNativeFiberSendSource::Build { owned, plan });
                        *progressed = true;
                        self.restore_fiber_park(pid, NativeFiberPark::Exit(pending));
                        return None;
                    }
                    Err(OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                        self.terminate_process(pid, ExitReason::SystemLimit);
                        return None;
                    }
                }
            }
            PendingNativeFiberSendSource::Owned(reason) => reason,
        };
        if self.with_resident_mut(pid, |process| process.has_selected_seq_trace_token())
            != Some(false)
        {
            if let Some(incident) = retire_selected_send_values(reason) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            self.terminate_process(pid, ExitReason::SystemLimit);
            return None;
        }
        match self.publish_selected_host_exit(
            &pending.target,
            pid,
            reason.clone(),
            pending.target == *pid,
        ) {
            SelectedInboundExitPublication::Retry => {
                pending.source = Some(PendingNativeFiberSendSource::Owned(reason));
                *progressed = true;
                self.restore_fiber_park(pid, NativeFiberPark::Exit(pending));
                None
            }
            SelectedInboundExitPublication::Settled {
                retirement_incident: false,
                incident: None,
            } => {
                if let Some(incident) = retire_selected_send_values(reason) {
                    crate::host_attachment::retire_panic_contained(incident);
                    self.terminate_process(pid, ExitReason::SystemLimit);
                    return None;
                }
                if pending.target == *pid {
                    self.restore_fiber_park(pid, NativeFiberPark::SelfExitAwaitSignal);
                    None
                } else {
                    Some(Some(Resume::EffectDone))
                }
            }
            SelectedInboundExitPublication::Settled {
                retirement_incident,
                incident,
            }
            | SelectedInboundExitPublication::Fatal {
                retirement_incident,
                incident,
            } => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::native_fiber",
                        "selected exit source retirement contained a panic"
                    );
                }
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if let Some(incident) = retire_selected_send_values(reason) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.terminate_process(pid, ExitReason::SystemLimit);
                None
            }
        }
    }

    /// Advance a native fiber send without releasing its source before the
    /// selected destination publication has crossed the allocation gates.
    #[cfg(not(feature = "beam"))]
    fn advance_selected_native_fiber_send(
        &mut self,
        pid: &DreamPid,
        mut pending: PendingNativeFiberSend,
        progressed: &mut bool,
    ) -> Option<Option<Resume>> {
        use dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure;

        let source = pending
            .source
            .take()
            .expect("one parked fiber send retains its exact source");
        let (owned, plan) = match source {
            PendingNativeFiberSendSource::Recipe(recipe) => recipe.into_parts(),
            PendingNativeFiberSendSource::Build { owned, plan } => (owned, plan),
            PendingNativeFiberSendSource::Owned(message) => {
                // Jump straight to routing when Owned was already materialized.
                return self
                    .finish_selected_native_fiber_send_route(pid, pending, message, progressed);
            }
        };
        let message = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            self.state.term_domain_lease(),
            owned,
            plan,
            |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
        ) {
            Ok((message, false)) => message,
            Ok((message, true)) => {
                if let Some(incident) = retire_selected_send_values(message) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.terminate_process(pid, ExitReason::SystemLimit);
                return None;
            }
            Err(OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                pending.source = Some(PendingNativeFiberSendSource::Build { owned, plan });
                *progressed = true;
                self.restore_fiber_park(pid, NativeFiberPark::Send(pending));
                return None;
            }
            Err(OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                self.terminate_process(pid, ExitReason::SystemLimit);
                return None;
            }
        };
        self.finish_selected_native_fiber_send_route(pid, pending, message, progressed)
    }

    #[cfg(not(feature = "beam"))]
    fn finish_selected_native_fiber_send_route(
        &mut self,
        pid: &DreamPid,
        pending: PendingNativeFiberSend,
        message: OwnedTerm,
        progressed: &mut bool,
    ) -> Option<Option<Resume>> {
        use dreamvm_messaging::Dest;
        let retry = |this: &mut Self,
                     mut pending: PendingNativeFiberSend,
                     message,
                     progressed: &mut bool| {
            pending.source = Some(PendingNativeFiberSendSource::Owned(message));
            *progressed = true;
            this.restore_fiber_park(pid, NativeFiberPark::Send(pending));
            None
        };
        let target = match &pending.dest {
            Dest::Pid(target) if target.local_parts(self.state.identity_domain()).is_some() => {
                Some((target.clone(), None))
            }
            Dest::Name(name) => self
                .state
                .whereis_name(&AtomIndex::pack(name.clone(), 0, 0))
                .and_then(|entry| match entry {
                    RegName::Pid(target) => Some((target, None)),
                    RegName::Port(_) => None,
                }),
            Dest::NameOnNode(name, node) if self.state.is_local_node(node.as_atom()) => self
                .state
                .whereis_name(&AtomIndex::pack(name.clone(), 0, 0))
                .and_then(|entry| match entry {
                    RegName::Pid(target) => Some((target, None)),
                    RegName::Port(_) => None,
                }),
            Dest::Alias(alias) if alias.local_parts(self.state.identity_domain()).is_some() => {
                if let Some(target) = self.state.resolve_alias(alias) {
                    Some((target, Some(alias.clone())))
                } else {
                    let reservation = match self.state.reserve_selected_channel_alias(alias) {
                        Ok(reservation) => reservation,
                        Err(()) => return retry(self, pending, message, progressed),
                    };
                    let callback_incident = if let Some(sender) =
                        reservation.and_then(|reservation| reservation.commit())
                    {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            sender.send_owned(message.clone())
                        }))
                        .err()
                    } else {
                        None
                    };
                    let retirement_incident = retire_selected_send_values(message);
                    let failed = callback_incident.is_some() || retirement_incident.is_some();
                    if let Some(incident) = callback_incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if let Some(incident) = retirement_incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if failed {
                        self.terminate_process(pid, ExitReason::SystemLimit);
                        return None;
                    }
                    return Some(Some(Resume::EffectDone));
                }
            }
            Dest::Pid(_)
            | Dest::NameOnNode(_, _)
            | Dest::Alias(_)
            | Dest::Global(_)
            | Dest::Via(_, _) => None,
        };
        let Some((target, alias)) = target else {
            if let Some(incident) = retire_selected_send_values(message) {
                crate::host_attachment::retire_panic_contained(incident);
                self.terminate_process(pid, ExitReason::SystemLimit);
                return None;
            }
            return Some(Some(Resume::EffectDone));
        };
        if self.with_resident_mut(pid, |process| process.has_selected_seq_trace_token())
            != Some(false)
        {
            if let Some(incident) = retire_selected_send_values(message) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            self.terminate_process(pid, ExitReason::SystemLimit);
            return None;
        }
        let route = match self.state.prepare_resident_delivery_route(&target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                if let Some(incident) = retire_selected_send_values(message) {
                    crate::host_attachment::retire_panic_contained(incident);
                    self.terminate_process(pid, ExitReason::SystemLimit);
                    return None;
                }
                return Some(Some(Resume::EffectDone));
            }
            Err(()) => return retry(self, pending, message, progressed),
        };
        let mut roles = Vec::new();
        if roles.try_reserve_exact(1).is_err() {
            return retry(self, pending, message, progressed);
        }
        let payload =
            dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message.clone());
        let delivery = if let Some(alias) = alias {
            match route.prepare_signal_recipe_recover(payload.into_alias_signal_with_storage(
                alias,
                dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                false,
                roles,
            )) {
                Ok(delivery) => delivery,
                Err((route, recipe)) => {
                    if let Some(incident) = retire_selected_send_values((route, recipe)) {
                        crate::host_attachment::retire_panic_contained(incident);
                        self.terminate_process(pid, ExitReason::SystemLimit);
                        return None;
                    }
                    return retry(self, pending, message, progressed);
                }
            }
        } else {
            match route.prepare_user_message_recover(payload.into_local_message_with_storage(
                false,
                dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                roles,
            )) {
                Ok(delivery) => delivery,
                Err((route, staged)) => {
                    if let Some(incident) = retire_selected_send_values((route, staged)) {
                        crate::host_attachment::retire_panic_contained(incident);
                        self.terminate_process(pid, ExitReason::SystemLimit);
                        return None;
                    }
                    return retry(self, pending, message, progressed);
                }
            }
        };
        let publication = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        });
        let retirement = retire_selected_send_values(message);
        if let Err(incident) = publication {
            crate::host_attachment::retire_panic_contained(incident);
            if let Some(later) = retirement {
                crate::host_attachment::retire_panic_contained(later);
            }
            self.terminate_process(pid, ExitReason::SystemLimit);
            return None;
        }
        if let Some(incident) = retirement {
            crate::host_attachment::retire_panic_contained(incident);
            self.terminate_process(pid, ExitReason::SystemLimit);
            return None;
        }
        Some(Some(Resume::EffectDone))
    }

    #[cfg(not(feature = "beam"))]
    fn resolve_fiber_wake(
        &mut self,
        pid: &DreamPid,
        progressed: &mut bool,
    ) -> Option<Option<Resume>> {
        self.local_pid_key(pid)?;
        let park = {
            let fiber = self.fibers.get_mut(pid)?;
            std::mem::replace(&mut fiber.park, NativeFiberPark::Ready)
        };
        let now = dreamvm_timer::now_ms();
        match park {
            NativeFiberPark::Requests => {
                match self.drive_fiber_requests(pid) {
                    FiberRequestDrive::Ready {
                        resume,
                        work_performed,
                    } => {
                        *progressed |= work_performed != 0;
                        return Some(Some(resume));
                    }
                    FiberRequestDrive::Retry { work_performed } => {
                        *progressed |= work_performed != 0;
                        *progressed = true;
                    }
                    FiberRequestDrive::Waiting { work_performed } => {
                        *progressed |= work_performed != 0;
                    }
                }
                self.restore_fiber_park(pid, NativeFiberPark::Requests);
                None
            }
            NativeFiberPark::Ready => Some(None),
            #[cfg(not(feature = "beam"))]
            NativeFiberPark::StartupWaiting => {
                self.restore_fiber_park(pid, NativeFiberPark::StartupWaiting);
                None
            }
            #[cfg(not(feature = "beam"))]
            NativeFiberPark::StartupReleased => Some(Some(Resume::StartupReleased)),
            NativeFiberPark::Sleep(deadline) if now >= deadline => Some(Some(Resume::TimerFired)),
            NativeFiberPark::Sleep(deadline) => {
                self.restore_fiber_park(pid, NativeFiberPark::Sleep(deadline));
                None
            }
            NativeFiberPark::RecvAny(deadline) => self
                .resolve_native_fiber_recv_any(pid, deadline, now, progressed)
                .map(Some),

            NativeFiberPark::RecvRefs { refs, deadline } => self
                .resolve_native_fiber_recv_refs(pid, refs, deadline, now, progressed)
                .map(Some),

            NativeFiberPark::Send(pending) => {
                self.advance_selected_native_fiber_send(pid, pending, progressed)
            }

            NativeFiberPark::Exit(pending) => {
                self.advance_selected_native_fiber_exit(pid, pending, progressed)
            }

            NativeFiberPark::SelfExitAwaitSignal => {
                if self.with_resident(pid, |process| process.has_pending_signals()) == Some(true) {
                    self.restore_fiber_park(pid, NativeFiberPark::SelfExitAwaitSignal);
                    None
                } else if self.resident_is_alive(pid) {
                    Some(Some(Resume::EffectDone))
                } else {
                    None
                }
            }

            NativeFiberPark::RelationshipAck { effect, receiver } => self
                .resolve_native_fiber_relationship_ack(pid, effect, receiver)
                .map(Some),

            NativeFiberPark::TimerArm(pending) => {
                self.advance_selected_native_fiber_timer_arm(pid, pending, progressed)
            }
        }
    }

    #[cfg(not(feature = "beam"))]
    fn resolve_native_fiber_recv_any(
        &mut self,
        pid: &DreamPid,
        deadline: Option<u64>,
        now: u64,
        progressed: &mut bool,
    ) -> Option<Resume> {
        let take = self.take_selected_native_fiber_message(pid);
        *progressed |= take.work_performed != 0;
        let message = match take.result {
            Ok(message) => message,
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending) => {
                *progressed = true;
                self.restore_fiber_park(pid, NativeFiberPark::RecvAny(deadline));
                return None;
            }
            Err(
                dreamvm_process::ResidentNativeMailboxTakeFailure::SlotOccupied
                | dreamvm_process::ResidentNativeMailboxTakeFailure::Detach(_)
                | dreamvm_process::ResidentNativeMailboxTakeFailure::ColdState(_)
                | dreamvm_process::ResidentNativeMailboxTakeFailure::StaleCandidate,
            ) => {
                self.restore_fiber_park(pid, NativeFiberPark::RecvAny(deadline));
                return None;
            }
            Err(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Term(_)
                | dreamvm_process::ResidentNativeMailboxTakeFailure::Projection(_),
            ) => {
                panic!("a selected native mailbox entry retains a valid resident term");
            }
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Dictionary) => {
                unreachable!("ordinary native receive does not detach dictionary metadata")
            }
        };
        if let Some(message) = message {
            Some(Resume::Message(message))
        } else if deadline.is_some_and(|deadline| now >= deadline) {
            Some(Resume::TimedOut)
        } else {
            self.restore_fiber_park(pid, NativeFiberPark::RecvAny(deadline));
            None
        }
    }

    #[cfg(not(feature = "beam"))]
    fn resolve_native_fiber_recv_refs(
        &mut self,
        pid: &DreamPid,
        refs: Vec<DreamRef>,
        deadline: Option<u64>,
        now: u64,
        progressed: &mut bool,
    ) -> Option<Resume> {
        let taken = self.take_selected_native_fiber_ref_message(pid, &refs);
        *progressed |= taken.work_performed != 0;
        match taken.result {
            Ok(Some((message, _watched_index, _kind))) => Some(Resume::Message(message)),
            Ok(None) if deadline.is_some_and(|deadline| now >= deadline) => {
                self.clear_selected_native_fiber_ref_scan(pid);
                Some(Resume::TimedOut)
            }
            Ok(None) => {
                self.restore_fiber_park(pid, NativeFiberPark::RecvRefs { refs, deadline });
                None
            }
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending) => {
                *progressed = true;
                self.restore_fiber_park(pid, NativeFiberPark::RecvRefs { refs, deadline });
                None
            }
            Err(
                dreamvm_process::ResidentNativeMailboxTakeFailure::SlotOccupied
                | dreamvm_process::ResidentNativeMailboxTakeFailure::Detach(_)
                | dreamvm_process::ResidentNativeMailboxTakeFailure::ColdState(_)
                | dreamvm_process::ResidentNativeMailboxTakeFailure::StaleCandidate,
            ) => {
                self.restore_fiber_park(pid, NativeFiberPark::RecvRefs { refs, deadline });
                None
            }
            Err(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Term(_)
                | dreamvm_process::ResidentNativeMailboxTakeFailure::Projection(_),
            ) => {
                panic!("a selected native ref candidate retains a valid resident term");
            }
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Dictionary) => {
                unreachable!("native ref receive does not detach dictionary metadata")
            }
        }
    }

    #[cfg(not(feature = "beam"))]
    fn resolve_native_fiber_relationship_ack(
        &mut self,
        pid: &DreamPid,
        effect: NativeFiberRelationshipEffect,
        mut receiver: tokio::sync::oneshot::Receiver<
            Result<ProcessEffectOutcome, ProcessEffectError>,
        >,
    ) -> Option<Resume> {
        match receiver.try_recv() {
            Ok(Ok(ProcessEffectOutcome::Demonitored(active)))
                if matches!(effect, NativeFiberRelationshipEffect::Demonitor) =>
            {
                Some(Resume::Demonitored(active))
            }
            Ok(Ok(ProcessEffectOutcome::Done)) => Some(Resume::EffectDone),
            Ok(Err(ProcessEffectError::NoProcess)) => Some(Resume::EffectNoProcess),
            Ok(Err(ProcessEffectError::RemoteUnsupported)) => Some(Resume::EffectRemoteUnsupported),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                self.restore_fiber_park(pid, NativeFiberPark::RelationshipAck { effect, receiver });
                None
            }
            Ok(Ok(_)) | Ok(Err(_)) | Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                self.terminate_process(pid, ExitReason::SystemLimit);
                None
            }
        }
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn restore_fiber_park(&mut self, pid: &DreamPid, park: NativeFiberPark) {
        if let Some(fiber) = self.fibers.get_mut(pid) {
            fiber.park = park;
        }
    }

    /// Freeze a selected native timer's local route and deadline before any
    /// payload build. The pending source stays on the fiber until publication.
    #[cfg(not(feature = "beam"))]
    fn start_selected_native_fiber_timer_arm(
        &mut self,
        pid: &DreamPid,
        now: u64,
        dest: dreamvm_messaging::Dest,
        when: TimerDeadline,
        message: dreamvm_nif::EncodeRecipe,
        wrapped: bool,
    ) -> NativeFiberPark {
        use dreamvm_messaging::Dest;

        let destination = match dest {
            Dest::Pid(target) if target.local_parts(self.state().identity_domain()).is_some() => {
                dreamvm_timer::SelectedTimerDestination::Pid(target)
            }
            Dest::Name(name) => dreamvm_timer::SelectedTimerDestination::Name(name),
            Dest::NameOnNode(name, node) if self.state().is_local_node(node.as_atom()) => {
                dreamvm_timer::SelectedTimerDestination::Name(name)
            }
            rejected => {
                if let Some(incident) = retire_selected_send_values((rejected, message)) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.fibers
                    .get_mut(pid)
                    .expect("the requesting native fiber remains installed")
                    .resume = Resume::EffectRemoteUnsupported;
                return NativeFiberPark::Ready;
            }
        };
        let deadline = match when {
            TimerDeadline::After(delay_ms) => now.saturating_add(delay_ms),
            TimerDeadline::At(deadline_ms) => deadline_ms,
        };
        let timer_ref = self.state().reserve_selected_timer_ref();
        let kind = if wrapped {
            dreamvm_timer::DeliveryKind::Wrapped
        } else {
            dreamvm_timer::DeliveryKind::Bare
        };
        NativeFiberPark::TimerArm(
            crate::selected_timer_arm::PendingResidentFiberTimerArm::new(
                destination,
                deadline,
                timer_ref,
                kind,
                message,
            ),
        )
    }

    /// Build one timer payload under the exact native resident and its full
    /// selected root inventory. An allocation refusal returns the original
    /// owned roles and plan to the parked fiber without publishing a timer.
    #[cfg(not(feature = "beam"))]
    fn build_selected_native_fiber_timer_source(
        &mut self,
        pid: &DreamPid,
        source: crate::selected_timer_arm::PendingNativeResidentSendSource,
    ) -> RunningNativeEncodeBuild {
        use crate::selected_timer_arm::PendingNativeResidentSendSource;
        use dreamvm_gc::{
            ProcessRecoverableOwnedTermBuildFailure,
            ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure,
        };

        let (owned, plan) = match source {
            PendingNativeResidentSendSource::Encode(recipe) => recipe.into_parts(),
            PendingNativeResidentSendSource::Build { owned, plan } => (owned, plan),
            #[cfg(feature = "beam")]
            PendingNativeResidentSendSource::Owned(source) => {
                return RunningNativeEncodeBuild::Ready {
                    source,
                    retirement_incident: false,
                };
            }
        };
        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            ..
        } = self;
        let Some(mut lease) = residents.lease_pid(pid).ok().flatten() else {
            if let Some(incident) = retire_selected_send_values((owned.take(), plan.take())) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return RunningNativeEncodeBuild::Fatal(None);
        };
        if lease.execution_kind() != ResidentExecutionKind::Fiber {
            let _ = lease.restore_origin();
            if let Some(incident) = retire_selected_send_values((owned.take(), plan.take())) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return RunningNativeEncodeBuild::Fatal(None);
        }
        let holder = native_selected_holder_root_authority(
            ResidentExecutionKind::Fiber,
            pid,
            lease.address().directory_generation(),
            host_attachments,
            fibers,
        )
        .expect("a parked selected fiber retains its exact holder root proof");
        let term_lease = state.term_domain_lease();
        let atom_table = state.atom_table();
        let state_roots = state.gc_root_authorities();
        let mut detach_retirement = None;
        let built = lease.with_native_selected_action_gc_scope(
            |process, mut heap_scope, store_roots, _action| {
                let mut retained_zero_roots = None;
                let installer = heap_scope.prepare_guarded_owned_term_term_build(
                    term_lease,
                    &mut owned,
                    &mut plan,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                    |admission| {
                        let (mut roots, zero, refresh) = admit_native_selected_process_roots(
                            process,
                            state_roots,
                            store_roots,
                            holder,
                            admission,
                            NativeSelectedRootOrder::ProcessVisit,
                        )?;
                        roots.retain_post_rewrite(refresh);
                        retained_zero_roots = Some(zero);
                        Ok::<_, NativeSelectedRootAdmissionFailure>(roots)
                    },
                );
                let installer = match installer {
                    Ok(installer) => installer,
                    Err(
                        PreparationFailure::Inventory(
                            NativeSelectedRootAdmissionFailure::Allocation,
                        )
                        | PreparationFailure::RootScratchAllocationFailure,
                    ) => {
                        return RunningNativeEncodeBuild::Retry(
                            PendingNativeResidentSendSource::Build {
                                owned: owned.take().expect("a refused build retains its roles"),
                                plan: plan.take().expect("a refused build retains its plan"),
                            },
                        );
                    }
                    Err(_) => return RunningNativeEncodeBuild::fatal(&mut owned, &mut plan),
                };
                let zero = retained_zero_roots
                    .expect("a native timer build admits the complete resident inventory");
                let result = match installer.build_owned(&mut detach_retirement) {
                    Ok((source, _objects, _words, retirement_incident)) => {
                        RunningNativeEncodeBuild::Ready {
                            source,
                            retirement_incident,
                        }
                    }
                    Err(ProcessRecoverableOwnedTermBuildFailure::Install {
                        owned,
                        plan,
                        failure,
                    }) => {
                        let source = PendingNativeResidentSendSource::Build { owned, plan };
                        if failure.rejection
                            == dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                            && !failure.retirement_incident
                        {
                            RunningNativeEncodeBuild::Retry(source)
                        } else {
                            RunningNativeEncodeBuild::Fatal(Some(source))
                        }
                    }
                    Err(
                        ProcessRecoverableOwnedTermBuildFailure::Detach { .. }
                        | ProcessRecoverableOwnedTermBuildFailure::Publication { .. },
                    ) => RunningNativeEncodeBuild::Fatal(None),
                };
                // End the inventory loan before restoring the exact resident lease.
                #[allow(clippy::drop_non_drop)]
                drop(zero);
                result
            },
        );
        lease.finish_parked();
        if let Some(cancellation) = detach_retirement.take()
            && let Err(incident) = cancellation.retire()
        {
            crate::host_attachment::retire_panic_contained(incident);
            return RunningNativeEncodeBuild::Fatal(None);
        }
        match built {
            Ok(RunningNativeEncodeBuild::Fatal(source)) => {
                if let Some(incident) =
                    retire_selected_send_values((source, owned.take(), plan.take()))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                RunningNativeEncodeBuild::Fatal(None)
            }
            Ok(result) => result,
            Err(_) => {
                if let Some(incident) = retire_selected_send_values((owned.take(), plan.take())) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                RunningNativeEncodeBuild::Fatal(None)
            }
        }
    }

    /// Advance one selected native-only timer arm without replaying an owned
    /// payload or exposing the wheel entry before the final build commits.
    #[cfg(not(feature = "beam"))]
    fn advance_selected_native_fiber_timer_arm(
        &mut self,
        pid: &DreamPid,
        pending: crate::selected_timer_arm::PendingResidentFiberTimerArm,
        progressed: &mut bool,
    ) -> Option<Option<Resume>> {
        use crate::selected_timer_arm::{
            PendingNativeResidentSendSource, PendingResidentFiberTimerArm,
            PendingResidentFiberTimerSource,
        };
        use dreamvm_nif::{EncodeRecipe, EncodeRejection};

        let (destination, deadline, timer_ref, kind, source) = pending.into_parts();
        if let PendingResidentFiberTimerSource::Wrap(payload) = source {
            let encoded = EncodeRecipe::try_from_owned((
                erly_symbols::Atom::known("timeout"),
                &timer_ref,
                payload,
            ));
            let source = match encoded {
                Ok(recipe) => PendingResidentFiberTimerSource::Final(
                    PendingNativeResidentSendSource::Encode(recipe),
                ),
                Err(failure) => {
                    let dreamvm_nif::EncodeFailure {
                        source: (_, _, payload),
                        owned_roles,
                        rejection,
                    } = failure;
                    let incident = retire_selected_send_values(owned_roles);
                    let retirement_failed = incident.is_some();
                    if let Some(incident) = incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if matches!(rejection, EncodeRejection::Storage) && !retirement_failed {
                        PendingResidentFiberTimerSource::Wrap(payload)
                    } else {
                        if let Some(incident) = retire_selected_send_values(payload) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        self.terminate_process(pid, ExitReason::SystemLimit);
                        return None;
                    }
                }
            };
            *progressed = true;
            self.restore_fiber_park(
                pid,
                NativeFiberPark::TimerArm(PendingResidentFiberTimerArm::from_parts(
                    destination,
                    deadline,
                    timer_ref,
                    kind,
                    source,
                )),
            );
            return None;
        }

        let (source, final_payload) = match source {
            PendingResidentFiberTimerSource::Payload(source) => {
                (source, matches!(kind, dreamvm_timer::DeliveryKind::Bare))
            }
            PendingResidentFiberTimerSource::Final(source) => (source, true),
            PendingResidentFiberTimerSource::Wrap(_) => unreachable!("handled above"),
        };
        if final_payload && self.state_mut().reserve_selected_timer_insertion().is_err() {
            let source = if matches!(kind, dreamvm_timer::DeliveryKind::Bare) {
                PendingResidentFiberTimerSource::Payload(source)
            } else {
                PendingResidentFiberTimerSource::Final(source)
            };
            *progressed = true;
            self.restore_fiber_park(
                pid,
                NativeFiberPark::TimerArm(PendingResidentFiberTimerArm::from_parts(
                    destination,
                    deadline,
                    timer_ref,
                    kind,
                    source,
                )),
            );
            return None;
        }
        let payload = match self.build_selected_native_fiber_timer_source(pid, source) {
            RunningNativeEncodeBuild::Ready {
                source,
                retirement_incident: false,
            } => source,
            RunningNativeEncodeBuild::Ready {
                source,
                retirement_incident: true,
            } => {
                if let Some(incident) = retire_selected_send_values(source) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.terminate_process(pid, ExitReason::SystemLimit);
                return None;
            }
            RunningNativeEncodeBuild::Retry(source) => {
                let source = if final_payload {
                    if matches!(kind, dreamvm_timer::DeliveryKind::Bare) {
                        PendingResidentFiberTimerSource::Payload(source)
                    } else {
                        PendingResidentFiberTimerSource::Final(source)
                    }
                } else {
                    PendingResidentFiberTimerSource::Payload(source)
                };
                *progressed = true;
                self.restore_fiber_park(
                    pid,
                    NativeFiberPark::TimerArm(PendingResidentFiberTimerArm::from_parts(
                        destination,
                        deadline,
                        timer_ref,
                        kind,
                        source,
                    )),
                );
                return None;
            }
            RunningNativeEncodeBuild::Fatal(source) => {
                if let Some(incident) = retire_selected_send_values(source) {
                    crate::host_attachment::retire_panic_contained(incident);
                }

                self.terminate_process(pid, ExitReason::SystemLimit);
                return None;
            }
        };
        if !final_payload {
            *progressed = true;
            self.restore_fiber_park(
                pid,
                NativeFiberPark::TimerArm(PendingResidentFiberTimerArm::from_parts(
                    destination,
                    deadline,
                    timer_ref,
                    kind,
                    PendingResidentFiberTimerSource::Wrap(payload),
                )),
            );
            return None;
        }
        match self.state_mut().commit_selected_timer(
            timer_ref.clone(),
            deadline,
            destination,
            payload,
            kind,
        ) {
            Ok(()) => {
                *progressed = true;
                Some(Some(Resume::TimerArmed(timer_ref)))
            }
            Err((_timer_ref, _destination, payload)) => {
                if let Some(incident) = retire_selected_send_values(payload) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.terminate_process(pid, ExitReason::SystemLimit);
                None
            }
        }
    }
}

#[cfg(all(test, not(feature = "beam")))]
mod cut3_tests {
    use super::*;
    use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, selected_normal_completion};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn cooperative_in_slot_desires_complete_without_extra_turns() {
        let mut kernel = ProcessKernel::new();
        kernel.claim_resident_home().expect("resident home claims");
        let target = kernel.spawn_resident(SpawnOpts::default());
        let target_for_body = target.clone();
        let observed_pid = Arc::new(std::sync::Mutex::new(None));
        let observed_pid_body = Arc::clone(&observed_pid);
        let done = Arc::new(AtomicBool::new(false));
        let done_body = Arc::clone(&done);

        let fiber = FiberFuture::from_body(
            FiberBuild {
                label: "cut3-in-slot".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                let me = fiber.self_pid();
                *observed_pid_body.lock().expect("pid mutex") = Some(me);
                fiber
                    .link(target_for_body.clone())
                    .expect("link succeeds in-slot");
                let monitor = fiber
                    .monitor(target_for_body.clone())
                    .expect("monitor succeeds in-slot");
                assert!(
                    fiber
                        .demonitor(&monitor)
                        .expect("demonitor succeeds in-slot")
                );
                fiber
                    .unlink(target_for_body.clone())
                    .expect("unlink succeeds in-slot");
                fiber
                    .send(target_for_body, 99_i64)
                    .expect("send succeeds in-slot");
                assert!(fiber.try_recv::<i64>().is_none());
                done_body.store(true, Ordering::SeqCst);
                selected_normal_completion()
            },
        )
        .expect("fiber stack allocates");
        let pid = kernel.spawn_fiber(fiber, SpawnOpts::default());

        assert!(kernel.drive_fibers());
        assert!(done.load(Ordering::SeqCst));
        assert_eq!(observed_pid.lock().expect("pid mutex").as_ref(), Some(&pid));
        assert!(kernel.fibers.exact_key(&pid).is_none());
        assert_eq!(
            kernel.with_resident(&target, |process| process.has_staged_arrival()),
            Some(true)
        );
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(
                &target,
                ResidentStagedDrainIntent::Service
            ),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false
            }
        ));
        assert_eq!(
            kernel.with_resident(&target, |process| process.inbox.message_len()),
            Some(1)
        );
    }

    #[test]
    fn cooperative_in_slot_loop_yields_after_2000_reduction_budget() {
        let mut kernel = ProcessKernel::new();
        kernel.claim_resident_home().expect("resident home claims");
        let target = kernel.spawn_resident(SpawnOpts::default());
        let done = Arc::new(AtomicBool::new(false));
        let done_body = Arc::clone(&done);

        let fiber = FiberFuture::from_body(
            FiberBuild {
                label: "cut3-budget".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                for _ in 0..1_050 {
                    let monitor = fiber.monitor(target.clone()).expect("monitor succeeds");
                    assert!(fiber.demonitor(&monitor).expect("demonitor succeeds"));
                }
                done_body.store(true, Ordering::SeqCst);
                selected_normal_completion()
            },
        )
        .expect("fiber stack allocates");
        let pid = kernel.spawn_fiber(fiber, SpawnOpts::default());

        assert!(kernel.drive_fibers());
        assert!(!done.load(Ordering::SeqCst));
        assert_eq!(
            kernel.with_resident(&pid, |process| process.reductions),
            Some(u64::from(ProcessKernel::NATIVE_FIBER_SLOT_REDUCTION_BUDGET))
        );

        assert!(kernel.drive_fibers());
        assert!(done.load(Ordering::SeqCst));
        assert!(kernel.fibers.exact_key(&pid).is_none());
    }

    #[test]
    fn cooperative_in_slot_loop_yields_immediately_on_empty_recv() {
        let mut kernel = ProcessKernel::new();
        kernel.claim_resident_home().expect("resident home claims");
        let target = kernel.spawn_resident(SpawnOpts::default());
        let target_for_body = target.clone();
        let received = Arc::new(AtomicBool::new(false));
        let received_body = Arc::clone(&received);

        let fiber = FiberFuture::from_body(
            FiberBuild {
                label: "cut3-empty-recv".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                let _me = fiber.self_pid();
                fiber
                    .send(target_for_body, 7_i64)
                    .expect("send succeeds in-slot");
                let _ = fiber.recv::<i64>();
                received_body.store(true, Ordering::SeqCst);
                selected_normal_completion()
            },
        )
        .expect("fiber stack allocates");
        let pid = kernel.spawn_fiber(fiber, SpawnOpts::default());

        assert!(kernel.drive_fibers());
        assert!(!received.load(Ordering::SeqCst));
        assert_eq!(
            kernel
                .fibers
                .get(&pid)
                .map(|f| matches!(f.park, NativeFiberPark::RecvAny(None))),
            Some(true)
        );
        // `self_pid` cost 0 reductions; `send` cost 1 reduction; `recv` yielded without spinning.
        assert_eq!(
            kernel.with_resident(&pid, |process| process.reductions),
            Some(1)
        );
        assert_eq!(
            kernel.with_resident(&target, |process| process.has_staged_arrival()),
            Some(true)
        );
    }
}
