//! Public value types: [`Allocations`], [`OriginEntry`],
//! [`TypeHistogram`], [`AllocationOrigin`], [`Carriers`],
//! [`CarrierEntry`], [`CarrierAllocation`].

use rizer_symbols::{Atom, Pid, Port};

/// A parsed `instrument:allocations/0,1` result.
///
/// One [`OriginEntry`] per origin (NIF / driver atom, registered
/// process name, mfa, pid, or port -- depending on the flags the
/// caller passed to `allocations/1`). With default options on
/// OTP 28, only atom origins appear.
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
    /// except the last bucket has no upper bound -- OTP's
    /// `MIN(get_hist_slot(size / histogram_start), histogram_width - 1)`
    /// clamp folds the tail in.
    ///
    /// Worked example matching `instrument.erl`'s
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
    /// Per-block-type histograms for this origin. Order is the
    /// source map's iteration order (which is hash-bucket order
    /// in OTP, not lex; consumers that want lex order sort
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
    /// except the last bucket has no upper bound (OTP clamps
    /// `get_hist_slot(size / histogram_start)` to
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
    /// Upper bound of free-block histogram bucket 0, in bytes.
    /// Defaults to 512 in OTP for `carriers/0`.
    pub fn histogram_start(&self) -> u64 {
        self.histogram_start
    }

    /// Per-carrier summaries. Order is unspecified by OTP -- the
    /// BIF flattens results from per-scheduler workers in
    /// receive-order.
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
    /// `erl_alloc_util.c:8153-8175` builds the list by prepending with CONS).
    /// Consumers wanting alphabetical or any other ordering must sort.
    pub allocations: Vec<CarrierAllocation>,
    /// Free-block histogram rooted at [`Carriers::histogram_start`]
    /// (default 512). The carrier scan (`erl_alloc_util.c:8086-8089`)
    /// adds a `+1` offset after computing the slot index, so bucket 0
    /// is always zero (no free block produces slot 0). Bucket 1 covers
    /// `[0, histogram_start)`; bucket `i` (for `i >= 2`) covers
    /// `[histogram_start * 2^(i-2), histogram_start * 2^(i-1))`.
    /// The last bucket has no upper bound (OTP clamps to
    /// `histogram_width - 1`).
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
