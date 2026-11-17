//! ArrivalIngress multi-scheduler arrival staging and same-owner arrival.

use super::*;

/// Thread-safe cross-owner arrival state for one process.
///
/// Under the selected profile, the stable `ArrivalCell` installs this
/// value lazily for routed multi-scheduler admission. One mutex owns staged
/// batches, accepted and observed frontiers, close, and wake state. A move-only
/// claim becomes one transport notice and then the process's resident drain
/// claim. The guarded `Action` consumer creates resident words only through the
/// exact destination heap transaction. Selected movement refuses an installed
/// ingress until owner-granted transfer owns restamping and the ordering fence.
/// A single-scheduler VM retains the same batch in an owner-local claim and
/// does not install this value.
///
/// Its mutex protects the staged arrivals; the process's resident drain claim
/// is the single consumer. Every staged heap-carried value is detached from its
/// sender.
pub struct ArrivalIngress {
    pub(super) staged: Mutex<ArrivalIngressState>,

    quiesced: Condvar,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ArrivalWakeState {
    Quiet(u64),
    Claimed(u64),
    Posted(u64),
    OwnerClaimed(u64),
    Terminal(u64),
}

impl ArrivalWakeState {
    const fn generation(self) -> u64 {
        match self {
            Self::Quiet(generation)
            | Self::Claimed(generation)
            | Self::Posted(generation)
            | Self::OwnerClaimed(generation)
            | Self::Terminal(generation) => generation,
        }
    }
}

pub(super) struct ArrivalIngressState {
    queue: OwnedBatchQueue<StagedEntry>,
    batch: Option<OwnedBatchDrain<StagedEntry>>,
    pub(super) borrowed: usize,
    pub(super) accepted: u64,
    pub(super) observed: u64,
    messages: usize,
    pub(super) signals: usize,
    high_priority_signals: usize,
    staged_system_task_work: usize,
    closed: bool,
    pub(super) owner_transfer: bool,
    pub(super) wake: ArrivalWakeState,
}

impl ArrivalIngressState {
    const fn new(closed: bool) -> Self {
        Self {
            queue: OwnedBatchQueue::new(),
            batch: None,
            borrowed: 0,
            accepted: 0,
            observed: 0,
            messages: 0,
            signals: 0,
            high_priority_signals: 0,
            staged_system_task_work: 0,
            closed,
            owner_transfer: false,
            wake: if closed {
                ArrivalWakeState::Terminal(0)
            } else {
                ArrivalWakeState::Quiet(0)
            },
        }
    }

    pub(super) fn retained_len(&self) -> usize {
        self.queue.len() + self.batch.as_ref().map_or(0, OwnedBatchDrain::len) + self.borrowed
    }

    fn assert_invariants(&self) {
        let retained = u64::try_from(self.retained_len())
            .ok()
            .and_then(|retained| self.observed.checked_add(retained))
            .expect("arrival ingress frontier fits u64");
        assert_eq!(self.accepted, retained);
        if matches!(self.wake, ArrivalWakeState::Terminal(_)) {
            assert!(self.closed);
        }
        if self.closed
            && self.retained_len() == 0
            && !matches!(self.wake, ArrivalWakeState::OwnerClaimed(_))
        {
            assert!(matches!(self.wake, ArrivalWakeState::Terminal(_)));
        }
    }
}

impl std::ops::Deref for ArrivalIngressState {
    type Target = OwnedBatchQueue<StagedEntry>;

    fn deref(&self) -> &Self::Target {
        &self.queue
    }
}

impl std::ops::DerefMut for ArrivalIngressState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.queue
    }
}

/// Move-only authority to publish the sole notice for one nonquiet ingress.
#[doc(hidden)]
pub struct ArrivalWakeClaim {
    ingress: Arc<ArrivalIngress>,
    generation: u64,
}

impl std::fmt::Debug for ArrivalWakeClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArrivalWakeClaim")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Move-only owner authority carried by the resident from notice admission
/// through the exact `RunLease` which drains the corresponding FIFO batch.
#[doc(hidden)]
pub(super) struct RoutedArrivalOwnerState {
    ingress: Arc<ArrivalIngress>,
    generation: u64,
    pub(super) route: crate::ResolvedPidRoute,
    pub(super) action: PreparedArrivalOwnerAction,
}

/// Move-only routed owner whose storage was admitted before publication.
#[doc(hidden)]
pub struct RoutedArrivalOwnerClaim {
    owner: ArrivalOwnerClaim,
}

/// Empty storage admitted before any accepted source changes its owner.
pub(crate) struct PreparedArrivalOwnerClaimStorage(
    pub(super) Box<[Option<ArrivalOwnerClaimKind>; 1]>,
);

#[cfg(test)]
std::thread_local! {
    pub(super) static FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

impl PreparedArrivalOwnerClaimStorage {
    #[doc(hidden)]
    pub fn try_new() -> Result<Self, ()> {
        #[cfg(test)]
        if FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.replace(false)) {
            return Err(());
        }
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| ())?;
        if storage.capacity() != 1 {
            return Err(());
        }
        storage.push(None);
        let storage = storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one admitted arrival claim retains one slot"));
        Ok(Self(storage))
    }

    fn install(mut self, kind: ArrivalOwnerClaimKind) -> ArrivalOwnerClaim {
        assert!(self.0[0].is_none());
        self.0[0] = Some(kind);
        ArrivalOwnerClaim { storage: self }
    }
}

/// Allocation-complete storage for an existing owner-local arrival purpose.
/// It retains no signal, resident word, or alternate target membership.
#[doc(hidden)]
pub struct PreparedOwnerLocalArrivalStorage {
    storage: PreparedArrivalOwnerClaimStorage,
    state: OwnerLocalArrivalState,
}

/// The bounded storage for an owner-local arrival could not be admitted.
#[derive(Debug)]
#[doc(hidden)]
pub struct PreparedOwnerLocalArrivalStorageError;

impl PreparedOwnerLocalArrivalStorage {
    /// Admit the bounded storage for one owner-local arrival before publication.
    ///
    /// # Errors
    /// Returns when either bounded backing allocation is refused.
    #[doc(hidden)]
    pub fn try_new() -> Result<Self, PreparedOwnerLocalArrivalStorageError> {
        Ok(Self {
            storage: PreparedArrivalOwnerClaimStorage::try_new()
                .map_err(|()| PreparedOwnerLocalArrivalStorageError)?,
            state: OwnerLocalArrivalState::try_new()
                .map_err(|()| PreparedOwnerLocalArrivalStorageError)?,
        })
    }
}

pub(super) struct OwnerLocalArrivalState(Box<[ArrivalIngressState; 1]>);

impl OwnerLocalArrivalState {
    fn try_new() -> Result<Self, ()> {
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| ())?;
        // Conversion must not shrink or allocate after admission.
        if storage.capacity() != 1 {
            return Err(());
        }
        storage.push(ArrivalIngressState::new(false));
        let storage = storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one admitted arrival state retains one slot"));
        Ok(Self(storage))
    }
}

impl std::ops::Deref for OwnerLocalArrivalState {
    type Target = ArrivalIngressState;

    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl std::ops::DerefMut for OwnerLocalArrivalState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

/// Sole selected arrival authority retained by one resident until its next
/// Action drain.
///
/// Routed arrivals keep the immutable cross-scheduler ingress claim. A
/// routes-disabled single-scheduler VM keeps the already prepared batch
/// in one fallibly admitted cold state instead, so local delivery installs
/// neither a shared route nor an `Arc<Mutex<_>>` producer.
#[doc(hidden)]
pub(super) enum ArrivalOwnerClaimKind {
    Routed(RoutedArrivalOwnerState),
    OwnerLocal {
        target: dreamvm_term::Pid,
        state: OwnerLocalArrivalState,
    },
    Direct {
        ingress: Arc<ArrivalIngress>,
        generation: u64,
    },
}

#[doc(hidden)]
pub struct ArrivalOwnerClaim {
    pub(super) storage: PreparedArrivalOwnerClaimStorage,
}

/// Sole consumer fence while the exact resident changes physical owner.
///
/// Producers continue appending to the canonical ingress. The integrator must
/// retain this fence until the resident and its claim are seated and restamped.
#[doc(hidden)]
#[must_use = "retain the fence through exact route and resident publication"]
pub struct ArrivalOwnerTransferFence {
    ingress: Arc<ArrivalIngress>,
    armed: bool,
}

impl ArrivalOwnerTransferFence {
    pub(crate) fn matches(&self, ingress: &Arc<ArrivalIngress>) -> bool {
        self.armed && Arc::ptr_eq(&self.ingress, ingress)
    }

    pub(crate) fn finish(
        &mut self,
        route: crate::ResolvedPidRoute,
        owner: Option<&mut ArrivalOwnerClaim>,
    ) -> Result<(), ()> {
        if !route.same_arrival_ingress(&self.ingress) {
            return Err(());
        }
        let mut state = self
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.owner_transfer || state.borrowed != 0 {
            return Err(());
        }
        if let Some(owner) = owner {
            let Some(ArrivalOwnerClaimKind::Routed(held)) = owner.storage.0[0].as_mut() else {
                return Err(());
            };
            if !Arc::ptr_eq(&held.ingress, &self.ingress)
                || !matches!(state.wake, ArrivalWakeState::OwnerClaimed(generation) if generation == held.generation)
            {
                return Err(());
            }
            held.route = route.clone();
            held.action.route = route;
        } else if matches!(state.wake, ArrivalWakeState::OwnerClaimed(_)) {
            return Err(());
        }
        state.owner_transfer = false;
        self.armed = false;
        Ok(())
    }
}

impl Drop for ArrivalOwnerTransferFence {
    fn drop(&mut self) {
        if self.armed {
            self.ingress
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .owner_transfer = false;
        }
    }
}

/// Exact-route proof that one live resident owns an `Action` seat.
///
/// The Store reserves the seat's capacity when it seats the resident. This
/// token carries no allocation reservation of its own; it proves which route
/// may consume that seating-time capacity after arrival is durable.
#[doc(hidden)]
pub struct PreparedArrivalOwnerAction {
    pub(super) route: crate::ResolvedPidRoute,
}

impl PreparedArrivalOwnerAction {
    pub(crate) fn new(route: crate::ResolvedPidRoute) -> Self {
        Self { route }
    }

    #[must_use]
    pub fn route(&self) -> &crate::ResolvedPidRoute {
        &self.route
    }
}

impl ArrivalOwnerClaim {
    pub(crate) fn seal_admission(&mut self) {
        self.with_state(|state| {
            state.closed = true;
            state.assert_invariants();
        });
    }

    /// Whether this claimed ingress has accepted work not yet folded by its
    /// resident owner.
    #[must_use]
    pub fn has_staged(&self) -> bool {
        self.inspect_state(|state| state.accepted != state.observed)
    }

    /// Exact accepted prefix still retained by this sole consumer.
    #[doc(hidden)]
    #[must_use]
    pub fn pending_len(&self) -> usize {
        self.inspect_state(ArrivalIngressState::retained_len)
    }

    /// Accepted messages not yet folded by the resident owner.
    #[must_use]
    pub fn pending_message_len(&self) -> usize {
        self.inspect_state(|state| state.messages)
    }

    /// Accepted signals not yet folded by the resident owner.
    #[must_use]
    pub fn pending_signal_len(&self) -> usize {
        self.inspect_state(|state| state.signals)
    }

    /// Whether the claimed ingress retains a high-priority signal.
    #[must_use]
    pub fn has_staged_high_priority_signal(&self) -> bool {
        self.inspect_state(|state| state.high_priority_signals != 0)
    }

    /// Whether the claimed ingress retains selected system-task work.
    #[must_use]
    pub fn has_staged_system_task_work(&self) -> bool {
        self.inspect_state(|state| state.staged_system_task_work != 0)
    }

    pub(super) fn inspect_state<R>(&self, inspect: impl FnOnce(&ArrivalIngressState) -> R) -> R {
        match self.storage.0[0]
            .as_ref()
            .expect("an owner claim retains its admitted purpose")
        {
            ArrivalOwnerClaimKind::Routed(claim) => {
                let state = claim
                    .ingress
                    .staged
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                inspect(&state)
            }
            ArrivalOwnerClaimKind::Direct { ingress, .. } => {
                let state = ingress
                    .staged
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                inspect(&state)
            }
            ArrivalOwnerClaimKind::OwnerLocal { state, .. } => inspect(state),
        }
    }

    fn with_state<R>(&mut self, update: impl FnOnce(&mut ArrivalIngressState) -> R) -> R {
        match self.storage.0[0]
            .as_mut()
            .expect("an owner claim retains its admitted purpose")
        {
            ArrivalOwnerClaimKind::Routed(claim) => {
                let mut state = claim
                    .ingress
                    .staged
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                update(&mut state)
            }
            ArrivalOwnerClaimKind::Direct { ingress, .. } => {
                let mut state = ingress
                    .staged
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                update(&mut state)
            }
            ArrivalOwnerClaimKind::OwnerLocal { state, .. } => update(state),
        }
    }

    fn generation(&self) -> u64 {
        match self.storage.0[0]
            .as_ref()
            .expect("an owner claim retains its admitted purpose")
        {
            ArrivalOwnerClaimKind::Routed(claim) => claim.generation,
            ArrivalOwnerClaimKind::Direct { generation, .. } => *generation,
            ArrivalOwnerClaimKind::OwnerLocal { state, .. } => state.wake.generation(),
        }
    }

    fn notify_quiesced(&self) {
        match self.storage.0[0]
            .as_ref()
            .expect("an owner claim retains its admitted purpose")
        {
            ArrivalOwnerClaimKind::Routed(claim) => {
                claim.ingress.quiesced.notify_all();
            }
            ArrivalOwnerClaimKind::Direct { ingress, .. } => {
                ingress.quiesced.notify_all();
            }
            ArrivalOwnerClaimKind::OwnerLocal { .. } => {}
        }
    }

    pub(crate) fn new_owner_local(
        target: dreamvm_term::Pid,
        batch: PreparedOwnerLocalArrivalBatch,
    ) -> Result<Self, PreparedOwnerLocalArrivalBatch> {
        let prepared = match PreparedOwnerLocalArrivalStorage::try_new() {
            Ok(prepared) => prepared,
            Err(_) => return Err(batch),
        };
        Ok(Self::new_owner_local_prepared(target, batch, prepared))
    }

    pub(crate) fn new_owner_local_prepared(
        target: dreamvm_term::Pid,
        batch: PreparedOwnerLocalArrivalBatch,
        prepared: PreparedOwnerLocalArrivalStorage,
    ) -> Self {
        let exact_target = target.clone();
        let mut owner = Self::new_owner_local_empty(target, prepared);
        owner
            .append_owner_local(&exact_target, batch)
            .unwrap_or_else(|_| panic!("a fresh local arrival owner accepts its first batch"));
        owner
    }

    pub(crate) fn new_owner_local_empty(
        target: dreamvm_term::Pid,
        prepared: PreparedOwnerLocalArrivalStorage,
    ) -> Self {
        let PreparedOwnerLocalArrivalStorage { storage, mut state } = prepared;
        state.wake = ArrivalWakeState::OwnerClaimed(1);
        storage.install(ArrivalOwnerClaimKind::OwnerLocal { target, state })
    }

    pub(crate) fn can_append_owner_local(
        &self,
        target: &dreamvm_term::Pid,
        batch: &PreparedOwnerLocalArrivalBatch,
    ) -> bool {
        let ArrivalOwnerClaimKind::OwnerLocal {
            target: owner_target,
            state,
        } = self.storage.0[0]
            .as_ref()
            .expect("an owner claim retains its purpose")
        else {
            return false;
        };
        if owner_target != target || state.closed {
            return false;
        }
        assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(_)));
        assert!(
            state
                .accepted
                .checked_add(u64::try_from(batch.batch.len()).expect("arrival batch fits u64"))
                .is_some(),
            "arrival accepted frontier exhausted"
        );
        assert!(
            state.messages.checked_add(batch.messages).is_some(),
            "message count overflowed"
        );
        assert!(
            state.signals.checked_add(batch.signals).is_some(),
            "signal count overflowed"
        );
        assert!(
            state
                .high_priority_signals
                .checked_add(batch.high_priority_signals)
                .is_some(),
            "high-priority signal count overflowed"
        );
        assert!(
            state
                .staged_system_task_work
                .checked_add(batch.staged_system_task_work)
                .is_some(),
            "staged system-task work count overflowed"
        );
        true
    }

    pub(crate) fn append_owner_local(
        &mut self,
        target: &dreamvm_term::Pid,
        batch: PreparedOwnerLocalArrivalBatch,
    ) -> Result<(), PreparedOwnerLocalArrivalBatch> {
        self.append_owner_local_with_receipt(target, batch, None)
    }

    pub(crate) fn append_owner_local_with_receipt(
        &mut self,
        target: &dreamvm_term::Pid,
        batch: PreparedOwnerLocalArrivalBatch,
        receipt: Option<(&mut Option<InboxMessageDataMode>, InboxMessageDataMode)>,
    ) -> Result<(), PreparedOwnerLocalArrivalBatch> {
        let ArrivalOwnerClaimKind::OwnerLocal {
            target: owner_target,
            state,
        } = self.storage.0[0]
            .as_mut()
            .expect("an owner claim retains its admitted purpose")
        else {
            return Err(batch);
        };
        if owner_target != target {
            return Err(batch);
        }
        if state.closed {
            return Err(batch);
        }
        assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(_)));
        let accepted = state
            .accepted
            .checked_add(u64::try_from(batch.batch.len()).expect("arrival batch fits u64"))
            .expect("arrival accepted frontier exhausted");
        let messages = state
            .messages
            .checked_add(batch.messages)
            .expect("message count overflowed");
        let signals = state
            .signals
            .checked_add(batch.signals)
            .expect("signal count overflowed");
        let high_priority_signals = state
            .high_priority_signals
            .checked_add(batch.high_priority_signals)
            .expect("high-priority signal count overflowed");
        let staged_system_task_work = state
            .staged_system_task_work
            .checked_add(batch.staged_system_task_work)
            .expect("staged system-task work count overflowed");
        state.commit_prepared(batch.batch);
        state.accepted = accepted;
        state.messages = messages;
        state.signals = signals;
        state.high_priority_signals = high_priority_signals;
        state.staged_system_task_work = staged_system_task_work;
        if let Some((accepted, mode)) = receipt {
            *accepted = Some(mode);
        }
        state.assert_invariants();
        Ok(())
    }
}

impl RoutedArrivalOwnerClaim {
    fn state(&self) -> &RoutedArrivalOwnerState {
        let ArrivalOwnerClaimKind::Routed(state) = self.owner.storage.0[0]
            .as_ref()
            .expect("a routed claim retains its admitted purpose")
        else {
            unreachable!("a routed claim retains a routed purpose")
        };
        state
    }

    #[must_use]
    pub fn route(&self) -> &crate::ResolvedPidRoute {
        &self.state().route
    }

    #[must_use]
    pub fn action(&self) -> &PreparedArrivalOwnerAction {
        &self.state().action
    }
}

impl From<RoutedArrivalOwnerClaim> for ArrivalOwnerClaim {
    fn from(claim: RoutedArrivalOwnerClaim) -> Self {
        claim.owner
    }
}

/// Typed remote notice for one exact arrival-cell wake generation.
#[doc(hidden)]
pub struct ArrivalWakeNotice {
    route: crate::ResolvedPidRoute,
    claim: Option<ArrivalWakeClaim>,
    action: Option<PreparedArrivalOwnerAction>,
    storage: Option<PreparedArrivalOwnerClaimStorage>,
}

impl ArrivalWakeClaim {
    /// Exact wake generation published by this claim.
    #[must_use]
    #[doc(hidden)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Claim ownership directly for one exact wake generation.
    #[doc(hidden)]
    pub fn into_owner_claim(self) -> Option<ArrivalOwnerClaim> {
        let storage = PreparedArrivalOwnerClaimStorage::try_new().ok()?;
        let mut state = self
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(
            state.wake,
            ArrivalWakeState::Claimed(generation) if generation == self.generation
        ) {
            drop(state);
            return None;
        }
        state.wake = ArrivalWakeState::OwnerClaimed(self.generation);
        let generation = self.generation;
        let ingress = Arc::clone(&self.ingress);
        state.assert_invariants();
        drop(state);
        Some(storage.install(ArrivalOwnerClaimKind::Direct {
            ingress,
            generation,
        }))
    }

    pub(crate) fn retire_claimed(&self) -> Vec<StagedEntry> {
        let mut state = self
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(
            state.wake,
            ArrivalWakeState::Claimed(generation) if generation == self.generation
        ) {
            return Vec::new();
        }
        state.closed = true;
        state.wake = ArrivalWakeState::Terminal(self.generation);
        let mut retired = state.batch.take().map_or_else(Vec::new, Iterator::collect);
        retired.extend(state.queue.drain());
        state.observed = state.accepted;
        state.borrowed = 0;
        state.messages = 0;
        state.signals = 0;
        state.high_priority_signals = 0;
        state.staged_system_task_work = 0;
        state.assert_invariants();
        self.ingress.quiesced.notify_all();
        drop(state);
        retired
    }

    /// Publish this generation against the exact route which selected ingress.
    pub(crate) fn into_notice_recover(
        self,
        route: crate::ResolvedPidRoute,
        action: PreparedArrivalOwnerAction,
        storage: PreparedArrivalOwnerClaimStorage,
    ) -> Result<ArrivalWakeNotice, Self> {
        if action.route != route {
            return Err(self);
        }
        if !route.same_arrival_ingress(&self.ingress) {
            return Err(self);
        }
        let mut state = self
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(
            state.wake,
            ArrivalWakeState::Claimed(generation) if generation == self.generation
        ) {
            drop(state);
            return Err(self);
        }
        state.wake = ArrivalWakeState::Posted(self.generation);
        drop(state);
        Ok(ArrivalWakeNotice {
            route,
            claim: Some(self),
            action: Some(action),
            storage: Some(storage),
        })
    }

    pub(crate) fn into_notice(
        self,
        route: crate::ResolvedPidRoute,
        action: PreparedArrivalOwnerAction,
        storage: PreparedArrivalOwnerClaimStorage,
    ) -> Option<ArrivalWakeNotice> {
        match self.into_notice_recover(route, action, storage) {
            Ok(notice) => Some(notice),
            Err(claim) => {
                drop(claim.retire_claimed());
                None
            }
        }
    }
}

impl ArrivalWakeNotice {
    fn retire_posted(&mut self) -> Vec<StagedEntry> {
        let Some(claim) = self.claim.take() else {
            return Vec::new();
        };
        let mut state = claim
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(
            state.wake,
            ArrivalWakeState::Posted(generation) if generation == claim.generation
        ) {
            return Vec::new();
        }
        state.closed = true;
        state.wake = ArrivalWakeState::Terminal(claim.generation);
        let mut retired = state.batch.take().map_or_else(Vec::new, Iterator::collect);
        retired.extend(state.queue.drain());
        state.observed = state.accepted;
        state.borrowed = 0;
        state.messages = 0;
        state.signals = 0;
        state.high_priority_signals = 0;
        state.staged_system_task_work = 0;
        state.assert_invariants();
        claim.ingress.quiesced.notify_all();
        drop(state);
        retired
    }

    /// Exact route which must still name the notice's stable arrival cell.
    #[must_use]
    pub fn route(&self) -> &crate::ResolvedPidRoute {
        &self.route
    }

    /// Restamp a posted notice onto a freshly classified route for the same
    /// immutable ingress cell.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "route rejection returns the exact posted notice and retained wake claim"
    )]
    pub fn restamp(mut self, route: crate::ResolvedPidRoute) -> Result<Self, Self> {
        let Some(claim) = self.claim.as_ref() else {
            return Err(self);
        };
        if !route.same_arrival_ingress(&claim.ingress)
            || route.key().pid() != self.route.key().pid()
        {
            return Err(self);
        }
        self.route = route;
        self.action
            .as_mut()
            .expect("a posted notice retains its Action proof")
            .route = self.route.clone();
        Ok(self)
    }

    /// Accept this exact posted generation for its resident owner.
    ///
    /// # Panics
    ///
    /// Panics if the validated notice loses its prepared action proof before
    /// transferring the posted generation to its resident owner, or if the
    /// caller uses this consuming adapter during an owner transfer.
    pub fn into_owner_claim(self) -> Option<RoutedArrivalOwnerClaim> {
        match self.into_owner_claim_recover() {
            Ok(owner) => Some(owner),
            Err(notice) => {
                assert!(
                    !notice.claim.as_ref().is_some_and(|claim| claim
                        .ingress
                        .staged
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .owner_transfer),
                    "a transferring owner requires recoverable notice admission"
                );
                None
            }
        }
    }

    /// Admit a posted notice, returning its exact sources while ownership is fenced.
    ///
    /// # Errors
    /// Returns the original notice for a fenced ingress or invalid exact claim.
    ///
    /// # Panics
    /// Panics if validated notice storage loses its prepared action or owner slot.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original posted notice"
    )]
    pub fn into_owner_claim_recover(mut self) -> Result<RoutedArrivalOwnerClaim, Self> {
        let Some(claim) = self.claim.as_ref() else {
            return Err(self);
        };
        let Some(action) = self.action.as_ref() else {
            return Err(self);
        };
        if action.route != self.route {
            return Err(self);
        }
        if !self.route.same_arrival_ingress(&claim.ingress) {
            return Err(self);
        }
        let mut state = claim
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.owner_transfer {
            drop(state);
            return Err(self);
        }
        if !matches!(
            state.wake,
            ArrivalWakeState::Posted(generation) if generation == claim.generation
        ) {
            drop(state);
            return Err(self);
        }
        state.wake = ArrivalWakeState::OwnerClaimed(claim.generation);
        let generation = claim.generation;
        let ingress = Arc::clone(&claim.ingress);
        drop(state);
        self.claim.take();
        let action = self
            .action
            .take()
            .expect("a validated notice retains its Action proof");
        let storage = self
            .storage
            .take()
            .expect("a posted notice retains admitted owner storage");
        Ok(RoutedArrivalOwnerClaim {
            owner: storage.install(ArrivalOwnerClaimKind::Routed(RoutedArrivalOwnerState {
                ingress,
                generation,
                route: self.route.clone(),
                action,
            })),
        })
    }

    /// Close this posted ingress and return every accepted source for
    /// VM-owned shutdown classification.
    ///
    /// The arrival transport receiver calls this after it has closed sender
    /// admission. Returning the entries, rather than destroying them in the
    /// generic channel, preserves the process layer's exact request and
    /// resource retirement terminals.
    #[doc(hidden)]
    pub fn retire_for_shutdown(mut self) -> Vec<StagedEntry> {
        self.retire_posted()
    }
}

impl Drop for ArrivalWakeNotice {
    fn drop(&mut self) {
        drop(self.retire_posted());
    }
}

/// Exact receiver-local root slot carried by its original arrival batch.
///
/// The original weak Inbox brand and slot generation reject foreign owners
/// and reused slots. The locator carries neither a term word nor execution
/// authority; its original queue batch still owns arrival ordering and credit.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SameOwnerInboxArrival {
    pub(super) inbox: std::sync::Weak<InboxPublicationBrand>,
    pub(super) slot: usize,
    pub(super) generation: u64,
}

#[derive(Debug)]
pub(super) struct SameOwnerInboxArrivalSlot {
    generation: u64,
    /// Stable message order despite physical-slot reuse.
    ordinal: u64,
    pub(super) payload: Option<ExecutionWord>,
    installed: bool,
    /// Mode captured when this accepted arrival reserved its root slot.
    pub(super) data_mode: InboxMessageDataMode,
    /// Words of the copied message that arrived as an attached fragment.
    pub(super) fragment_words: u32,
    /// Exact attached source returned by the incoming copy commit.
    pub(super) fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
}

impl SameOwnerInboxArrivalSlot {
    pub(super) const fn ordinal(&self) -> u64 {
        self.ordinal
    }

    pub(super) const fn is_installed(&self) -> bool {
        self.installed
    }
}

pub(super) struct SameOwnerArrivalSlotReservation {
    arrival: SameOwnerInboxArrival,
    ordinal: u64,
    append_slot: bool,
    data_mode: InboxMessageDataMode,
}

/// Lexical mutable reborrow of one preadmitted receiver-local root slot.
///
/// Preparation qualifies the original Inbox brand and slot generation before
/// the copy commit. The borrow prevents another Inbox operation from retiring
/// or replacing that slot while the canonical nonmoving writer commits.
#[doc(hidden)]
#[must_use = "a copied arrival target must fill or return to its original preparation"]
pub struct PreparedSameOwnerInboxArrival<'inbox> {
    payload: &'inbox mut ExecutionWord,
    installed: &'inbox mut bool,
    fragment_words: &'inbox mut u32,
    fragment_span: &'inbox mut Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    data_mode: InboxMessageDataMode,
    fragment_state: &'inbox mut Option<InboxFragmentStateBox>,
    queued_fragment_spans: usize,
    prepared_fragment_words: Option<u32>,
    prepared_queued_fragment_words: Option<u32>,
    prepared_queued_on_heap_fragment_words: Option<u32>,
    prepared_fragment_span_count: Option<usize>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl PreparedSameOwnerInboxArrival<'_> {
    /// Reserve matched-fragment custody when the prepared copy selects it.
    ///
    /// # Errors
    /// Returns storage or count refusal before the receiver heap commits.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "every reservation refusal takes the same allocation-free retry path"
    )]
    pub fn try_reserve_fragment_slot(&mut self, fragment_words: usize) -> Result<(), ()> {
        if self.prepared_fragment_words.is_some() {
            return Err(());
        }
        let fragment_words = u32::try_from(fragment_words).map_err(|_| ())?;
        let state = Inbox::ensure_fragment_state(self.fragment_state)?;
        let queued_fragment_words = state
            .queued_fragment_words
            .checked_add(fragment_words)
            .ok_or(())?;
        let queued_on_heap_fragment_words = if self.data_mode == InboxMessageDataMode::OnHeap {
            Some(
                state
                    .queued_on_heap_fragment_words
                    .checked_add(fragment_words)
                    .ok_or(())?,
            )
        } else {
            None
        };
        let queued_fragment_span_count =
            state.queued_fragment_span_count.checked_add(1).ok_or(())?;
        let additional = self.queued_fragment_spans.checked_add(1).ok_or(())?;
        state
            .matched_fragments
            .try_reserve(additional)
            .map_err(|_| ())?;
        self.prepared_fragment_words = Some(fragment_words);
        self.prepared_queued_fragment_words = Some(queued_fragment_words);
        self.prepared_queued_on_heap_fragment_words = queued_on_heap_fragment_words;
        self.prepared_fragment_span_count = Some(queued_fragment_span_count);
        Ok(())
    }

    /// Consume exactly one opaque committed payload into its original root.
    ///
    /// Arity refusal retains the complete result without allocation or writes.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original unpublished result"
    )]
    pub fn install(
        self,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), dreamvm_gc::ProcessBuiltTerm> {
        let built = built.into_single_publication()?;
        let fragment_words = u32::try_from(built.fragment_words())
            .expect("a committed same-owner copy was admitted against the Inbox word bound");
        let (fragment_span, literal_area_admissions) =
            built.publish_into_with_fragment_span(self.payload);
        *self.fragment_words = fragment_words;
        assert!(
            fragment_words == 0 || fragment_span.is_some(),
            "fragment words retain their exact Fragment span"
        );
        if fragment_span.is_some() {
            assert_eq!(
                self.prepared_fragment_words,
                Some(fragment_words),
                "Fragment span and matched custody are preadmitted before the owner commit"
            );
            let state = self
                .fragment_state
                .as_mut()
                .expect("a copied Fragment span retains its preadmitted owner");
            state.queued_fragment_words = self
                .prepared_queued_fragment_words
                .expect("the Fragment word total was checked before owner commit");
            if self.data_mode == InboxMessageDataMode::OnHeap {
                state.queued_on_heap_fragment_words = self
                    .prepared_queued_on_heap_fragment_words
                    .expect("the on-heap Fragment subtotal was checked before owner commit");
            }
            state.queued_fragment_span_count = self
                .prepared_fragment_span_count
                .expect("the attached-row count was checked before owner commit");
        } else {
            assert_eq!(fragment_words, 0);
            assert!(self.prepared_fragment_words.is_none());
        }
        *self.fragment_span = fragment_span;
        *self.installed = true;
        drop(literal_area_admissions);
        Ok(())
    }
}

/// One allocation-complete selected signal entry awaiting its exact producer.
///
/// The signal box and queue seal are both owned before a source process claims
/// Directory Closing. Deferred exit-reason replacement may still rewrite the
/// typed recipe in place; publication only moves this prepared entry into the
/// producer queue.
#[doc(hidden)]
pub struct PreparedResidentSignalBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete resident user-message entry awaiting its producer.
#[doc(hidden)]
pub struct PreparedResidentMessageBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
    // Native request messages admit a fresh owner-local claim before
    // publishing their trace prefix. Other messages keep the existing path.
    owner_local_storage: Option<PreparedOwnerLocalArrivalStorage>,
}

/// Heap-independent reason retained while one selected port-exit publication
/// reserves its stable destination.
#[derive(Debug)]
#[doc(hidden)]
pub enum PreparedResidentPortExitReason<'reason> {
    /// The fixed `normal` reason needs no resident root.
    Normal,
    /// Every other trappable reason owns one immutable source value.
    Abnormal(&'reason OwnedTerm),
}

/// One allocation-complete system-task reply entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentSystemTaskReplyBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
    // Canonical process-info default replies must remain publishable after
    // target teardown, when allocating a fresh local claim is too late.
    owner_local_storage: Option<PreparedOwnerLocalArrivalStorage>,
}

/// One allocation-complete call-trace entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentCallTraceBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete ordinary send-trace entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentSendTraceBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete sequential SEND entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentSeqTraceSendBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete exit-trace entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentExitTraceBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete sequential-trace receive entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentSeqTraceReceiveBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete routes-disabled arrival retained directly by its
/// resident owner.
#[doc(hidden)]
pub struct PreparedOwnerLocalArrivalBatch {
    pub(super) batch: PreparedOwnedBatch<StagedEntry>,
    pub(super) messages: usize,
    pub(super) signals: usize,
    pub(super) high_priority_signals: usize,
    pub(super) staged_system_task_work: usize,
}

/// Exact result of one routes-disabled resident arrival attempt.
#[doc(hidden)]
pub enum OwnerLocalArrivalCommit {
    Accepted,
    Rejected(PreparedOwnerLocalArrivalBatch),
}

impl PreparedOwnerLocalArrivalBatch {
    pub(crate) fn set_selected_message_placement(
        &mut self,
        mode: InboxMessageDataMode,
        force_fragment: bool,
    ) {
        for entry in self.batch.iter_mut() {
            match entry {
                StagedEntry::ResidentMessage(message) => {
                    assert!(
                        message
                            .accepted_placement
                            .replace(SelectedMessagePlacement::new(mode, force_fragment))
                            .is_none()
                    );
                    return;
                }
                StagedEntry::Signal(signal) => {
                    if let StagedSignalKind::Resident(recipe) = &mut signal.0 {
                        recipe.set_selected_alias_fragment_mode(mode);
                        return;
                    }
                }
                _ => {}
            }
        }
        panic!("a selected local send retains its message or alias signal");
    }

    /// Recover the original single Link signal after an owner-local refusal.
    /// The admitted batch storage and source entry are retained unchanged.
    pub(crate) fn into_single_signal(mut self) -> PreparedResidentSignalBatch {
        assert_eq!(self.messages, 0);
        assert!((1..=2).contains(&self.signals));
        let entry = self
            .batch
            .pop_prepared()
            .expect("one prepared Link retains one entry");
        assert!(
            self.batch.len() <= 1,
            "only a MONITOR prefix precedes the signal"
        );
        PreparedResidentSignalBatch {
            entry: Some(entry),
            batch: self.batch,
        }
    }

    pub(crate) fn into_single_message(mut self) -> PreparedResidentMessageBatch {
        assert_eq!((self.messages, self.staged_system_task_work), (1, 0));
        assert!(self.signals <= 1);
        let entry = self
            .batch
            .pop_prepared()
            .expect("one message retains one entry");
        assert!(
            self.batch.len() <= 1,
            "only a MONITOR prefix precedes a message"
        );
        assert!(matches!(&entry, StagedEntry::ResidentMessage(_)));
        PreparedResidentMessageBatch {
            entry: Some(entry),
            batch: self.batch,
            owner_local_storage: None,
        }
    }

    pub(crate) fn from_batch(
        batch: PreparedOwnedBatch<StagedEntry>,
        messages: usize,
        signals: usize,
        high_priority_signals: usize,
        staged_system_task_work: usize,
    ) -> Self {
        debug_assert_eq!(messages + signals, batch.len());
        Self {
            batch,
            messages,
            signals,
            high_priority_signals,
            staged_system_task_work,
        }
    }

    pub(crate) fn into_entries(self) -> Vec<StagedEntry> {
        self.batch.into_entries()
    }
}

fn prepend_monitor_entry(
    batch: &mut PreparedOwnedBatch<StagedEntry>,
    entry: StagedEntry,
) -> Result<(), std::collections::TryReserveError> {
    assert!(
        batch.is_empty(),
        "one publication has at most one pending monitor prefix"
    );
    let mut cohort = PreparedOwnedBatch::try_with_capacity(2)?;
    cohort.push_prepared(entry);
    *batch = cohort;
    Ok(())
}

fn assert_monitor_prefix(prefix: StagedEntry) {
    let StagedEntry::Signal(signal) = prefix else {
        panic!("a pending monitor has a signal prefix");
    };
    assert!(match &signal.0 {
        StagedSignalKind::Monitor { .. } => true,
        StagedSignalKind::Resident(recipe) => recipe.untagged_down_ref().is_some(),
        _ => false,
    });
}

fn prepend_monitor_signal(
    batch: &mut PreparedOwnedBatch<StagedEntry>,
    signal: Signal,
) -> Result<(), std::collections::TryReserveError> {
    let Signal::Monitor {
        ref_id,
        by,
        registered_name,
    } = &signal
    else {
        unreachable!("only an exact process monitor is a pending monitor prefix");
    };
    if !batch.is_empty() {
        let same_monitor = batch.len() == 1
            && batch.iter_mut().next().is_some_and(|entry| {
                let StagedEntry::Signal(signal) = entry else {
                    return false;
                };
                matches!(
                    &signal.0,
                    StagedSignalKind::Monitor {
                        ref_id: existing_ref,
                        by: existing_observer,
                        registered_name: existing_name,
                    } if existing_ref == ref_id
                        && existing_observer == by
                        && existing_name == registered_name
                )
            });
        assert!(
            same_monitor,
            "an existing pending monitor prefix must match its exact identity"
        );
        return Ok(());
    }
    prepend_monitor_entry(
        batch,
        StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(signal))),
    )
}

impl PreparedResidentMessageBatch {
    pub(crate) fn selected_send_message(&self) -> &ResidentStagedMessage {
        let Some(StagedEntry::ResidentMessage(message)) = &self.entry else {
            unreachable!("selected delivery retains its original message");
        };
        message
    }
    pub(crate) fn selected_send_message_mut(&mut self) -> &mut ResidentStagedMessage {
        let Some(StagedEntry::ResidentMessage(message)) = &mut self.entry else {
            unreachable!("selected delivery retains its original message");
        };
        message
    }
    /// Admit owner-local arrival claim storage before publishing an effect.
    /// Repeated admission keeps the original reservation.
    pub(crate) fn prepare_owner_local_storage(&mut self) -> Result<(), ()> {
        if self.owner_local_storage.is_some() {
            return Ok(());
        }
        self.owner_local_storage =
            Some(PreparedOwnerLocalArrivalStorage::try_new().map_err(|_| ())?);
        Ok(())
    }

    pub(crate) fn take_owner_local_storage(&mut self) -> Option<PreparedOwnerLocalArrivalStorage> {
        self.owner_local_storage.take()
    }

    pub(crate) fn restore_owner_local_storage(
        &mut self,
        storage: Option<PreparedOwnerLocalArrivalStorage>,
    ) {
        assert!(
            self.owner_local_storage.is_none(),
            "a recovered message cannot replace its admitted storage"
        );
        self.owner_local_storage = storage;
    }

    pub(crate) fn prepend_monitor_down(
        &mut self,
        entry: StagedEntry,
    ) -> Result<(), std::collections::TryReserveError> {
        prepend_monitor_entry(&mut self.batch, entry)
    }

    pub(crate) fn prepend_monitor(
        &mut self,
        signal: Signal,
    ) -> Result<(), std::collections::TryReserveError> {
        prepend_monitor_signal(&mut self.batch, signal)
    }

    pub(crate) fn monitor_prefix_len(&self) -> usize {
        self.batch.len()
    }

    pub(crate) fn remove_monitor_prefix(&mut self) {
        if let Some(prefix) = self.batch.pop_prepared() {
            assert_monitor_prefix(prefix);
        }
        assert!(self.batch.is_empty());
    }

    /// Prepare one source-conserving resident user message.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(message: ResidentStagedMessage) -> Result<Self, ResidentStagedMessage> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(message),
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentMessage(message)),
            batch,
            owner_local_storage: None,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

impl PreparedResidentCallTraceBatch {
    /// Complete the clock on the original unpublished trace recipe.
    #[doc(hidden)]
    pub(crate) fn select_timestamp(
        &mut self,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) {
        let Some(StagedEntry::ResidentCallTrace(recipe)) = &mut self.entry else {
            unreachable!("an admitted call trace still owns its original entry");
        };
        recipe.timestamp = timestamp;
    }

    /// Prepare one destination-built call trace without touching its tracer.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(
        recipe: ResidentCallTraceRecipe,
    ) -> Result<Self, ResidentCallTraceRecipeFailure> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(ResidentCallTraceRecipeFailure { recipe }),
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentCallTrace(Box::new(recipe))),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

impl PreparedResidentSendTraceBatch {
    /// Prepare one destination-built ordinary send trace without touching its tracer.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(
        recipe: ResidentSendTraceRecipe,
    ) -> Result<Self, ResidentSendTraceRecipeFailure> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(ResidentSendTraceRecipeFailure { recipe }),
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSendTrace(Box::new(recipe))),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

impl PreparedResidentSeqTraceSendBatch {
    /// Prepare one destination-built sequential SEND without touching its tracer.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(
        recipe: ResidentSeqTraceSendRecipe,
    ) -> Result<Self, ResidentSeqTraceSendRecipeFailure> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(ResidentSeqTraceSendRecipeFailure { recipe }),
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSeqTraceSend(Box::new(recipe))),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

impl PreparedResidentSeqTraceReceiveBatch {
    /// Prepare one destination-built receive trace without touching its tracer.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(
        recipe: ResidentSeqTraceReceiveRecipe,
    ) -> Result<Self, ResidentSeqTraceReceiveRecipeFailure> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => {
                return Err(ResidentSeqTraceReceiveRecipeFailure { recipe });
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSeqTraceReceive(Box::new(recipe))),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

impl PreparedResidentExitTraceBatch {
    /// Prepare one destination-built exit trace without touching its tracer.
    #[doc(hidden)]
    pub fn try_new(
        reason: OwnedTerm,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Result<Self, ResidentExitTraceRecipeFailure> {
        let recipe = ResidentExitTraceRecipe::new(reason, tracee, timestamp);
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => {
                let reason = recipe.into_reason();
                return Err(ResidentExitTraceRecipeFailure { reason });
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentExitTrace(Box::new(recipe))),
            batch,
        })
    }

    pub(crate) fn owns_selected_owner_exit_reason(&self) -> bool {
        matches!(self.entry, Some(StagedEntry::ResidentExitTrace(_)))
    }

    pub(crate) fn replace_selected_owner_exit_reason(&mut self, reason: OwnedTerm) {
        let Some(StagedEntry::ResidentExitTrace(recipe)) = self.entry.as_mut() else {
            unreachable!("one prepared exit trace retains one reason recipe")
        };
        drop(core::mem::replace(&mut recipe.reason, reason));
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

impl PreparedResidentSystemTaskReplyBatch {
    /// Prepare one destination-built reply without touching its requester.
    #[doc(hidden)]
    pub fn try_new(
        request_id: OwnedTerm,
        kind: &SystemTaskKind,
        result: bool,
    ) -> Result<Self, ResidentSystemTaskReplyRecipeFailure> {
        let recipe = ResidentSystemTaskReplyRecipe::try_new(request_id, kind, result)?;
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => {
                let request_id = recipe.into_request_id();
                return Err(ResidentSystemTaskReplyRecipeFailure { request_id });
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSystemTaskReply(Box::new(recipe))),
            batch,
            owner_local_storage: None,
        })
    }

    /// Retain exactly the unrestricted final asynchronous tag for a tuple reply.
    pub(crate) fn try_suspension_tag(
        tag: OwnedTerm,
        status: erly_symbols::Atom,
    ) -> Result<Self, ResidentSystemTaskReplyRecipeFailure> {
        let recipe = ResidentSystemTaskReplyRecipe::SuspensionTag {
            request_id: tag,
            status,
        };
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => {
                return Err(ResidentSystemTaskReplyRecipeFailure {
                    request_id: recipe.into_request_id(),
                });
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSystemTaskReply(Box::new(recipe))),
            batch,
            owner_local_storage: None,
        })
    }

    pub(crate) fn select_suspension_status(&mut self, status: erly_symbols::Atom) {
        let Some(StagedEntry::ResidentSystemTaskReply(recipe)) = self.entry.as_mut() else {
            unreachable!("a prepared tag reply retains its canonical source role")
        };
        let ResidentSystemTaskReplyRecipe::SuspensionTag {
            status: current, ..
        } = recipe.as_mut()
        else {
            unreachable!("a suspension reply retains its tag purpose")
        };
        *current = status;
    }

    pub(crate) fn try_process_flag(reference: dreamvm_term::Ref) -> Result<Self, ()> {
        let recipe = ResidentSystemTaskReplyRecipe::ProcessFlag {
            reference,
            previous: None,
            inputs: None,
        };
        let batch = PreparedOwnedBatch::try_with_capacity(1).map_err(|_| ())?;
        Ok(Self {
            entry: Some(StagedEntry::ResidentSystemTaskReply(Box::new(recipe))),
            batch,
            owner_local_storage: None,
        })
    }

    pub(crate) fn try_process_info(reference: dreamvm_term::Ref) -> Result<Self, ()> {
        let batch = PreparedOwnedBatch::try_with_capacity(1).map_err(|_| ())?;
        let storage = PreparedOwnerLocalArrivalStorage::try_new().map_err(|_| ())?;
        Ok(Self {
            entry: Some(StagedEntry::ResidentSystemTaskReply(Box::new(
                ResidentSystemTaskReplyRecipe::ProcessInfo {
                    reference,
                    value: None,
                },
            ))),
            batch,
            owner_local_storage: Some(storage),
        })
    }

    pub(crate) fn is_process_info(&self) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::ResidentSystemTaskReply(recipe))
                if matches!(recipe.as_ref(), ResidentSystemTaskReplyRecipe::ProcessInfo { .. })
        )
    }

    pub(crate) fn select_process_info_result(&mut self, result: OwnedTerm) {
        let Some(StagedEntry::ResidentSystemTaskReply(recipe)) = self.entry.as_mut() else {
            unreachable!("a process-info reply retains its original ordinary message purpose")
        };
        let ResidentSystemTaskReplyRecipe::ProcessInfo { value, .. } = recipe.as_mut() else {
            unreachable!("a process-info reply retains its original ordinary message purpose")
        };
        assert!(value.is_none());
        *value = Some(result);
    }

    pub(crate) fn take_owner_local_storage(&mut self) -> Option<PreparedOwnerLocalArrivalStorage> {
        self.owner_local_storage.take()
    }

    pub(crate) fn retain_process_flag_inputs(
        &mut self,
        source: std::sync::Arc<dreamvm_term::OwnedTermCohort>,
    ) {
        let Some(StagedEntry::ResidentSystemTaskReply(recipe)) = self.entry.as_mut() else {
            unreachable!("flag inputs follow their original reply recipe")
        };
        let ResidentSystemTaskReplyRecipe::ProcessFlag { inputs, .. } = recipe.as_mut() else {
            unreachable!("flag inputs follow their original reply recipe")
        };
        assert!(inputs.is_none());
        *inputs = Some(source);
    }

    pub(crate) fn take_process_flag_inputs(
        &mut self,
    ) -> Option<std::sync::Arc<dreamvm_term::OwnedTermCohort>> {
        match self.entry.as_mut() {
            Some(StagedEntry::ResidentSystemTaskReply(recipe)) => match recipe.as_mut() {
                ResidentSystemTaskReplyRecipe::ProcessFlag { inputs, .. } => inputs.take(),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn select_process_flag_previous(&mut self, previous: usize) {
        let Some(StagedEntry::ResidentSystemTaskReply(recipe)) = self.entry.as_mut() else {
            unreachable!("a flag reply retains its scalar purpose")
        };
        let ResidentSystemTaskReplyRecipe::ProcessFlag {
            previous: current, ..
        } = recipe.as_mut()
        else {
            unreachable!("a flag reply retains its scalar purpose")
        };
        *current = Some(previous);
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

impl PreparedResidentSignalBatch {
    pub(crate) fn selected_send_recipe(&self) -> &ResidentSignalPublicationRecipe {
        let Some(StagedEntry::Signal(signal)) = &self.entry else {
            unreachable!("selected delivery retains its original signal");
        };
        let StagedSignalKind::Resident(recipe) = &signal.0 else {
            unreachable!("selected delivery retains its alias recipe");
        };
        recipe
    }
    pub(crate) fn selected_send_recipe_mut(&mut self) -> &mut ResidentSignalPublicationRecipe {
        let Some(StagedEntry::Signal(signal)) = &mut self.entry else {
            unreachable!("selected delivery retains its original signal");
        };
        let StagedSignalKind::Resident(recipe) = &mut signal.0 else {
            unreachable!("selected delivery retains its alias recipe");
        };
        recipe
    }
    pub(crate) fn prepend_monitor_down(
        &mut self,
        entry: StagedEntry,
    ) -> Result<(), std::collections::TryReserveError> {
        prepend_monitor_entry(&mut self.batch, entry)
    }

    pub(crate) fn prepend_monitor(
        &mut self,
        signal: Signal,
    ) -> Result<(), std::collections::TryReserveError> {
        prepend_monitor_signal(&mut self.batch, signal)
    }

    pub(crate) fn monitor_prefix_len(&self) -> usize {
        self.batch.len()
    }

    pub(crate) fn remove_monitor_prefix(&mut self) {
        if let Some(prefix) = self.batch.pop_prepared() {
            assert_monitor_prefix(prefix);
        }
        assert!(self.batch.is_empty());
    }

    pub(crate) fn is_staged_system_task_work(&self) -> bool {
        self.entry
            .as_ref()
            .is_some_and(StagedEntry::is_staged_system_task_work)
    }

    pub(crate) fn is_high_priority(&self) -> bool {
        self.entry
            .as_ref()
            .is_some_and(StagedEntry::is_high_priority_signal)
    }

    /// Recover the unpublished signal entry for an outer abort transaction.
    ///
    /// No destination lock has adopted this batch. Returning the entry lets
    /// the owner settle request fallbacks before any payload is destroyed.
    pub(crate) fn into_uncommitted_entry(mut self) -> Option<StagedEntry> {
        self.entry.take()
    }

    /// Prepare one resident signal recipe without touching its destination.
    pub(crate) fn try_recipe(
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<Self, std::collections::TryReserveError> {
        let entry = StagedEntry::Signal(Box::new(StagedSignal::from_resident_recipe(recipe)));
        let batch = PreparedOwnedBatch::try_with_capacity(1)?;
        Ok(Self {
            entry: Some(entry),
            batch,
        })
    }

    /// Prepare one resident signal while recovering its exact owned roots on
    /// capacity refusal.
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_recipe_recover(
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<Self, ResidentSignalPublicationRecipe> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(recipe),
        };
        Ok(Self {
            entry: Some(StagedEntry::Signal(Box::new(
                StagedSignal::from_resident_recipe(recipe),
            ))),
            batch,
        })
    }

    /// Prebuild one port-exit entry while recovering the exact reason on every
    /// fallible reservation rejection.
    pub(crate) fn try_port_exit(
        from: &dreamvm_term::Port,
        reason: PreparedResidentPortExitReason<'_>,
    ) -> Result<Self, ()> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(()),
        };
        let recipe = match reason {
            PreparedResidentPortExitReason::Normal => {
                ResidentSignalPublicationRecipe::normal_port_exit(from.clone())
                    .expect("a normal port exit owns no term roles")
            }
            PreparedResidentPortExitReason::Abnormal(reason) => {
                let mut storage = match OwnedTermCohort::reserve_exact_storage(1) {
                    Ok(storage) => storage,
                    Err(_) => return Err(()),
                };
                storage.push(reason.clone());
                let roots = OwnedTermCohort::from_preallocated(storage)
                    .expect("one exact owned reason always forms one cohort");
                ResidentSignalPublicationRecipe::abnormal_port_exit(from.clone(), roots)
                    .expect("an abnormal port exit owns exactly one term role")
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::Signal(Box::new(
                StagedSignal::from_resident_recipe(recipe),
            ))),
            batch,
        })
    }

    /// Prepare one request which keeps its false reply until inbox install.
    pub(crate) fn try_system_task_request(
        recipe: ResidentSignalPublicationRecipe,
        failure: Option<crate::PreparedResidentSignalDelivery>,
    ) -> Result<Self, std::collections::TryReserveError> {
        let entry = StagedEntry::ResidentSystemTaskRequest {
            signal: Box::new(StagedSignal::from_resident_recipe(recipe)),
            failure: failure.map(Box::new),
        };
        let batch = PreparedOwnedBatch::try_with_capacity(1)?;
        Ok(Self {
            entry: Some(entry),
            batch,
        })
    }

    pub(crate) fn retain_process_flag_inputs(
        &mut self,
        source: std::sync::Arc<dreamvm_term::OwnedTermCohort>,
    ) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("flag inputs retain their original signal")
        };
        let StagedSignalKind::ProcessFlagRequest { reply, .. } = &mut signal.0 else {
            unreachable!("flag inputs retain their original request")
        };
        reply.retain_process_flag_inputs(source);
    }

    /// Prepare one rootless identity signal without touching its destination.
    pub(crate) fn try_identity(signal: Signal) -> Result<Self, std::collections::TryReserveError> {
        let entry = StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(signal)));
        let batch = PreparedOwnedBatch::try_with_capacity(1)?;
        Ok(Self {
            entry: Some(entry),
            batch,
        })
    }

    /// Prepare one identity signal while returning its exact source on a
    /// carrier-allocation refusal.
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_identity_recover(
        signal: Signal,
    ) -> Result<Self, (std::collections::TryReserveError, Signal)> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(error) => return Err((error, signal)),
        };
        Ok(Self {
            entry: Some(StagedEntry::Signal(Box::new(
                StagedSignal::from_identity_signal(signal),
            ))),
            batch,
        })
    }

    pub(crate) fn select_process_suspension_result(
        &mut self,
        result: dreamvm_resources::ProcessSuspensionResult,
    ) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a suspension reply retains one identity signal")
        };
        let StagedSignalKind::ProcessSuspensionReply { fence, .. } = &mut signal.0 else {
            unreachable!("a suspension reply retains its exact fence")
        };
        fence.select(result);
    }

    /// Mark the unique stable liveness reply as a live-target answer.
    pub(crate) fn select_native_info_snapshot(
        &mut self,
        value: Option<crate::NativeResidentSnapshot>,
    ) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a native diagnostic reply retains its identity signal")
        };
        let StagedSignalKind::NativeInfoReply { fence } = &mut signal.0 else {
            unreachable!("a native diagnostic reply retains its exact purpose")
        };
        fence.select(value);
    }

    pub(crate) fn mark_process_liveness_alive(&mut self) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a prepared liveness reply retains one identity signal")
        };
        let StagedSignalKind::ProcessLivenessReply { fence } = &mut signal.0 else {
            unreachable!("a prepared liveness reply retains its exact fence")
        };
        fence.mark_alive();
    }

    pub(crate) fn select_debugger_context_unavailable(&mut self) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a debugger refusal retains one identity signal")
        };
        let StagedSignalKind::IntrospectReply { fence } = &mut signal.0 else {
            unreachable!("a debugger refusal retains its exact fence")
        };
        fence.select_debugger_context_unavailable();
    }

    /// Select a source-free trace snapshot in the exact prepared reply fence.
    pub(crate) fn select_trace_info_result(
        &mut self,
        snapshot: Result<
            dreamvm_resources::ResidentTraceInfoSnapshot,
            dreamvm_resources::ResidentTraceInfoFailure,
        >,
    ) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("an introspection reply retains one identity signal")
        };
        let StagedSignalKind::IntrospectReply { fence } = &mut signal.0 else {
            unreachable!("an introspection reply retains its exact fence")
        };
        fence.select_trace_info(snapshot);
    }

    /// Replace the default-`undefined` introspection reply with the unique
    /// detached snapshot selected by target service.
    pub(crate) fn select_introspect_result(&mut self, result: dreamvm_term::DetachedTerm) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a prepared introspection reply retains one identity signal")
        };
        let StagedSignalKind::IntrospectReply { fence } = &mut signal.0 else {
            unreachable!("a prepared introspection reply retains its exact fence")
        };
        fence.select_result(result);
    }

    pub(crate) fn owns_selected_owner_exit_reason(&self) -> bool {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_ref() else {
            unreachable!("a prepared signal batch retains one signal entry")
        };
        match &signal.0 {
            StagedSignalKind::Resident(recipe) => recipe.owns_selected_owner_exit_reason(),
            _ => false,
        }
    }

    pub(crate) fn replace_selected_owner_exit_reason(&mut self, roots: OwnedTermCohort) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a prepared signal batch retains one signal entry")
        };
        let StagedSignalKind::Resident(recipe) = &mut signal.0 else {
            unreachable!("an owner-reason publication retains one resident recipe")
        };
        recipe.replace_selected_owner_exit_reason(roots);
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

/// One producer admission held after its paired notice is allocation-complete.
///
/// The signal remains private until the caller publishes it and consumes the
/// returned wake claim into the already-prepared notice. Dropping an
/// uncommitted admission releases the producer lock before destroying the
/// detached signal batch.
pub(crate) struct PreparedResidentSignalCommit<'producer> {
    producer: &'producer Arc<ArrivalIngress>,
    staged: Option<MutexGuard<'producer, ArrivalIngressState>>,
    batch: Option<PreparedOwnedBatch<StagedEntry>>,
    staged_system_task_work: bool,
    high_priority: bool,
}

impl PreparedResidentSignalCommit<'_> {
    pub(crate) fn commit_selected_alias(
        mut self,
        route: &crate::ResolvedPidRoute,
        accepted: &mut Option<InboxMessageDataMode>,
    ) -> Option<ArrivalWakeClaim> {
        assert!(accepted.is_none());
        assert!(route.same_arrival_ingress(self.producer));
        let mode = InboxMessageDataMode::from_off_heap(route.effective_mailbox_off_heap());
        let batch = self
            .batch
            .as_mut()
            .expect("an admission retains its source");
        let recipe = batch
            .iter_mut()
            .find_map(|entry| match entry {
                StagedEntry::Signal(signal) => match &mut signal.0 {
                    StagedSignalKind::Resident(recipe) => Some(recipe),
                    _ => None,
                },
                _ => None,
            })
            .expect("a selected alias retains its signal recipe");
        recipe.set_selected_alias_fragment_mode(mode);
        self.commit_with(|| *accepted = Some(mode))
    }
    /// Restore the original allocation-complete signal after a revoked loan.
    /// The arrival lock is released before returning its unchanged source.
    pub(crate) fn into_uncommitted_signal(mut self) -> PreparedResidentSignalBatch {
        drop(self.staged.take());
        let mut batch = self
            .batch
            .take()
            .expect("an uncommitted signal retains its batch");
        let entry = batch
            .pop_prepared()
            .expect("one signal occupies one reserved entry");
        assert!(
            batch.len() <= 1,
            "only a MONITOR prefix precedes the signal"
        );
        PreparedResidentSignalBatch {
            entry: Some(entry),
            batch,
        }
    }

    /// Publish the signal before consuming its wake claim into the notice.
    pub(crate) fn commit(self) -> Option<ArrivalWakeClaim> {
        self.commit_with(|| {})
    }

    /// Commit a prepared source and its scalar admission under the same guard.
    pub(crate) fn commit_with(mut self, publish: impl FnOnce()) -> Option<ArrivalWakeClaim> {
        let batch = self.batch.take()?;
        let Some(staged) = self.staged.as_mut() else {
            drop(batch);
            return None;
        };
        let signal_count = batch.len();
        let high_priority = self.high_priority;
        let staged_system_task_work = self.staged_system_task_work;
        self.producer.commit_staged_prepared(
            staged,
            batch,
            |staged| {
                staged.signals = staged
                    .signals
                    .checked_add(signal_count)
                    .expect("signal count overflowed");
                staged.high_priority_signals = staged
                    .high_priority_signals
                    .checked_add(usize::from(high_priority))
                    .expect("high-priority signal count overflowed");
                if staged_system_task_work {
                    staged.staged_system_task_work = staged
                        .staged_system_task_work
                        .checked_add(1)
                        .expect("staged system-task work count overflowed");
                }
            },
            None,
            publish,
        )
    }
}

impl Drop for PreparedResidentSignalCommit<'_> {
    fn drop(&mut self) {
        drop(self.staged.take());
        drop(self.batch.take());
    }
}

/// One producer admission held after its paired reply notice is prepared.
#[doc(hidden)]
pub struct PreparedResidentEntryCommit<'producer> {
    producer: &'producer Arc<ArrivalIngress>,
    staged: Option<MutexGuard<'producer, ArrivalIngressState>>,
    batch: Option<PreparedOwnedBatch<StagedEntry>>,
}

impl PreparedResidentEntryCommit<'_> {
    /// Publish a routed message with its accepted mode and placement choice.
    /// The exact route's mode is read while this admission retains the ingress guard.
    #[doc(hidden)]
    pub fn commit_selected_message(
        mut self,
        route: &crate::ResolvedPidRoute,
        force_fragment: bool,
        accepted: &mut Option<InboxMessageDataMode>,
    ) -> (Option<ArrivalWakeClaim>, InboxMessageDataMode) {
        assert!(
            accepted.is_none(),
            "one routed admission settles one receipt"
        );
        assert!(route.same_arrival_ingress(self.producer));
        let mode = InboxMessageDataMode::from_off_heap(route.effective_mailbox_off_heap());
        let batch = self
            .batch
            .as_mut()
            .expect("an admission retains its source");
        let message = batch
            .iter_mut()
            .find_map(|entry| match entry {
                StagedEntry::ResidentMessage(message) => Some(message),
                _ => None,
            })
            .expect("a routed user message retains its original entry");
        assert!(
            message
                .accepted_placement
                .replace(SelectedMessagePlacement::new(mode, force_fragment))
                .is_none()
        );
        (self.commit_inner(Some((accepted, mode))), mode)
    }
    /// Recover the original user message before arrival publication.
    /// The ingress guard is released before its source is returned.
    pub(crate) fn into_uncommitted_message(mut self) -> PreparedResidentMessageBatch {
        drop(self.staged.take());
        let mut batch = self
            .batch
            .take()
            .expect("an uncommitted message retains its batch");
        let entry = batch
            .pop_prepared()
            .expect("one message retains one reserved entry");
        assert!(
            batch.len() <= 1,
            "only a MONITOR prefix precedes the message"
        );
        assert!(matches!(&entry, StagedEntry::ResidentMessage(_)));
        PreparedResidentMessageBatch {
            entry: Some(entry),
            batch,
            owner_local_storage: None,
        }
    }

    #[doc(hidden)]
    pub fn commit(self) -> Option<ArrivalWakeClaim> {
        self.commit_inner(None)
    }

    fn commit_inner(
        mut self,
        accepted_mode: Option<(&mut Option<InboxMessageDataMode>, InboxMessageDataMode)>,
    ) -> Option<ArrivalWakeClaim> {
        let batch = self.batch.take()?;
        let Some(staged) = self.staged.as_mut() else {
            drop(batch);
            return None;
        };
        let monitor_count = batch.len().saturating_sub(1);
        self.producer.commit_staged_prepared(
            staged,
            batch,
            |staged| {
                staged.signals = staged
                    .signals
                    .checked_add(monitor_count)
                    .expect("signal count overflowed");
                staged.messages = staged
                    .messages
                    .checked_add(1)
                    .expect("message count overflowed");
            },
            accepted_mode,
            || {},
        )
    }
}

impl Drop for PreparedResidentEntryCommit<'_> {
    fn drop(&mut self) {
        drop(self.staged.take());
        drop(self.batch.take());
    }
}

impl StagedSignal {
    fn is_resident_recipe(&self) -> bool {
        matches!(self.0, StagedSignalKind::Resident(_))
    }

    pub(super) fn is_high_priority(&self) -> bool {
        matches!(
            &self.0,
            StagedSignalKind::Resident(recipe) if recipe.is_high_priority()
        )
    }
}

/// One owner-side FIFO drain which keeps later producers behind its front.
///
/// The guard takes the admitted batch while retaining the producer lock. A
/// temporary destination failure can therefore restore the current entry and
/// untouched suffix without allocating and without letting a later arrival
/// overtake either. Successful entries are retired from the guard one at a
/// time. An unreturnable source failure explicitly retires the suffix before
/// the destination enters its fatal terminal.
#[doc(hidden)]
pub struct GuardedResidentStagedDrain {
    owner: Option<ArrivalOwnerClaim>,
}

/// One unwind-safe staged front claim.
#[doc(hidden)]
pub struct GuardedResidentStagedFront<'drain> {
    drain: &'drain mut GuardedResidentStagedDrain,
    pub(super) entry: Option<StagedEntry>,
    is_message: bool,
    is_high_priority: bool,
    is_staged_system_task_work: bool,
}

/// Prepared rootless publication which restores its claimed source on unwind.
#[doc(hidden)]
pub struct GuardedResidentRootlessStagedPublication<'drain> {
    pub(super) front: Option<GuardedResidentStagedFront<'drain>>,
    pub(super) publication: Option<PrevalidatedResidentSignalPublication>,
    #[cfg(test)]
    pub(super) reject_postcommit: bool,
}

/// Result of reserving one guarded rootless producer front.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the guarded source and its prepared destination stay together for allocation-free restoration"
)]
pub enum ResidentRootlessStagedFrontPreparation<'drain> {
    /// The source and destination reservation remain joined until publication.
    Prepared(GuardedResidentRootlessStagedPublication<'drain>),
    /// A rooted source remains armed at the exact FIFO front.
    Rooted(GuardedResidentStagedFront<'drain>),
    /// An already canceled conversion retains its original staged front.
    Discard(GuardedResidentStagedFront<'drain>),
    /// Temporary destination storage refusal retains the exact source.
    Retry(GuardedResidentStagedFront<'drain>),
    /// A permanent reservation or validation failure retains the exact front.
    Fatal(GuardedResidentStagedFront<'drain>),
}

/// Armed rooted publication which restores its exact producer front on drop.
#[doc(hidden)]
pub struct GuardedResidentStagedPublication<'drain> {
    pub(super) front: Option<GuardedResidentStagedFront<'drain>>,
    pub(super) publication: Option<PrevalidatedResidentStagedPublication>,
}

/// Result of prevalidating one rooted arrival front.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the move-only staged protocol retains its complete admitted owner inline"
)]
pub enum ResidentStagedFrontPreparation<'drain> {
    Prepared(GuardedResidentStagedPublication<'drain>),
    /// Persistent origin withdrawn before any destination graph is installed.
    Discard(GuardedResidentStagedFront<'drain>),
    /// A frozen queue conversion still owns this exact same-owner source row.
    MessageQueueDataConversionRequired(GuardedResidentStagedFront<'drain>),
    Retry(GuardedResidentStagedFront<'drain>),
    Fatal(GuardedResidentStagedFront<'drain>),
}

impl GuardedResidentStagedFront<'_> {
    /// Exact persistent origin carried by this original ingress front.
    #[doc(hidden)]
    pub fn time_offset_reference(&self) -> Option<&Ref> {
        let StagedEntry::Signal(signal) = self.entry.as_ref()? else {
            return None;
        };
        let StagedSignalKind::Resident(recipe) = &signal.0 else {
            return None;
        };
        recipe.time_offset_reference()
    }

    pub(crate) fn untagged_down_ref(&self) -> Option<&Ref> {
        let StagedEntry::Signal(signal) = self.entry.as_ref()? else {
            return None;
        };
        let StagedSignalKind::Resident(recipe) = &signal.0 else {
            return None;
        };
        recipe.untagged_down_ref()
    }

    /// Enrich this same front before destination prevalidation. The caller
    /// keeps its original immutable tag owner until signal fold commits.
    pub(crate) fn try_attach_down_tag(&mut self, tag: OwnedTerm) -> Result<(), ()> {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            return Err(());
        };
        let StagedSignalKind::Resident(recipe) = &mut signal.0 else {
            return Err(());
        };
        recipe.try_attach_down_tag(tag)
    }

    fn restore_current(&mut self) {
        let Some(entry) = self.entry.take() else {
            return;
        };
        let owner = self
            .drain
            .owner
            .as_mut()
            .expect("an active arrival drain retains its owner claim");
        owner.with_state(|state| {
            let drain = state
                .batch
                .as_mut()
                .expect("an active arrival front retains its source batch");
            if let Err(entry) = drain.restore_front(entry) {
                std::mem::forget(entry);
            }
            state.borrowed = state
                .borrowed
                .checked_sub(1)
                .expect("one borrowed arrival front remains accounted");
            state.assert_invariants();
        });
        owner.notify_quiesced();
    }

    /// Restore this exact FIFO front and return its resident owner claim.
    ///
    /// # Panics
    ///
    /// Panics if the active front loses its source batch or owner claim, or
    /// restoring it violates arrival accounting.
    #[must_use]
    pub fn restore_and_take_owner_claim(mut self) -> ArrivalOwnerClaim {
        self.restore_current();
        self.drain
            .owner
            .take()
            .expect("an unfinished arrival drain retains its owner claim")
    }

    /// Whether the original front can publish without installing heap words.
    #[must_use]
    #[doc(hidden)]
    pub fn is_rootless_identity(&self) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::Signal(signal)) if !signal.is_resident_recipe()
        )
    }

    /// Whether this front is a scalar relationship with no trace or mailbox
    /// configuration effect. Its original signal fold still owns accounting.
    #[must_use]
    #[doc(hidden)]
    pub fn is_scalar_relationship(&self) -> bool {
        matches!(self.entry.as_ref(), Some(StagedEntry::Signal(signal))
            if matches!(&signal.0, StagedSignalKind::Monitor { .. } | StagedSignalKind::Demonitor { .. }))
    }

    /// Whether a following message needs only bounded plain-message import.
    #[must_use]
    #[doc(hidden)]
    pub fn is_plain_portable_small_message(&self) -> bool {
        matches!(self.entry.as_ref(), Some(StagedEntry::ResidentMessage(message))
            if !message.priority && matches!(message.token, ResidentStagedSeqTrace::Reset)
                && matches!(message.source, ResidentStagedMessageSource::PortableSmall(_)))
    }

    /// Whether this FIFO front names the exact receiver-local copied row.
    /// The weak Inbox brand and slot generation remain observations only.
    #[must_use]
    #[doc(hidden)]
    pub fn is_same_owner_arrival(&self, expected: &SameOwnerInboxArrival) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::ResidentMessage(ResidentStagedMessage {
                source: ResidentStagedMessageSource::SameOwner(actual), ..
            })) if actual.inbox.ptr_eq(&expected.inbox)
                && actual.slot == expected.slot
                && actual.generation == expected.generation
        )
    }

    pub(crate) fn same_owner_arrival(&self) -> Option<&SameOwnerInboxArrival> {
        let Some(StagedEntry::ResidentMessage(ResidentStagedMessage {
            source: ResidentStagedMessageSource::SameOwner(arrival),
            ..
        })) = self.entry.as_ref()
        else {
            return None;
        };
        Some(arrival)
    }

    /// Whether the retained owner claim includes an unprocessed direct kill.
    pub(crate) fn has_staged_direct_kill(&self) -> bool {
        self.drain
            .owner
            .as_ref()
            .is_some_and(ArrivalOwnerClaim::has_staged_high_priority_signal)
    }

    /// Whether this exact arrival front installs an ordered process signal.
    /// The receiver services that prefix before importing later messages.
    #[must_use]
    #[doc(hidden)]
    pub fn is_signal(&self) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::Signal(_) | StagedEntry::ResidentSystemTaskRequest { .. })
        )
    }

    pub(crate) fn owned_system_task_kind(&self) -> Option<bool> {
        let signal = match self.entry.as_ref()? {
            StagedEntry::Signal(signal) | StagedEntry::ResidentSystemTaskRequest { signal, .. } => {
                signal
            }
            _ => return None,
        };
        let StagedSignalKind::Resident(recipe) = &signal.0 else {
            return None;
        };
        recipe.system_task_kind()
    }

    pub(crate) fn take_owned_system_task(
        &mut self,
    ) -> (
        ResidentSignalPublicationRecipe,
        Option<crate::PreparedResidentSignalDelivery>,
    ) {
        let (signal, failure) = match self
            .entry
            .take()
            .expect("the original system request remains guarded")
        {
            StagedEntry::Signal(signal) => (signal, None),
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                (signal, failure.map(|failure| *failure))
            }
            _ => unreachable!(),
        };
        let ResidentStagedSignal::Recipe(recipe) = signal.into_resident_signal() else {
            unreachable!()
        };
        (recipe, failure)
    }

    pub(crate) fn owned_message_purpose(
        &self,
    ) -> Option<(bool, bool, Option<SelectedMessagePlacement>)> {
        let Some(StagedEntry::ResidentMessage(message)) = self.entry.as_ref() else {
            return None;
        };
        matches!(
            message.source,
            ResidentStagedMessageSource::Owned(_)
                | ResidentStagedMessageSource::PortableSmall(_)
                | ResidentStagedMessageSource::NativeRecipe(_)
        )
        .then_some((
            message.priority,
            matches!(message.token, ResidentStagedSeqTrace::Live(_)),
            message.accepted_placement,
        ))
    }

    pub(crate) fn is_message_queue_data_conversion(&self) -> bool {
        matches!(self.entry.as_ref(), Some(StagedEntry::Signal(signal))
            if matches!(&signal.0, StagedSignalKind::MessageQueueDataConversion(_)))
    }

    #[doc(hidden)]
    pub fn take_owned_message(&mut self) -> ResidentStagedMessage {
        let Some(StagedEntry::ResidentMessage(message)) = self.entry.take() else {
            unreachable!("the prevalidated owned arrival retains its original message")
        };
        message
    }

    pub(crate) fn is_signal_fold_recipe(&self) -> bool {
        matches!(self.entry.as_ref(), Some(StagedEntry::Signal(signal))
            if matches!(&signal.0, StagedSignalKind::Resident(recipe)
                if recipe.fold_snapshot().is_some()))
    }

    pub(crate) fn take_signal_fold_recipe(&mut self) -> ResidentSignalPublicationRecipe {
        let Some(StagedEntry::Signal(signal)) = self.entry.take() else {
            unreachable!("the prevalidated fold front retains its original signal")
        };
        let ResidentStagedSignal::Recipe(recipe) = signal.into_resident_signal() else {
            unreachable!("the prevalidated fold front retains its original recipe")
        };
        recipe
    }

    /// Whether this exact FIFO front is one selected introspection request.
    ///
    /// The owner samples this scalar classification before destination
    /// publication. After the request commits, dropping the enclosing guarded
    /// drain restores the untouched producer suffix, which gives the request
    /// the same message-queue cutoff OTP applies at `PROCESS_INFO`.
    #[must_use]
    #[doc(hidden)]
    pub fn is_selected_introspect_request(&self) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::Signal(signal))
                if matches!(&signal.0, StagedSignalKind::IntrospectRequest { .. })
        )
    }

    /// Retire a selected request which cannot run under a native holder.
    ///
    /// The request never entered the resident inbox, so its paired false reply
    /// remains the sole completion authority.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_system_task_request(
        mut self,
    ) -> Result<RetiredSelectedSystemTaskRequest, Self> {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match entry {
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let failure = failure.map(|failure| *failure);
                self.commit();
                let source_drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(signal);
                }));
                Ok(RetiredSelectedSystemTaskRequest {
                    failure,
                    source_drop,
                })
            }
            entry => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    /// Retire a selected introspection request which cannot run here.
    ///
    /// The prepared default reply is separated before the item source can run
    /// user resource destructors. The caller must restore the producer lock by
    /// dropping the enclosing drain before publishing or retiring either half.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_introspect_request(
        mut self,
    ) -> Result<RetiredSelectedIntrospectRequest, Self> {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match entry.retire_selected_introspect_request() {
            Ok(retired) => {
                self.commit();
                Ok(retired)
            }
            Err(entry) => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    /// Retire one exact introspection request and return its owner claim.
    ///
    /// # Panics
    ///
    /// Panics if the active front loses its entry or owner claim, or committing
    /// the front violates arrival accounting.
    ///
    /// # Errors
    ///
    /// Returns the unchanged guarded front if its entry is not the requested
    /// request kind. Dropping that front restores the entry for retry.
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_introspect_request_and_take_owner(
        mut self,
    ) -> Result<(RetiredSelectedIntrospectRequest, ArrivalOwnerClaim), Self> {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match entry.retire_selected_introspect_request() {
            Ok(retired) => {
                let owner = self.commit_and_take_owner_claim();
                Ok((retired, owner))
            }
            Err(entry) => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    /// Retire one exact system-task request and return its owner claim.
    ///
    /// # Panics
    ///
    /// Panics if the active front loses its entry or owner claim, or committing
    /// the front violates arrival accounting.
    ///
    /// # Errors
    ///
    /// Returns the unchanged guarded front if its entry is not the requested
    /// request kind. Dropping that front restores the entry for retry.
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_system_task_request_and_take_owner(
        mut self,
    ) -> Result<(RetiredSelectedSystemTaskRequest, ArrivalOwnerClaim), Self> {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match entry {
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let failure = failure.map(|failure| *failure);
                let owner = self.commit_and_take_owner_claim();
                let source_drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(signal);
                }));
                Ok((
                    RetiredSelectedSystemTaskRequest {
                        failure,
                        source_drop,
                    },
                    owner,
                ))
            }
            entry => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    pub(super) fn take_rootless_identity_after_prevalidation(&mut self) -> Signal {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        let StagedEntry::Signal(signal) = entry else {
            unreachable!("the prevalidated rootless source remains a signal")
        };
        let ResidentStagedSignal::Identity(signal) = signal.into_resident_signal() else {
            unreachable!("the prevalidated rootless source remains identity-only")
        };
        signal
    }

    /// Commit a successfully installed and published source.
    fn commit_state(&mut self) {
        assert!(
            self.entry.is_none(),
            "a staged front cannot commit before source transit"
        );
        let owner = self
            .drain
            .owner
            .as_mut()
            .expect("an active arrival drain retains its owner claim");
        owner.with_state(|state| {
            state.observed = state
                .observed
                .checked_add(1)
                .expect("arrival observed frontier exhausted");
            state.borrowed = state
                .borrowed
                .checked_sub(1)
                .expect("one committed arrival front remains accounted");
            if self.is_message {
                state.messages = state
                    .messages
                    .checked_sub(1)
                    .expect("one committed message was counted in the arrival cohort");
            } else {
                state.signals = state
                    .signals
                    .checked_sub(1)
                    .expect("one committed signal was counted in the arrival cohort");
                if self.is_staged_system_task_work {
                    state.staged_system_task_work =
                        state.staged_system_task_work.checked_sub(1).expect(
                            "one committed system-task entry was counted in the arrival cohort",
                        );
                }
                if self.is_high_priority {
                    state.high_priority_signals =
                        state.high_priority_signals.checked_sub(1).expect(
                            "one committed high-priority signal was counted in the arrival cohort",
                        );
                }
            }
            state.assert_invariants();
        });
        owner.notify_quiesced();
    }

    #[doc(hidden)]
    pub fn commit(mut self) {
        self.commit_state();
    }

    /// Commit this exact front and return the claim for a later owner slot.
    ///
    /// # Panics
    ///
    /// Panics if the source has not entered transit, the owner claim is absent,
    /// or the observed frontier and borrowed-front counters cannot advance.
    #[must_use]
    pub fn commit_and_take_owner_claim(mut self) -> ArrivalOwnerClaim {
        self.commit_state();
        self.drain
            .owner
            .take()
            .expect("an unfinished arrival drain retains its owner claim")
    }

    /// Complete only this withdrawn notification and return its original source
    /// for retirement after the resident loan. The suffix keeps its owner claim.
    ///
    /// # Panics
    ///
    /// Panics if the original source or arrival owner claim is absent.
    #[must_use]
    pub fn discard_and_take_owner_claim(mut self) -> (StagedEntry, ArrivalOwnerClaim) {
        let entry = self
            .entry
            .take()
            .expect("discard retains its exact source front");
        self.commit_state();
        let owner = self
            .drain
            .owner
            .take()
            .expect("discard keeps the original suffix claim");
        (entry, owner)
    }

    /// Seal admission and retire the current source plus untouched suffix.
    ///
    /// # Panics
    ///
    /// Panics if the guarded current source or its owner claim is absent.
    pub fn seal_admission_and_retire(mut self) -> Vec<StagedEntry> {
        let current = self
            .entry
            .take()
            .expect("fatal containment retains its current source");
        self.drain
            .seal_admission_and_retire_current_and_suffix(current)
    }

    /// Seal admission after the installer has irreversibly retired the source.
    ///
    /// # Panics
    ///
    /// Panics if the source has not moved out of the front or its owner claim
    /// is absent.
    pub fn seal_admission_after_source_transit(self) -> Vec<StagedEntry> {
        assert!(
            self.entry.is_none(),
            "source transit begins only after the guarded source moves"
        );
        self.drain.seal_admission_and_retire_suffix()
    }
}

impl GuardedResidentRootlessStagedPublication<'_> {
    /// Publish the prevalidated identity signal and retire its exact source.
    ///
    /// A rejected postcommit conversion returns the still-armed transaction.
    /// Dropping that transaction restores the source at the producer front.
    ///
    /// # Errors
    ///
    /// Returns the still-armed transaction if its identity publication cannot
    /// become a rootless postcommit carrier. Drop restores the original front.
    ///
    /// # Panics
    ///
    /// Panics if the armed transaction loses its publication or source claim,
    /// or the prevalidated destination and arrival accounting disagree.
    #[allow(
        clippy::result_large_err,
        reason = "failed conversion returns the armed publication for exact producer-front restoration"
    )]
    pub fn publish_into(mut self, inbox: &mut Inbox) -> Result<bool, Self> {
        #[cfg(test)]
        if self.reject_postcommit {
            return Err(self);
        }
        let publication = self
            .publication
            .take()
            .expect("an armed rootless transaction retains one publication");
        let postcommit = match publication.into_rootless_scheduler_postcommit() {
            Ok(postcommit) => postcommit,
            Err(publication) => {
                self.publication = Some(publication);
                return Err(self);
            }
        };
        let (retired, _) = inbox
            .prepare_scheduler_resident_inbox_postcommit(postcommit)
            .publish();
        self.front
            .take()
            .expect("an armed rootless transaction retains its source claim")
            .commit();
        Ok(retired)
    }

    /// Seal admission after a postcommit conversion rejects the exact source.
    ///
    /// # Panics
    ///
    /// Panics if the transaction loses its publication or source claim, or
    /// restoring that source would replace an already retained entry.
    pub fn seal_admission_and_retire(mut self) -> Vec<StagedEntry> {
        let publication = self
            .publication
            .take()
            .expect("an armed rootless transaction retains one publication");
        let entry = publication.into_identity_staged_entry();
        let mut front = self
            .front
            .take()
            .expect("an armed rootless transaction retains its source claim");
        assert!(
            front.entry.replace(entry).is_none(),
            "one failed rootless transaction restores exactly one source"
        );
        front.seal_admission_and_retire()
    }
}

impl GuardedResidentStagedPublication<'_> {
    /// Whether installation may publish priority-message marker work.
    #[doc(hidden)]
    pub fn requires_priority_marker_count_storage(&self) -> bool {
        self.publication.as_ref().is_some_and(
            PrevalidatedResidentStagedPublication::requires_priority_marker_count_storage,
        )
    }

    /// Install an already copied receiver-local message without moving roots.
    ///
    /// A miss keeps this exact prepared front armed for the ordinary consumer.
    /// Qualification reads the current payload under the original heap loan;
    /// no inventory, import, collection or callback can run on this branch.
    ///
    /// # Errors
    ///
    /// Returns a miss without consuming the prepared publication if its source
    /// is not the exact copied-message family, its token is not reset, or its
    /// current payload fails qualification under this heap loan.
    ///
    /// # Panics
    ///
    /// Panics if a qualified copied-message publication changes family or the
    /// canonical nonmoving installer violates its no-further-refusal contract.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "a miss leaves the original prepared front armed for its canonical consumer"
    )]
    pub fn try_install_same_owner_message(
        &mut self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<SchedulerResidentInboxPostcommitPublication, ()> {
        let needs_marker_scan = self.publication.as_ref().is_some_and(
            PrevalidatedResidentStagedPublication::requires_priority_marker_count_storage,
        );
        let Some(PrevalidatedResidentStagedPublication::Message(message)) =
            self.publication.as_mut()
        else {
            return Err(());
        };
        if !matches!(message.source, ResidentStagedMessageSource::SameOwner(_))
            || !matches!(message.token, ResidentInboxMsgToken::Nil)
        {
            return Err(());
        }
        let payload = message.payload;
        let inspected = heap.with_term_ref(payload, |term| {
            if needs_marker_scan {
                term.visit_internal_refs(|reference| {
                    message.observe_priority_marker_reference(reference);
                })
            } else {
                Ok(())
            }
        });
        if !matches!(inspected, Ok(Ok(()))) {
            return Err(());
        }
        let PrevalidatedResidentStagedPublication::Message(message) = self.take_publication()
        else {
            unreachable!("the qualified publication remains the original message");
        };
        // SameOwner installation reuses the original root. Priority work scans
        // that exact value before the publication consumes its source.
        Ok(message
            .install_for_scheduler_terminal(
                heap,
                lease,
                None,
                atoms,
                |_| Err::<Rootset<'_>, ()>(()),
            )
            .unwrap_or_else(|_| {
                panic!("a qualified copied message installs without further refusal")
            }))
    }

    /// Lend the prevalidated carrier to the one destination installer.
    ///
    /// # Panics
    ///
    /// Panics if this transaction no longer owns an unconsumed publication.
    pub fn take_publication(&mut self) -> PrevalidatedResidentStagedPublication {
        self.publication
            .take()
            .expect("an armed rooted transaction retains one publication")
    }

    /// Restore a retryable installer result to the still-guarded FIFO front.
    ///
    /// # Panics
    ///
    /// Panics if the source claim is absent or already holds a restored entry.
    pub fn restore_retry(&mut self, entry: StagedEntry) {
        let front = self
            .front
            .as_mut()
            .expect("an armed rooted transaction retains its source claim");
        assert!(
            front.entry.replace(entry).is_none(),
            "one rooted retry restores exactly one source"
        );
    }

    /// Commit a successfully installed source.
    ///
    /// # Panics
    ///
    /// Panics if the publication has not been consumed, its source claim is
    /// absent, or committing the front violates arrival accounting.
    pub fn commit(mut self) {
        assert!(
            self.publication.is_none(),
            "rooted publication commits only after installation"
        );
        self.front
            .take()
            .expect("an armed rooted transaction retains its source claim")
            .commit();
    }

    /// Commit one installed front and return the owner claim for a later slot.
    ///
    /// # Panics
    ///
    /// Panics if installation has not consumed the publication or the source
    /// and owner claims no longer satisfy the front-commit contract.
    #[must_use]
    pub fn commit_and_take_owner_claim(mut self) -> ArrivalOwnerClaim {
        assert!(
            self.publication.is_none(),
            "rooted publication commits only after installation"
        );
        self.front
            .take()
            .expect("an armed rooted transaction retains its source claim")
            .commit_and_take_owner_claim()
    }

    /// Restore an uncommitted front and return the owner claim for retry.
    ///
    /// # Panics
    ///
    /// Panics if the source claim is absent or restoring the publication
    /// would replace an already retained entry.
    #[must_use]
    pub fn restore_and_take_owner_claim(mut self) -> ArrivalOwnerClaim {
        if let Some(publication) = self.publication.take() {
            let entry = publication.into_staged_entry();
            let front = self
                .front
                .as_mut()
                .expect("an armed rooted transaction retains its source claim");
            assert!(front.entry.replace(entry).is_none());
        }
        self.front
            .take()
            .expect("an armed rooted transaction retains its source claim")
            .restore_and_take_owner_claim()
    }

    /// Seal admission after one-way source transit rejected.
    ///
    /// # Panics
    ///
    /// Panics if the installer has not consumed the publication or its source
    /// claim and owner claim are absent.
    pub fn seal_admission_after_source_transit(mut self) -> Vec<StagedEntry> {
        assert!(
            self.publication.is_none(),
            "source transit follows consumption by the installer"
        );
        self.front
            .take()
            .expect("an armed rooted transaction retains its source claim")
            .seal_admission_after_source_transit()
    }
}

impl Drop for GuardedResidentStagedPublication<'_> {
    fn drop(&mut self) {
        let Some(publication) = self.publication.take() else {
            return;
        };
        let entry = publication.into_staged_entry();
        let front = self
            .front
            .as_mut()
            .expect("an armed rooted publication retains its source claim");
        assert!(
            front.entry.replace(entry).is_none(),
            "one rooted transaction restores exactly one source"
        );
    }
}

impl Drop for GuardedResidentRootlessStagedPublication<'_> {
    fn drop(&mut self) {
        let Some(publication) = self.publication.take() else {
            return;
        };
        let entry = publication.into_identity_staged_entry();
        let front = self
            .front
            .as_mut()
            .expect("an armed rootless publication retains its source claim");
        assert!(
            front.entry.replace(entry).is_none(),
            "one rootless transaction restores exactly one source"
        );
    }
}

impl Drop for GuardedResidentStagedFront<'_> {
    fn drop(&mut self) {
        self.restore_current();
    }
}

impl GuardedResidentStagedDrain {
    /// Seal ingress admission while retaining every previously admitted
    /// source in this guarded FIFO.
    ///
    /// Owner-exit preparation uses this before installing the prefix under its
    /// complete holder inventory. A later producer therefore observes closure,
    /// while unwind still restores every unconsumed source through this
    /// guard's ordinary drop path.
    ///
    /// # Panics
    ///
    /// Panics if this active drain has lost its owner claim.
    pub fn seal_admission(&mut self) {
        let owner = self
            .owner
            .as_mut()
            .expect("an active arrival drain retains its owner claim");
        owner.seal_admission();
    }

    /// Claim the next exact FIFO entry while retaining unwind restoration.
    ///
    /// # Panics
    ///
    /// Panics if the owner claim or its wake generation no longer matches the
    /// active drain, or arrival borrowed-front accounting overflows.
    pub fn claim_front<'drain>(&'drain mut self) -> Option<GuardedResidentStagedFront<'drain>> {
        let owner = self
            .owner
            .as_mut()
            .expect("an active arrival drain retains its owner claim");
        let generation = owner.generation();
        let claimed = owner.with_state(|state| {
            assert!(
                !state.owner_transfer,
                "an arrival owner drains only after completed handoff"
            );
            assert!(matches!(
                state.wake,
                ArrivalWakeState::OwnerClaimed(current) if current == generation
            ));
            loop {
                let entry = state.batch.as_mut().and_then(Iterator::next);
                if let Some(entry) = entry {
                    state.borrowed = state
                        .borrowed
                        .checked_add(1)
                        .expect("arrival borrowed-front count overflowed");
                    let is_message = matches!(
                        entry,
                        StagedEntry::ResidentMessage(_)
                            | StagedEntry::ResidentSystemTaskReply(_)
                            | StagedEntry::ResidentCallTrace(_)
                            | StagedEntry::ResidentSendTrace(_)
                            | StagedEntry::ResidentSeqTraceSend(_)
                            | StagedEntry::ResidentExitTrace(_)
                            | StagedEntry::ResidentSeqTraceReceive(_)
                    );
                    let is_staged_system_task_work = entry.is_staged_system_task_work();
                    let is_high_priority = entry.is_high_priority_signal();
                    break Some((
                        entry,
                        is_message,
                        is_high_priority,
                        is_staged_system_task_work,
                    ));
                }
                state.batch = None;
                if state.queue.is_empty() {
                    state.wake = if state.closed {
                        ArrivalWakeState::Terminal(generation)
                    } else {
                        ArrivalWakeState::Quiet(generation)
                    };
                    state.assert_invariants();
                    break None;
                }
                state.batch = Some(state.queue.drain());
            }
        });
        let Some((entry, is_message, is_high_priority, is_staged_system_task_work)) = claimed
        else {
            owner.notify_quiesced();
            self.owner.take();
            return None;
        };
        Some(GuardedResidentStagedFront {
            drain: self,
            entry: Some(entry),
            is_message,
            is_high_priority,
            is_staged_system_task_work,
        })
    }

    /// Seal producer admission and move the current source and suffix out.
    fn seal_admission_and_retire_current_and_suffix(
        &mut self,
        current: StagedEntry,
    ) -> Vec<StagedEntry> {
        let mut owner = self
            .owner
            .take()
            .expect("an active arrival drain retains its owner claim");
        let generation = owner.generation();
        let retired = owner.with_state(|state| {
            state.closed = true;
            state.wake = ArrivalWakeState::Terminal(generation);
            let suffix_len =
                state.batch.as_ref().map_or(0, OwnedBatchDrain::len) + state.queue.len();
            let mut retired = Vec::with_capacity(suffix_len.saturating_add(1));
            retired.push(current);
            if let Some(drain) = state.batch.take() {
                retired.extend(drain);
            }
            retired.extend(state.queue.drain());
            state.observed = state.accepted;
            state.borrowed = 0;
            state.messages = 0;
            state.signals = 0;
            state.high_priority_signals = 0;
            state.staged_system_task_work = 0;
            state.assert_invariants();
            retired
        });
        owner.notify_quiesced();
        retired
    }

    fn seal_admission_and_retire_suffix(&mut self) -> Vec<StagedEntry> {
        let mut owner = self
            .owner
            .take()
            .expect("an active arrival drain retains its owner claim");
        let generation = owner.generation();
        let retired = owner.with_state(|state| {
            state.closed = true;
            state.wake = ArrivalWakeState::Terminal(generation);
            let mut retired = state.batch.take().map_or_else(Vec::new, Iterator::collect);
            retired.extend(state.queue.drain());
            state.observed = state.accepted;
            state.borrowed = 0;
            state.messages = 0;
            state.signals = 0;
            state.high_priority_signals = 0;
            state.staged_system_task_work = 0;
            state.assert_invariants();
            retired
        });
        owner.notify_quiesced();
        retired
    }

    /// Return the exact owner claim when destination work must retry.
    ///
    /// # Panics
    ///
    /// Panics if the unfinished drain no longer retains its owner claim.
    #[must_use]
    pub fn into_owner_claim(mut self) -> ArrivalOwnerClaim {
        self.owner
            .take()
            .expect("an unfinished arrival drain retains its owner claim")
    }

    /// Seal the ingress and return its unclaimed accepted suffix for the
    /// process-exit retirement transaction.
    #[doc(hidden)]
    pub fn seal_and_take_staged(mut self) -> Vec<StagedEntry> {
        self.seal_admission_and_retire_suffix()
    }
}

impl Drop for GuardedResidentStagedDrain {
    fn drop(&mut self) {
        let Some(mut owner) = self.owner.take() else {
            return;
        };
        let generation = owner.generation();
        let retired = owner.with_state(|state| {
            if !matches!(
                state.wake,
                ArrivalWakeState::OwnerClaimed(current) if current == generation
            ) {
                return None;
            }
            state.closed = true;
            let mut retired = state.batch.take().map_or_else(Vec::new, Iterator::collect);
            retired.extend(state.queue.drain());
            state.observed = state.accepted;
            state.borrowed = 0;
            state.messages = 0;
            state.signals = 0;
            state.high_priority_signals = 0;
            state.staged_system_task_work = 0;
            state.wake = ArrivalWakeState::Terminal(generation);
            state.assert_invariants();
            Some(retired)
        });
        let Some(retired) = retired else {
            return;
        };
        owner.notify_quiesced();
        drop(retired);
    }
}

impl ArrivalIngress {
    #[cfg(test)]
    pub(crate) fn test_accepted_frontier(&self) -> Option<u64> {
        self.staged.try_lock().ok().map(|state| state.accepted)
    }

    pub(crate) fn with_admission_lock<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f()
    }
    /// Keep future producers behind one direct owner publication while this
    /// ingress has no accepted or borrowed arrival and no outstanding wake.
    pub(crate) fn with_quiet_owner_local_arrival<R>(
        &self,
        publish: impl FnOnce() -> R,
    ) -> Option<R> {
        let state = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed
            || state.owner_transfer
            || state.borrowed != 0
            || state.accepted != state.observed
            || state.batch.is_some()
            || !matches!(state.wake, ArrivalWakeState::Quiet(_))
        {
            return None;
        }
        let result = publish();
        drop(state);
        Some(result)
    }

    /// Fence owner consumption before an exact resident handoff.
    ///
    /// The caller holds the withdrawn resident. An existing owner claim must
    /// be supplied as proof; the caller retains it with the complete body.
    /// No accepted source, wake generation, or frontier changes on refusal.
    ///
    /// # Errors
    /// Returns refusal for closed, already fenced, borrowed, or mismatched ownership.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the integrator retains the entire source on refusal"
    )]
    pub fn prepare_owner_transfer(
        self: &Arc<Self>,
        owner: Option<&ArrivalOwnerClaim>,
    ) -> Result<ArrivalOwnerTransferFence, ()> {
        let mut state = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed || state.owner_transfer || state.borrowed != 0 {
            return Err(());
        }
        match (state.wake, owner) {
            (ArrivalWakeState::OwnerClaimed(generation), Some(owner)) => {
                let Some(ArrivalOwnerClaimKind::Routed(held)) = owner.storage.0[0].as_ref() else {
                    return Err(());
                };
                if held.generation != generation || !Arc::ptr_eq(&held.ingress, self) {
                    return Err(());
                }
            }
            (ArrivalWakeState::OwnerClaimed(_) | ArrivalWakeState::Terminal(_), _)
            | (_, Some(_)) => return Err(()),
            _ => {}
        }
        state.owner_transfer = true;
        Ok(ArrivalOwnerTransferFence {
            ingress: Arc::clone(self),
            armed: true,
        })
    }

    pub(super) fn commit_staged_prepared(
        self: &Arc<Self>,
        staged: &mut ArrivalIngressState,
        batch: PreparedOwnedBatch<StagedEntry>,
        bump: impl FnOnce(&mut ArrivalIngressState),
        accepted_mode: Option<(&mut Option<InboxMessageDataMode>, InboxMessageDataMode)>,
        after_accept: impl FnOnce(),
    ) -> Option<ArrivalWakeClaim> {
        let was_quiet = staged.accepted == staged.observed
            && staged.batch.is_none()
            && matches!(staged.wake, ArrivalWakeState::Quiet(_));
        let accepted = staged
            .accepted
            .checked_add(u64::try_from(batch.len()).expect("arrival batch fits u64"))
            .expect("arrival accepted frontier exhausted");
        bump(staged);
        let wake_generation = was_quiet.then(|| {
            staged
                .wake
                .generation()
                .checked_add(1)
                .expect("arrival wake generation exhausted")
        });
        staged.commit_prepared(batch);
        staged.accepted = accepted;
        if let Some((receipt, mode)) = accepted_mode {
            *receipt = Some(mode);
        }
        after_accept();
        let claim = self.publish_wake_claim(staged, wake_generation);
        staged.assert_invariants();
        claim
    }

    fn publish_wake_claim(
        self: &Arc<Self>,
        state: &mut ArrivalIngressState,
        generation: Option<u64>,
    ) -> Option<ArrivalWakeClaim> {
        let generation = generation?;
        state.wake = ArrivalWakeState::Claimed(generation);
        Some(ArrivalWakeClaim {
            ingress: Arc::clone(self),
            generation,
        })
    }

    /// Whether one admitted arrival entry awaits owner consumption.
    #[doc(hidden)]
    pub fn has_staged(&self) -> bool {
        let state = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.accepted != state.observed
    }

    /// Whether a staged direct kill must dominate an ordinary owner service.
    ///
    /// This scalar observation neither claims nor projects an entry. The
    /// owning scheduler uses it only to decide whether the guarded stable
    /// drain must run before a same-IP semantic Service barrier.
    #[doc(hidden)]
    pub fn has_staged_high_priority_signal(&self) -> bool {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .high_priority_signals
            != 0
    }

    /// Whether selected system-task work awaits the owner-side FIFO fold.
    ///
    /// The scalar does not grant priority or project the entry. It only lets
    /// the owner run the ordinary guarded drain before resuming a same-IP
    /// semantic service, matching OTP's signal-order-preserving system-task
    /// scheduling boundary.
    #[doc(hidden)]
    pub fn has_staged_system_task_work(&self) -> bool {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .staged_system_task_work
            != 0
    }

    /// Compile-time ownership contract for the cross-scheduler staging owner.
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self { staged, quiesced } = self;

        let _: &Mutex<ArrivalIngressState> = staged;

        let _: &Condvar = quiesced;

        let _: fn(&StagedEntry) = StagedEntry::assert_detached_root_contract;
    }

    /// A fresh, empty producer handle.
    #[doc(hidden)]
    pub fn new(closed: bool) -> Arc<Self> {
        Arc::new(Self {
            staged: Mutex::new(ArrivalIngressState::new(closed)),

            quiesced: Condvar::new(),
        })
    }

    /// Take one owner claim when this ingress has pending arrivals or has been closed.
    #[doc(hidden)]
    pub fn try_claim_owner(self: &Arc<Self>) -> Option<ArrivalOwnerClaim> {
        let storage = PreparedArrivalOwnerClaimStorage::try_new().ok()?;
        let mut state = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.owner_transfer || state.borrowed != 0 {
            return None;
        }
        let generation = match state.wake {
            ArrivalWakeState::Quiet(wake_gen) => {
                if state.closed {
                    return None;
                }
                let next = wake_gen.checked_add(1)?;
                state.wake = ArrivalWakeState::OwnerClaimed(next);
                next
            }
            ArrivalWakeState::Claimed(wake_gen) | ArrivalWakeState::Posted(wake_gen) => {
                state.wake = ArrivalWakeState::OwnerClaimed(wake_gen);
                wake_gen
            }
            ArrivalWakeState::OwnerClaimed(_) | ArrivalWakeState::Terminal(_) => return None,
        };
        state.assert_invariants();
        drop(state);
        Some(storage.install(ArrivalOwnerClaimKind::Direct {
            ingress: Arc::clone(self),
            generation,
        }))
    }

    /// Commit one allocation-complete selected signal entry.
    ///
    /// Rejection returns ownership out of the staging lock before destruction.
    /// The caller may therefore pair this with a prepared wake without a lock
    /// re-entry or payload destructor running in the producer critical section.
    #[allow(
        clippy::result_large_err,
        reason = "closed admission returns the unchanged allocation-complete signal batch"
    )]
    pub(crate) fn begin_prepared_resident_signal_commit(
        self: &Arc<Self>,
        prepared: PreparedResidentSignalBatch,
    ) -> Result<PreparedResidentSignalCommit<'_>, PreparedResidentSignalBatch> {
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            drop(guard);
            return Err(prepared);
        }
        let staged_system_task_work = prepared.is_staged_system_task_work();
        let high_priority = prepared
            .entry
            .as_ref()
            .is_some_and(StagedEntry::is_high_priority_signal);
        let batch = match prepared.try_into_batch() {
            Ok(batch) => batch,
            Err(prepared) => {
                drop(guard);
                return Err(prepared);
            }
        };
        Ok(PreparedResidentSignalCommit {
            producer: self,
            staged: Some(guard),
            batch: Some(batch),
            staged_system_task_work,
            high_priority,
        })
    }

    /// Admit one allocation-complete entry batch with its paired wake.
    ///
    /// The caller converts its typed prepared batch with `try_into_batch`; a
    /// refused conversion or a closed ingress returns `None` and drops the
    /// input.
    pub(crate) fn begin_prepared_entry_commit<P>(
        self: &Arc<Self>,
        prepared: Result<PreparedOwnedBatch<StagedEntry>, P>,
    ) -> Option<PreparedResidentEntryCommit<'_>> {
        let Ok(batch) = prepared else {
            return None;
        };
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            drop(guard);
            drop(batch);
            return None;
        }
        Some(PreparedResidentEntryCommit {
            producer: self,
            staged: Some(guard),
            batch: Some(batch),
        })
    }

    /// Admit one allocation-complete resident user message with its wake.
    #[doc(hidden)]
    pub fn begin_prepared_resident_message_commit(
        self: &Arc<Self>,
        prepared: PreparedResidentMessageBatch,
    ) -> Option<PreparedResidentEntryCommit<'_>> {
        self.begin_prepared_resident_message_commit_recover(prepared)
            .ok()
    }

    /// Refusal retains the exact source and its reserved batch storage.
    #[allow(
        clippy::result_large_err,
        reason = "refusal conserves the original unpublished message"
    )]
    pub(crate) fn begin_prepared_resident_message_commit_recover(
        self: &Arc<Self>,
        prepared: PreparedResidentMessageBatch,
    ) -> Result<PreparedResidentEntryCommit<'_>, PreparedResidentMessageBatch> {
        let batch = prepared.try_into_batch()?;
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let commit = PreparedResidentEntryCommit {
            producer: self,
            staged: Some(guard),
            batch: Some(batch),
        };
        if commit
            .staged
            .as_ref()
            .expect("the original ingress guard is held")
            .closed
        {
            return Err(commit.into_uncommitted_message());
        }
        let staged = commit
            .staged
            .as_ref()
            .expect("the original ingress guard is held");
        staged
            .accepted
            .checked_add(
                u64::try_from(
                    commit
                        .batch
                        .as_ref()
                        .expect("the original cohort remains admitted")
                        .len(),
                )
                .expect("arrival batch fits u64"),
            )
            .expect("arrival accepted frontier exhausted");
        staged
            .messages
            .checked_add(1)
            .expect("message count overflowed");
        if staged.accepted == staged.observed
            && staged.batch.is_none()
            && matches!(staged.wake, ArrivalWakeState::Quiet(_))
        {
            staged
                .wake
                .generation()
                .checked_add(1)
                .expect("arrival wake generation exhausted");
        }
        Ok(commit)
    }

    /// Fence and take one selected owner-side staged batch.
    ///
    /// The returned guard retains the producer mutex through destination
    /// publication. This is intentionally narrower than a generic dequeue:
    /// only the scheduler owner may combine it with a complete resident root
    /// transaction.
    #[doc(hidden)]
    pub fn begin_guarded_resident_drain(
        owner: impl Into<ArrivalOwnerClaim>,
    ) -> GuardedResidentStagedDrain {
        GuardedResidentStagedDrain {
            owner: Some(owner.into()),
        }
    }

    #[doc(hidden)]
    pub fn close_admission(&self) {
        let mut state = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        if matches!(state.wake, ArrivalWakeState::Quiet(_)) {
            state.wake = ArrivalWakeState::Terminal(state.wake.generation());
        }
        state.assert_invariants();
    }
}

impl Inbox {
    fn prepare_same_owner_arrival_slot(
        &mut self,
        data_mode: InboxMessageDataMode,
    ) -> Option<SameOwnerArrivalSlotReservation> {
        let vacant = self
            .same_owner_arrivals
            .iter()
            .position(|slot| slot.payload.is_none());
        let (slot, generation, append_slot) = match vacant {
            Some(slot) => (
                slot,
                self.same_owner_arrivals[slot].generation.checked_add(1)?,
                false,
            ),
            None => {
                self.same_owner_arrivals.try_reserve(1).ok()?;
                (self.same_owner_arrivals.len(), 1, true)
            }
        };
        let ordinal = self.publication_identity.issue_epoch()?.get();
        Some(SameOwnerArrivalSlotReservation {
            arrival: SameOwnerInboxArrival {
                inbox: Arc::downgrade(&self.publication_identity.brand),
                slot,
                generation,
            },
            ordinal,
            append_slot,
            data_mode,
        })
    }

    fn commit_same_owner_arrival_slot(
        &mut self,
        reservation: SameOwnerArrivalSlotReservation,
        placeholder: ExecutionWord,
    ) -> SameOwnerInboxArrival {
        let SameOwnerArrivalSlotReservation {
            arrival,
            ordinal,
            append_slot,
            data_mode,
        } = reservation;
        if append_slot {
            debug_assert_eq!(arrival.slot, self.same_owner_arrivals.len());
            self.same_owner_arrivals.push(SameOwnerInboxArrivalSlot {
                generation: arrival.generation,
                ordinal,
                payload: Some(placeholder),
                installed: false,
                data_mode,
                fragment_words: 0,
                fragment_span: None,
            });
        } else {
            let row = &mut self.same_owner_arrivals[arrival.slot];
            debug_assert!(row.payload.is_none());
            row.generation = arrival.generation;
            row.ordinal = ordinal;
            row.payload = Some(placeholder);
            row.installed = false;
            row.data_mode = data_mode;
            row.fragment_words = 0;
            row.fragment_span = None;
        }
        if let Some(table) = self.recv_markers.as_mut() {
            table.same_owner_latest_live_ordinal = Some(
                table
                    .same_owner_latest_live_ordinal
                    .map_or(ordinal, |prior| prior.max(ordinal)),
            );
        }
        arrival
    }

    /// Preadmit one invisible receiver root and its original arrival storage.
    ///
    /// Only an ordinary sender whose original token effect is suppression with
    /// reset may use this path. Traced sends keep their detached staging path.
    /// `placeholder` is the receiver's owner-qualified nil. The producer admits
    /// the returned batch before copying, fills this exact slot, and commits
    /// that original arrival without another allocation.
    #[doc(hidden)]
    pub fn prepare_same_owner_arrival(
        &mut self,
        placeholder: ExecutionWord,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
        data_mode: InboxMessageDataMode,
    ) -> Option<(SameOwnerInboxArrival, PreparedResidentMessageBatch)> {
        let batch = PreparedOwnedBatch::try_with_capacity(1).ok()?;
        let reservation = self.prepare_same_owner_arrival_slot(data_mode)?;
        let arrival = reservation.arrival.clone();
        Some((
            self.commit_same_owner_arrival_slot(reservation, placeholder),
            PreparedResidentMessageBatch {
                entry: Some(StagedEntry::ResidentMessage(ResidentStagedMessage {
                    source: ResidentStagedMessageSource::SameOwner(arrival),
                    token: ResidentStagedSeqTrace::Reset,
                    priority,
                    from,
                    accepted_placement: None,
                })),
                batch,
                owner_local_storage: None,
            },
        ))
    }

    /// Prepare an owner-local same-owner arrival directly in its final FIFO batch.
    ///
    /// The batch capacity is reserved before the receiver slot is changed. This
    /// variant is for the owner-local producer, which commits
    /// the prepared batch directly and does not need the recoverable typed
    /// message wrapper used by routed arrivals.
    #[doc(hidden)]
    pub fn prepare_owner_local_same_owner_arrival(
        &mut self,
        placeholder: ExecutionWord,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
        data_mode: InboxMessageDataMode,
    ) -> Option<(SameOwnerInboxArrival, crate::PreparedOwnerLocalArrivalBatch)> {
        let mut batch = PreparedOwnedBatch::try_with_capacity(1).ok()?;
        let reservation = self.prepare_same_owner_arrival_slot(data_mode)?;
        let entry = StagedEntry::ResidentMessage(ResidentStagedMessage {
            source: ResidentStagedMessageSource::SameOwner(reservation.arrival.clone()),
            token: ResidentStagedSeqTrace::Reset,
            priority,
            from,
            accepted_placement: None,
        });
        // The fresh capacity-one batch cannot reject this push. Keep even an
        // impossible stale-census refusal before publishing the receiver slot;
        // the sender's payload remains in its original caller root.
        if let Err(entry) = batch.try_push_prepared(entry) {
            drop(entry);
            return None;
        }
        let arrival = self.commit_same_owner_arrival_slot(reservation, placeholder);
        Some((
            arrival,
            crate::PreparedOwnerLocalArrivalBatch::from_batch(batch, 1, 0, 0, 0),
        ))
    }

    /// Qualify and lend the exact empty root slot before the copy commit.
    #[doc(hidden)]
    pub fn prepare_same_owner_arrival_install(
        &mut self,
        arrival: &SameOwnerInboxArrival,
    ) -> Option<PreparedSameOwnerInboxArrival<'_>> {
        self.prepare_same_owner_arrival_install_with_pending_spans(arrival, 0)
    }

    #[doc(hidden)]
    pub fn prepare_same_owner_arrival_install_with_pending_spans(
        &mut self,
        arrival: &SameOwnerInboxArrival,
        pending_fragment_spans: usize,
    ) -> Option<PreparedSameOwnerInboxArrival<'_>> {
        if !self.owns_same_owner_arrival(arrival) {
            return None;
        }
        let queued_fragment_spans = self
            .fragment_state
            .as_ref()
            .map_or(0, |state| state.queued_fragment_span_count)
            .checked_add(pending_fragment_spans)?;
        debug_assert_eq!(
            self.literal_area_fragment_span_counts().0,
            self.fragment_state
                .as_ref()
                .map_or(0, |state| state.queued_fragment_span_count),
            "the queued span aggregate follows every Inbox carrier"
        );
        let Inbox {
            same_owner_arrivals,
            fragment_state,
            ..
        } = self;
        let slot = same_owner_arrivals.get_mut(arrival.slot)?;
        if slot.generation != arrival.generation || slot.installed {
            return None;
        }
        Some(PreparedSameOwnerInboxArrival {
            payload: slot.payload.as_mut()?,
            installed: &mut slot.installed,
            fragment_words: &mut slot.fragment_words,
            fragment_span: &mut slot.fragment_span,
            data_mode: slot.data_mode,
            fragment_state,
            queued_fragment_spans,
            prepared_fragment_words: None,
            prepared_queued_fragment_words: None,
            prepared_queued_on_heap_fragment_words: None,
            prepared_fragment_span_count: None,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Remove an unqueued empty preparation before the detached fallback.
    ///
    /// The producer must first recover its original uncommitted arrival batch.
    /// An installed root cannot be cancelled through this pre-copy operation.
    #[doc(hidden)]
    pub fn cancel_same_owner_arrival(&mut self, arrival: &SameOwnerInboxArrival) -> bool {
        if !self.owns_same_owner_arrival(arrival) {
            return false;
        }
        let latest = self
            .recv_markers
            .as_ref()
            .and_then(|table| table.same_owner_latest_live_ordinal);
        let Some(slot) = self.same_owner_arrivals.get_mut(arrival.slot) else {
            return false;
        };
        if slot.generation != arrival.generation || slot.installed || slot.payload.is_none() {
            return false;
        }
        let retired_latest = latest == Some(slot.ordinal);
        slot.payload = None;
        if retired_latest {
            self.refresh_same_owner_latest_live_ordinal();
        }
        true
    }

    fn owns_same_owner_arrival(&self, arrival: &SameOwnerInboxArrival) -> bool {
        std::ptr::eq(
            arrival.inbox.as_ptr(),
            Arc::as_ptr(&self.publication_identity.brand),
        )
    }

    pub(super) fn same_owner_arrival_payload(
        &self,
        arrival: &SameOwnerInboxArrival,
    ) -> Option<ExecutionWord> {
        if !self.owns_same_owner_arrival(arrival) {
            return None;
        }
        let slot = self.same_owner_arrivals.get(arrival.slot)?;
        (slot.generation == arrival.generation && slot.installed)
            .then_some(slot.payload)
            .flatten()
    }

    /// Fragment words recorded by the copy that filled this arrival slot.
    pub(super) fn take_same_owner_arrival_fragment_state(
        &mut self,
        arrival: &SameOwnerInboxArrival,
    ) -> (
        InboxMessageDataMode,
        u32,
        Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    ) {
        assert!(self.owns_same_owner_arrival(arrival));
        let slot = self
            .same_owner_arrivals
            .get_mut(arrival.slot)
            .expect("the selected same-owner row remains installed");
        assert_eq!(slot.generation, arrival.generation);
        assert!(slot.installed && slot.payload.is_some());
        let data_mode = slot.data_mode;
        let fragment_words = slot.fragment_words;
        let fragment_span = slot.fragment_span.take();
        slot.fragment_words = 0;
        self.remove_queued_fragment_words(fragment_words, data_mode, fragment_span.is_some());
        (data_mode, fragment_words, fragment_span)
    }

    pub(super) fn same_owner_arrival_fragment_words_at(&self, slot: usize) -> u32 {
        self.same_owner_arrivals
            .get(slot)
            .filter(|arrival| arrival.installed && arrival.payload.is_some())
            .map_or(0, |arrival| arrival.fragment_words)
    }

    pub(super) fn retire_same_owner_arrival(&mut self, arrival: SameOwnerInboxArrival) {
        assert!(self.owns_same_owner_arrival(&arrival));
        let latest = self
            .recv_markers
            .as_ref()
            .and_then(|table| table.same_owner_latest_live_ordinal);
        let (fragment_words, data_mode, fragment_span_present, retired_latest) = {
            let slot = self
                .same_owner_arrivals
                .get_mut(arrival.slot)
                .expect("a copied publication retains its original receiver root slot");
            assert_eq!(slot.generation, arrival.generation);
            assert!(slot.installed && slot.payload.is_some());
            let metadata = (
                slot.fragment_words,
                slot.data_mode,
                slot.fragment_span.is_some(),
                latest == Some(slot.ordinal),
            );
            slot.payload = None;
            slot.installed = false;
            slot.fragment_words = 0;
            slot.fragment_span = None;
            metadata
        };
        if retired_latest {
            self.refresh_same_owner_latest_live_ordinal();
        }
        self.remove_queued_fragment_words(fragment_words, data_mode, fragment_span_present);
    }
}

#[cfg(test)]
mod monitor_cohort_tests {
    use super::*;
    use crate::ResidentOwner;

    #[test]
    fn same_owner_live_frontier_handles_reuse_and_out_of_order_retirement() {
        let proof = dreamvm_term::execution_word_proof();
        let from =
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
        let mut inbox = Inbox::new();
        let (first, first_batch) = inbox
            .prepare_same_owner_arrival(
                proof.nil(),
                false,
                from.clone(),
                InboxMessageDataMode::OnHeap,
            )
            .expect("the initial slot reserves its stable ordinal");
        inbox.same_owner_arrivals[first.slot].installed = true;
        inbox.retire_same_owner_arrival(first.clone());

        let marker = inbox
            .try_prepare_message_queue_data_conversion_marker()
            .expect("the marker has one preadmitted Inbox slot");
        let acceptance = inbox.message_queue_data_conversion_acceptance_frontier();
        inbox.commit_message_queue_data_conversion_marker(marker);

        let (reused, reused_batch) = inbox
            .prepare_same_owner_arrival(
                proof.nil(),
                false,
                from.clone(),
                InboxMessageDataMode::OnHeap,
            )
            .expect("the retired physical slot is reused");
        let (middle, middle_batch) = inbox
            .prepare_same_owner_arrival(
                proof.nil(),
                false,
                from.clone(),
                InboxMessageDataMode::OnHeap,
            )
            .expect("another post-marker slot remains live");
        let (latest, latest_batch) = inbox
            .prepare_same_owner_arrival(proof.nil(), false, from, InboxMessageDataMode::OnHeap)
            .expect("the latest post-marker slot remains live");
        assert_eq!(first.slot, reused.slot);
        for arrival in [&reused, &middle, &latest] {
            inbox.same_owner_arrivals[arrival.slot].installed = true;
        }
        assert!(inbox.message_queue_data_conversion_has_following_otp_entry(acceptance));

        inbox.retire_same_owner_arrival(reused);
        assert!(inbox.message_queue_data_conversion_has_following_otp_entry(acceptance));
        inbox.retire_same_owner_arrival(latest);
        assert!(inbox.message_queue_data_conversion_has_following_otp_entry(acceptance));
        inbox.retire_same_owner_arrival(middle);
        assert!(!inbox.message_queue_data_conversion_has_following_otp_entry(acceptance));
        drop((first_batch, reused_batch, middle_batch, latest_batch));
    }

    #[test]
    fn queue_conversion_guard_tracks_the_live_same_owner_prefix_row() {
        use dreamvm_term::RegionSetLiteralMessageLane as Lane;

        let proof = dreamvm_term::execution_word_proof();
        let from =
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
        let mut inbox = Inbox::new();
        let (arrival, batch) = inbox
            .prepare_owner_local_same_owner_arrival(
                proof.nil(),
                false,
                from,
                InboxMessageDataMode::OnHeap,
            )
            .expect("the original same-owner source and FIFO entry are admitted together");
        inbox.push_test_priority_message(proof.nil());
        inbox
            .try_reserve_native_request_cleanup_frontier()
            .expect("ordinary receive-table admission reserves without scanning the mailbox");
        let table = inbox.recv_markers.as_ref().unwrap();
        assert_eq!(table.same_owner_latest_live_ordinal, None);
        assert_eq!(table.priority_latest_live_message_ordinal, None);

        let marker = inbox
            .try_prepare_message_queue_data_conversion_marker()
            .expect("conversion admission reseeds both message frontiers");
        let table = inbox.recv_markers.as_ref().unwrap();
        assert_eq!(
            table.same_owner_latest_live_ordinal,
            Some(inbox.same_owner_arrivals[arrival.slot].ordinal())
        );
        assert_eq!(
            table.priority_latest_live_message_ordinal,
            inbox.latest_priority_message_ordinal()
        );
        inbox.commit_message_queue_data_conversion_marker(marker);

        let frontier = inbox.literal_release_message_frontier();
        assert!(frontier[0].is_some());
        assert!(!inbox.same_owner_arrival_is_unconverted_on_heap_prefix(&arrival, None));
        inbox.same_owner_arrivals[arrival.slot].installed = true;

        let domain = dreamvm_term::VmIdentityDomain::new();
        let pid = domain.mint_pid(1, 0).expect("the fixture PID is valid");
        let owner = ArrivalOwnerClaim::new_owner_local(pid, batch)
            .unwrap_or_else(|_| panic!("the staged same-owner entry retains its owner claim"));
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let front = drain
            .claim_front()
            .expect("the accepted batch has one front");
        let source = front
            .same_owner_arrival()
            .expect("the front retains the exact same-owner locator");
        assert!(front.is_same_owner_arrival(&arrival));
        // No active candidate is retained. Liveness comes from the frozen
        // frontier and the exact same-owner source row.
        assert!(inbox.same_owner_arrival_is_unconverted_on_heap_prefix(source, frontier[0]));
        assert_eq!(inbox.resident_root_counts(), (2, 0));
        let owner = front.restore_and_take_owner_claim();

        let candidate = inbox
            .next_message_queue_conversion_candidate_from_positions(frontier, [None; 3], [0; 3])
            .expect("the still-live source stays in the frozen prefix");
        assert_eq!(candidate.lane(), Lane::SameOwner);
        assert_eq!(candidate.row_index, arrival.slot);
        assert!(inbox.fragment_state.is_none());
        let mut carrier = inbox
            .prepare_message_queue_data_conversion_candidate(candidate)
            .expect("the same source is still installed and on heap");
        assert_eq!(candidate.data_mode, InboxMessageDataMode::OnHeap);
        let payload = carrier.source_payload();
        assert_eq!(payload, proof.nil());
        assert!(!carrier.is_attached());
        let prepared = carrier
            .prepare_copy_commit(0, false)
            .expect("the immediate value has no Fragment allocation");
        carrier.commit_copy(payload, None, None, prepared);
        assert!(inbox.fragment_state.is_none());

        assert!(!inbox.same_owner_arrival_is_unconverted_on_heap_prefix(&arrival, frontier[0]));
        assert_eq!(inbox.resident_root_counts(), (2, 0));
        assert_eq!(inbox.literal_area_fragment_span_counts(), (0, 0));
        let converted = inbox.same_owner_arrivals[arrival.slot].payload;
        assert_eq!(
            inbox.same_owner_arrivals[arrival.slot].data_mode,
            InboxMessageDataMode::OffHeap
        );
        assert_eq!(inbox.same_owner_arrivals[arrival.slot].fragment_words, 0);
        assert_eq!(
            converted,
            Some(payload),
            "conversion retains the exact source row"
        );

        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let front = drain
            .claim_front()
            .expect("conversion retained the FIFO front");
        assert!(front.is_same_owner_arrival(&arrival));
        assert_eq!(front.seal_admission_and_retire().len(), 1);
        inbox.retire_same_owner_arrival(arrival);
    }

    #[test]
    fn same_owner_fragment_reserve_refusal_keeps_the_original_root_uninstalled() {
        let proof = dreamvm_term::execution_word_proof();
        let from =
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
        let mut inbox = Inbox::new();
        let (arrival, batch) = inbox
            .prepare_same_owner_arrival(proof.nil(), false, from, InboxMessageDataMode::OnHeap)
            .expect("the receiver root and arrival slot are admitted together");
        let mut prepared = inbox
            .prepare_same_owner_arrival_install_with_pending_spans(&arrival, usize::MAX - 1)
            .expect("the original empty root remains the selected destination");

        assert!(prepared.try_reserve_fragment_slot(1).is_err());
        drop(prepared);

        let slot = &inbox.same_owner_arrivals[arrival.slot];
        assert!(
            !slot.installed,
            "capacity refusal does not publish the copy"
        );
        assert_eq!(slot.payload, Some(proof.nil()));
        assert_eq!(slot.fragment_words, 0);
        assert!(slot.fragment_span.is_none());
        let state = inbox
            .fragment_state
            .as_ref()
            .expect("a nonempty attachment attempt preadmits its owner");
        assert_eq!(state.queued_fragment_words, 0);
        assert_eq!(state.queued_on_heap_fragment_words, 0);
        assert_eq!(state.queued_fragment_span_count, 0);
        assert!(state.matched_fragments.is_empty());
        drop(batch);
    }

    #[test]
    fn quiet_direct_publication_locks_the_frontier_and_refuses_an_older_signal() {
        let ingress = ArrivalIngress::new(false);
        assert_eq!(
            ingress.with_quiet_owner_local_arrival(|| {
                assert!(matches!(
                    ingress.staged.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                ));
                7
            }),
            Some(7)
        );
        let table = crate::ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let signal = PreparedResidentSignalBatch::try_identity(Signal::Demonitor {
            ref_id: table.state().mint_ref(),
        })
        .unwrap();
        let wake = ingress
            .begin_prepared_resident_signal_commit(signal)
            .ok()
            .unwrap()
            .commit();
        assert_eq!(ingress.with_quiet_owner_local_arrival(|| 9), None);
        assert!(ingress.has_staged());
        drop(wake);
    }

    #[test]
    fn routed_monitor_cohorts_count_every_arrival() {
        let mut table =
            crate::ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let reservation = table
            .reserve_direct_process(crate::SpawnOpts::default())
            .unwrap();
        let observer = reservation.pid().clone();
        reservation.publish(&mut table);
        let reference = table.state().mint_ref();
        let monitor = || Signal::Monitor {
            ref_id: reference.clone(),
            by: observer.clone(),
            registered_name: None,
        };
        let message = ResidentStagedMessage::try_from_selected_system_payload(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("request")),
            dreamvm_resources::SelectedMessageFrom::Process(observer.clone()),
        )
        .unwrap();
        let mut message = PreparedResidentMessageBatch::try_new(message).ok().unwrap();
        message.prepend_monitor(monitor()).unwrap();
        let ingress = ArrivalIngress::new(false);
        let wake = ingress
            .begin_prepared_resident_message_commit_recover(message)
            .ok()
            .unwrap()
            .commit();
        {
            let state = ingress.staged.lock().unwrap();
            assert_eq!(
                (state.accepted, state.observed, state.retained_len()),
                (2, 0, 2)
            );
            assert_eq!(
                (
                    state.messages,
                    state.signals,
                    state.high_priority_signals,
                    state.staged_system_task_work
                ),
                (1, 1, 0, 0)
            );
            state.assert_invariants();
        }
        drop(wake);
        let mut signal = PreparedResidentSignalBatch::try_identity(Signal::Demonitor {
            ref_id: table.state().mint_ref(),
        })
        .unwrap();
        signal.prepend_monitor(monitor()).unwrap();
        let ingress = ArrivalIngress::new(false);
        let wake = ingress
            .begin_prepared_resident_signal_commit(signal)
            .ok()
            .unwrap()
            .commit();
        {
            let state = ingress.staged.lock().unwrap();
            assert_eq!(
                (state.accepted, state.observed, state.retained_len()),
                (2, 0, 2)
            );
            assert_eq!(
                (
                    state.messages,
                    state.signals,
                    state.high_priority_signals,
                    state.staged_system_task_work
                ),
                (0, 2, 0, 0)
            );
            state.assert_invariants();
        }
        drop(wake);
    }

    #[test]
    fn owner_local_message_storage_survives_source_refusal_without_reallocation() {
        let mut table =
            crate::ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let reservation = table
            .reserve_direct_process(crate::SpawnOpts::default())
            .expect("one owner-local receiver seat");
        let receiver = reservation.pid().clone();
        reservation.publish(&mut table);

        let message = ResidentStagedMessage::try_from_selected_system_payload(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("request")),
            dreamvm_resources::SelectedMessageFrom::Process(receiver.clone()),
        )
        .expect("one owned request message");
        let route = table
            .state_mut()
            .prepare_resident_delivery_route(&receiver)
            .expect("the owner-local route prepares")
            .expect("the receiver remains live");
        let mut delivery = route
            .prepare_user_message(message)
            .expect("the message prepares on its original route");
        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(true));
        let admission = delivery.prepare_owner_local_message_storage();
        let admission_attempted =
            !FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(std::cell::Cell::get);
        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(false));
        assert!(admission_attempted, "the route is owner-local");
        assert!(
            admission.is_err(),
            "storage refusal leaves the message intact"
        );
        delivery
            .prepare_owner_local_message_storage()
            .expect("the request admits its owner-local claim before publication");

        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(true));
        let refused =
            crate::commit_prepared_resident_message_delivery_with(&mut table, delivery, || false);
        let reused_before_refusal =
            FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(std::cell::Cell::get);
        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(false));
        assert!(reused_before_refusal);
        let delivery = match refused {
            Ok(Err(delivery)) => delivery,
            _ => panic!("the source refusal returns the exact uncommitted message"),
        };

        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(true));
        let accepted =
            crate::commit_prepared_resident_message_delivery_with(&mut table, delivery, || true);
        let reused_after_refusal =
            FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(std::cell::Cell::get);
        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(false));
        assert!(reused_after_refusal);
        assert!(matches!(accepted, Ok(Ok(true))));
    }

    #[test]
    fn monitor_prefix_refusal_keeps_the_original_signal_and_sender() {
        check_monitor_prefix_refusal(false);
    }

    #[test]
    fn monitor_unlink_refusal_keeps_the_original_id_and_sender_link() {
        check_monitor_prefix_refusal(true);
    }

    fn check_monitor_prefix_refusal(unlink: bool) {
        let mut table =
            crate::ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let mut spawn = || {
            let reservation = table
                .reserve_direct_process(crate::SpawnOpts::default())
                .unwrap();
            let pid = reservation.pid().clone();
            reservation.publish(&mut table);
            pid
        };
        let observer = spawn();
        let target = spawn();
        let reference = table.state().mint_ref();
        let process = table.get_mut(&observer).unwrap();
        process
            .try_reserve_selected_process_monitor_origin()
            .unwrap();
        process.commit_selected_process_monitor_origin(reference.clone(), target.clone());
        process.rare_mut().pending_local_monitor = Some(reference.clone());
        let unlink_id = 7;
        if unlink {
            let process = table.get_mut(&observer).unwrap();
            process.try_reserve_selected_process_link().unwrap();
            process.commit_selected_process_link(target.clone());
            process.try_reserve_selected_process_unlink().unwrap();
        }
        let other_reference = table.state().mint_ref();
        let route = table
            .state_mut()
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap();
        let delivery = if unlink {
            route.prepare_dist_unlink(observer.clone(), unlink_id).ok()
        } else {
            route
                .prepare_process_demonitor(other_reference.clone())
                .ok()
        }
        .expect("the original relationship signal prepares");
        let mut delivery = delivery;
        delivery
            .prepend_process_monitor(reference.clone(), observer.clone(), None)
            .unwrap();
        let mut sender_committed = false;
        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(true));
        let result = crate::commit_prepared_rootless_signal_delivery_with(
            &mut table,
            delivery,
            None,
            |owner| {
                sender_committed = true;
                if unlink {
                    owner
                        .get_mut(&observer)
                        .unwrap()
                        .commit_selected_process_unlink(target.clone(), unlink_id);
                }
                owner
                    .get_mut(&observer)
                    .unwrap()
                    .rare_mut()
                    .pending_local_monitor = None;
            },
        )
        .unwrap();
        let crate::PreparedResidentLinkDeliveryCommit::Retry(mut delivery) = result else {
            panic!("Action storage refusal retains the original cohort");
        };
        assert!(!sender_committed);
        if unlink {
            assert_eq!(
                table
                    .get(&observer)
                    .unwrap()
                    .selected_process_link_state(&target),
                (true, false),
                "refusal preserves the original active link"
            );
        }
        assert!(!table.get(&target).unwrap().has_staged_arrival());
        assert_eq!(
            table
                .get(&observer)
                .unwrap()
                .rare_opt()
                .unwrap()
                .pending_local_monitor
                .as_ref(),
            Some(&reference)
        );
        delivery.remove_process_monitor_prefix();
        delivery
            .prepend_process_monitor(reference.clone(), observer.clone(), None)
            .unwrap();
        assert!(matches!(
            crate::commit_prepared_rootless_signal_delivery_with(
                &mut table,
                delivery,
                None,
                |owner| {
                    sender_committed = true;
                    if unlink {
                        owner
                            .get_mut(&observer)
                            .unwrap()
                            .commit_selected_process_unlink(target.clone(), unlink_id);
                    }
                    owner
                        .get_mut(&observer)
                        .unwrap()
                        .rare_mut()
                        .pending_local_monitor = None;
                },
            ),
            Ok(crate::PreparedResidentLinkDeliveryCommit::Settled)
        ));
        assert!(sender_committed);
        assert!(
            table
                .get(&observer)
                .unwrap()
                .rare_opt()
                .unwrap()
                .pending_local_monitor
                .is_none()
        );
        if unlink {
            assert_eq!(
                table
                    .get(&observer)
                    .unwrap()
                    .selected_process_link_state(&target),
                (true, true)
            );
            assert_eq!(
                table
                    .get(&observer)
                    .unwrap()
                    .rare_opt()
                    .unwrap()
                    .links_unlinking
                    .get(&target),
                Some(&unlink_id)
            );
        }
        let owner = table
            .get_mut(&target)
            .unwrap()
            .take_arrival_owner_claim()
            .unwrap();
        let mut drain = crate::ArrivalIngress::begin_guarded_resident_drain(owner);
        let entries = drain
            .claim_front()
            .expect("the accepted cohort has a front")
            .seal_admission_and_retire();
        let mut entries = entries.into_iter();
        let Some(StagedEntry::Signal(first)) = entries.next() else {
            panic!("the monitor remains first");
        };
        assert!(
            matches!(first.into_resident_signal(), ResidentStagedSignal::Identity(Signal::Monitor { ref_id, .. }) if ref_id == reference)
        );
        let Some(StagedEntry::Signal(second)) = entries.next() else {
            panic!("the triggering signal remains second");
        };
        match second.into_resident_signal() {
            ResidentStagedSignal::Identity(Signal::Unlink { from, id }) if unlink => {
                assert_eq!(from, observer);
                assert_eq!(id, unlink_id);
            }
            ResidentStagedSignal::Identity(Signal::Demonitor { ref_id }) if !unlink => {
                assert_eq!(ref_id, other_reference);
            }
            _ => panic!("the original triggering signal and correlation remain second"),
        }
        assert!(entries.next().is_none());
    }
}
