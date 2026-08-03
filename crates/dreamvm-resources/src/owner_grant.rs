//! Generation-stamped demand authority for owner-granted scheduler balancing.
//!
//! The production scheduler does not consume this module yet. It establishes
//! the shared packed state machine that the normal and Loom tests exercise
//! before queue selection, record recovery, and transport are wired to it.
//!
//! The atomic word is the complete grant authority. It publishes no pointer or
//! side data, so every access deliberately uses [`Ordering::Relaxed`]. Record
//! transport, lifecycle state, and recovery establish their own happens-before
//! edges at their owning locks, channels, and endpoint authorities.

#[cfg(not(target_has_atomic = "64"))]
compile_error!("owner-granted balancing requires 64-bit atomic support");

#[cfg(loom)]
use loom::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(loom))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use core::fmt;

/// Bits occupied by the demand phase.
pub const DEMAND_PHASE_BITS: u32 = 4;
/// Bits occupied by the source scheduler home.
pub const DEMAND_SOURCE_BITS: u32 = 10;
/// Bits occupied by the non-wrapping generation.
pub const DEMAND_GENERATION_BITS: u32 = u64::BITS - DEMAND_PHASE_BITS - DEMAND_SOURCE_BITS;
/// Scheduler homes representable in one demand cell.
pub const DEMAND_MAX_SCHEDULERS: usize = 1 << DEMAND_SOURCE_BITS;
/// Final generation that may be issued before the cell enters `Exhausted`.
pub const DEMAND_MAX_GENERATION: u64 = (1_u64 << DEMAND_GENERATION_BITS) - 1;

const PHASE_MASK: u64 = (1 << DEMAND_PHASE_BITS) - 1;
const SOURCE_SHIFT: u32 = DEMAND_PHASE_BITS;
const SOURCE_VALUE_MASK: u64 = (1 << DEMAND_SOURCE_BITS) - 1;
const SOURCE_MASK: u64 = SOURCE_VALUE_MASK << SOURCE_SHIFT;
const GENERATION_SHIFT: u32 = DEMAND_PHASE_BITS + DEMAND_SOURCE_BITS;
const CELL_ORDER: Ordering = Ordering::Relaxed;

/// One canonical phase in a demand cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DemandPhase {
    /// No open request exists at this generation.
    Idle = 0,
    /// The destination has published idle capacity.
    Demand = 1,
    /// One exact source has offered a candidate.
    Offered = 2,
    /// The destination accepted the exact source after its final drain.
    Accepted = 3,
    /// The source published ownership transfer for an extracted resident.
    InFlight = 4,
    /// The published owner is resolving process close or permanent shutdown.
    ClosingInFlight = 5,
    /// The destination cell or VM is permanently closed.
    Closed = 6,
    /// The final generation completed without wrapping.
    Exhausted = 7,
    /// Balancing is disabled after recovery from a protocol failure.
    Failed = 8,
}

impl DemandPhase {
    fn decode(code: u64) -> Option<Self> {
        match code {
            0 => Some(Self::Idle),
            1 => Some(Self::Demand),
            2 => Some(Self::Offered),
            3 => Some(Self::Accepted),
            4 => Some(Self::InFlight),
            5 => Some(Self::ClosingInFlight),
            6 => Some(Self::Closed),
            7 => Some(Self::Exhausted),
            8 => Some(Self::Failed),
            9..=15 => None,
            _ => unreachable!("the phase mask admits only four bits"),
        }
    }

    const fn carries_source(self) -> bool {
        matches!(
            self,
            Self::Offered | Self::Accepted | Self::InFlight | Self::ClosingInFlight
        )
    }

    const fn is_open(self) -> bool {
        matches!(
            self,
            Self::Idle
                | Self::Demand
                | Self::Offered
                | Self::Accepted
                | Self::InFlight
                | Self::ClosingInFlight
        )
    }
}

/// The generation stamp shared by every transition in one demand attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DemandTicket {
    generation: u64,
}

impl DemandTicket {
    /// Return the exact non-wrapping generation.
    #[must_use]
    pub const fn generation(self) -> u64 {
        self.generation
    }
}

/// A decoded snapshot of the full packed authority word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DemandState {
    raw: u64,
    generation: u64,
    phase: DemandPhase,
    source: Option<usize>,
    canonical: bool,
}

impl DemandState {
    /// Return the generation observed with this exact phase and source.
    #[must_use]
    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// Return the fail-closed phase observed in the cell.
    #[must_use]
    pub const fn phase(self) -> DemandPhase {
        self.phase
    }

    /// Return the source carried by an offer, acceptance, or flight phase.
    #[must_use]
    pub const fn source(self) -> Option<usize> {
        self.source
    }

    /// Return whether the word uses a defined phase and canonical source bits.
    ///
    /// An invalid phase code or nonzero source in a source-free phase is
    /// exposed as non-canonical [`DemandPhase::Failed`]. No grant transition
    /// accepts that word.
    #[must_use]
    pub const fn is_canonical(self) -> bool {
        self.canonical
    }

    /// Return the generation ticket represented by this snapshot.
    #[must_use]
    pub const fn ticket(self) -> DemandTicket {
        DemandTicket {
            generation: self.generation,
        }
    }
}

/// Result of publishing idle demand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandPublish {
    /// This call opened a new demand generation.
    Published(DemandTicket),
    /// The same generation is already open and remains authoritative.
    Coalesced(DemandTicket),
    /// A published owner is resolving a close.
    Closing,
    /// The destination cell is permanently closed.
    Closed,
    /// No later generation can be issued without wrapping.
    Exhausted,
    /// The protocol failed closed or the packed word is invalid.
    Failed,
}

/// Result of an exact completion or cancellation that advances a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandAdvance {
    /// The cell returned to idle at the supplied next generation.
    Idle(DemandTicket),
    /// The completed ticket was the final usable generation.
    Exhausted,
    /// The exact phase, source, or generation no longer matched.
    Lost,
}

/// Result of requesting permanent destination or table shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandPermanentClose {
    /// No ownership transfer was published, so the cell is now closed.
    Closed,
    /// A published owner must finish terminal cleanup before closing the cell.
    ClosingFlight {
        /// The exact flight generation.
        ticket: DemandTicket,
        /// The exact source that published the move.
        source: usize,
        /// Whether this call won `InFlight -> ClosingInFlight`.
        newly_started: bool,
    },
}

/// Invalid scheduler topology or destination home supplied to a demand table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandTopologyError {
    /// A VM cannot have an empty scheduler topology.
    Empty,
    /// The topology exceeds the source field's representable range.
    TooMany {
        /// The rejected scheduler count.
        scheduler_count: usize,
    },
    /// A destination home is outside this table.
    DestinationOutOfRange {
        /// The rejected destination home.
        home: usize,
        /// The table's scheduler count.
        scheduler_count: usize,
    },
}

impl fmt::Display for DemandTopologyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("owner-grant topology cannot be empty"),
            Self::TooMany { scheduler_count } => write!(
                f,
                "owner-grant topology has {scheduler_count} schedulers, maximum is {DEMAND_MAX_SCHEDULERS}"
            ),
            Self::DestinationOutOfRange {
                home,
                scheduler_count,
            } => write!(
                f,
                "owner-grant destination home {home} is outside scheduler count {scheduler_count}"
            ),
        }
    }
}

impl std::error::Error for DemandTopologyError {}

/// A transient builder for one cell per scheduler home.
///
/// [`DemandTable::new`] returns `None` for a one-scheduler VM, ensuring that
/// topology installs no table or source hint when balancing has no sibling.
/// Scheduler integration may consume the boxed slice into its eventual shared
/// table without retaining this wrapper.
pub struct DemandTable {
    cells: Box<[DemandCell]>,
}

impl DemandTable {
    /// Construct cells for a validated scheduler topology.
    ///
    /// # Errors
    ///
    /// Returns [`DemandTopologyError::Empty`] for zero schedulers and
    /// [`DemandTopologyError::TooMany`] above [`DEMAND_MAX_SCHEDULERS`].
    pub fn new(scheduler_count: usize) -> Result<Option<Self>, DemandTopologyError> {
        if scheduler_count == 0 {
            return Err(DemandTopologyError::Empty);
        }
        if scheduler_count > DEMAND_MAX_SCHEDULERS {
            return Err(DemandTopologyError::TooMany { scheduler_count });
        }
        if scheduler_count == 1 {
            return Ok(None);
        }

        Ok(Some(Self {
            cells: (0..scheduler_count)
                .map(|_| DemandCell::new(scheduler_count))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        }))
    }

    /// Construct every cell at one exact generation for bounded proofs.
    #[cfg(any(test, loom))]
    #[doc(hidden)]
    pub fn for_proof(
        scheduler_count: usize,
        generation: u64,
    ) -> Result<Option<Self>, DemandTopologyError> {
        if scheduler_count == 0 {
            return Err(DemandTopologyError::Empty);
        }
        if scheduler_count > DEMAND_MAX_SCHEDULERS {
            return Err(DemandTopologyError::TooMany { scheduler_count });
        }
        if scheduler_count == 1 {
            return Ok(None);
        }

        Ok(Some(Self {
            cells: (0..scheduler_count)
                .map(|_| DemandCell::for_proof(scheduler_count, generation))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        }))
    }

    /// Return the number of represented scheduler homes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// Return whether the installed table contains no cells.
    ///
    /// A successfully constructed table is never empty. This method exists so
    /// callers can use the ordinary collection contract without special cases.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Resolve a destination cell within this topology.
    ///
    /// # Errors
    ///
    /// Returns [`DemandTopologyError::DestinationOutOfRange`] when `home` is
    /// not represented by this table.
    pub fn cell(&self, home: usize) -> Result<&DemandCell, DemandTopologyError> {
        self.cells
            .get(home)
            .ok_or(DemandTopologyError::DestinationOutOfRange {
                home,
                scheduler_count: self.cells.len(),
            })
    }

    /// Consume the builder into its exactly sized cell slice.
    #[must_use]
    pub fn into_cells(self) -> Box<[DemandCell]> {
        self.cells
    }
}

/// One destination demand authority plus its coalescing source hint.
///
/// The 128-byte alignment isolates independently polled scheduler cells. The
/// Boolean occupies existing padding, so the hint does not add a second cache
/// line. It is only a scan prompt and never authorizes a transition. Each cell
/// retains its immutable scheduler count in existing padding, so every encoded
/// source is validated without consulting a table or adding a hot lookup.
#[repr(align(128))]
pub struct DemandCell {
    state: AtomicU64,
    source_hint: AtomicBool,
    scheduler_count: u16,
}

impl DemandCell {
    /// Construct an idle cell at generation zero with no source hint.
    fn new(scheduler_count: usize) -> Self {
        debug_assert!((2..=DEMAND_MAX_SCHEDULERS).contains(&scheduler_count));
        Self {
            state: AtomicU64::new(encode(0, DemandPhase::Idle, 0)),
            source_hint: AtomicBool::new(false),
            scheduler_count: scheduler_count as u16,
        }
    }

    /// Construct an idle cell at an exact generation for bounded proofs.
    ///
    /// This seam is absent from ordinary production builds. It lets unit and
    /// Loom tests exercise the final real 50-bit generation without iterating
    /// through all preceding tickets.
    ///
    /// # Panics
    ///
    /// Panics if `scheduler_count` cannot install a table or `generation`
    /// exceeds [`DEMAND_MAX_GENERATION`].
    #[cfg(any(test, loom))]
    #[doc(hidden)]
    #[must_use]
    pub fn for_proof(scheduler_count: usize, generation: u64) -> Self {
        assert!((2..=DEMAND_MAX_SCHEDULERS).contains(&scheduler_count));
        assert!(generation <= DEMAND_MAX_GENERATION);
        Self {
            state: AtomicU64::new(encode(generation, DemandPhase::Idle, 0)),
            source_hint: AtomicBool::new(false),
            scheduler_count: scheduler_count as u16,
        }
    }

    /// Load one full packed snapshot.
    #[must_use]
    pub fn snapshot(&self) -> DemandState {
        self.decode(self.state.load(CELL_ORDER))
    }

    /// Publish idle capacity or coalesce with the already-open generation.
    pub fn publish(&self) -> DemandPublish {
        loop {
            let observed = self.state.load(CELL_ORDER);
            let decoded = self.decode(observed);
            if !decoded.canonical {
                return DemandPublish::Failed;
            }
            let ticket = decoded.ticket();
            match decoded.phase {
                DemandPhase::Idle => {
                    let desired = encode(decoded.generation, DemandPhase::Demand, 0);
                    if self.cas(observed, desired) {
                        return DemandPublish::Published(ticket);
                    }
                }
                DemandPhase::Demand
                | DemandPhase::Offered
                | DemandPhase::Accepted
                | DemandPhase::InFlight => return DemandPublish::Coalesced(ticket),
                DemandPhase::ClosingInFlight => return DemandPublish::Closing,
                DemandPhase::Closed => return DemandPublish::Closed,
                DemandPhase::Exhausted => return DemandPublish::Exhausted,
                DemandPhase::Failed => return DemandPublish::Failed,
            }
        }
    }

    /// Offer one representable source for an exact demand ticket.
    #[must_use]
    pub fn offer(&self, source: usize, ticket: DemandTicket) -> bool {
        let Some(source) = self.source(source) else {
            return false;
        };
        self.cas(
            encode(ticket.generation, DemandPhase::Demand, 0),
            encode(ticket.generation, DemandPhase::Offered, source),
        )
    }

    /// Accept the exact source and generation after the destination's drain.
    #[must_use]
    pub fn accept(&self, source: usize, ticket: DemandTicket) -> bool {
        let Some(source) = self.source(source) else {
            return false;
        };
        self.cas(
            encode(ticket.generation, DemandPhase::Offered, source),
            encode(ticket.generation, DemandPhase::Accepted, source),
        )
    }

    /// Cancel an exact `Demand`, `Offered`, or `Accepted` generation.
    ///
    /// The full-word compare-exchange makes permanent `Accepted -> Closed`
    /// race correctly against source `Accepted -> InFlight`: only one can win.
    pub fn cancel_open(&self, ticket: DemandTicket) -> DemandAdvance {
        loop {
            let observed = self.state.load(CELL_ORDER);
            let decoded = self.decode(observed);
            if !decoded.canonical
                || decoded.generation != ticket.generation
                || !matches!(
                    decoded.phase,
                    DemandPhase::Demand | DemandPhase::Offered | DemandPhase::Accepted
                )
            {
                return DemandAdvance::Lost;
            }
            let (desired, advanced) = next(decoded.generation);
            if self.cas(observed, desired) {
                return advanced;
            }
        }
    }

    /// Cancel one exact accepted source before ownership transfer is published.
    pub fn cancel_accepted(&self, source: usize, ticket: DemandTicket) -> DemandAdvance {
        self.advance_source_exact(DemandPhase::Accepted, source, ticket)
    }

    /// Publish ownership transfer from one exact accepted source.
    #[must_use]
    pub fn begin_flight(&self, source: usize, ticket: DemandTicket) -> bool {
        self.transition_source_exact(DemandPhase::Accepted, DemandPhase::InFlight, source, ticket)
    }

    /// Complete one exact installed or recovered flight and advance the cell.
    pub fn complete_flight(&self, source: usize, ticket: DemandTicket) -> DemandAdvance {
        self.advance_source_exact(DemandPhase::InFlight, source, ticket)
    }

    /// Start cleanup for one exact published owner.
    #[must_use]
    pub fn begin_closing_flight(&self, source: usize, ticket: DemandTicket) -> bool {
        self.transition_source_exact(
            DemandPhase::InFlight,
            DemandPhase::ClosingInFlight,
            source,
            ticket,
        )
    }

    /// Finish ordinary process-close cleanup and keep the scheduler cell usable.
    ///
    /// The later move-only cleanup authority, not the packed cell, selects this
    /// transition instead of [`DemandCell::complete_closing_terminal`].
    pub fn complete_closing_reusable(&self, source: usize, ticket: DemandTicket) -> DemandAdvance {
        self.advance_source_exact(DemandPhase::ClosingInFlight, source, ticket)
    }

    /// Finish permanent VM or table cleanup and close the scheduler cell.
    ///
    /// The later move-only cleanup authority, not the packed cell, selects this
    /// transition instead of [`DemandCell::complete_closing_reusable`].
    #[must_use]
    pub fn complete_closing_terminal(&self, source: usize, ticket: DemandTicket) -> bool {
        let Some(source) = self.source(source) else {
            return false;
        };
        self.cas(
            encode(ticket.generation, DemandPhase::ClosingInFlight, source),
            encode(ticket.generation, DemandPhase::Closed, 0),
        )
    }

    /// Disable balancing after any extracted resident has been recovered.
    ///
    /// The caller supplies the exact snapshot observed after recovery. This
    /// cell cannot establish record recovery itself; it only prevents a stale
    /// caller from failing a later generation or different owner.
    #[must_use]
    pub fn fail_after_recovery(&self, observed: DemandState) -> bool {
        if !observed.canonical || !observed.phase.is_open() {
            return false;
        }
        self.cas(
            observed.raw,
            encode(observed.generation, DemandPhase::Failed, 0),
        )
    }

    /// Permanently close a destination cell or begin terminal flight cleanup.
    ///
    /// `Accepted` still names source ownership, so it transitions directly to
    /// `Closed`. A racing source then loses its full-word `Accepted -> InFlight`
    /// transition and retains or restores the resident locally. Only an exact
    /// published `InFlight` owner enters `ClosingInFlight`.
    pub fn close_permanently(&self) -> DemandPermanentClose {
        loop {
            let observed = self.state.load(CELL_ORDER);
            let decoded = self.decode(observed);
            if !decoded.canonical {
                let desired = encode(decoded.generation, DemandPhase::Closed, 0);
                if self.cas(observed, desired) {
                    return DemandPermanentClose::Closed;
                }
                continue;
            }

            match decoded.phase {
                DemandPhase::InFlight => {
                    let source = decoded.source.expect("InFlight carries a source");
                    let desired = encode(
                        decoded.generation,
                        DemandPhase::ClosingInFlight,
                        source as u64,
                    );
                    if self.cas(observed, desired) {
                        return DemandPermanentClose::ClosingFlight {
                            ticket: decoded.ticket(),
                            source,
                            newly_started: true,
                        };
                    }
                }
                DemandPhase::ClosingInFlight => {
                    return DemandPermanentClose::ClosingFlight {
                        ticket: decoded.ticket(),
                        source: decoded.source.expect("ClosingInFlight carries a source"),
                        newly_started: false,
                    };
                }
                DemandPhase::Closed => return DemandPermanentClose::Closed,
                DemandPhase::Idle
                | DemandPhase::Demand
                | DemandPhase::Offered
                | DemandPhase::Accepted
                | DemandPhase::Exhausted
                | DemandPhase::Failed => {
                    let desired = encode(decoded.generation, DemandPhase::Closed, 0);
                    if self.cas(observed, desired) {
                        return DemandPermanentClose::Closed;
                    }
                }
            }
        }
    }

    /// Set this source's coalescing scan hint.
    ///
    /// Returns `true` only for `false -> true`, which is when the caller should
    /// issue a notification permit. The hint is not grant authority.
    #[must_use]
    pub fn set_source_hint(&self) -> bool {
        !self.source_hint.swap(true, CELL_ORDER)
    }

    /// Claim and clear this source's coalescing scan hint.
    #[must_use]
    pub fn take_source_hint(&self) -> bool {
        self.source_hint.swap(false, CELL_ORDER)
    }

    /// Observe the advisory source hint without claiming it.
    #[must_use]
    pub fn source_hint_is_set(&self) -> bool {
        self.source_hint.load(CELL_ORDER)
    }

    fn transition_source_exact(
        &self,
        from: DemandPhase,
        to: DemandPhase,
        source: usize,
        ticket: DemandTicket,
    ) -> bool {
        let Some(source) = self.source(source) else {
            return false;
        };
        self.cas(
            encode(ticket.generation, from, source),
            encode(ticket.generation, to, source),
        )
    }

    fn advance_source_exact(
        &self,
        phase: DemandPhase,
        source: usize,
        ticket: DemandTicket,
    ) -> DemandAdvance {
        let Some(source) = self.source(source) else {
            return DemandAdvance::Lost;
        };
        let (desired, advanced) = next(ticket.generation);
        if self.cas(encode(ticket.generation, phase, source), desired) {
            advanced
        } else {
            DemandAdvance::Lost
        }
    }

    fn cas(&self, current: u64, new: u64) -> bool {
        self.state
            .compare_exchange(current, new, CELL_ORDER, CELL_ORDER)
            .is_ok()
    }

    fn source(&self, source: usize) -> Option<u64> {
        (source < self.scheduler_count as usize).then_some(source as u64)
    }

    fn decode(&self, raw: u64) -> DemandState {
        decode(raw, self.scheduler_count as usize)
    }
}

fn encode(generation: u64, phase: DemandPhase, source: u64) -> u64 {
    debug_assert!(generation <= DEMAND_MAX_GENERATION);
    debug_assert!(source <= SOURCE_VALUE_MASK);
    debug_assert!(phase.carries_source() || source == 0);
    (generation << GENERATION_SHIFT) | (source << SOURCE_SHIFT) | phase as u64
}

fn decode(raw: u64, scheduler_count: usize) -> DemandState {
    let generation = raw >> GENERATION_SHIFT;
    let source = ((raw & SOURCE_MASK) >> SOURCE_SHIFT) as usize;
    let Some(phase) = DemandPhase::decode(raw & PHASE_MASK) else {
        return DemandState {
            raw,
            generation,
            phase: DemandPhase::Failed,
            source: None,
            canonical: false,
        };
    };
    if (!phase.carries_source() && source != 0)
        || (phase.carries_source() && source >= scheduler_count)
    {
        return DemandState {
            raw,
            generation,
            phase: DemandPhase::Failed,
            source: None,
            canonical: false,
        };
    }
    DemandState {
        raw,
        generation,
        phase,
        source: phase.carries_source().then_some(source),
        canonical: true,
    }
}

fn next(generation: u64) -> (u64, DemandAdvance) {
    if generation == DEMAND_MAX_GENERATION {
        (
            encode(generation, DemandPhase::Exhausted, 0),
            DemandAdvance::Exhausted,
        )
    } else {
        let generation = generation + 1;
        (
            encode(generation, DemandPhase::Idle, 0),
            DemandAdvance::Idle(DemandTicket { generation }),
        )
    }
}

#[cfg(test)]
mod tests {
    use core::mem::{align_of, offset_of, size_of};

    use super::*;

    const SOURCE: usize = 3;
    const SCHEDULERS: usize = 4;

    fn cell() -> DemandCell {
        DemandCell::new(SCHEDULERS)
    }

    fn ticket(cell: &DemandCell) -> DemandTicket {
        match cell.publish() {
            DemandPublish::Published(ticket) => ticket,
            other => panic!("expected a new demand, got {other:?}"),
        }
    }

    fn accepted(cell: &DemandCell) -> DemandTicket {
        let ticket = ticket(cell);
        assert!(cell.offer(SOURCE, ticket));
        assert!(cell.accept(SOURCE, ticket));
        ticket
    }

    fn set(cell: &DemandCell, generation: u64, phase: DemandPhase, source: usize) {
        cell.state.store(
            encode(
                generation,
                phase,
                if phase.carries_source() {
                    source as u64
                } else {
                    0
                },
            ),
            CELL_ORDER,
        );
    }

    #[test]
    fn packed_layout_and_topology_bounds_are_exact() {
        assert_eq!(size_of::<DemandCell>(), 128);
        assert_eq!(align_of::<DemandCell>(), 128);
        assert_eq!(offset_of!(DemandCell, state), 0);
        assert!(offset_of!(DemandCell, source_hint) < 128);
        assert_eq!(DEMAND_PHASE_BITS, 4);
        assert_eq!(DEMAND_SOURCE_BITS, 10);
        assert_eq!(DEMAND_GENERATION_BITS, 50);
        assert_eq!(DEMAND_MAX_SCHEDULERS, 1_024);
        assert_eq!(DEMAND_MAX_GENERATION, 1_125_899_906_842_623);

        assert!(matches!(
            DemandTable::new(0),
            Err(DemandTopologyError::Empty)
        ));
        assert!(
            DemandTable::new(1)
                .expect("one scheduler is valid")
                .is_none()
        );
        let table = DemandTable::new(DEMAND_MAX_SCHEDULERS)
            .expect("maximum topology is valid")
            .expect("multi-scheduler topology installs cells");
        assert_eq!(table.len(), DEMAND_MAX_SCHEDULERS);
        assert!(!table.is_empty());
        assert!(table.cell(DEMAND_MAX_SCHEDULERS - 1).is_ok());
        assert!(matches!(
            table.cell(DEMAND_MAX_SCHEDULERS),
            Err(DemandTopologyError::DestinationOutOfRange { .. })
        ));
        assert!(matches!(
            DemandTable::new(DEMAND_MAX_SCHEDULERS + 1),
            Err(DemandTopologyError::TooMany { .. })
        ));

        let two = DemandTable::new(2)
            .expect("two schedulers are valid")
            .expect("two schedulers install cells");
        let cell = two.cell(0).expect("first home is installed");
        let ticket = ticket(cell);
        assert!(cell.offer(1, ticket));
        assert!(!cell.offer(2, ticket));
        assert_eq!(cell.snapshot().source(), Some(1));
        cell.state
            .store(encode(7, DemandPhase::Offered, 2), CELL_ORDER);
        assert!(!cell.snapshot().is_canonical());
    }

    #[test]
    fn happy_path_and_open_cancellation_advance_exact_generations() {
        let cell = cell();
        let first = ticket(&cell);
        assert_eq!(cell.publish(), DemandPublish::Coalesced(first));
        assert!(cell.offer(SOURCE, first));
        assert_eq!(cell.publish(), DemandPublish::Coalesced(first));
        assert!(cell.accept(SOURCE, first));
        assert_eq!(cell.publish(), DemandPublish::Coalesced(first));
        assert!(cell.begin_flight(SOURCE, first));
        assert_eq!(cell.publish(), DemandPublish::Coalesced(first));
        assert_eq!(
            cell.complete_flight(SOURCE, first),
            DemandAdvance::Idle(DemandTicket { generation: 1 })
        );

        let second = ticket(&cell);
        assert_eq!(second.generation(), 1);
        assert_eq!(
            cell.cancel_open(second),
            DemandAdvance::Idle(DemandTicket { generation: 2 })
        );
    }

    #[test]
    fn accepted_permanent_close_beats_flight_without_publishing_an_owner() {
        let cell = cell();
        let ticket = accepted(&cell);

        assert_eq!(cell.close_permanently(), DemandPermanentClose::Closed);
        assert_eq!(cell.snapshot().phase(), DemandPhase::Closed);
        assert!(!cell.begin_flight(SOURCE, ticket));
        assert_eq!(cell.cancel_accepted(SOURCE, ticket), DemandAdvance::Lost);
    }

    #[test]
    fn closing_in_flight_has_distinct_exact_reusable_and_terminal_completions() {
        let reusable = cell();
        let reusable_ticket = accepted(&reusable);
        assert!(reusable.begin_flight(SOURCE, reusable_ticket));
        assert!(reusable.begin_closing_flight(SOURCE, reusable_ticket));
        assert!(!reusable.complete_closing_terminal(SOURCE + 1, reusable_ticket));
        assert_eq!(
            reusable.complete_closing_reusable(SOURCE, reusable_ticket),
            DemandAdvance::Idle(DemandTicket { generation: 1 })
        );
        assert_eq!(reusable.snapshot().phase(), DemandPhase::Idle);
        assert!(!reusable.complete_closing_terminal(SOURCE, reusable_ticket));

        let terminal = cell();
        let terminal_ticket = accepted(&terminal);
        assert!(terminal.begin_flight(SOURCE, terminal_ticket));
        assert_eq!(
            terminal.close_permanently(),
            DemandPermanentClose::ClosingFlight {
                ticket: terminal_ticket,
                source: SOURCE,
                newly_started: true,
            }
        );
        assert_eq!(
            terminal.close_permanently(),
            DemandPermanentClose::ClosingFlight {
                ticket: terminal_ticket,
                source: SOURCE,
                newly_started: false,
            }
        );
        assert_eq!(
            terminal.complete_closing_reusable(SOURCE + 1, terminal_ticket),
            DemandAdvance::Lost
        );
        assert!(terminal.complete_closing_terminal(SOURCE, terminal_ticket));
        assert_eq!(terminal.snapshot().phase(), DemandPhase::Closed);
        assert_eq!(
            terminal.complete_closing_reusable(SOURCE, terminal_ticket),
            DemandAdvance::Lost
        );
    }

    #[test]
    fn closing_completions_reject_every_other_phase() {
        for phase in [
            DemandPhase::Idle,
            DemandPhase::Demand,
            DemandPhase::Offered,
            DemandPhase::Accepted,
            DemandPhase::InFlight,
            DemandPhase::Closed,
            DemandPhase::Exhausted,
            DemandPhase::Failed,
        ] {
            let cell = cell();
            set(&cell, 7, phase, SOURCE);
            let ticket = DemandTicket { generation: 7 };
            assert_eq!(
                cell.complete_closing_reusable(SOURCE, ticket),
                DemandAdvance::Lost,
                "reusable completion accepted {phase:?}"
            );
            assert!(
                !cell.complete_closing_terminal(SOURCE, ticket),
                "terminal completion accepted {phase:?}"
            );
        }
    }

    #[test]
    fn every_no_flight_phase_closes_directly_and_only_flight_enters_closing() {
        for phase in [
            DemandPhase::Idle,
            DemandPhase::Demand,
            DemandPhase::Offered,
            DemandPhase::Accepted,
            DemandPhase::Exhausted,
            DemandPhase::Failed,
        ] {
            let cell = cell();
            set(&cell, 7, phase, SOURCE);
            assert_eq!(
                cell.close_permanently(),
                DemandPermanentClose::Closed,
                "permanent close mishandled {phase:?}"
            );
            assert_eq!(cell.snapshot().phase(), DemandPhase::Closed);
        }

        let cell = cell();
        set(&cell, 7, DemandPhase::InFlight, SOURCE);
        assert!(matches!(
            cell.close_permanently(),
            DemandPermanentClose::ClosingFlight {
                newly_started: true,
                ..
            }
        ));
        assert_eq!(cell.snapshot().phase(), DemandPhase::ClosingInFlight);
    }

    #[test]
    fn final_generation_exhausts_on_cancellation_and_completion_without_wrap() {
        let cancelled = DemandCell::for_proof(SCHEDULERS, DEMAND_MAX_GENERATION);
        let ticket = ticket(&cancelled);
        assert_eq!(cancelled.cancel_open(ticket), DemandAdvance::Exhausted);
        assert_eq!(cancelled.snapshot().phase(), DemandPhase::Exhausted);
        assert_eq!(cancelled.publish(), DemandPublish::Exhausted);

        let completed = DemandCell::for_proof(SCHEDULERS, DEMAND_MAX_GENERATION);
        let ticket = accepted(&completed);
        assert!(completed.begin_flight(SOURCE, ticket));
        assert_eq!(
            completed.complete_flight(SOURCE, ticket),
            DemandAdvance::Exhausted
        );
        let state = completed.snapshot();
        assert_eq!(state.generation(), DEMAND_MAX_GENERATION);
        assert_eq!(state.phase(), DemandPhase::Exhausted);
        assert!(!completed.offer(SOURCE, ticket));
    }

    #[test]
    fn failed_state_requires_an_exact_open_snapshot_after_recovery() {
        let cell = cell();
        let ticket = accepted(&cell);
        assert!(cell.begin_flight(SOURCE, ticket));
        let flight = cell.snapshot();
        assert!(cell.fail_after_recovery(flight));
        assert_eq!(cell.snapshot().phase(), DemandPhase::Failed);
        assert!(!cell.fail_after_recovery(flight));
        assert_eq!(cell.publish(), DemandPublish::Failed);

        let terminal = cell.snapshot();
        assert!(!cell.fail_after_recovery(terminal));
    }

    #[test]
    fn invalid_words_fail_closed_and_can_only_be_permanently_closed() {
        let cell = cell();
        cell.state.store(9, CELL_ORDER);
        let state = cell.snapshot();
        assert!(!state.is_canonical());
        assert_eq!(state.phase(), DemandPhase::Failed);
        assert_eq!(cell.publish(), DemandPublish::Failed);
        assert!(!cell.fail_after_recovery(state));
        assert_eq!(cell.close_permanently(), DemandPermanentClose::Closed);
        assert!(cell.snapshot().is_canonical());
        assert_eq!(cell.snapshot().phase(), DemandPhase::Closed);
    }

    #[test]
    fn source_free_phases_reject_nonzero_source_bits() {
        let cell = cell();
        cell.state.store(
            encode(7, DemandPhase::Idle, 0) | (1 << SOURCE_SHIFT),
            CELL_ORDER,
        );

        let state = cell.snapshot();
        assert!(!state.is_canonical());
        assert_eq!(state.phase(), DemandPhase::Failed);
        assert_eq!(cell.publish(), DemandPublish::Failed);
    }

    #[test]
    fn source_hint_coalesces_and_carries_no_transition_authority() {
        let cell = cell();
        assert!(!cell.source_hint_is_set());
        assert!(cell.set_source_hint());
        assert!(!cell.set_source_hint());
        assert!(cell.source_hint_is_set());
        assert_eq!(cell.snapshot().phase(), DemandPhase::Idle);
        assert!(cell.take_source_hint());
        assert!(!cell.take_source_hint());
        assert_eq!(cell.snapshot().phase(), DemandPhase::Idle);
    }

    #[test]
    fn source_outside_the_immutable_topology_never_aliases_the_packed_field() {
        let cell = cell();
        let ticket = ticket(&cell);
        assert!(!cell.offer(SCHEDULERS, ticket));
        assert_eq!(cell.snapshot().phase(), DemandPhase::Demand);
    }
}
