//! Public value types: [`Allocations`], [`OriginEntry`],
//! [`TypeHistogram`], [`AllocationOrigin`], [`Carriers`],
//! [`CarrierEntry`], [`CarrierAllocation`].

use erly_symbols::{Atom, Pid, Port};

/// A parsed `instrument:allocations/0,1` result.
///
/// One [`OriginEntry`] per origin (NIF or driver atom, registered
/// process name, mfa, pid, or port, depending on the flags the
/// caller passed to `allocations/1`). With default options, only
/// atom origins appear.
#[derive(Debug, Clone, PartialEq)]
pub struct Allocations {
    pub(crate) histogram_start: u64,
    pub(crate) unscanned_size: u64,
    pub(crate) origins: Vec<OriginEntry>,
}

impl Allocations {
    /// Upper bound of histogram bucket 0, in bytes. Defaults to
    /// 128 in OTP for `allocations/0`. Bucket 0 covers sizes in
    /// `[0, histogram_start)`. Bucket `i` (for `i >= 1`) covers
    /// `[histogram_start * 2^(i-1), histogram_start * 2^i)`,
    /// except the last bucket has no upper bound (OTP clamps to
    /// `histogram_width - 1`).
    ///
    /// Worked example with histogram
    /// `{0, 40, 78, 2, 2, ...}` (default `histogram_start = 128`):
    /// bucket 1 covers `[128, 256)`, bucket 2 covers `[256, 512)`,
    /// bucket 3 covers `[512, 1024)`, and so on.
    pub fn histogram_start(&self) -> u64 {
        self.histogram_start
    }

    /// Bytes the BEAM allocator skipped to avoid harming system
    /// responsiveness during the scan. Zero when the scan was
    /// complete.
    pub fn unscanned_size(&self) -> u64 {
        self.unscanned_size
    }

    /// Per-origin histogram entries in source-map order.
    pub fn origins(&self) -> &[OriginEntry] {
        &self.origins
    }
}

/// One origin's per-block-type histograms.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginEntry {
    /// Origin (NIF / driver name, registered-process atom, mfa,
    /// pid, or port).
    pub origin: AllocationOrigin,
    /// Per-block-type histograms for this origin. Order follows the
    /// source map's pair order (OTP leaves map iteration order
    /// unspecified; callers that want lex order sort
    /// themselves).
    pub types: Vec<TypeHistogram>,
}

/// One block-type histogram.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeHistogram {
    /// Block-type atom (`heap`, `binary`, `message`, ...). Open
    /// set: new types appear in nearly every OTP minor release.
    /// Preserved as [`Atom`] rather than a closed enum.
    pub block_type: Atom,
    /// `histogram_width` non-negative bucket counts. Bucket 0
    /// holds blocks with size in `[0, histogram_start)`; bucket
    /// `i` (for `i >= 1`) holds blocks with size in
    /// `[histogram_start * 2^(i-1), histogram_start * 2^i)`,
    /// except the last bucket has no upper bound (OTP clamps to
    /// `histogram_width - 1`).
    pub buckets: Vec<u64>,
}

/// Origin of an allocation set. Default options to
/// `instrument:allocations/0,1` produce [`Named`] origins;
/// `flags => [per_process | per_port | per_mfa]` produce the other
/// variants. Registered processes are substituted for their
/// registered name atom upstream.
///
/// [`Named`]: AllocationOrigin::Named
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AllocationOrigin {
    /// NIF / driver atom, registered-process name, or `'system'`
    /// when the scanner could not attribute the blocks to
    /// anything more specific.
    Named(Atom),
    /// `{Module, Function, Arity}` from `flags => [per_mfa]`.
    Mfa {
        /// Module atom.
        module: Atom,
        /// Function atom.
        function: Atom,
        /// Arity.
        arity: u32,
    },
    /// From `flags => [per_process]`. Registered pids are substituted
    /// for their registered-name atom upstream; this variant only
    /// carries unregistered pids.
    Pid(Pid),
    /// From `flags => [per_port]`.
    Port(Port),
}

/// A parsed `instrument:carriers/0,1` result.
#[derive(Debug, Clone, PartialEq)]
pub struct Carriers {
    pub(crate) histogram_start: u64,
    pub(crate) carriers: Vec<CarrierEntry>,
}

impl Carriers {
    /// The `histogram_start` option value reported by OTP.
    /// Defaults to 512 in OTP for `carriers/0`. The native carrier
    /// scan classifies free blocks against twice this value; see
    /// [`CarrierEntry::free_blocks`].
    pub fn histogram_start(&self) -> u64 {
        self.histogram_start
    }

    /// Per-carrier summaries. The decoder preserves the source
    /// list's sequence. OTP documents no carrier order guarantee;
    /// callers that want a specific order sort themselves.
    pub fn carriers(&self) -> &[CarrierEntry] {
        &self.carriers
    }
}

/// One carrier's summary.
#[derive(Debug, Clone, PartialEq)]
pub struct CarrierEntry {
    /// Owning allocator atom (`eheap_alloc`, `binary_alloc`,
    /// ...). Open set, preserved as [`Atom`].
    pub allocator_type: Atom,
    /// Whether the carrier is in the migration pool.
    pub in_pool: bool,
    /// Total carrier size in bytes (including header).
    pub total_size: u64,
    /// Bytes skipped when the scan bailed out for
    /// responsiveness. Zero when fully scanned.
    pub unscanned_size: u64,
    /// Per-block-type aggregate `(count, total_bytes)` pairs.
    /// Empty when no blocks were attributed in this carrier.
    ///
    /// The list preserves OTP's emission order, which is reversed
    /// allocator-enum order (`ERTS_ALC_A_MAX` down to `ERTS_ALC_A_MIN`;
    /// the emitter builds the list by prepending with CONS). Callers
    /// wanting alphabetical or any other ordering must sort.
    pub allocations: Vec<CarrierAllocation>,
    /// Free-block histogram with one count per configured width slot
    /// (14 by default for `carriers/0`). The native carrier scan
    /// classifies each free block against twice
    /// [`Carriers::histogram_start`] and then shifts the slot one to
    /// the right, clamping to the last slot. With width >= 2, bucket
    /// 0 stays zero, bucket 1 covers block sizes below twice
    /// `histogram_start` (in bytes), and bucket `i` (for `i >= 2`)
    /// covers `[2^(i-1) * histogram_start, 2^i * histogram_start)`;
    /// the last bucket is the clamp target and has no upper bound.
    /// With width 1 every counted free block lands in bucket 0.
    ///
    /// This differs from the allocation histograms
    /// ([`TypeHistogram::buckets`]), which classify against
    /// `histogram_start` directly with no slot shift.
    pub free_blocks: Vec<u64>,
}

/// One per-block-type aggregate inside a carrier.
#[derive(Debug, Clone, PartialEq)]
pub struct CarrierAllocation {
    /// Block-type atom.
    pub block_type: Atom,
    /// Number of allocated blocks of this type in the carrier.
    pub count: u64,
    /// Aggregate size of those blocks in bytes (including
    /// per-block headers).
    pub total_bytes: u64,
}
