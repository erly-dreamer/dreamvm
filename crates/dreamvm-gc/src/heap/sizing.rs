//! OTP heap sizing: the heap-size table, binary virtual-heap policy and collection limits.

use super::*;

/// Initial young-generation collection threshold.
///
/// Matches BEAM's `H_DEFAULT_SIZE = 233`. The value is in BEAM words. Both
/// collectors compare it with physical BEAM-word occupancy.
pub const INITIAL_HEAP_SIZE: usize = 233;

#[inline]
pub(super) fn old_binary_vheap_is_full(used: usize, limit: usize) -> bool {
    used >= limit
}

pub(super) fn hibernate_region_set_young_limit(live_words: usize) -> usize {
    INITIAL_HEAP_SIZE.max(live_words.saturating_add(1))
}

/// Resize a binary virtual heap after a collection has measured what survived.
///
/// This is OTP's `do_next_vheap_size`, a three-band hysteresis rather than the
/// Fibonacci table that [`next_bin_vheap_size_with_floor`] applies. The distinction is
/// load-bearing and easy to get wrong: the table rounds the *floor* a user
/// requests through `process_flag(min_bin_vheap_size, N)`, while a collection
/// resizes the live limit by ratio.
///
/// - Above 75% occupancy (`vheap / 3 > vheap_sz / 4`), grow by the golden ratio
///   repeatedly until the band clears.
/// - Below 25%, halve.
/// - Between, hold.
///
/// The growth loop keeps OTP's overflow guard: a multiplication that fails to
/// increase the value returns the current size rather than spinning.
///
/// Differentially verified against OTP 29.0.5: a process holding 65536 words of
/// binary payload reports `bin_vheap_block_size == 75110` (`46422 * 1.618`),
/// not the neighbouring table entry `75113`.
pub(super) fn do_next_bin_vheap_size(vheap: usize, vheap_sz: usize) -> usize {
    if vheap / 3 > vheap_sz / 4 {
        let mut vheap_sz = vheap_sz;
        while vheap / 3 > vheap_sz / 4 {
            // OTP performs this in `double` and truncates back, so the same
            // rounding has to happen here for the reported block sizes to match.
            let grown = (vheap_sz as f64 * 1.618) as usize;
            if grown <= vheap_sz {
                return vheap_sz;
            }
            vheap_sz = grown;
        }
        return vheap_sz;
    }
    if vheap < vheap_sz / 4 {
        return vheap_sz >> 1;
    }
    vheap_sz
}

/// Minimum binary virtual heap size for a fresh process.
///
/// Matches BEAM's `BIN_VH_MIN_SIZE`, defined as
/// `erts_next_heap_size(VH_DEFAULT_SIZE, 0)` where `VH_DEFAULT_SIZE = 32768`;
/// the Fibonacci-rounded result is 46422 on 64-bit OTP 29.
///
/// This is the floor that `process_flag(min_bin_vheap_size, N)` enforces:
/// any requested value below this constant is clamped to `BIN_VH_MIN_SIZE`.
/// Verified differentially against OTP 29: setting `min_bin_vheap_size` to 100
/// stores 46422, and a fresh process reports `{min_bin_vheap_size, 46422}`
/// before any explicit flag set.
pub const BIN_VH_MIN_SIZE: usize = 46422;

/// Maximum heap size (words) for the 64-bit BEAM, mirroring OTP's runtime
/// computation in `erts_init_gc`:
///   `max_heap_size = ((Uint64)1 << 53) / sizeof(Eterm)`
/// On 64-bit `sizeof(Eterm) = 8`, so `(1u64 << 53) / 8 = (1u64 << 50)`.
///
/// `build_heap_sizes` stops adding stage-2 entries when the next value
/// would exceed this limit (identical to OTP's `heap_sizes[i] > max_heap_size`
/// check). This gives 137 entries on 64-bit OTP 29.
pub(super) const HEAP_SIZE_MAX_WORDS: usize = (1u64 << 53) as usize / 8;

/// Number of entries in `HEAP_SIZES` on a 64-bit target.
///
/// OTP computes `num_heap_sizes` at startup by filling `heap_sizes[]` until
/// the next 20%-growth entry would exceed `max_heap_size`
/// (`((Uint64)1 << 53) / sizeof(Eterm)` words). This yields 137 entries on
/// OTP 29 64-bit.
///
/// Differential oracle: `erlang:system_info(heap_sizes)` on OTP 29 returns a
/// 137-element list. DREAM must match.
pub(super) const NUM_HEAP_SIZES: usize = 137;

/// OTP's precomputed heap-size growth table (`heap_sizes[]`).
///
/// Mirrors the 64-bit BEAM table:
/// - `s[0] = 12`, `s[1] = 38` (seeds).
/// - indices 2..=22: Fibonacci+1 (`s[i] = s[i-1] + s[i-2] + 1`).
/// - indices 23..: 20% growth, stopping when the next entry would exceed
///   `HEAP_SIZE_MAX_WORDS` (identical to OTP's break condition).
///
/// The interpreter's `process_info(heap_size)` / `total_heap_size` results
/// are read straight off these sizes, so the sequence must match C BEAM
/// exactly.
pub(super) const HEAP_SIZES: [usize; NUM_HEAP_SIZES] = build_heap_sizes();

/// Build [`HEAP_SIZES`] at compile time.
pub(super) const fn build_heap_sizes() -> [usize; NUM_HEAP_SIZES] {
    let mut sizes = [0usize; NUM_HEAP_SIZES];
    sizes[0] = 12;
    sizes[1] = 38;

    // Stage 1 (indices 2..=22): Fibonacci + 1.
    let mut i = 2;
    while i < 23 {
        sizes[i] = sizes[i - 1] + sizes[i - 2] + 1;
        i += 1;
    }

    // Stage 2 (indices 23..): 20% growth, stopping (and NOT including)
    // any entry that would exceed HEAP_SIZE_MAX_WORDS. This mirrors OTP's
    // `if (heap_sizes[i] > max_heap_size) { i--; break; }` in erl_gc.c:285.
    while i < NUM_HEAP_SIZES {
        let next = sizes[i - 1] + sizes[i - 1] / 5;
        // Compile-time assert: if `next` would exceed the limit we have
        // computed NUM_HEAP_SIZES incorrectly. The const-eval panic catches
        // this at build time.
        assert!(
            next <= HEAP_SIZE_MAX_WORDS,
            "heap_sizes entry exceeds OTP max"
        );
        sizes[i] = next;
        i += 1;
    }

    sizes
}

/// Maximum number of minor GCs before a major GC is forced.
///
/// OTP default: `u16::MAX` (initialised as `(erts_aint32_t) ((Uint16) -1)`).
/// In practice, OTP forces a full sweep on heap pressure rather than hitting
/// this counter. DREAM keeps the same high default.
pub const DEFAULT_MAX_MINOR_GCS: u16 = u16::MAX;

/// The OTP heap-size growth table as a slice, for `erlang:system_info(heap_sizes)`.
///
/// Backed by OTP's `heap_sizes[]` table and the `erts_next_heap_size/1`
/// search. `system_info(heap_sizes)` returns this table as a list of
/// integers.
///
/// OTP 29 (64-bit): 137 entries, starting `[12, 38, 51, 90, 142, ...]`.
pub fn heap_sizes_slice() -> &'static [usize] {
    &HEAP_SIZES
}

/// Round a binary-vheap request against an explicit VM-local floor.
///
/// OTP's mutable `BIN_VH_MIN_SIZE` is the floor for process and spawn options,
/// while `system_flag(min_bin_vheap_size, N)` replaces that global with the
/// heap-table ceiling of `N` itself. Passing zero as `floor` models the system
/// flag; passing the current VM default models a process-local update.
///
/// OTP 29.0.5 source: `erts/emulator/beam/bif.c`, the
/// `am_min_bin_vheap_size` arms of `process_flag_2` and `system_flag_2`.
pub fn next_bin_vheap_size_with_floor(requested: usize, floor: usize) -> usize {
    let floored = requested.max(floor);
    next_heap_size(floored, 0)
}

// ---------------------------------------------------------------------------
// ProcessHeap
// ---------------------------------------------------------------------------

/// Complete per-process binary virtual-heap policy.
///
/// OTP stores these five words on `Process`. DREAM keeps them behind one
/// private value so a heap transaction can publish usage, limits, and floor
/// with one assignment. Physical RegionSet reports remain the two usage
/// totals; they are inputs to this process-owned policy, not partial policy
/// authorities.
///
/// OTP 29.0.5 source: `erts/emulator/beam/erl_process.h` (`Process` and
/// `ErtsMessage` off-heap state), `erts/emulator/beam/erl_gc.h`
/// (`ERTS_IS_GC_DESIRED_INTERNAL`), and `erts/emulator/beam/erl_gc.c`
/// (`sweep_off_heap` and `do_next_vheap_size`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcessBinaryVHeapPolicy {
    /// Young off-heap binary payload, in BEAM words (`MSO(p).overhead`).
    pub(super) bin_vheap: usize,
    /// Young virtual-heap limit (`bin_vheap_sz`).
    pub(super) bin_vheap_sz: usize,
    /// Promoted off-heap binary payload, in BEAM words (`bin_old_vheap`).
    pub(super) bin_old_vheap: usize,
    /// Promoted virtual-heap limit (`bin_old_vheap_sz`).
    pub(super) bin_old_vheap_sz: usize,
    /// Process-local floor for both virtual-heap limits (`min_vheap_size`).
    pub(super) min_bin_vheap_size: usize,
}

impl ProcessBinaryVHeapPolicy {
    pub(super) fn new(min_bin_vheap_size: usize) -> Self {
        Self {
            bin_vheap: 0,
            bin_vheap_sz: min_bin_vheap_size,
            bin_old_vheap: 0,
            bin_old_vheap_sz: min_bin_vheap_size,
            min_bin_vheap_size,
        }
    }

    /// Replace physical young and old usage while preserving policy limits.
    pub(super) fn with_imported_usage(self, bin_vheap: usize, bin_old_vheap: usize) -> Self {
        Self {
            bin_vheap,
            bin_old_vheap,
            ..self
        }
    }

    /// Settle one minor collection from its complete physical usage report.
    pub(super) fn after_minor(self, bin_vheap: usize, bin_old_vheap: usize) -> Self {
        Self {
            bin_vheap,
            bin_vheap_sz: do_next_bin_vheap_size(bin_vheap, self.bin_vheap_sz)
                .max(self.min_bin_vheap_size),
            bin_old_vheap,
            ..self
        }
    }

    /// Settle one full or hibernate collection.
    ///
    /// OTP resizes the old limit from the young usage observed before the
    /// sweep, resets old usage, and resizes the young limit from survivors.
    pub(super) fn after_full_sweep(self, young_before: usize, surviving_young: usize) -> Self {
        Self {
            bin_vheap: surviving_young,
            bin_vheap_sz: do_next_bin_vheap_size(surviving_young, self.bin_vheap_sz)
                .max(self.min_bin_vheap_size),
            bin_old_vheap: 0,
            bin_old_vheap_sz: do_next_bin_vheap_size(young_before, self.bin_old_vheap_sz)
                .max(self.min_bin_vheap_size),
            min_bin_vheap_size: self.min_bin_vheap_size,
        }
    }

    /// Replace only the floor, matching OTP `process_flag/2`.
    pub(super) fn with_minimum(self, min_bin_vheap_size: usize) -> Self {
        Self {
            min_bin_vheap_size,
            ..self
        }
    }
}

pub(super) struct MaxHeapSizeLimits {
    pub(super) young: usize,
    pub(super) old: usize,
}

/// Original stopped-stack and allocation reservation for one collection.
///
/// The prospective Full block includes `stack_and_guard_words` but excludes
/// the triggering allocation. Post-sweep sizing uses `reserved_young_words`,
/// which already includes the requesting stack, guard and allocation sum.
/// The original additional need also survives separately for Minor's MAX
/// calculation. These values grant no heap or root authority; the caller retains the
/// original process and request through the collection transaction.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessRegionCollectionCapacity {
    pub(super) stack_and_guard_words: usize,
    pub(super) reserved_young_words: usize,
    // Original GC_TEST need, including any not-yet-opened stack frame.
    pub(super) additional_words: usize,
}

impl ProcessRegionCollectionCapacity {
    /// Retain the original combined reservation and the current stopped stack.
    ///
    /// If the current stack differs from the request's stack, preserve the
    /// larger capacity requirement from the original reservation and current
    /// stack plus the original additional need. The latter is GC_TEST's heap
    /// plus future-stack request, excluding the guard. No stack is inferred
    /// by subtracting from the already combined original reservation.
    #[must_use]
    pub const fn new(
        stack_and_guard_words: usize,
        reserved_young_words: usize,
        additional_words: usize,
    ) -> Self {
        let current_required = stack_and_guard_words.saturating_add(additional_words);
        Self {
            stack_and_guard_words,
            additional_words,
            reserved_young_words: if reserved_young_words > current_required {
                reserved_young_words
            } else {
                current_required
            },
        }
    }
}

pub(super) struct MaxHeapCollectionSizing {
    pub(super) kind: RegionSetCollectionKind,
    pub(super) young_before: usize,
    pub(super) young_survivor_before: usize,
    pub(super) old_before: usize,
    pub(super) young_after: usize,
    pub(super) min_heap_size: usize,
    pub(super) capacity: ProcessRegionCollectionCapacity,
}

pub(super) struct RegionSetCollectionPolicy {
    pub(super) kind: RegionSetCollectionKind,
    pub(super) min_heap_size: usize,
    pub(super) capacity: ProcessRegionCollectionCapacity,
    pub(super) excluded_roots: Option<RegionSetCollectionRootRange>,
}

/// Charge unused source space and the prospective full-collection block.
///
/// The caller already charges stopped young and old usage, stack and guard.
/// OTP's `major_collection` also retains unused space in both original blocks
/// until the replacement exists. Young capacity includes stack and guard, so
/// exclude those already charged words before adding its unused portion.
/// These are the original process's BEAM-semantic capacities, not B5 backing
/// extents. This does not select destination capacity or charge shared binaries.
#[doc(hidden)]
#[must_use]
pub fn full_collection_max_heap_extra_words(
    young_words: usize,
    old_words: usize,
    young_capacity: usize,
    old_capacity: usize,
    stack_words: usize,
    min_heap_size: usize,
) -> usize {
    let young_with_stack = young_words
        .saturating_add(stack_words)
        .saturating_add(crate::STACK_HEAP_RESERVED_WORDS);
    let prospective = next_heap_size(
        young_with_stack
            .saturating_add(old_words)
            .max(min_heap_size),
        0,
    );
    prospective
        .saturating_add(young_capacity.saturating_sub(young_with_stack))
        .saturating_add(old_capacity.saturating_sub(old_words))
}

fn minor_old_block(young_before: usize, mature_before: usize, old_capacity: usize) -> usize {
    if old_capacity == 0 && mature_before != 0 {
        next_heap_size(young_before, 1)
    } else {
        old_capacity
    }
}

/// Whether the original mature prefix cannot fit an existing semantic old block.
///
/// Read at an actual collection, before survivor filtering. An absent old block
/// can be allocated by Minor; its potential size has a separate max-heap charge.
#[doc(hidden)]
#[must_use]
pub fn minor_collection_exceeds_old_space(
    words: dreamvm_term::RegionSetHeapWordObservation,
    old_capacity: usize,
) -> bool {
    words.old_words > old_capacity
        || (old_capacity != 0
            && words.young_survivor_words > old_capacity.saturating_sub(words.old_words))
}

/// OTP minor_collection checks the original unused interval, not just stack.
/// The potential old block depends on the original mature prefix, even when
/// tracing will drop every object in that prefix.
#[doc(hidden)]
#[must_use]
pub fn minor_collection_max_heap_words(
    young_before: usize,
    mature_before: usize,
    young_capacity: usize,
    old_capacity: usize,
    min_heap_size: usize,
    capacity: ProcessRegionCollectionCapacity,
) -> usize {
    let unused_interval = young_capacity.saturating_sub(young_before);
    let need = capacity
        .additional_words
        .saturating_add(crate::STACK_HEAP_RESERVED_WORDS);
    let prospective_young = next_heap_size(
        unused_interval
            .saturating_add(young_before.max(need))
            .max(min_heap_size),
        0,
    );
    young_before
        .saturating_add(minor_old_block(young_before, mature_before, old_capacity))
        .saturating_add(prospective_young)
}

/// Find the next heap size equal to or greater than `size`.
///
/// Mirrors OTP's `erts_next_heap_size`:
/// - `offset == 0` returns the smallest table entry `>= size`.
/// - `offset == 1` returns the entry one step beyond that (the next
///   strictly-larger size; used when a full generation must grow).
///
/// Sizes above the largest table entry saturate at the top of the table
/// rather than panicking as C BEAM's `erts_exit` does. DREAM degrades
/// gracefully on user-supplied bytecode.
pub(super) fn next_heap_size(size: usize, offset: usize) -> usize {
    if size < HEAP_SIZES[0] {
        return HEAP_SIZES[0];
    }

    // Binary search mirroring the C pointer walk over `heap_sizes`.
    let mut low = 0usize;
    let mut high = NUM_HEAP_SIZES;
    while low < high {
        let mid = low + (high - low) / 2;
        if size < HEAP_SIZES[mid] {
            high = mid;
        } else if size == HEAP_SIZES[mid] {
            return HEAP_SIZES[(mid + offset).min(NUM_HEAP_SIZES - 1)];
        } else if mid + 1 < NUM_HEAP_SIZES && size < HEAP_SIZES[mid + 1] {
            // HEAP_SIZES[mid] < size <= HEAP_SIZES[mid + 1].
            return HEAP_SIZES[(mid + offset + 1).min(NUM_HEAP_SIZES - 1)];
        } else {
            low = mid + 1;
        }
    }

    // size exceeds the largest table entry: saturate at the top.
    HEAP_SIZES[NUM_HEAP_SIZES - 1]
}

/// Grow a generation limit so it fits an allocation `need` in a single snap:
/// the DREAM analogue of OTP's `need` parameter to `erts_garbage_collect`.
///
/// When one slot allocates a live set larger than the current limit by more
/// than one table step (e.g. `lists:seq(1, 100000)` building 100k cells before
/// the slot yields), a single `grow` step undershoots: the limit would have
/// to be grown once per table entry to clear the live set. OTP instead sizes
/// the post-GC heap directly to `next_heap_size(MAX(size_before, need), 0)`
/// (the minor and `adjust_after_fullsweep` fullsweep sizing), snapping to the
/// smallest table entry that holds the whole live set in one shot.
///
/// `need` is the post-sweep generation occupancy (the live survivors that must
/// fit). The returned limit is the smallest OTP table entry greater than or
/// equal to `need`, never below `current`. An exact table-size fit is usable:
/// both OTP's `erts_next_heap_size(size, 0)` and DREAM's pressure trigger use
/// a strict overflow comparison.
pub(super) fn grow_to_fit(current: usize, need: usize) -> usize {
    next_heap_size(need, 0).max(current)
}

/// Resize the physical RegionSet direct-space collection budgets.
///
/// `kept` is reachable source-young direct storage, including both fresh
/// survivors and promotions. Cold integer occupancy is separate. These
/// physical budgets retain their existing growth policy; the semantic block
/// transition below owns observable max-heap sizes and original maturity.
/// A physical old budget is needed only when retained direct old storage
/// appears, rather than for OTP's potential allocation before tracing.
pub(super) fn size_limits_after_minor(
    size_before: usize,
    young_limit: &mut usize,
    old_limit: &mut usize,
    kept: usize,
    old_before: usize,
    old_after: usize,
    min_heap_size: usize,
) {
    *young_limit = (*young_limit).max(min_heap_size);
    if kept >= *young_limit {
        *young_limit = grow_to_fit(*young_limit, kept);
    }
    if old_before == 0 && old_after > 0 {
        *old_limit = next_heap_size(size_before, 1);
    }
}

/// Advance the capacity limits used only for BEAM max-heap accounting after
/// one RegionSet collection.
///
/// The RegionSet physically owns selected off-heap mailbox graphs, while OTP
/// keeps those graphs in message fragments. Callers therefore pass occupancy
/// with the mailbox-exclusive reachability removed. The sizing transitions
/// use the original semantic occupancy, stopped stack and combined reservation.
/// The reservation covers the allocation that caused the collection, so the
/// semantic limit is ready for the instruction to retry. Full follows
/// the prospective block and undoubled post-sweep need from OTP's
/// `major_collection` and `adjust_after_fullsweep`; physical growth headroom
/// does not select this observable max-heap quantity.
pub(super) fn size_max_heap_limits_after_region_collection(
    limits: &mut MaxHeapSizeLimits,
    sizing: MaxHeapCollectionSizing,
) {
    let MaxHeapCollectionSizing {
        kind,
        young_before,
        young_survivor_before,
        old_before,
        young_after,
        min_heap_size,
        capacity,
    } = sizing;
    match kind {
        RegionSetCollectionKind::Minor => {
            limits.old = minor_old_block(young_before, young_survivor_before, limits.old);
            let stack = capacity
                .stack_and_guard_words
                .saturating_sub(crate::STACK_HEAP_RESERVED_WORDS);
            let need = capacity
                .additional_words
                .saturating_add(crate::STACK_HEAP_RESERVED_WORDS);
            let replacement = next_heap_size(
                stack
                    .saturating_add(young_before.max(need))
                    .max(min_heap_size),
                0,
            );
            let needed = young_after.saturating_add(capacity.reserved_young_words);
            limits.young = if replacement > 3_000
                && needed.saturating_mul(4) < replacement
                && (replacement > 8_000 || replacement > limits.old)
            {
                let mut wanted = needed.saturating_mul(3);
                if wanted.saturating_mul(9) < limits.old {
                    wanted = wanted.max(limits.old / 8);
                }
                next_heap_size(wanted.max(min_heap_size), 0).min(replacement)
            } else if needed > replacement {
                next_heap_size(needed.max(min_heap_size), 0)
            } else {
                replacement
            };
        }
        RegionSetCollectionKind::Full => {
            limits.old = 0;
            // OTP first constructs the replacement from the original occupied
            // generations, then adjusts that block from the surviving need.
            // The triggering allocation participates only in post-sweep need.
            // Physical doubled growth does not select either semantic block.
            let replacement = next_heap_size(
                young_before
                    .saturating_add(old_before)
                    .saturating_add(capacity.stack_and_guard_words)
                    .max(min_heap_size),
                0,
            );
            let needed = young_after.saturating_add(capacity.reserved_young_words);
            limits.young = if needed > replacement {
                next_heap_size(needed.max(min_heap_size), 0)
            } else if needed.saturating_mul(4) < replacement && replacement > min_heap_size {
                next_heap_size(needed.saturating_mul(2).max(min_heap_size), 0).min(replacement)
            } else {
                replacement
            };
        }
        RegionSetCollectionKind::Hibernate => {
            limits.old = 0;
            limits.young = hibernate_region_set_young_limit(young_after);
        }
    }

    let required = young_after.saturating_add(capacity.reserved_young_words);
    if required > limits.young {
        limits.young = grow_to_fit(limits.young, required);
    }
}

/// Resize the young (new) heap after a major (fullsweep) collection, mirroring
/// OTP's `adjust_after_fullsweep`. Shared by the snapshot and arena major
/// paths.
///
/// OTP's `major_collection` ("Major collection. DISCARD the old heap") sweeps
/// all live data, both young and old, into a single fresh young heap and frees
/// the old heap outright (`OLD_HEAP = OLD_HTOP = OLD_HEND = NULL`). So the
/// post-fullsweep survivors live in the young heap, and it is `HEAP_SIZE(p)`
/// (the young block) that `adjust_after_fullsweep` grows or shrinks.
/// `heap_size` here is DREAM's `young_limit` (the OTP `HEAP_SIZE` analogue);
/// `need_after` is the post-sweep young occupancy (the true live survivors).
///
/// OTP's function has three branches. DREAM matches one exactly, deviates on
/// one, and omits one:
///
/// - **Grow** when survivors meet or exceed the limit. **DREAM deviates here.**
///   OTP snaps to `next_heap_size(p, need_after, 0)` -- the survivor count
///   *undoubled*. DREAM snaps to `next_heap_size(2 * need_after, 0)`, so it
///   reserves roughly double OTP's post-fullsweep headroom. The reason on
///   record is that a tight one-table-step grow made a monotonically-growing
///   live structure thrash major collections; that observation has not been
///   measured against OTP's exact rule, and OTP itself does not thrash on the
///   same shape. This physical collection policy remains unfinished in
///   `docs/reference/otp-parity-gaps.md`. The separate process-owned
///   max-heap limits use the semantic replacement and undoubled need instead;
///   copying this physical headroom there changes observable limit kills.
/// - **Postpone** when survivors need more than 75% of the current limit
///   (`3 * HEAP_SIZE(p) < 4 * need_after`): OTP sets `F_HEAP_GROW` so the *next*
///   collection grows instead. **DREAM has no analogue** and simply leaves the
///   limit alone in that band, which shifts when growth happens rather than
///   whether it does.
/// - **Shrink** when survivors need under 25% of the limit, toward
///   `2 * need_after` snapped to a table entry, floored at `INITIAL_HEAP_SIZE`
///   (OTP's `H_MIN_SIZE`), committed only when it actually reduces the limit.
///   **This matches OTP exactly.** (OTP's own comment notes the pre-rewrite
///   collector used `4 * need_after` here.) It collapses the young limit back
///   after a long-running garbage allocator's fullsweep reclaims its promoted
///   garbage.
pub(super) fn adjust_after_fullsweep(
    heap_size: usize,
    need_after: usize,
    min_heap_size: usize,
) -> usize {
    // Saturate rather than wrap. The multipliers are compared against a heap
    // limit, so a saturated product reads as "far larger than the limit" and
    // picks the same branch an infinitely-wide product would; wrapping would
    // read as "far smaller" and shrink the limit below the live survivors.
    let double = need_after.saturating_mul(2);
    let quadruple = need_after.saturating_mul(4);
    let adjusted = if need_after >= heap_size {
        // DEVIATION from OTP, which passes `need_after` undoubled here. DREAM
        // grows with ~2x headroom so a still-growing live set runs minor GCs
        // between fullsweeps instead of escalating to a major almost every slot.
        // Unmeasured against OTP's exact rule; see the doc comment above and the
        // max_heap_size row in the parity register before changing this.
        // `grow_to_fit` guarantees the result fits the occupancy and never drops
        // below the current limit.
        grow_to_fit(heap_size, double)
    } else if quadruple < heap_size && heap_size > min_heap_size {
        // Survivors need under 25% of capacity: shrink toward `2 * need_after`,
        // snapped to a table entry, floored at the minimum heap size. OTP only
        // commits the shrink when it actually reduces the limit.
        let wanted = double;
        let shrunk = if wanted < min_heap_size {
            min_heap_size
        } else {
            next_heap_size(wanted, 0)
        };
        if shrunk < heap_size {
            shrunk
        } else {
            heap_size
        }
    } else {
        heap_size
    };
    adjusted.max(min_heap_size)
}

#[cfg(test)]
mod selected_max_heap_limit_tests {
    use super::*;

    #[test]
    fn full_check_keeps_both_original_blocks_until_replacement() {
        // Live usage plus a prospective block alone fits this limit. Retaining
        // the unused original young and old spaces crosses it, as in the real
        // parked process regression. The stack and guard belong to young.
        let young = 1_000;
        let old = 2_000;
        let stack = 20;
        let original_young = 1_598;
        let original_old = 2_586;
        let occupied = young + old + stack + crate::STACK_HEAP_RESERVED_WORDS;
        let extra = full_collection_max_heap_extra_words(
            young,
            old,
            original_young,
            original_old,
            stack,
            INITIAL_HEAP_SIZE,
        );
        assert_eq!(occupied + extra, original_young + original_old + 4_185);
        assert!(occupied + 4_185 < 8_192);
        assert!(occupied + extra > 8_192);
    }

    #[test]
    fn full_check_does_not_invent_unused_space_past_capacity() {
        assert_eq!(
            full_collection_max_heap_extra_words(300, 10, 233, 0, 0, INITIAL_HEAP_SIZE),
            376,
        );
        assert_eq!(
            full_collection_max_heap_extra_words(0, 0, 233, 0, 0, 1_598),
            1_598 + 233 - crate::STACK_HEAP_RESERVED_WORDS,
        );
    }

    #[test]
    fn semantic_minor_sizes_first_old_heap_from_exclusive_free_occupancy() {
        let mut limits = MaxHeapSizeLimits {
            young: INITIAL_HEAP_SIZE,
            old: 0,
        };

        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Minor,
                young_before: 100,
                young_survivor_before: 2,
                old_before: 0,
                young_after: 0,

                min_heap_size: INITIAL_HEAP_SIZE,
                capacity: ProcessRegionCollectionCapacity::default(),
            },
        );

        assert_eq!(limits.young, INITIAL_HEAP_SIZE);
        assert_eq!(limits.old, next_heap_size(100, 1));
        assert_ne!(
            limits.old,
            next_heap_size(1_000, 1),
            "mailbox-only physical occupancy must not inflate semantic old capacity"
        );
    }

    #[test]
    fn minor_check_keeps_unused_interval_separate_from_the_stopped_stack() {
        // The original allocation need stays 200 when the stopped stack grows.
        // Hard max retains the original unused interval, while do_minor builds
        // from the actual stack. Neither phase subtracts a guessed old stack.
        let capacity = ProcessRegionCollectionCapacity::new(31, 207, 200);
        assert_eq!(capacity.reserved_young_words, 231);
        assert_eq!(
            minor_collection_max_heap_words(100, 100, 233, 0, 233, capacity),
            100 + 233 + 376,
        );
        let mut limits = MaxHeapSizeLimits { young: 233, old: 0 };
        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Minor,
                young_before: 100,
                young_survivor_before: 100,
                old_before: 0,
                young_after: 1,

                min_heap_size: 233,
                capacity,
            },
        );
        assert_eq!(
            limits.young, 233,
            "actual stack plus need fits the smaller destination"
        );
        assert_eq!(
            limits.old, 233,
            "dead mature words still require the original old block"
        );
    }

    #[test]
    fn minor_admission_can_exceed_the_full_charge_after_old_space_refusal() {
        // Original old free space is 33, below the mature prefix of 100.
        // Minor's unused-interval-plus-request block crosses the limit even
        // though the later Full charge fits. Full cannot erase that attempt.
        let before = dreamvm_term::RegionSetHeapWordObservation {
            young_words: 100,
            old_words: 200,
            young_survivor_words: 100,
        };
        assert!(minor_collection_exceeds_old_space(before, 233));
        let capacity = ProcessRegionCollectionCapacity::new(2, 1_002, 1_000);
        let minor = minor_collection_max_heap_words(100, 100, 1_598, 233, 233, capacity);
        let full =
            100 + 200 + 2 + full_collection_max_heap_extra_words(100, 200, 1_598, 233, 1, 233);
        assert_eq!(minor, 2_919);
        assert_eq!(full, 2_207);
        assert!(full < 2_500 && minor > 2_500);
    }

    #[test]
    fn semantic_full_and_hibernate_reset_old_and_follow_live_words() {
        let mut limits = MaxHeapSizeLimits {
            young: 2_586,
            old: 1_598,
        };

        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Full,
                young_before: 1_000,
                young_survivor_before: 1,
                old_before: 400,
                young_after: 1,

                min_heap_size: INITIAL_HEAP_SIZE,
                capacity: ProcessRegionCollectionCapacity::default(),
            },
        );
        assert_eq!(limits.young, INITIAL_HEAP_SIZE);
        assert_eq!(limits.old, 0);

        limits.old = 987;
        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Hibernate,
                young_before: 1,
                young_survivor_before: 400,
                old_before: 1,
                young_after: 400,

                min_heap_size: INITIAL_HEAP_SIZE,
                capacity: ProcessRegionCollectionCapacity::default(),
            },
        );
        assert_eq!(limits.young, 401);
        assert_eq!(limits.old, 0);
    }

    #[test]
    fn semantic_full_capacity_does_not_copy_physical_growth_headroom() {
        // The original on-heap mailbox law reaches this Full after two minors.
        // Its semantic replacement must retain the block that holds the
        // original 2200 words and stopped stack, without the physical
        // collector's doubled survivor headroom. Otherwise the next parked
        // Full kills 3000 queued words under the original 8192-word limit.
        let mut limits = MaxHeapSizeLimits {
            young: 987,
            old: 987,
        };
        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Full,
                young_before: 1_000,
                young_survivor_before: 1_000,
                old_before: 1_200,
                young_after: 2_200,

                min_heap_size: INITIAL_HEAP_SIZE,
                capacity: ProcessRegionCollectionCapacity::new(2, 2, 0),
            },
        );
        assert_eq!(limits.young, 2_586);
        assert_eq!(limits.old, 0);
        assert_eq!(
            adjust_after_fullsweep(987, 2_200, INITIAL_HEAP_SIZE),
            6_772,
            "physical growth does not select the semantic max-heap block",
        );
    }

    #[test]
    fn semantic_limit_reserves_the_allocation_that_triggered_collection() {
        let mut limits = MaxHeapSizeLimits {
            young: INITIAL_HEAP_SIZE,
            old: 0,
        };

        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Full,
                young_before: 100,
                young_survivor_before: 100,
                old_before: 0,
                young_after: 100,

                min_heap_size: INITIAL_HEAP_SIZE,
                capacity: ProcessRegionCollectionCapacity::new(0, 510, 510),
            },
        );

        assert_eq!(limits.young, grow_to_fit(INITIAL_HEAP_SIZE, 610));
        assert_eq!(limits.old, 0);
        assert!(limits.young >= 610);
    }

    #[test]
    fn semantic_full_separates_stopped_stack_from_triggering_allocation() {
        // Garbage can disappear before the request retries. Including that
        // request in the initial block would retain 376 instead of 233.
        // Conversely, surviving usage plus BOTH stack and request crosses 233
        // in the second case; taking their maximum would miss the growth.
        for (young_after, stack_and_guard, allocation, expected) in
            [(100, 2, 100, 233), (200, 4, 30, 376), (199, 4, 30, 233)]
        {
            let mut limits = MaxHeapSizeLimits { young: 233, old: 0 };
            size_max_heap_limits_after_region_collection(
                &mut limits,
                MaxHeapCollectionSizing {
                    kind: RegionSetCollectionKind::Full,
                    young_before: 200,
                    young_survivor_before: young_after,
                    old_before: 0,
                    young_after,

                    min_heap_size: INITIAL_HEAP_SIZE,
                    capacity: ProcessRegionCollectionCapacity::new(
                        stack_and_guard,
                        stack_and_guard + allocation,
                        allocation,
                    ),
                },
            );
            assert_eq!(limits.young, expected, "live={young_after}");
        }
    }
}
