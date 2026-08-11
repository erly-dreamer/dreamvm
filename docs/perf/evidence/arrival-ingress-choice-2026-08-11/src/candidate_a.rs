//! Candidate A: one mutex owns the complete ingress cohort.

use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};
#[cfg(feature = "validation-observers")]
use std::sync::OnceLock;
#[cfg(not(feature = "loom-model"))]
use std::sync::Weak;
#[cfg(feature = "validation-observers")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use crate::sync::{Arc, AtomicUsize, Condvar, Mutex};

use crate::common::{
    Admission, ArrivalFrontier, CellGeneration, CellId, CellSnapshot, CounterSnapshot,
    NoticeTransport, Payload, PostFault, PostOutcome, PostResult, ProtocolCounters, ProtocolError,
    RouteEpoch, RoutePhase, RouteStamp, RouteState, StageClass, TransportOutcome, WakeGeneration,
    WakeNotice as CommonWakeNotice, allocate_cell_id, lock_recover, wait_recover,
};

pub type WakeNotice = CommonWakeNotice<Cell>;

#[cfg(feature = "validation-observers")]
static TEST_TRANSPORTS: OnceLock<Mutex<Vec<Arc<NoticeTransport<WakeNotice>>>>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeState {
    Quiet(WakeGeneration),
    Claimed(WakeGeneration),
    Posted(WakeGeneration, RouteStamp),
    OwnerClaimed(WakeGeneration),
    HeldMoving(WakeGeneration),
    Terminal(WakeGeneration),
}

impl WakeState {
    fn generation(self) -> WakeGeneration {
        match self {
            Self::Quiet(generation)
            | Self::Claimed(generation)
            | Self::Posted(generation, _)
            | Self::OwnerClaimed(generation)
            | Self::HeldMoving(generation)
            | Self::Terminal(generation) => generation,
        }
    }

    fn tag(self) -> u8 {
        match self {
            Self::Quiet(_) => 0,
            Self::Claimed(_) => 1,
            Self::Posted(_, _) => 2,
            Self::OwnerClaimed(_) => 3,
            Self::HeldMoving(_) => 4,
            Self::Terminal(_) => 5,
        }
    }
}

struct BatchState {
    entries: VecDeque<Payload>,
    through: ArrivalFrontier,
    borrowed: usize,
}

struct State {
    queue: VecDeque<Payload>,
    batch: Option<BatchState>,
    accepted: ArrivalFrontier,
    observed: ArrivalFrontier,
    terminal: u64,
    admission: Admission,
    reservations: usize,
    wake: WakeState,
    #[cfg(feature = "validation-observers")]
    held_semantic_repost: bool,
}

impl State {
    fn new(queue_capacity: usize) -> Self {
        Self {
            queue: VecDeque::with_capacity(queue_capacity),
            batch: None,
            accepted: ArrivalFrontier(0),
            observed: ArrivalFrontier(0),
            terminal: 0,
            admission: Admission::Open,
            reservations: 0,
            wake: WakeState::Quiet(WakeGeneration(0)),
            #[cfg(feature = "validation-observers")]
            held_semantic_repost: false,
        }
    }

    fn recoverable(&self) -> usize {
        self.batch
            .as_ref()
            .map_or(0, |batch| batch.entries.len() + batch.borrowed)
    }

    fn assert_invariants(&self) {
        let retained = self
            .observed
            .0
            .checked_add(self.recoverable() as u64)
            .and_then(|value| value.checked_add(self.queue.len() as u64))
            .and_then(|value| value.checked_add(self.terminal))
            .expect("candidate A conservation sum overflowed");
        assert_eq!(self.accepted.0, retained);
        if let Some(batch) = &self.batch {
            assert!(self.observed <= batch.through);
            assert!(batch.through <= self.accepted);
        }
        if self.admission == Admission::Closed {
            assert!(matches!(self.wake, WakeState::Terminal(_)));
        }
    }
}

struct Ingress {
    state: Mutex<State>,
    quiesced: Condvar,
    queued_hint: AtomicUsize,
}

impl Ingress {
    fn new(queue_capacity: usize) -> Self {
        Self {
            state: Mutex::new(State::new(queue_capacity)),
            quiesced: Condvar::new(),
            queued_hint: AtomicUsize::new(0),
        }
    }
}

/// Stable cell used only by the external evidence crate.
struct RouteCohort {
    state: RouteState,
    ingress: Option<Arc<Ingress>>,
}

impl Deref for RouteCohort {
    type Target = RouteState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl DerefMut for RouteCohort {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

pub struct Cell {
    route: Mutex<RouteCohort>,
    route_quiesced: Condvar,
    #[cfg(feature = "validation-observers")]
    test_transport: Weak<NoticeTransport<WakeNotice>>,
    counters: ProtocolCounters,
    #[cfg(feature = "validation-observers")]
    fail_next_reserve: AtomicBool,
    queue_capacity: usize,
}

#[cfg(not(feature = "loom-model"))]
enum SeatState {
    Live(Arc<Cell>),
    Dead {
        cell: Weak<Cell>,
        stamp: RouteStamp,
        queue_capacity: usize,
    },
}

#[cfg(not(feature = "loom-model"))]
pub struct Seat {
    state: Mutex<SeatState>,
    #[cfg(feature = "validation-observers")]
    test_transport: Weak<NoticeTransport<WakeNotice>>,
}

#[cfg(not(feature = "loom-model"))]
impl Seat {
    pub fn new_with_transport(
        home: usize,
        queue_capacity: usize,
        transport: &Arc<NoticeTransport<WakeNotice>>,
        cell_id: CellId,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SeatState::Live(Cell::new_with_transport_and_id(
                home,
                queue_capacity,
                transport,
                cell_id,
            ))),
            #[cfg(feature = "validation-observers")]
            test_transport: Arc::downgrade(transport),
        })
    }

    pub fn resolve_with_transport(
        &self,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> Result<AdmissionPin, ProtocolError> {
        let state = lock_recover(&self.state);
        match &*state {
            SeatState::Live(cell) => cell.resolve_with_transport(transport),
            SeatState::Dead { .. } => Err(ProtocolError::Closed),
        }
    }

    #[cfg(feature = "validation-observers")]
    pub fn resolve(&self) -> Result<AdmissionPin, ProtocolError> {
        let state = lock_recover(&self.state);
        match &*state {
            SeatState::Live(cell) => cell.resolve(),
            SeatState::Dead { .. } => Err(ProtocolError::Closed),
        }
    }

    fn live(&self) -> Result<Arc<Cell>, ProtocolError> {
        let state = lock_recover(&self.state);
        match &*state {
            SeatState::Live(cell) => Ok(Arc::clone(cell)),
            SeatState::Dead { .. } => Err(ProtocolError::Closed),
        }
    }

    pub fn close(&self) -> Result<Vec<Payload>, ProtocolError> {
        let cell = self.live()?;
        let retired = cell.close()?;
        let stamp = cell.snapshot().route;
        let queue_capacity = cell.queue_capacity;
        let weak = Arc::downgrade(&cell);
        let mut state = lock_recover(&self.state);
        match &*state {
            SeatState::Live(current) if Arc::ptr_eq(current, &cell) => {
                *state = SeatState::Dead {
                    cell: weak,
                    stamp,
                    queue_capacity,
                };
            }
            _ => return Err(ProtocolError::Stale),
        }
        drop(state);
        drop(cell);
        Ok(retired)
    }

    pub fn publish_fresh_with_transport(
        &self,
        home: usize,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> Result<(), ProtocolError> {
        let mut state = lock_recover(&self.state);
        let SeatState::Dead {
            cell,
            stamp,
            queue_capacity,
        } = &*state
        else {
            return Err(ProtocolError::Busy);
        };
        if cell.upgrade().is_some() {
            return Err(ProtocolError::Busy);
        }
        if home >= transport.homes() {
            return Err(ProtocolError::Stale);
        }
        let next = stamp.cell.checked_next()?;
        let fresh = Arc::new(Cell {
            route: Mutex::new(RouteCohort {
                state: RouteState {
                    stamp: RouteStamp {
                        cell_id: stamp.cell_id,
                        cell: next,
                        epoch: RouteEpoch(1),
                        home,
                    },
                    phase: RoutePhase::Live,
                    admission_pins: 0,
                },
                ingress: None,
            }),
            route_quiesced: Condvar::new(),
            #[cfg(feature = "validation-observers")]
            test_transport: Arc::downgrade(transport),
            counters: ProtocolCounters::new(),
            #[cfg(feature = "validation-observers")]
            fail_next_reserve: AtomicBool::new(false),
            queue_capacity: *queue_capacity,
        });
        *state = SeatState::Live(fresh);
        Ok(())
    }

    #[cfg(feature = "validation-observers")]
    pub fn publish_fresh(&self, home: usize) -> Result<(), ProtocolError> {
        let transport = self.test_transport.upgrade().ok_or(ProtocolError::Closed)?;
        self.publish_fresh_with_transport(home, &transport)
    }

    pub fn snapshot(&self) -> CellSnapshot {
        match &*lock_recover(&self.state) {
            SeatState::Live(cell) => cell.snapshot(),
            SeatState::Dead { stamp, .. } => CellSnapshot {
                installed: false,
                accepted: 0,
                observed: 0,
                recoverable: 0,
                queued: 0,
                terminal: 0,
                reservations: 0,
                active_claims: 0,
                phase: RoutePhase::Closed,
                route: *stamp,
                wake: WakeGeneration(0),
                wake_tag: 5,
            },
        }
    }

    pub fn move_to_with_transport(
        &self,
        home: usize,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> Result<(), ProtocolError> {
        self.live()?.move_to_with_transport(home, transport)
    }

    #[cfg(feature = "validation-observers")]
    pub fn move_to(&self, home: usize) -> Result<(), ProtocolError> {
        self.live()?.move_to(home)
    }

    pub fn park_ready(&self) -> bool {
        self.live().is_ok_and(|cell| cell.park_ready())
    }

    pub fn retained_bytes_excluding_transport(&self) -> usize {
        self.live().map_or(std::mem::size_of::<Self>(), |cell| {
            std::mem::size_of::<Self>() + cell.retained_bytes_excluding_transport()
        })
    }

    pub fn counters(&self) -> CounterSnapshot {
        self.live()
            .map_or_else(|_| CounterSnapshot::default(), |cell| cell.counters())
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn force_route_for_test(&self, cell: u64, epoch: u64, phase: RoutePhase) {
        self.live()
            .expect("test seat is live")
            .force_route_for_test(cell, epoch, phase);
    }
}

impl Cell {
    #[cfg(feature = "validation-observers")]
    pub fn new(
        home: usize,
        homes: usize,
        queue_capacity: usize,
        notice_capacity: usize,
    ) -> Arc<Self> {
        assert!(home < homes);
        let transport = NoticeTransport::new(homes, notice_capacity);
        let cell = Self::new_with_transport(home, queue_capacity, &transport);
        #[cfg(feature = "validation-observers")]
        lock_recover(TEST_TRANSPORTS.get_or_init(|| Mutex::new(Vec::new()))).push(transport);
        cell
    }

    pub fn new_with_transport(
        home: usize,
        queue_capacity: usize,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> Arc<Self> {
        Self::new_with_transport_and_id(home, queue_capacity, transport, allocate_cell_id())
    }

    pub fn new_with_transport_and_id(
        home: usize,
        queue_capacity: usize,
        transport: &Arc<NoticeTransport<WakeNotice>>,
        cell_id: CellId,
    ) -> Arc<Self> {
        assert!(home < transport.homes());
        Arc::new(Self {
            route: Mutex::new(RouteCohort {
                state: RouteState {
                    stamp: RouteStamp {
                        cell_id,
                        cell: CellGeneration(1),
                        epoch: RouteEpoch(1),
                        home,
                    },
                    phase: RoutePhase::Live,
                    admission_pins: 0,
                },
                ingress: None,
            }),
            route_quiesced: Condvar::new(),
            #[cfg(feature = "validation-observers")]
            test_transport: Arc::downgrade(transport),
            counters: ProtocolCounters::new(),
            #[cfg(feature = "validation-observers")]
            fail_next_reserve: AtomicBool::new(false),
            queue_capacity,
        })
    }

    pub fn candidate_name(&self) -> &'static str {
        "A-mutex-cohort"
    }

    #[cfg(not(feature = "loom-model"))]
    pub fn layout_bytes_for_evidence() -> (usize, usize, usize, usize) {
        (
            std::mem::size_of::<Seat>(),
            std::mem::size_of::<Self>(),
            std::mem::size_of::<Ingress>(),
            std::mem::size_of::<State>(),
        )
    }

    fn open_ingress(&self, pin: &AdmissionPin) -> Result<Arc<Ingress>, ProtocolError> {
        let mut route = lock_recover(&self.route);
        if route.stamp.cell_id != pin.route.cell_id
            || route.stamp.cell != pin.route.cell
            || !matches!(route.phase, RoutePhase::Live | RoutePhase::Moving)
        {
            return Err(ProtocolError::Closed);
        }
        let ingress = Arc::clone(
            route
                .ingress
                .get_or_insert_with(|| Arc::new(Ingress::new(self.queue_capacity))),
        );
        drop(route);
        Ok(ingress)
    }

    fn installed_ingress(&self) -> Arc<Ingress> {
        self.ingress_snapshot()
            .expect("live protocol authority installed ingress")
    }

    fn ingress_snapshot(&self) -> Option<Arc<Ingress>> {
        lock_recover(&self.route).ingress.clone()
    }

    fn route_snapshot(&self) -> RouteState {
        lock_recover(&self.route).state
    }

    pub fn is_installed(&self) -> bool {
        self.ingress_snapshot().is_some()
    }

    /// The pristine N=1 local path deliberately does not initialize or touch
    /// shared ingress state.
    pub fn local_n1_bypass(payload: Payload) -> u64 {
        let digest = payload.digest();
        drop(payload);
        digest
    }

    pub fn resolve_with_transport(
        self: &Arc<Self>,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> Result<AdmissionPin, ProtocolError> {
        let route = lock_recover(&self.route);
        if route.stamp.home >= transport.homes() {
            return Err(ProtocolError::Stale);
        }
        match route.phase {
            RoutePhase::Live | RoutePhase::Moving => Ok(AdmissionPin {
                cell: Arc::clone(self),
                route: route.stamp,
                transport: Arc::clone(transport),
            }),
            RoutePhase::MovingSeating => Err(ProtocolError::Busy),
            RoutePhase::Closing | RoutePhase::Closed => Err(ProtocolError::Closed),
        }
    }

    #[cfg(feature = "validation-observers")]
    pub fn resolve(self: &Arc<Self>) -> Result<AdmissionPin, ProtocolError> {
        let transport = self.transport_root()?;
        self.resolve_with_transport(&transport)
    }

    fn begin_publish(self: &Arc<Self>) -> Option<PublishPin> {
        let mut route = lock_recover(&self.route);
        if matches!(route.phase, RoutePhase::Live | RoutePhase::Moving) {
            route.admission_pins = route
                .admission_pins
                .checked_add(1)
                .expect("publish pin count overflowed");
            Some(PublishPin {
                cell: Arc::clone(self),
                route: route.stamp,
            })
        } else {
            None
        }
    }

    fn wait_publishers(&self) {
        let mut route = lock_recover(&self.route);
        while route.admission_pins != 0 {
            route = wait_recover(&self.route_quiesced, route);
        }
    }

    fn stage_into(
        self: &Arc<Self>,
        ingress: &Arc<Ingress>,
        transport: &Arc<NoticeTransport<WakeNotice>>,
        payload: Payload,
        _class: StageClass,
        count_transaction: bool,
        reservation_admitted: bool,
    ) -> Result<Option<WakeClaim>, ProtocolError> {
        let mut state = lock_recover(&ingress.state);
        if state.admission == Admission::Closed
            || (state.admission == Admission::Closing && !reservation_admitted)
        {
            return Err(ProtocolError::Closed);
        }
        let was_quiet = state.accepted == state.observed && state.batch.is_none();
        let next = state.accepted.checked_next()?;
        let next_wake = if was_quiet {
            Some(state.wake.generation().checked_next()?)
        } else {
            None
        };
        state
            .queue
            .try_reserve(1)
            .map_err(|_| ProtocolError::Capacity)?;
        // Everything below this point is a no-error publication tail.
        state.queue.push_back(payload);
        state.accepted = next;
        ingress
            .queued_hint
            .store(state.queue.len(), Ordering::Release);
        let claim = if was_quiet {
            let next_wake = next_wake.expect("quiet preflight produced wake generation");
            state.wake = WakeState::Claimed(next_wake);
            Some(WakeClaim {
                cell: Arc::clone(self),
                transport: Arc::clone(transport),
                generation: next_wake,
                #[cfg(feature = "validation-observers")]
                semantic_repost: false,
                armed: true,
            })
        } else {
            None
        };
        state.assert_invariants();
        drop(state);
        if count_transaction {
            self.counters.transaction(1);
        }
        Ok(claim)
    }

    fn reserve_trace_with(
        self: &Arc<Self>,
        admission: AdmissionPin,
    ) -> Result<TraceReservation, ProtocolError> {
        let ingress = self.open_ingress(&admission)?;
        let mut state = lock_recover(&ingress.state);
        if state.admission != Admission::Open {
            return Err(ProtocolError::Closed);
        }
        state.reservations += 1;
        drop(state);
        let transport = Arc::clone(&admission.transport);
        drop(admission);
        Ok(TraceReservation {
            cell: Arc::clone(self),
            ingress,
            transport,
            first_claim: None,
            entries: 0,
            trace_recorded: false,
            active: true,
        })
    }

    fn finish_reservation(&self, dropped: bool) {
        let Some(ingress) = self.ingress_snapshot() else {
            return;
        };
        let mut state = lock_recover(&ingress.state);
        state.reservations = state
            .reservations
            .checked_sub(1)
            .expect("reservation count underflowed");
        ingress.quiesced.notify_all();
        drop(state);
        if dropped {
            self.counters.reservation_drop();
        }
    }

    fn prepare_post(
        self: &Arc<Self>,
        generation: WakeGeneration,
        #[cfg(feature = "validation-observers")] semantic_repost: bool,
    ) -> Result<(PostOutcome, Option<WakeNotice>, bool), ProtocolError> {
        // A live or moving route observation remains pinned until the ingress
        // transition has completed. Movement waits these short admissions
        // before it restamps the exact wake state.
        let publisher = self.begin_publish();
        let route = lock_recover(&self.route);
        let ingress = Arc::clone(
            route
                .ingress
                .as_ref()
                .expect("wake authority installed ingress"),
        );
        let mut state = lock_recover(&ingress.state);
        let mut initial = false;
        let result = match (route.phase, state.wake) {
            (RoutePhase::Live, WakeState::Claimed(current)) if current == generation => {
                state.wake = WakeState::Posted(generation, route.stamp);
                initial = true;
                (
                    PostOutcome::Posted,
                    Some(WakeNotice::new(Arc::clone(self), route.stamp, generation)),
                )
            }
            (RoutePhase::Live, WakeState::Posted(current, stamp)) if current == generation => (
                PostOutcome::DuplicatePosted,
                Some(WakeNotice::new(Arc::clone(self), stamp, generation)),
            ),
            (RoutePhase::Moving | RoutePhase::MovingSeating, WakeState::Claimed(current))
                if current == generation =>
            {
                #[cfg(feature = "validation-observers")]
                {
                    state.held_semantic_repost = semantic_repost;
                }
                state.wake = WakeState::HeldMoving(generation);
                (PostOutcome::HeldMoving, None)
            }
            (RoutePhase::Moving | RoutePhase::MovingSeating, WakeState::Posted(current, _))
                if current == generation =>
            {
                #[cfg(feature = "validation-observers")]
                {
                    state.held_semantic_repost = true;
                }
                state.wake = WakeState::HeldMoving(generation);
                (PostOutcome::HeldMoving, None)
            }
            (RoutePhase::Closing | RoutePhase::Closed, _) => {
                state.wake = WakeState::Terminal(generation);
                (PostOutcome::Terminal, None)
            }
            _ => (PostOutcome::Stale, None),
        };
        state.assert_invariants();
        ingress.quiesced.notify_all();
        drop(state);
        drop(route);
        drop(publisher);
        Ok((result.0, result.1, initial))
    }

    fn post_generation(
        self: &Arc<Self>,
        transport_root: &Arc<NoticeTransport<WakeNotice>>,
        generation: WakeGeneration,
        fault: PostFault,
        #[cfg(feature = "validation-observers")] semantic_repost: bool,
    ) -> Result<PostOutcome, ProtocolError> {
        let (outcome, notice, initial) = self.prepare_post(
            generation,
            #[cfg(feature = "validation-observers")]
            semantic_repost,
        )?;
        let Some(notice) = notice else {
            if outcome == PostOutcome::Terminal {
                self.counters.terminal_notice();
            }
            return Ok(outcome);
        };

        // No route or ingress lock is held across channel enqueue or Notify.
        let notice_route = notice.route();
        let post = transport_root.post(notice, notice_route.home, fault);
        let transport = match post {
            PostResult::Transferred(outcome) => outcome,
            PostResult::Retained { notice, outcome } => {
                drop(notice);
                outcome
            }
        };
        if transport == TransportOutcome::Closed {
            return Ok(self.terminalize_unwakeable(generation));
        }
        let failed_before = transport == TransportOutcome::Capacity;
        #[cfg(feature = "validation-observers")]
        let failed_before = failed_before || transport == TransportOutcome::FailedBeforeEnqueue;
        if failed_before {
            let ingress = self.installed_ingress();
            let mut state = lock_recover(&ingress.state);
            if initial
                && matches!(state.wake, WakeState::Posted(current, stamp)
                    if current == generation && stamp == notice_route)
            {
                state.wake = WakeState::Claimed(generation);
            }
            ingress.quiesced.notify_all();
        } else {
            #[cfg(feature = "validation-observers")]
            if initial && !semantic_repost {
                self.counters.initial_notice();
            } else {
                self.counters.repost();
            }
        }
        match transport {
            TransportOutcome::Complete => Ok(outcome),
            TransportOutcome::Closed => unreachable!("closed transport terminalized above"),
            #[cfg(feature = "validation-observers")]
            TransportOutcome::FailedBeforeEnqueue => {
                Err(ProtocolError::Injected(PostFault::BeforeEnqueue))
            }
            TransportOutcome::Capacity => Err(ProtocolError::Capacity),
            #[cfg(feature = "validation-observers")]
            TransportOutcome::FailedAfterEnqueue => {
                Err(ProtocolError::Injected(PostFault::AfterEnqueue))
            }
            #[cfg(feature = "validation-observers")]
            TransportOutcome::FailedAfterNotify => {
                Err(ProtocolError::Injected(PostFault::AfterNotify))
            }
        }
    }

    fn terminalize_unwakeable(&self, generation: WakeGeneration) -> PostOutcome {
        let ingress = self.installed_ingress();
        let mut state = lock_recover(&ingress.state);
        let remaining = state.queue.len() as u64;
        state.queue.clear();
        state.terminal = state
            .terminal
            .checked_add(remaining)
            .expect("terminal count overflowed");
        state.wake = WakeState::Terminal(generation);
        ingress.queued_hint.store(0, Ordering::Release);
        state.assert_invariants();
        ingress.quiesced.notify_all();
        self.counters.terminal_notice();
        PostOutcome::Terminal
    }

    pub fn accept_notice(
        self: &Arc<Self>,
        notice: WakeNotice,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> Option<OwnerClaim> {
        let route = self.route_snapshot();
        let ingress = self.installed_ingress();
        let mut state = lock_recover(&ingress.state);
        let accepted = route.phase == RoutePhase::Live
            && route.stamp == notice.route()
            && matches!(state.wake, WakeState::Posted(generation, stamp)
                if generation == notice.wake() && stamp == notice.route());
        if accepted {
            state.wake = WakeState::OwnerClaimed(notice.wake());
        }
        let generation = notice.wake();
        drop(state);
        drop(notice);
        accepted.then(|| OwnerClaim {
            cell: Arc::clone(self),
            transport: Arc::clone(transport),
            generation,
            armed: true,
        })
    }

    pub fn apply_notice(
        self: &Arc<Self>,
        notice: WakeNotice,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> (u64, usize) {
        let Some(owner) = self.accept_notice(notice, transport) else {
            return (0, 0);
        };
        let mut digest = 0_u64;
        let mut applied = 0_usize;
        let mut batch = owner.begin_batch().expect("accepted owner claim can batch");
        while let Some(entry) = batch.next_entry() {
            digest ^= entry.payload().digest();
            entry.commit();
            applied += 1;
        }
        if let Some(claim) = batch.finish().expect("complete batch can finish") {
            claim.post().expect("unfaulted repost succeeds");
        }
        (digest, applied)
    }

    pub fn dispatch_notice(
        notice: WakeNotice,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> (u64, usize) {
        let (cell, route, wake) = notice.into_parts();
        let notice = WakeNotice::new(Arc::clone(&cell), route, wake);
        cell.apply_notice(notice, transport)
    }

    fn begin_batch(self: &Arc<Self>, generation: WakeGeneration) -> Result<(), ProtocolError> {
        let ingress = self.installed_ingress();
        let mut state = lock_recover(&ingress.state);
        if !matches!(state.wake, WakeState::OwnerClaimed(current) if current == generation) {
            return Err(ProtocolError::Stale);
        }
        if state.batch.is_none() {
            let entries = std::mem::take(&mut state.queue);
            ingress.queued_hint.store(0, Ordering::Release);
            state.batch = Some(BatchState {
                entries,
                through: state.accepted,
                borrowed: 0,
            });
        }
        state.assert_invariants();
        Ok(())
    }

    fn take_batch_entry(
        &self,
        generation: WakeGeneration,
    ) -> Result<Option<Payload>, ProtocolError> {
        let ingress = self.installed_ingress();
        let mut state = lock_recover(&ingress.state);
        if !matches!(state.wake, WakeState::OwnerClaimed(current) if current == generation) {
            return Err(ProtocolError::Stale);
        }
        let batch = state.batch.as_mut().ok_or(ProtocolError::Busy)?;
        let entry = batch.entries.pop_front();
        if entry.is_some() {
            batch.borrowed += 1;
        }
        Ok(entry)
    }

    fn commit_batch_entry(&self, generation: WakeGeneration) {
        let ingress = self.installed_ingress();
        let mut state = lock_recover(&ingress.state);
        assert!(matches!(state.wake, WakeState::OwnerClaimed(current) if current == generation));
        let batch = state.batch.as_mut().expect("batch exists");
        batch.borrowed = batch
            .borrowed
            .checked_sub(1)
            .expect("borrowed entry underflowed");
        state.observed = state
            .observed
            .checked_next()
            .expect("observed frontier exhausted");
        state.assert_invariants();
        ingress.quiesced.notify_all();
    }

    fn recover_batch_entry(&self, generation: WakeGeneration, payload: Payload) {
        let ingress = self.installed_ingress();
        let mut state = lock_recover(&ingress.state);
        assert!(matches!(state.wake, WakeState::OwnerClaimed(current) if current == generation));
        let batch = state.batch.as_mut().expect("batch exists");
        batch.borrowed = batch
            .borrowed
            .checked_sub(1)
            .expect("borrowed entry underflowed");
        // pop_front released one slot in this same allocation, so recovery is
        // allocation-free even when later arrivals occupy the separate queue.
        batch.entries.push_front(payload);
        state.assert_invariants();
        ingress.quiesced.notify_all();
    }

    fn complete_batch(
        self: &Arc<Self>,
        generation: WakeGeneration,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> Result<Option<WakeClaim>, ProtocolError> {
        let route = self.route_snapshot();
        let ingress = self.installed_ingress();
        let mut state = lock_recover(&ingress.state);
        let batch = state.batch.as_ref().ok_or(ProtocolError::Busy)?;
        if !batch.entries.is_empty() || batch.borrowed != 0 {
            return Err(ProtocolError::Busy);
        }
        state.batch = None;
        let claim = if state.accepted == state.observed && route.phase == RoutePhase::Live {
            state.wake = WakeState::Quiet(generation);
            None
        } else if route.phase == RoutePhase::Live {
            state.wake = WakeState::Claimed(generation);
            Some(WakeClaim {
                cell: Arc::clone(self),
                transport: Arc::clone(transport),
                generation,
                #[cfg(feature = "validation-observers")]
                semantic_repost: true,
                armed: true,
            })
        } else if matches!(route.phase, RoutePhase::Moving | RoutePhase::MovingSeating) {
            #[cfg(feature = "validation-observers")]
            {
                state.held_semantic_repost = true;
            }
            state.wake = WakeState::HeldMoving(generation);
            None
        } else {
            let remaining = state.queue.len() as u64;
            state.queue.clear();
            state.terminal = state
                .terminal
                .checked_add(remaining)
                .expect("terminal count overflowed");
            state.wake = WakeState::Terminal(generation);
            None
        };
        state.assert_invariants();
        ingress.quiesced.notify_all();
        Ok(claim)
    }

    fn abandon_owner(
        self: &Arc<Self>,
        generation: WakeGeneration,
        transport: &Arc<NoticeTransport<WakeNotice>>,
        fault: PostFault,
    ) -> Result<(), ProtocolError> {
        let route = self.route_snapshot();
        let ingress = self.installed_ingress();
        let mut state = lock_recover(&ingress.state);
        if !matches!(state.wake, WakeState::OwnerClaimed(current) if current == generation) {
            return Ok(());
        }
        let repost = if route.phase == RoutePhase::Live {
            state.wake = WakeState::Claimed(generation);
            true
        } else if matches!(route.phase, RoutePhase::Moving | RoutePhase::MovingSeating) {
            #[cfg(feature = "validation-observers")]
            {
                state.held_semantic_repost = true;
            }
            state.wake = WakeState::HeldMoving(generation);
            false
        } else {
            state.wake = WakeState::Terminal(generation);
            false
        };
        ingress.quiesced.notify_all();
        drop(state);
        if repost {
            WakeClaim {
                cell: Arc::clone(self),
                transport: Arc::clone(transport),
                generation,
                #[cfg(feature = "validation-observers")]
                semantic_repost: true,
                armed: true,
            }
            .post_with_fault(fault)?;
        }
        Ok(())
    }

    fn abandon_batch(
        self: &Arc<Self>,
        generation: WakeGeneration,
        transport: &Arc<NoticeTransport<WakeNotice>>,
        fault: PostFault,
    ) -> Result<(), ProtocolError> {
        // Keep the bounded route-to-ingress cohort intact while deciding
        // whether the recoverable batch is reposted or terminalized. Close
        // must not observe Closing after a stale Live snapshot and then wait
        // forever for a batch that this Drop preserved.
        let route = lock_recover(&self.route);
        let ingress = Arc::clone(
            route
                .ingress
                .as_ref()
                .expect("batch authority installed ingress"),
        );
        let mut state = lock_recover(&ingress.state);
        if !matches!(state.wake, WakeState::OwnerClaimed(current) if current == generation) {
            return Ok(());
        }
        let repost = if route.phase == RoutePhase::Live {
            state.wake = WakeState::Claimed(generation);
            true
        } else if matches!(route.phase, RoutePhase::Moving | RoutePhase::MovingSeating) {
            #[cfg(feature = "validation-observers")]
            {
                state.held_semantic_repost = true;
            }
            state.wake = WakeState::HeldMoving(generation);
            false
        } else {
            let batch = state.batch.take().expect("active batch exists");
            let remaining = batch.entries.len() + state.queue.len();
            drop(batch);
            state.queue.clear();
            state.terminal = state
                .terminal
                .checked_add(remaining as u64)
                .expect("terminal count overflowed");
            state.wake = WakeState::Terminal(generation);
            false
        };
        state.assert_invariants();
        ingress.quiesced.notify_all();
        drop(state);
        drop(route);
        if repost {
            WakeClaim {
                cell: Arc::clone(self),
                transport: Arc::clone(transport),
                generation,
                #[cfg(feature = "validation-observers")]
                semantic_repost: true,
                armed: true,
            }
            .post_with_fault(fault)?;
        }
        Ok(())
    }

    pub fn move_to_with_transport(
        self: &Arc<Self>,
        new_home: usize,
        transport: &Arc<NoticeTransport<WakeNotice>>,
    ) -> Result<(), ProtocolError> {
        if new_home >= transport.homes() {
            return Err(ProtocolError::Stale);
        }
        self.begin_move_for_test()?;
        self.finish_move_with_transport(new_home, transport, PostFault::None)
    }

    #[cfg(feature = "validation-observers")]
    pub fn move_to(self: &Arc<Self>, new_home: usize) -> Result<(), ProtocolError> {
        let transport = self.transport_root()?;
        self.move_to_with_transport(new_home, &transport)
    }

    #[doc(hidden)]
    pub fn begin_move_for_test(&self) -> Result<(), ProtocolError> {
        // Phase 1 removes the old publication. The route lock is released
        // before ingress is marked held.
        {
            let mut route = lock_recover(&self.route);
            if route.phase != RoutePhase::Live {
                return Err(ProtocolError::Busy);
            }
            let next_epoch = route.stamp.epoch.checked_next()?;
            route.phase = RoutePhase::Moving;
            route.stamp.epoch = next_epoch;
        }
        if let Some(ingress) = self.ingress_snapshot() {
            let mut state = lock_recover(&ingress.state);
            if let WakeState::Posted(generation, _) = state.wake {
                #[cfg(feature = "validation-observers")]
                {
                    state.held_semantic_repost = true;
                }
                state.wake = WakeState::HeldMoving(generation);
            }
        }
        Ok(())
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn finish_move_for_test(self: &Arc<Self>, new_home: usize) -> Result<(), ProtocolError> {
        let transport = self.transport_root()?;
        self.finish_move_with_transport(new_home, &transport, PostFault::None)
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn finish_move_with_fault_for_test(
        self: &Arc<Self>,
        new_home: usize,
        fault: PostFault,
    ) -> Result<(), ProtocolError> {
        let transport = self.transport_root()?;
        self.finish_move_with_transport(new_home, &transport, fault)
    }

    fn finish_move_with_transport(
        self: &Arc<Self>,
        new_home: usize,
        transport: &Arc<NoticeTransport<WakeNotice>>,
        fault: PostFault,
    ) -> Result<(), ProtocolError> {
        if new_home >= transport.homes() {
            return Err(ProtocolError::Stale);
        }
        {
            let mut route = lock_recover(&self.route);
            match route.phase {
                RoutePhase::Moving => route.phase = RoutePhase::MovingSeating,
                RoutePhase::MovingSeating => {}
                RoutePhase::Closing | RoutePhase::Closed => return Err(ProtocolError::Closed),
                RoutePhase::Live => return Err(ProtocolError::Busy),
            }
        }
        self.wait_publishers();
        // Seat the destination while Moving. The exact route becomes Live only
        // after every pre-move publisher has completed and wake state has been
        // converted back to one armed claim.
        let mut repost = None;
        #[cfg(feature = "validation-observers")]
        let mut semantic_repost = false;
        {
            let mut route = lock_recover(&self.route);
            if route.phase != RoutePhase::MovingSeating {
                return Err(ProtocolError::Closed);
            }
            route.stamp.home = new_home;
            if let Some(ingress) = route.ingress.clone() {
                let mut state = lock_recover(&ingress.state);
                if let WakeState::HeldMoving(generation) | WakeState::Posted(generation, _) =
                    state.wake
                {
                    #[cfg(feature = "validation-observers")]
                    {
                        semantic_repost = state.held_semantic_repost
                            || matches!(state.wake, WakeState::Posted(_, _));
                        state.held_semantic_repost = false;
                    }
                    state.wake = WakeState::Claimed(generation);
                    repost = Some(generation);
                }
                state.assert_invariants();
            }
            route.phase = RoutePhase::Live;
        }
        if let Some(generation) = repost {
            WakeClaim {
                cell: Arc::clone(self),
                transport: Arc::clone(transport),
                generation,
                #[cfg(feature = "validation-observers")]
                semantic_repost,
                armed: true,
            }
            .post_with_fault(fault)?;
        }
        Ok(())
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn hold_publish_for_test(self: &Arc<Self>) -> TestPublishPin {
        TestPublishPin {
            _pin: self
                .begin_publish()
                .expect("test publish pin requires live or moving route"),
        }
    }

    pub fn close(self: &Arc<Self>) -> Result<Vec<Payload>, ProtocolError> {
        // Remove the route first, then seal ingress without retaining the route
        // lock. This models the production two-phase owner protocol.
        let (expected, ingress) = {
            let mut route = lock_recover(&self.route);
            if route.phase == RoutePhase::Closed {
                return Err(ProtocolError::Closed);
            }
            route.phase = RoutePhase::Closing;
            (route.stamp, route.ingress.clone())
        };
        let Some(ingress) = ingress else {
            let mut route = lock_recover(&self.route);
            if route.stamp != expected || route.phase != RoutePhase::Closing {
                return Err(ProtocolError::Stale);
            }
            route.phase = RoutePhase::Closed;
            return Ok(Vec::new());
        };

        {
            let mut state = lock_recover(&ingress.state);
            state.admission = Admission::Closing;
        }

        let mut state = lock_recover(&ingress.state);
        while state.reservations != 0
            || (state.batch.is_some() && matches!(state.wake, WakeState::OwnerClaimed(_)))
        {
            state = wait_recover(&ingress.quiesced, state);
        }
        let batch_len = state.batch.as_ref().map_or(0, |batch| batch.entries.len());
        let mut terminal = Vec::with_capacity(batch_len + state.queue.len());
        if let Some(batch) = state.batch.take() {
            assert_eq!(batch.borrowed, 0, "inactive batch has no borrowed entry");
            terminal.extend(batch.entries);
        }
        terminal.extend(state.queue.drain(..));
        state.terminal = state
            .terminal
            .checked_add(terminal.len() as u64)
            .expect("terminal count overflowed");
        state.admission = Admission::Closed;
        state.wake = WakeState::Terminal(state.wake.generation());
        ingress.queued_hint.store(0, Ordering::Release);
        state.assert_invariants();
        drop(state);

        let mut route = lock_recover(&self.route);
        if route.stamp != expected || route.phase != RoutePhase::Closing {
            return Err(ProtocolError::Stale);
        }
        route.phase = RoutePhase::Closed;
        Ok(terminal)
    }

    pub fn park_ready(&self) -> bool {
        let Some(ingress) = self.ingress_snapshot() else {
            return true;
        };
        if ingress.queued_hint.load(Ordering::Acquire) != 0 {
            return false;
        }
        let state = lock_recover(&ingress.state);
        state.accepted == state.observed
            && state.batch.is_none()
            && matches!(state.wake, WakeState::Quiet(_))
    }

    pub fn snapshot(&self) -> CellSnapshot {
        let route = self.route_snapshot();
        let Some(ingress) = self.ingress_snapshot() else {
            return CellSnapshot {
                installed: false,
                accepted: 0,
                observed: 0,
                recoverable: 0,
                queued: 0,
                terminal: 0,
                reservations: 0,
                active_claims: 0,
                phase: route.phase,
                route: route.stamp,
                wake: WakeGeneration(0),
                wake_tag: 0,
            };
        };
        let state = lock_recover(&ingress.state);
        let snapshot = CellSnapshot {
            installed: true,
            accepted: state.accepted.0,
            observed: state.observed.0,
            recoverable: state.recoverable(),
            queued: state.queue.len(),
            terminal: state.terminal,
            reservations: state.reservations,
            active_claims: usize::from(
                state.batch.is_some() && matches!(state.wake, WakeState::OwnerClaimed(_)),
            ),
            phase: route.phase,
            route: route.stamp,
            wake: state.wake.generation(),
            wake_tag: state.wake.tag(),
        };
        snapshot.assert_conserved();
        snapshot
    }

    pub fn counters(&self) -> CounterSnapshot {
        self.counters.snapshot()
    }

    #[cfg(feature = "validation-observers")]
    pub fn transport_root(&self) -> Result<Arc<NoticeTransport<WakeNotice>>, ProtocolError> {
        self.test_transport.upgrade().ok_or(ProtocolError::Closed)
    }

    pub fn retained_bytes_excluding_transport(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        let ingress = self.ingress_snapshot().map_or(0, |ingress| {
            let state = lock_recover(&ingress.state);
            std::mem::size_of::<Ingress>()
                + state.queue.capacity() * std::mem::size_of::<Payload>()
                + state.batch.as_ref().map_or(0, |batch| {
                    batch.entries.capacity() * std::mem::size_of::<Payload>()
                })
        });
        base + ingress
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn force_frontiers_for_test(self: &Arc<Self>, accepted: u64, observed: u64, wake: u64) {
        let pin = self.resolve().expect("test route resolves");
        let ingress = self.open_ingress(&pin).expect("test ingress opens");
        let mut state = lock_recover(&ingress.state);
        assert!(state.queue.is_empty() && state.batch.is_none());
        state.accepted = ArrivalFrontier(accepted);
        state.observed = ArrivalFrontier(observed);
        state.wake = WakeState::Quiet(WakeGeneration(wake));
    }

    #[doc(hidden)]
    #[cfg(feature = "validation-observers")]
    pub fn fail_next_reserve_for_test(&self) {
        self.fail_next_reserve.store(true, Ordering::Release);
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn poison_for_test(&self) {
        let ingress = self.installed_ingress();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = lock_recover(&ingress.state);
            panic!("inject ingress poison");
        }));
        assert!(result.is_err());
        self.transport_root()
            .expect("test transport remains online")
            .poison_lane_for_test(0);
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn notice_is_current_for_test(&self, notice: &WakeNotice) -> bool {
        let route = self.route_snapshot();
        let Some(ingress) = self.ingress_snapshot() else {
            return false;
        };
        let state = lock_recover(&ingress.state);
        route.phase == RoutePhase::Live
            && route.stamp == notice.route()
            && matches!(state.wake, WakeState::Posted(generation, stamp)
                if generation == notice.wake() && stamp == notice.route())
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn force_route_for_test(&self, cell: u64, epoch: u64, phase: RoutePhase) {
        let mut route = lock_recover(&self.route);
        route.stamp.cell = CellGeneration(cell);
        route.stamp.epoch = RouteEpoch(epoch);
        route.phase = phase;
    }

    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub const fn max_wake_generation_for_test() -> u64 {
        u64::MAX
    }
}

pub struct AdmissionPin {
    cell: Arc<Cell>,
    route: RouteStamp,
    transport: Arc<NoticeTransport<WakeNotice>>,
}

impl AdmissionPin {
    pub fn observed_route(&self) -> RouteStamp {
        self.route
    }

    pub fn try_stage(
        self,
        payload: Payload,
        class: StageClass,
    ) -> Result<Option<WakeClaim>, ProtocolError> {
        self.cell.counters.delivery_attempt();
        #[cfg(feature = "validation-observers")]
        if self.cell.fail_next_reserve.swap(false, Ordering::AcqRel) {
            self.cell.counters.delivery_reject();
            return Err(ProtocolError::Capacity);
        }
        let ingress = match self.cell.open_ingress(&self) {
            Ok(ingress) => ingress,
            Err(error) => {
                self.cell.counters.delivery_reject();
                return Err(error);
            }
        };
        let result = self
            .cell
            .stage_into(&ingress, &self.transport, payload, class, true, false);
        if result.is_err() {
            self.cell.counters.delivery_reject();
        }
        result
    }

    pub fn try_reserve_nif(self) -> Result<TraceReservation, ProtocolError> {
        self.cell.counters.reservation_attempt();
        let cell = Arc::clone(&self.cell);
        let result = cell.reserve_trace_with(self);
        if result.is_err() {
            cell.counters.reservation_reject();
        }
        result
    }
}

struct PublishPin {
    cell: Arc<Cell>,
    route: RouteStamp,
}

#[cfg(feature = "validation-observers")]
pub struct TestPublishPin {
    _pin: PublishPin,
}

impl Drop for PublishPin {
    fn drop(&mut self) {
        let mut route = lock_recover(&self.cell.route);
        assert_eq!(route.stamp.cell_id, self.route.cell_id);
        assert_eq!(route.stamp.cell, self.route.cell);
        route.admission_pins = route
            .admission_pins
            .checked_sub(1)
            .expect("publish pin count underflowed");
        if route.admission_pins == 0 {
            self.cell.route_quiesced.notify_all();
        }
    }
}

pub struct WakeClaim {
    cell: Arc<Cell>,
    transport: Arc<NoticeTransport<WakeNotice>>,
    generation: WakeGeneration,
    #[cfg(feature = "validation-observers")]
    semantic_repost: bool,
    armed: bool,
}

impl WakeClaim {
    pub fn generation(&self) -> WakeGeneration {
        self.generation
    }

    pub fn post(mut self) -> Result<PostOutcome, ProtocolError> {
        let result = self.cell.post_generation(
            &self.transport,
            self.generation,
            PostFault::None,
            #[cfg(feature = "validation-observers")]
            self.semantic_repost,
        );
        if result.is_ok() {
            self.armed = false;
        }
        result
    }

    pub fn post_with_fault(mut self, fault: PostFault) -> Result<PostOutcome, ProtocolError> {
        let result = self.cell.post_generation(
            &self.transport,
            self.generation,
            fault,
            #[cfg(feature = "validation-observers")]
            self.semantic_repost,
        );
        if result.is_ok() {
            self.armed = false;
        }
        result
    }
}

impl Drop for WakeClaim {
    fn drop(&mut self) {
        if self.armed {
            let outcome = self
                .cell
                .post_generation(
                    &self.transport,
                    self.generation,
                    PostFault::None,
                    #[cfg(feature = "validation-observers")]
                    self.semantic_repost,
                )
                .expect("armed wake claim Drop must settle");
            assert!(matches!(
                outcome,
                PostOutcome::Posted
                    | PostOutcome::DuplicatePosted
                    | PostOutcome::HeldMoving
                    | PostOutcome::Terminal
                    | PostOutcome::Stale
            ));
            self.armed = false;
        }
    }
}

pub struct TraceReservation {
    cell: Arc<Cell>,
    ingress: Arc<Ingress>,
    transport: Arc<NoticeTransport<WakeNotice>>,
    first_claim: Option<WakeClaim>,
    entries: usize,
    trace_recorded: bool,
    active: bool,
}

impl TraceReservation {
    pub fn record_trace(&mut self, payload: Payload) -> Result<(), ProtocolError> {
        if self.trace_recorded {
            return Err(ProtocolError::Busy);
        }
        let claim = self.cell.stage_into(
            &self.ingress,
            &self.transport,
            payload,
            StageClass::Nif,
            false,
            true,
        )?;
        self.entries += 1;
        self.trace_recorded = true;
        if self.first_claim.is_none() {
            self.first_claim = claim;
        } else {
            drop(claim);
        }
        Ok(())
    }

    pub fn commit_payload(mut self, payload: Payload) -> Result<(), ProtocolError> {
        let claim = self.cell.stage_into(
            &self.ingress,
            &self.transport,
            payload,
            StageClass::Nif,
            false,
            true,
        )?;
        self.entries += 1;
        if self.first_claim.is_none() {
            self.first_claim = claim;
        } else {
            drop(claim);
        }
        self.cell.counters.transaction(self.entries);
        self.cell.counters.reservation_commit();
        self.cell.finish_reservation(false);
        self.active = false;
        if let Some(claim) = self.first_claim.take() {
            claim.post()?;
        }
        Ok(())
    }
}

impl Drop for TraceReservation {
    fn drop(&mut self) {
        if self.active {
            if self.entries != 0 {
                self.cell.counters.transaction(self.entries);
            }
            self.cell.finish_reservation(true);
            self.active = false;
            // The first trace's armed claim posts only after the reservation is
            // released, so reentrant close cannot deadlock on this Drop.
            drop(self.first_claim.take());
        }
    }
}

pub struct OwnerClaim {
    cell: Arc<Cell>,
    transport: Arc<NoticeTransport<WakeNotice>>,
    generation: WakeGeneration,
    armed: bool,
}

impl OwnerClaim {
    pub fn begin_batch(mut self) -> Result<BatchClaim, ProtocolError> {
        self.cell.begin_batch(self.generation)?;
        self.armed = false;
        Ok(BatchClaim {
            cell: Arc::clone(&self.cell),
            transport: Arc::clone(&self.transport),
            generation: self.generation,
            armed: true,
        })
    }

    #[doc(hidden)]
    pub fn abandon_with_fault(mut self, fault: PostFault) -> Result<(), ProtocolError> {
        self.armed = false;
        self.cell
            .abandon_owner(self.generation, &self.transport, fault)
    }
}

impl Drop for OwnerClaim {
    fn drop(&mut self) {
        if self.armed {
            self.cell
                .abandon_owner(self.generation, &self.transport, PostFault::None)
                .expect("owner Drop repost settles");
            self.armed = false;
        }
    }
}

pub struct BatchClaim {
    cell: Arc<Cell>,
    transport: Arc<NoticeTransport<WakeNotice>>,
    generation: WakeGeneration,
    armed: bool,
}

impl BatchClaim {
    pub fn next_entry(&mut self) -> Option<EntryGuard<'_>> {
        let payload = self
            .cell
            .take_batch_entry(self.generation)
            .expect("live batch claim remains current")?;
        Some(EntryGuard {
            cell: Arc::clone(&self.cell),
            generation: self.generation,
            payload: Some(payload),
            committed: false,
            _claim: self,
        })
    }

    pub fn finish(mut self) -> Result<Option<WakeClaim>, ProtocolError> {
        let claim = self.cell.complete_batch(self.generation, &self.transport)?;
        self.armed = false;
        Ok(claim)
    }

    #[doc(hidden)]
    pub fn abandon_with_fault(mut self, fault: PostFault) -> Result<(), ProtocolError> {
        self.armed = false;
        self.cell
            .abandon_batch(self.generation, &self.transport, fault)
    }
}

impl Drop for BatchClaim {
    fn drop(&mut self) {
        if self.armed {
            self.cell
                .abandon_batch(self.generation, &self.transport, PostFault::None)
                .expect("batch Drop repost settles");
            self.armed = false;
        }
    }
}

pub struct EntryGuard<'a> {
    cell: Arc<Cell>,
    generation: WakeGeneration,
    payload: Option<Payload>,
    committed: bool,
    _claim: &'a mut BatchClaim,
}

impl EntryGuard<'_> {
    pub fn payload(&self) -> &Payload {
        self.payload.as_ref().expect("entry guard owns its payload")
    }

    pub fn commit(mut self) {
        drop(self.payload.take());
        self.cell.commit_batch_entry(self.generation);
        self.committed = true;
    }
}

impl Drop for EntryGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let payload = self.payload.take().expect("armed entry guard owns payload");
            self.cell.recover_batch_entry(self.generation, payload);
        }
    }
}
