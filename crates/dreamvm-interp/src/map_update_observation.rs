//! Feature-gated aggregate observation for map-update opcode work.
//!
//! The observer is caller-thread local, fixed-size, and content-blind. It
//! retains no term, module, instruction address, process identity, or VM
//! identity. A stopped scheduler thread must take its snapshot before exit.

use std::cell::RefCell;

/// Execution backend that attempted one map update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MapUpdateBackend {
    /// Canonical interpreter opcode path.
    Interpreter,
    /// Generated native helper path.
    Native,
}

impl MapUpdateBackend {
    /// Every backend in stable report order.
    pub const ALL: [Self; 2] = [Self::Interpreter, Self::Native];

    /// Stable report name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Interpreter => "interpreter",
            Self::Native => "native",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Map-update opcode family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MapUpdateOperation {
    /// Insert absent keys and replace present values.
    Assoc,
    /// Replace present values and reject an absent key.
    Exact,
}

impl MapUpdateOperation {
    /// Every operation in stable report order.
    pub const ALL: [Self; 2] = [Self::Assoc, Self::Exact];

    /// Stable report name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Assoc => "assoc",
            Self::Exact => "exact",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Source representation observed at one map-update boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MapUpdateSource {
    /// Sorted flat map with at most 32 entries.
    Flat,
    /// Persistent HAMT map.
    Hamt,
    /// Source was not a map.
    NonMap,
}

impl MapUpdateSource {
    /// Every source class in stable report order.
    pub const ALL: [Self; 3] = [Self::Flat, Self::Hamt, Self::NonMap];

    /// Stable report name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Hamt => "hamt",
            Self::NonMap => "non_map",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Terminal outcome for one attempted update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MapUpdateOutcome {
    /// The selected backend installed the updated result.
    Completed,
    /// Native execution returned to the interpreter without installing a result.
    Deoptimized,
    /// Interpreter execution took a fail label or raised an update exception.
    Failed,
    /// An early error or unwind dropped the guard before explicit classification.
    Aborted,
}

impl MapUpdateOutcome {
    /// Every terminal in stable report order.
    pub const ALL: [Self; 4] = [
        Self::Completed,
        Self::Deoptimized,
        Self::Failed,
        Self::Aborted,
    ];

    /// Stable report name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Deoptimized => "deoptimized",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Fixed source-map-size bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MapUpdateSizeBucket {
    /// Empty source map or non-map sentinel size.
    Zero,
    /// One entry.
    One,
    /// Two through four entries.
    TwoToFour,
    /// Five through eight entries.
    FiveToEight,
    /// Nine through sixteen entries.
    NineToSixteen,
    /// Seventeen through thirty-one entries.
    SeventeenToThirtyOne,
    /// Exact flat-map ceiling of 32 entries.
    ThirtyTwo,
    /// 33 through 64 entries.
    ThirtyThreeToSixtyFour,
    /// 65 through 256 entries.
    SixtyFiveToTwoFiftySix,
    /// 257 through 1,024 entries.
    TwoFiftySevenToOneThousandTwentyFour,
    /// More than 1,024 entries.
    AboveOneThousandTwentyFour,
}

impl MapUpdateSizeBucket {
    /// Number of stable size buckets.
    pub const COUNT: usize = 11;

    /// Every bucket in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Zero,
        Self::One,
        Self::TwoToFour,
        Self::FiveToEight,
        Self::NineToSixteen,
        Self::SeventeenToThirtyOne,
        Self::ThirtyTwo,
        Self::ThirtyThreeToSixtyFour,
        Self::SixtyFiveToTwoFiftySix,
        Self::TwoFiftySevenToOneThousandTwentyFour,
        Self::AboveOneThousandTwentyFour,
    ];

    /// Stable report name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
            Self::TwoToFour => "2_4",
            Self::FiveToEight => "5_8",
            Self::NineToSixteen => "9_16",
            Self::SeventeenToThirtyOne => "17_31",
            Self::ThirtyTwo => "32",
            Self::ThirtyThreeToSixtyFour => "33_64",
            Self::SixtyFiveToTwoFiftySix => "65_256",
            Self::TwoFiftySevenToOneThousandTwentyFour => "257_1024",
            Self::AboveOneThousandTwentyFour => "1025_plus",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }

    const fn for_size(size: usize) -> Self {
        match size {
            0 => Self::Zero,
            1 => Self::One,
            2..=4 => Self::TwoToFour,
            5..=8 => Self::FiveToEight,
            9..=16 => Self::NineToSixteen,
            17..=31 => Self::SeventeenToThirtyOne,
            32 => Self::ThirtyTwo,
            33..=64 => Self::ThirtyThreeToSixtyFour,
            65..=256 => Self::SixtyFiveToTwoFiftySix,
            257..=1_024 => Self::TwoFiftySevenToOneThousandTwentyFour,
            _ => Self::AboveOneThousandTwentyFour,
        }
    }
}

const ROW_COUNT: usize = 2 * 2 * 3;

/// Aggregate work for one backend, operation, and source-representation row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapUpdateSiteSnapshot {
    attempts: u64,
    outcomes: [u64; 4],
    source_entries: u64,
    max_source_entries: u64,
    update_pairs: u64,
    max_update_pairs: u64,
    size_buckets: [u64; MapUpdateSizeBucket::COUNT],
    scratch_allocations: u64,
    scratch_requested_payload_bytes: u64,
    output_builder_buffers: u64,
    output_builder_requested_payload_bytes: u64,
    logical_source_entry_clones: u64,
}

impl MapUpdateSiteSnapshot {
    /// Const-construct an empty site snapshot with zero counts.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            attempts: 0,
            outcomes: [0; 4],
            source_entries: 0,
            max_source_entries: 0,
            update_pairs: 0,
            max_update_pairs: 0,
            size_buckets: [0; MapUpdateSizeBucket::COUNT],
            scratch_allocations: 0,
            scratch_requested_payload_bytes: 0,
            output_builder_buffers: 0,
            output_builder_requested_payload_bytes: 0,
            logical_source_entry_clones: 0,
        }
    }

    /// Attempt count.
    #[must_use]
    pub const fn attempts(self) -> u64 {
        self.attempts
    }

    /// Count for one terminal outcome.
    #[must_use]
    pub const fn outcomes(self, outcome: MapUpdateOutcome) -> u64 {
        self.outcomes[outcome.index()]
    }

    /// Sum of source entries presented to this row.
    #[must_use]
    pub const fn source_entries(self) -> u64 {
        self.source_entries
    }

    /// Largest source entry count presented to this row.
    #[must_use]
    pub const fn max_source_entries(self) -> u64 {
        self.max_source_entries
    }

    /// Sum of key-value update pairs presented to this row.
    #[must_use]
    pub const fn update_pairs(self) -> u64 {
        self.update_pairs
    }

    /// Largest update-pair count presented to this row.
    #[must_use]
    pub const fn max_update_pairs(self) -> u64 {
        self.max_update_pairs
    }

    /// Count for one source-size bucket.
    #[must_use]
    pub const fn size_bucket(self, bucket: MapUpdateSizeBucket) -> u64 {
        self.size_buckets[bucket.index()]
    }

    /// Heap scratch allocation count observed explicitly by the update path.
    #[must_use]
    pub const fn scratch_allocations(self) -> u64 {
        self.scratch_allocations
    }

    /// Sum of capacity times element size for observed heap scratch buffers.
    ///
    /// This is requested payload space. It excludes allocator metadata, unused
    /// size classes, retained output maps, and RSS.
    #[must_use]
    pub const fn scratch_requested_payload_bytes(self) -> u64 {
        self.scratch_requested_payload_bytes
    }

    /// Output-builder buffer count observed explicitly by the update path.
    #[must_use]
    pub const fn output_builder_buffers(self) -> u64 {
        self.output_builder_buffers
    }

    /// Sum of capacity times element size for observed output builders.
    ///
    /// This is requested payload space. It excludes allocator metadata,
    /// unused size classes, detached HAMT payloads, and RSS. An assoc builder
    /// may promote beyond a flat map; an exact-flat builder stays retained by
    /// the completed flat output.
    #[must_use]
    pub const fn output_builder_requested_payload_bytes(self) -> u64 {
        self.output_builder_requested_payload_bytes
    }

    /// Logical source-map entry positions transferred into an output builder.
    ///
    /// A transferred entry may retain its source value or replace it while
    /// cloning the source key. This is neither a count of `Term::clone` calls
    /// nor a claim that payload graphs or reference-counted interiors copy.
    #[must_use]
    pub const fn logical_source_entry_clones(self) -> u64 {
        self.logical_source_entry_clones
    }

    fn merge_from(&mut self, other: Self) {
        add(&mut self.attempts, other.attempts);
        merge_array(&mut self.outcomes, other.outcomes);
        add(&mut self.source_entries, other.source_entries);
        self.max_source_entries = self.max_source_entries.max(other.max_source_entries);
        add(&mut self.update_pairs, other.update_pairs);
        self.max_update_pairs = self.max_update_pairs.max(other.max_update_pairs);
        merge_array(&mut self.size_buckets, other.size_buckets);
        add(&mut self.scratch_allocations, other.scratch_allocations);
        add(
            &mut self.scratch_requested_payload_bytes,
            other.scratch_requested_payload_bytes,
        );
        add(
            &mut self.output_builder_buffers,
            other.output_builder_buffers,
        );
        add(
            &mut self.output_builder_requested_payload_bytes,
            other.output_builder_requested_payload_bytes,
        );
        add(
            &mut self.logical_source_entry_clones,
            other.logical_source_entry_clones,
        );
    }
}

/// Complete fixed-size caller-thread map-update snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapUpdateObservationSnapshot {
    rows: [MapUpdateSiteSnapshot; ROW_COUNT],
}

impl MapUpdateObservationSnapshot {
    /// Const-construct an empty observation snapshot with zero counts.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            rows: [MapUpdateSiteSnapshot::empty(); ROW_COUNT],
        }
    }

    /// Borrow the exact row for one backend, operation, and source class.
    #[must_use]
    pub const fn site(
        &self,
        backend: MapUpdateBackend,
        operation: MapUpdateOperation,
        source: MapUpdateSource,
    ) -> &MapUpdateSiteSnapshot {
        &self.rows[row_index(backend, operation, source)]
    }

    /// Merge a stopped caller-thread snapshot with saturating sums and maxima.
    pub fn merge_from(&mut self, other: Self) {
        for (row, other) in self.rows.iter_mut().zip(other.rows) {
            row.merge_from(other);
        }
    }
}

thread_local! {
    static MAP_UPDATE_OBSERVATION: RefCell<MapUpdateObservationSnapshot> =
        const { RefCell::new(MapUpdateObservationSnapshot::empty()) };
}

/// One attempt guard that guarantees exactly one terminal classification.
#[must_use = "a map-update observation attempt must reach one terminal"]
pub struct MapUpdateAttempt {
    row: usize,
    classified: bool,
}

impl MapUpdateAttempt {
    /// Record heap scratch buffers and their requested payload capacity.
    pub fn record_scratch(&self, allocations: usize, requested_payload_bytes: usize) {
        update_row(self.row, |row| {
            add(&mut row.scratch_allocations, usize_u64(allocations));
            add(
                &mut row.scratch_requested_payload_bytes,
                usize_u64(requested_payload_bytes),
            );
        });
    }

    /// Record output builders and their requested payload capacity.
    pub fn record_output_builder(&self, buffers: usize, requested_payload_bytes: usize) {
        update_row(self.row, |row| {
            add(&mut row.output_builder_buffers, usize_u64(buffers));
            add(
                &mut row.output_builder_requested_payload_bytes,
                usize_u64(requested_payload_bytes),
            );
        });
    }

    /// Record logical source entries cloned into an output builder.
    pub fn record_logical_source_entry_clones(&self, entries: usize) {
        update_row(self.row, |row| {
            add(&mut row.logical_source_entry_clones, usize_u64(entries));
        });
    }

    /// Classify successful installation by this backend.
    pub fn complete(self) {
        self.finish(MapUpdateOutcome::Completed);
    }

    /// Classify a native return to the interpreter without installation.
    pub fn deoptimize(self) {
        self.finish(MapUpdateOutcome::Deoptimized);
    }

    /// Classify an interpreter fail-label or exception outcome.
    pub fn fail(self) {
        self.finish(MapUpdateOutcome::Failed);
    }

    fn finish(mut self, outcome: MapUpdateOutcome) {
        record_outcome(self.row, outcome);
        self.classified = true;
    }
}

impl Drop for MapUpdateAttempt {
    fn drop(&mut self) {
        if !self.classified {
            record_outcome(self.row, MapUpdateOutcome::Aborted);
            self.classified = true;
        }
    }
}

/// Begin one content-blind aggregate attempt.
pub fn begin_map_update_observation(
    backend: MapUpdateBackend,
    operation: MapUpdateOperation,
    source: MapUpdateSource,
    source_entries: usize,
    update_pairs: usize,
) -> MapUpdateAttempt {
    let row_index = row_index(backend, operation, source);
    update_row(row_index, |row| {
        add(&mut row.attempts, 1);
        let source_entries = usize_u64(source_entries);
        add(&mut row.source_entries, source_entries);
        row.max_source_entries = row.max_source_entries.max(source_entries);
        let update_pairs = usize_u64(update_pairs);
        add(&mut row.update_pairs, update_pairs);
        row.max_update_pairs = row.max_update_pairs.max(update_pairs);
        let bucket =
            MapUpdateSizeBucket::for_size(usize::try_from(source_entries).unwrap_or(usize::MAX));
        add(&mut row.size_buckets[bucket.index()], 1);
    });
    MapUpdateAttempt {
        row: row_index,
        classified: false,
    }
}

/// Reset map-update observation for the calling thread.
pub fn reset_map_update_observation() {
    MAP_UPDATE_OBSERVATION.with(|cell| {
        *cell.borrow_mut() = MapUpdateObservationSnapshot::default();
    });
}

/// Take and reset map-update observation for the calling thread.
#[must_use]
pub fn take_map_update_observation() -> MapUpdateObservationSnapshot {
    MAP_UPDATE_OBSERVATION.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

const fn row_index(
    backend: MapUpdateBackend,
    operation: MapUpdateOperation,
    source: MapUpdateSource,
) -> usize {
    (backend.index() * MapUpdateOperation::ALL.len() * MapUpdateSource::ALL.len())
        + (operation.index() * MapUpdateSource::ALL.len())
        + source.index()
}

fn update_row(index: usize, update: impl FnOnce(&mut MapUpdateSiteSnapshot)) {
    MAP_UPDATE_OBSERVATION.with(|cell| update(&mut cell.borrow_mut().rows[index]));
}

fn record_outcome(row: usize, outcome: MapUpdateOutcome) {
    update_row(row, |row| add(&mut row.outcomes[outcome.index()], 1));
}

fn add(value: &mut u64, amount: u64) {
    *value = value.saturating_add(amount);
}

fn merge_array<const N: usize>(left: &mut [u64; N], right: [u64; N]) {
    for (left, right) in left.iter_mut().zip(right) {
        add(left, right);
    }
}

fn usize_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_have_one_terminal_and_take_resets_the_calling_thread() {
        reset_map_update_observation();
        let completed = begin_map_update_observation(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Assoc,
            MapUpdateSource::Flat,
            32,
            2,
        );
        completed.record_scratch(2, 4_096);
        completed.record_output_builder(1, 1_024);
        completed.record_logical_source_entry_clones(32);
        completed.complete();

        let deoptimized = begin_map_update_observation(
            MapUpdateBackend::Native,
            MapUpdateOperation::Exact,
            MapUpdateSource::Flat,
            4,
            1,
        );
        deoptimized.deoptimize();
        drop(begin_map_update_observation(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Exact,
            MapUpdateSource::Hamt,
            65,
            3,
        ));

        let snapshot = take_map_update_observation();
        let flat_assoc = snapshot.site(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Assoc,
            MapUpdateSource::Flat,
        );
        assert_eq!(flat_assoc.attempts(), 1);
        assert_eq!(flat_assoc.outcomes(MapUpdateOutcome::Completed), 1);
        assert_eq!(flat_assoc.source_entries(), 32);
        assert_eq!(flat_assoc.max_source_entries(), 32);
        assert_eq!(flat_assoc.update_pairs(), 2);
        assert_eq!(flat_assoc.size_bucket(MapUpdateSizeBucket::ThirtyTwo), 1);
        assert_eq!(flat_assoc.scratch_allocations(), 2);
        assert_eq!(flat_assoc.scratch_requested_payload_bytes(), 4_096);
        assert_eq!(flat_assoc.output_builder_buffers(), 1);
        assert_eq!(flat_assoc.output_builder_requested_payload_bytes(), 1_024);
        assert_eq!(flat_assoc.logical_source_entry_clones(), 32);

        let native_exact = snapshot.site(
            MapUpdateBackend::Native,
            MapUpdateOperation::Exact,
            MapUpdateSource::Flat,
        );
        assert_eq!(native_exact.attempts(), 1);
        assert_eq!(native_exact.outcomes(MapUpdateOutcome::Deoptimized), 1);

        let aborted = snapshot.site(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Exact,
            MapUpdateSource::Hamt,
        );
        assert_eq!(aborted.attempts(), 1);
        assert_eq!(aborted.outcomes(MapUpdateOutcome::Aborted), 1);
        assert_eq!(
            aborted.size_bucket(MapUpdateSizeBucket::SixtyFiveToTwoFiftySix),
            1
        );
        assert_eq!(
            take_map_update_observation(),
            MapUpdateObservationSnapshot::default()
        );
    }

    #[test]
    fn stopped_snapshots_merge_sums_maxima_and_every_terminal() {
        let mut first = MapUpdateObservationSnapshot::default();
        let mut second = MapUpdateObservationSnapshot::default();
        let row = row_index(
            MapUpdateBackend::Native,
            MapUpdateOperation::Assoc,
            MapUpdateSource::Hamt,
        );
        first.rows[row] = MapUpdateSiteSnapshot {
            attempts: 2,
            outcomes: [0, 2, 0, 0],
            source_entries: 80,
            max_source_entries: 47,
            update_pairs: 2,
            max_update_pairs: 1,
            size_buckets: {
                let mut buckets = [0; MapUpdateSizeBucket::COUNT];
                buckets[MapUpdateSizeBucket::ThirtyThreeToSixtyFour.index()] = 2;
                buckets
            },
            scratch_allocations: 1,
            scratch_requested_payload_bytes: 64,
            output_builder_buffers: 1,
            output_builder_requested_payload_bytes: 128,
            logical_source_entry_clones: 0,
        };
        second.rows[row] = MapUpdateSiteSnapshot {
            attempts: 1,
            outcomes: [0, 1, 0, 0],
            source_entries: 129,
            max_source_entries: 129,
            update_pairs: 4,
            max_update_pairs: 4,
            size_buckets: {
                let mut buckets = [0; MapUpdateSizeBucket::COUNT];
                buckets[MapUpdateSizeBucket::SixtyFiveToTwoFiftySix.index()] = 1;
                buckets
            },
            scratch_allocations: 2,
            scratch_requested_payload_bytes: 256,
            output_builder_buffers: 2,
            output_builder_requested_payload_bytes: 512,
            logical_source_entry_clones: 0,
        };

        first.merge_from(second);
        let merged = first.rows[row];
        assert_eq!(merged.attempts(), 3);
        assert_eq!(merged.outcomes(MapUpdateOutcome::Deoptimized), 3);
        assert_eq!(merged.source_entries(), 209);
        assert_eq!(merged.max_source_entries(), 129);
        assert_eq!(merged.update_pairs(), 6);
        assert_eq!(merged.max_update_pairs(), 4);
        assert_eq!(merged.scratch_allocations(), 3);
        assert_eq!(merged.scratch_requested_payload_bytes(), 320);
        assert_eq!(merged.output_builder_buffers(), 3);
        assert_eq!(merged.output_builder_requested_payload_bytes(), 640);
    }
}
