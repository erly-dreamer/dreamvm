#![forbid(unsafe_code)]

//! Build-time `.rodata` heap and code snapshots (`PrevalidatedBootImage` & `VmIsolate::from_snapshot`).
//!
//! Captures a booted single-scheduler [`VmIsolate`] at the pre-I/O readiness barrier (`before_listen`),
//! compacting every resident BEAM actor into `SPACE_OLD` (`0` `HDR_MATCH_CTX` words), sealing the
//! shared [`dreamvm_core_word::FrozenAtomBase`], deduplicating off-heap binaries (`BootBinTable`), serializing
//! typed cold resources (`BootColdDescriptor`), and recording the reference and unique-integer
//! watermarks (`min_next_ref_id`, `min_next_unique`).
//!
//! Snapshots support both:
//! - Static `64 B`-aligned `.rodata` embedding (`AlignedWords`, `AlignedInsns`, `AlignedBytes`)
//!   emitted by `dreamvm build --snapshot` so resident actors start directly on
//!   [`dreamvm_core_heap::OldSpace::StaticBorrowed`] (`0` `OriginAlloc<Processes>` bytes until tenuring or Full GC), and
//! - Validated binary serialization (`to_bytes` / `from_bytes`) backed by [`dreamvm_core_heap::OldSpace::SharedSlice`]
//!   for multi-tenant [`VmIsolate`] isolates sharing `Arc<PrevalidatedBootImage>` in memory.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};

use dreamvm_core_actor::{
    ActorStatus, Hibernation, INLINE_X_REGS, MAX_X_REGS, MonitorEntry, OriginMonitor,
    RECV_MARKER_SLOTS, RecvMarkerSlot,
};
use dreamvm_core_code::snapshot_codec::{
    BootSlotEntry, CodeServerRestoreInput, decode_module_meta, encode_module_meta,
};
use dreamvm_core_code::{
    BifIC, CallFrame, CatchFrame, CodeModule, CodeServer, CodeSlice, ExportIC, ExportRedirect,
    ExtCallDesc, ExtCallInlineKind, Insn, LoadOrigin, NifStubEntry, Opcode,
};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::cluster::{ActorColdSnapshotMeta, RestoredActorInput, SnapshotActorError};
use dreamvm_core_heap::MaxHeapSize;
use dreamvm_core_heap::cold_resources::{
    BootColdDescriptor, ColdHandleId, ColdRef, ColdSnapshotError, SharedColdResourceTable,
};
use dreamvm_core_heap::ets_full::{DetachedRow, EtsBinVec, EtsColdVec, EtsWordVec};
use dreamvm_core_heap::literal_pool::LiteralWordsSource;
use dreamvm_core_heap::origin_alloc::{Code, Ets, OriginAlloc};
use dreamvm_core_heap::persistent_term::PersistentSnapshotEntry;
use dreamvm_core_heap::region::{OldSpace, TrackedBinBox, validate_no_match_ctx_in_old_slice};
use dreamvm_core_word::{
    AtomTable, FrozenAtomBase, FunIdentity, FunLambda, REF_ID_LIMIT, RawWord, advance_ref_id_past,
    current_ref_id_watermark,
};
#[cfg(feature = "ets")]
use dreamvm_ets::registry::{
    AccessMode, EtsFixationSnapshot, EtsTableSnapshot, TableType, WriteConcurrency,
};
use sha2::{Digest as _, Sha256};

use crate::core_vm::{VmIsolate, VmIsolateConfig};

/// Binary magic header (`12` bytes) for serialized [`PrevalidatedBootImage`] blobs.
pub const SNAPSHOT_MAGIC: &[u8; 12] = b"DREAMSNAP01\0";
/// Current binary format version for [`PrevalidatedBootImage`].
///
/// Version 15 distinguishes emulator-preloaded code from caller-supplied
/// origin markers. Rebuild boot images captured with an earlier version.
pub const SNAPSHOT_FORMAT_VERSION: u32 = 15;

/// `64`-byte cache-line-aligned static `.rodata` word array for `SPACE_LITERAL` and `SPACE_OLD`.
#[repr(C, align(64))]
pub struct AlignedWords<const N: usize>(pub [RawWord; N]);

/// `64`-byte cache-line-aligned static `.rodata` instruction array for [`CodeModule`] streams.
#[repr(C, align(64))]
pub struct AlignedInsns<const N: usize>(pub [Insn; N]);

/// `64`-byte cache-line-aligned static `.rodata` byte array for `BootBinTable` and metadata blobs.
#[repr(C, align(64))]
pub struct AlignedBytes<const N: usize>(pub [u8; N]);

/// Static `.rodata` descriptor for one pre-lowered [`CodeModule`] in a generated `boot_snapshot.rs`.
#[derive(Clone, Copy)]
pub struct StaticModuleSpec {
    /// Assigned `mod_id` in `CodeServer`.
    pub mod_id: u32,
    /// `64 B`-aligned `.rodata` bytecode instruction stream.
    pub insns: &'static [Insn],
    /// Side-table metadata encoded by `dreamvm_core_code::snapshot_codec::encode_module_meta`.
    pub meta_bytes: &'static [u8],
}

/// Static `.rodata` descriptor for one resident actor's compacted `SPACE_OLD` heap.
#[derive(Clone, Copy)]
pub struct StaticActorOldSpec {
    /// Index into the snapshot's resident actor table.
    pub actor_index: usize,
    /// `64 B`-aligned `.rodata` `SPACE_OLD` words (`0` `HDR_MATCH_CTX` words).
    pub old_words: &'static [RawWord],
}

/// Complete static `.rodata` specification emitted by `dreamvm build --snapshot`.
#[derive(Clone, Copy)]
pub struct StaticBootImageSpec {
    /// The [`SNAPSHOT_FORMAT_VERSION`] the module was generated for. A module
    /// generated for another version is rejected before its bytes are decoded;
    /// rebuild with `dreamvm build --snapshot` to regenerate it.
    pub format_version: u32,
    /// Validated envelope metadata bytes (everything except static insns, literal words, actor old words, and bin payloads).
    pub envelope_bytes: &'static [u8],
    /// `64 B`-aligned `.rodata` `LiteralPool` word slab.
    pub literal_words: &'static [RawWord],
    /// Pre-lowered `.rodata` module specs.
    pub modules: &'static [StaticModuleSpec],
    /// Resident actor `.rodata` `SPACE_OLD` slices.
    pub actor_old_slices: &'static [StaticActorOldSpec],
    /// Deduplicated `BootBinTable` `.rodata` byte slices (`> 64 B` `HDR_REFC_BIN` backings).
    pub boot_bins: &'static [&'static [u8]],
}

/// Errors reported by [`VmIsolate::capture_snapshot_before_listen`].
#[derive(Debug, thiserror::Error)]
pub enum SnapshotCaptureError {
    /// Snapshot capture requires a single-scheduler `SimCluster` VM (`schedulers == 1`, `multi_threaded == false`).
    #[error(
        "snapshot capture requires single-scheduler pre-listen mode (MultiSchedulerPool active)"
    )]
    MultiSchedulerActive,
    /// External OS sockets, ports, or file descriptors were already opened before `before_listen`.
    #[error(
        "external I/O handles are open at snapshot barrier (sockets={open_sockets}, ports={open_ports}, files={open_files}); capture must occur at before_listen"
    )]
    ExternalIoOpenBeforeSnapshot {
        /// Open sockets in `CoreSocketRegistry`.
        open_sockets: u64,
        /// Active ports in `CorePortHost`.
        open_ports: usize,
        /// Open files in `CoreFileRegistry`.
        open_files: u64,
    },
    /// A resident actor could not be compacted into `SPACE_OLD` (`HDR_MATCH_CTX`, non-BEAM home, or mid-trap).
    #[error("resident actor {pid:?} cannot be frozen into .rodata snapshot: {detail}")]
    ActorCompactionFailed {
        /// Failing actor PID word.
        pid: RawWord,
        /// Reason detail.
        detail: String,
    },
    /// A live `ColdEntry::Resource` has no registered [`BootColdDescriptor`] serializer.
    #[error(
        "unserializable live cold resource (slot={slot_idx}, gen={generation}, type={type_name}) retained by {owner}"
    )]
    UnsupportedLiveResource {
        /// Cold table slot index.
        slot_idx: u32,
        /// Cold table generation.
        generation: u32,
        /// Concrete Rust resource type name.
        type_name: String,
        /// Human-readable owning process PID (`<0.N.0>`) or global table (`persistent_term` / `ets`).
        owner: String,
    },
    /// A cold handle word referenced a retired or missing slot.
    #[error("dangling cold handle (slot={slot_idx}, gen={generation}) referenced by {owner}")]
    MissingColdHandle {
        /// Cold table slot index.
        slot_idx: u32,
        /// Cold table generation.
        generation: u32,
        /// Human-readable owner label.
        owner: String,
    },
}

/// Largest payload [`PrevalidatedBootImage::to_bytes`] writes.
///
/// Collection counts and byte lengths are written as `u32` prefixes. Every
/// element takes at least one payload byte, so a payload within this bound
/// proves that no prefix was narrowed.
pub const MAX_SNAPSHOT_PAYLOAD_BYTES: u64 = u32::MAX as u64;

/// Errors reported when serializing a [`PrevalidatedBootImage`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotEncodeError {
    /// The encoded payload is larger than the format's `u32` length prefixes allow.
    #[error(
        "boot snapshot payload of {bytes} bytes exceeds the {MAX_SNAPSHOT_PAYLOAD_BYTES}-byte limit"
    )]
    PayloadTooLarge {
        /// Encoded payload size.
        bytes: u64,
    },
}

fn check_payload_extent(bytes: u64) -> Result<(), SnapshotEncodeError> {
    if bytes > MAX_SNAPSHOT_PAYLOAD_BYTES {
        return Err(SnapshotEncodeError::PayloadTooLarge { bytes });
    }
    Ok(())
}

/// A payload under construction that never grows past
/// [`MAX_SNAPSHOT_PAYLOAD_BYTES`]. Once a write would cross the bound it and
/// every later write are dropped and the size they asked for is kept, so an
/// oversized image reports [`SnapshotEncodeError::PayloadTooLarge`] without
/// first being built in memory.
#[derive(Clone, Default)]
struct SnapWriter {
    buf: Vec<u8>,
    /// Leading bytes of `buf` reserved for a header the caller fills in
    /// afterwards; they do not count against the payload bound.
    header_len: usize,
    refused: Option<u64>,
}

impl std::ops::Deref for SnapWriter {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.buf
    }
}

impl std::ops::DerefMut for SnapWriter {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.buf
    }
}

impl SnapWriter {
    /// A writer whose first `header_len` bytes are zeroed space reserved for
    /// a header, so the finished buffer needs no second copy.
    fn with_header(header_len: usize) -> Self {
        Self {
            buf: vec![0; header_len],
            header_len,
            refused: None,
        }
    }

    /// Whether `extra` more bytes fit; records the refusal when they do not.
    fn fits(&mut self, extra: u64) -> bool {
        if self.refused.is_some() {
            return false;
        }
        let total = ((self.buf.len() - self.header_len) as u64).saturating_add(extra);
        if check_payload_extent(total).is_err() {
            self.refused = Some(total);
            return false;
        }
        true
    }

    fn push(&mut self, byte: u8) {
        self.extend_from_slice(&[byte]);
    }

    fn extend_from_slice(&mut self, bytes: &[u8]) {
        if self.fits(bytes.len() as u64) {
            self.buf.extend_from_slice(bytes);
        }
    }

    /// The payload, or the size that was refused.
    fn finish(self) -> Result<Vec<u8>, SnapshotEncodeError> {
        match self.refused {
            Some(bytes) => Err(SnapshotEncodeError::PayloadTooLarge { bytes }),
            None => Ok(self.buf),
        }
    }
}

/// Errors reported when decoding or validating a [`PrevalidatedBootImage`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotDecodeError {
    /// Input bytes did not start with [`SNAPSHOT_MAGIC`].
    #[error("invalid boot snapshot magic header")]
    BadMagic,
    /// Snapshot version does not match [`SNAPSHOT_FORMAT_VERSION`].
    #[error("unsupported boot snapshot version {found} (expected {expected})")]
    UnsupportedVersion {
        /// Version found in header.
        found: u32,
        /// Supported version.
        expected: u32,
    },
    /// SHA-256 payload digest did not match header digest.
    #[error("boot snapshot SHA-256 integrity digest mismatch")]
    DigestMismatch,
    /// Truncated or malformed binary payload.
    #[error("corrupted boot snapshot payload: {0}")]
    CorruptPayload(String),
    /// A resident actor's `SPACE_OLD` slice contained a forbidden `HDR_MATCH_CTX` header or bad layout.
    #[error(
        "invalid or mutable HDR_MATCH_CTX object in actor #{actor_index} SPACE_OLD at word {word_idx}"
    )]
    InvalidOldSpaceSlice {
        /// Actor index in snapshot.
        actor_index: usize,
        /// Offending word offset.
        word_idx: usize,
    },
    /// A resident actor saved more extended X registers than a process can address.
    #[error("actor #{actor_index} saves {words} extended X registers; at most {max} fit")]
    XRegisterWindowTooWide {
        /// Actor index in snapshot.
        actor_index: usize,
        /// Saved extended register count.
        words: usize,
        /// The most extended registers a process can hold.
        max: usize,
    },
    /// Rehydrating a cold descriptor or ETS table failed.
    #[error("failed to rehydrate boot snapshot subsystem: {0}")]
    RehydrateFailed(String),
}

#[derive(Clone)]
enum WordsBacking {
    Static(&'static [RawWord]),
    Shared(Arc<[RawWord]>),
}

impl WordsBacking {
    fn as_slice(&self) -> &[RawWord] {
        match self {
            Self::Static(s) => s,
            Self::Shared(s) => s.as_ref(),
        }
    }

    fn to_old_space(&self) -> OldSpace {
        match self {
            Self::Static(s) => OldSpace::from_static(s),
            Self::Shared(s) => OldSpace::from_shared(Arc::clone(s)),
        }
    }

    fn to_literal_source(&self) -> LiteralWordsSource {
        match self {
            Self::Static(s) => LiteralWordsSource::Static(s),
            Self::Shared(s) => LiteralWordsSource::Shared(Arc::clone(s)),
        }
    }
}

#[derive(Clone)]
enum InsnsBacking {
    Static(&'static [Insn]),
    Shared(CodeSlice<Insn>),
}

impl InsnsBacking {
    fn as_slice(&self) -> &[Insn] {
        match self {
            Self::Static(s) => s,
            Self::Shared(s) => s.as_slice(),
        }
    }

    fn to_code_slice(&self) -> CodeSlice<Insn> {
        match self {
            Self::Static(s) => CodeSlice::Static(s),
            Self::Shared(s) => s.clone(),
        }
    }
}

#[derive(Clone)]
enum BytesBacking {
    Static(&'static [u8]),
    Shared(Arc<[u8]>),
}

impl BytesBacking {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::Shared(s) => s.as_ref(),
        }
    }

    fn to_tracked_bin_box(&self) -> Arc<TrackedBinBox> {
        match self {
            Self::Static(s) => Arc::new(TrackedBinBox::from_static(s)),
            Self::Shared(s) => Arc::new(TrackedBinBox::from_shared_slice(Arc::clone(s))),
        }
    }
}

#[derive(Clone)]
struct ModuleBootRecord {
    mod_id: u32,
    insns: InsnsBacking,
    meta_bytes: Vec<u8>,
}

#[derive(Clone)]
struct DetachedRowRecord {
    words: Vec<RawWord>,
    bin_indices: Vec<u32>,
    cold_ids: Vec<ColdHandleId>,
    root: RawWord,
}

#[derive(Clone, Default)]
struct EtsFixationRecord {
    processes: Vec<(RawWord, u32)>,
    first_fix_unix_micros: Option<u64>,
    first_fix_monotonic_nanos: Option<i64>,
}

#[derive(Clone)]
struct EtsTableRecord {
    id_num: u64,
    tid_ref_id: u64,
    table_type_code: u8,
    named_table: bool,
    name_atom: u32,
    owner_pid: RawWord,
    access_code: u8,
    initial_private: bool,
    keypos_1based: usize,
    read_concurrency: bool,
    write_concurrency_code: (u8, u32),
    compressed: bool,
    decentralized_counters: bool,
    heir: Option<(RawWord, Option<DetachedRowRecord>)>,
    fixation: EtsFixationRecord,
    rows: Vec<DetachedRowRecord>,
}

#[derive(Clone)]
struct ActorBootRecord {
    sched_id: u16,
    slot_idx: u32,
    generation: u16,
    initial_call: Option<(u32, u32, u8)>,
    pid: RawWord,
    status: ActorStatus,
    trap_exit: bool,
    gates: u32,
    pc: u32,
    reds: u32,
    total_reds: u64,
    timer_remaining_ms: Option<u64>,
    reply_alias_token: u64,
    msg_head: u32,
    save_cursor: u32,
    x: [RawWord; 6],
    y_top: u32,
    x_live: u16,
    x_ext: Vec<RawWord>,
    old_words: WordsBacking,
    bin_slots: Vec<Option<u32>>,
    cold_handles: Vec<ColdHandleId>,
    group_leader: RawWord,
    process_dict: Vec<(RawWord, RawWord)>,
    mailbox_entries: Vec<RawWord>,
    mailbox_markers: [RecvMarkerSlot; RECV_MARKER_SLOTS],
    mailbox_unread_count: u32,
    mailbox_prio_count: u32,
    monitors: Vec<MonitorEntry>,
    links: Vec<RawWord>,
    active_mod_id: u32,
    call_frames: Vec<CallFrame>,
    catch_frames: Vec<CatchFrame>,
    saved_words: Vec<RawWord>,
    cold_meta: Option<ActorColdSnapshotMeta>,
}

type CachedImmutableCold = (Arc<dyn core::any::Any + Send + Sync>, usize, &'static str);

struct CachedBootTemplate {
    frozen_atoms: Arc<FrozenAtomBase>,
    modules_by_id: Vec<Option<Arc<CodeModule>>>,
    static_bins: Vec<Option<Arc<TrackedBinBox>>>,
    cached_immutable_cold: Vec<Option<CachedImmutableCold>>,
}

/// Validated pre-warmed VM snapshot supporting sub-millisecond `.rodata` cold boot and zero-copy
/// multi-tenant sandboxed isolate instantiation.
pub struct PrevalidatedBootImage {
    atoms: Vec<String>,
    min_next_ref_id: u64,
    min_next_unique: u64,
    min_elapsed_monotonic_ns: u64,
    kernel_io_ready: bool,
    pub(crate) unicode_stdio: bool,
    epoch: u64,
    max_mod_id: usize,
    modules: Vec<ModuleBootRecord>,
    module_atoms_by_id: Vec<u32>,
    slots: Vec<BootSlotEntry>,
    active_export_stubs: HashSet<(u32, u32, u8)>,
    fun_entries: Vec<((u32, [u8; 16]), u32)>,
    fun_identities: Vec<(u32, FunIdentity)>,
    retired_lambdas: Vec<(u32, Arc<dreamvm_core_code::RetiredLambdas>)>,
    literal_words: WordsBacking,
    literal_blocks: Vec<(usize, usize, Vec<ColdHandleId>)>,
    persistent_terms: Vec<PersistentSnapshotEntry>,
    app_env: Vec<(u64, DetachedRowRecord, DetachedRowRecord)>,
    started_apps: Vec<u32>,
    code_server_started: bool,
    boot_started: bool,
    export_redirect: Option<ExportRedirect>,
    boot_init: Option<RawWord>,
    literal_area_collector: Option<RawWord>,
    system_logger: u64,
    init_args: Vec<(String, Vec<Vec<String>>)>,
    plain_args: Vec<String>,
    cold_descriptors: Vec<(ColdHandleId, BootColdDescriptor)>,
    boot_bins: Vec<BytesBacking>,
    ets_next_id: u64,
    ets_tables: Vec<EtsTableRecord>,
    registered_names: Vec<(u32, RawWord)>,
    actors: Vec<ActorBootRecord>,
    template_cache: OnceLock<Result<CachedBootTemplate, String>>,
}

impl core::fmt::Debug for PrevalidatedBootImage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PrevalidatedBootImage")
            .field("frozen_atom_count", &self.atoms.len())
            .field("module_count", &self.modules.len())
            .field("actor_count", &self.actors.len())
            .field("ets_table_count", &self.ets_tables.len())
            .field("boot_bin_count", &self.boot_bins.len())
            .field("min_next_ref_id", &self.min_next_ref_id)
            .field("min_next_unique", &self.min_next_unique)
            .field("min_elapsed_monotonic_ns", &self.min_elapsed_monotonic_ns)
            .finish()
    }
}

struct BinInterner {
    by_bytes: HashMap<Vec<u8>, u32>,
    bins: Vec<BytesBacking>,
}

impl BinInterner {
    fn new() -> Self {
        Self {
            by_bytes: HashMap::new(),
            bins: Vec::new(),
        }
    }

    fn intern(&mut self, bytes: &[u8]) -> u32 {
        if let Some(&idx) = self.by_bytes.get(bytes) {
            return idx;
        }
        let idx = self.bins.len() as u32;
        self.by_bytes.insert(bytes.to_vec(), idx);
        self.bins.push(BytesBacking::Shared(Arc::from(bytes)));
        idx
    }

    fn record_detached_row(
        &mut self,
        row: &DetachedRow,
        cold_owners: &mut HashMap<ColdHandleId, String>,
        owner_label: &str,
    ) -> DetachedRowRecord {
        let bin_indices = row
            .shared_bins
            .iter()
            .map(|b| self.intern(&b[..]))
            .collect();
        let cold_ids: Vec<ColdHandleId> = row
            .cold_refs
            .iter()
            .map(|c| {
                let id = c.id();
                cold_owners
                    .entry(id)
                    .or_insert_with(|| owner_label.to_owned());
                id
            })
            .collect();
        DetachedRowRecord {
            words: row.words.to_vec(),
            bin_indices,
            cold_ids,
            root: row.root,
        }
    }
}

fn format_pid_label(pid: RawWord) -> String {
    if let Some((sched, generation, slot_idx)) = pid.as_pid() {
        format!("<0.{}.{}> (sched={sched})", slot_idx, generation)
    } else {
        format!("pid({:#x})", pid.0)
    }
}

impl PrevalidatedBootImage {
    /// Number of frozen boot atoms (`0..N_frozen`) sealed into this snapshot.
    #[must_use]
    pub fn frozen_atom_count(&self) -> usize {
        self.atoms.len()
    }

    /// Number of pre-lowered BEAM modules stored in this snapshot.
    #[must_use]
    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    /// Number of compacted resident actors stored in this snapshot.
    #[must_use]
    pub fn actor_count(&self) -> usize {
        self.actors.len()
    }

    /// Number of resident ETS tables stored in this snapshot.
    #[must_use]
    pub fn ets_table_count(&self) -> usize {
        self.ets_tables.len()
    }

    /// Number of deduplicated off-heap boot binary payloads stored in this snapshot.
    #[must_use]
    pub fn boot_bin_count(&self) -> usize {
        self.boot_bins.len()
    }

    /// Monotonic reference watermark recorded at snapshot capture (`alloc_ref_id()` advances past this on restore).
    #[must_use]
    pub const fn min_next_ref_id(&self) -> u64 {
        self.min_next_ref_id
    }

    /// Returns `true` when every resident actor's `SPACE_OLD` slice and `LiteralPool` are backed by `'static` `.rodata`.
    #[must_use]
    pub fn is_static_rodata(&self) -> bool {
        matches!(self.literal_words, WordsBacking::Static(_))
            && self
                .actors
                .iter()
                .all(|a| matches!(a.old_words, WordsBacking::Static(_)))
    }

    /// Returns the shared [`FrozenAtomBase`] (`0..N_frozen`), initializing it on first access.
    ///
    /// # Errors
    /// Returns [`SnapshotDecodeError`] if cached template initialization fails.
    pub fn frozen_atom_base(&self) -> Result<Arc<FrozenAtomBase>, SnapshotDecodeError> {
        let tpl = self.ensure_template()?;
        Ok(Arc::clone(&tpl.frozen_atoms))
    }

    fn ensure_template(&self) -> Result<&CachedBootTemplate, SnapshotDecodeError> {
        let res = self.template_cache.get_or_init(|| {
            let _ = crate::core_vm::retain_core_bif_registrations();
            let lit_snap = match &self.literal_words {
                WordsBacking::Static(s) => {
                    dreamvm_core_heap::literal_pool::LiteralSnapshot::from_static_words(s)
                }
                WordsBacking::Shared(s) => {
                    dreamvm_core_heap::literal_pool::LiteralSnapshot::from_shared_words(Arc::clone(
                        s,
                    ))
                }
            };
            if self.max_mod_id > self.modules.len().saturating_add(1024) {
                return Err(format!(
                    "max_mod_id ({}) exceeds module_count + 1024 ({})",
                    self.max_mod_id,
                    self.modules.len().saturating_add(1024)
                ));
            }
            let mut modules_by_id: Vec<Option<Arc<CodeModule>>> = vec![None; self.max_mod_id];
            let workers = std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(8);
            let frozen_atoms = if workers > 1 && self.modules.len() >= 16 {
                let cursor = core::sync::atomic::AtomicUsize::new(0);
                let mods_ref = self.modules.as_slice();
                let lit_ref = &lit_snap;
                let atoms_slice = self.atoms.as_slice();
                let (frozen_res, batches) = std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(workers - 1);
                    for _ in 1..workers {
                        let cursor_ref = &cursor;
                        handles.push(scope.spawn(
                            move || -> Result<Vec<(u32, Arc<CodeModule>)>, String> {
                                let mut local = Vec::with_capacity(mods_ref.len() / workers + 2);
                                loop {
                                    let idx = cursor_ref
                                        .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                                    let Some(rec) = mods_ref.get(idx) else {
                                        break;
                                    };
                                    let code_mod = decode_module_meta(
                                        rec.insns.to_code_slice(),
                                        &rec.meta_bytes,
                                        lit_ref.clone(),
                                    )
                                    .map_err(|e| {
                                        format!("decode_module_meta(mod_id={}): {e}", rec.mod_id)
                                    })?;
                                    local.push((rec.mod_id, Arc::new(code_mod)));
                                }
                                Ok(local)
                            },
                        ));
                    }
                    // Build FrozenAtomBase on the caller thread while workers decode module metadata.
                    let frozen_res = FrozenAtomBase::from_ordered_atoms(atoms_slice)
                        .map(Arc::new)
                        .map_err(|e| format!("FrozenAtomBase: {e}"));
                    let main_batch = (|| -> Result<Vec<(u32, Arc<CodeModule>)>, String> {
                        let mut main_batch = Vec::with_capacity(mods_ref.len() / workers + 2);
                        loop {
                            let idx = cursor.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            let Some(rec) = mods_ref.get(idx) else {
                                break;
                            };
                            let code_mod = decode_module_meta(
                                rec.insns.to_code_slice(),
                                &rec.meta_bytes,
                                lit_ref.clone(),
                            )
                            .map_err(|e| {
                                format!("decode_module_meta(mod_id={}): {e}", rec.mod_id)
                            })?;
                            main_batch.push((rec.mod_id, Arc::new(code_mod)));
                        }
                        Ok(main_batch)
                    })();
                    let batches_res = match main_batch {
                        Err(e) => Err(e),
                        Ok(main) => {
                            let mut all = Vec::with_capacity(workers);
                            all.push(main);
                            let mut err_opt = None;
                            for h in handles {
                                match h.join() {
                                    Ok(Ok(batch)) => all.push(batch),
                                    Ok(Err(e)) if err_opt.is_none() => err_opt = Some(e),
                                    Ok(Err(_)) => {}
                                    Err(_) if err_opt.is_none() => {
                                        err_opt = Some(
                                            "snapshot template decoder worker panicked".to_owned(),
                                        );
                                    }
                                    Err(_) => {}
                                }
                            }
                            match err_opt {
                                Some(e) => Err(e),
                                None => Ok(all),
                            }
                        }
                    };
                    (frozen_res, batches_res)
                });
                for (mod_id, code_mod) in batches?.into_iter().flatten() {
                    modules_by_id[mod_id as usize] = Some(code_mod);
                }
                frozen_res?
            } else {
                let frozen_atoms = Arc::new(
                    FrozenAtomBase::from_ordered_atoms(&self.atoms)
                        .map_err(|e| format!("FrozenAtomBase: {e}"))?,
                );
                for rec in &self.modules {
                    let code_mod = decode_module_meta(
                        rec.insns.to_code_slice(),
                        &rec.meta_bytes,
                        lit_snap.clone(),
                    )
                    .map_err(|e| format!("decode_module_meta(mod_id={}): {e}", rec.mod_id))?;
                    modules_by_id[rec.mod_id as usize] = Some(Arc::new(code_mod));
                }
                frozen_atoms
            };
            reconcile_nif_stubs(&mut modules_by_id, &frozen_atoms);
            let static_bins: Vec<Option<Arc<TrackedBinBox>>> = self
                .boot_bins
                .iter()
                .map(|b| match b {
                    BytesBacking::Static(s) => Some(Arc::new(TrackedBinBox::from_static(s))),
                    BytesBacking::Shared(_) => None,
                })
                .collect();
            let cached_immutable_cold: Vec<Option<CachedImmutableCold>> = self
                .cold_descriptors
                .iter()
                .map(|(_, desc)| {
                    SharedColdResourceTable::precompile_immutable_boot_descriptor(desc)
                })
                .collect();
            Ok(CachedBootTemplate {
                frozen_atoms,
                modules_by_id,
                static_bins,
                cached_immutable_cold,
            })
        });
        res.as_ref()
            .map_err(|e| SnapshotDecodeError::CorruptPayload(e.clone()))
    }

    /// Constructs a zero-copy `.rodata`-backed [`PrevalidatedBootImage`] from a generated [`StaticBootImageSpec`].
    ///
    /// # Errors
    /// Returns [`SnapshotDecodeError`] if envelope metadata or any `.rodata` `SPACE_OLD` slice fails validation.
    pub fn from_static_rodata(spec: StaticBootImageSpec) -> Result<Self, SnapshotDecodeError> {
        if spec.format_version != SNAPSHOT_FORMAT_VERSION {
            return Err(SnapshotDecodeError::UnsupportedVersion {
                found: spec.format_version,
                expected: SNAPSHOT_FORMAT_VERSION,
            });
        }
        let mut image = Self::decode_envelope_only(spec.envelope_bytes)?;
        image.literal_words = WordsBacking::Static(spec.literal_words);
        let mut mod_map: HashMap<u32, &'static [Insn]> = HashMap::with_capacity(spec.modules.len());
        for m in spec.modules {
            if mod_map.insert(m.mod_id, m.insns).is_some() {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "duplicate static insns for mod_id={}",
                    m.mod_id
                )));
            }
        }
        for rec in &mut image.modules {
            let Some(&insns) = mod_map.get(&rec.mod_id) else {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "missing static insns for mod_id={}",
                    rec.mod_id
                )));
            };
            rec.insns = InsnsBacking::Static(insns);
        }
        let mut old_map: HashMap<usize, &'static [RawWord]> =
            HashMap::with_capacity(spec.actor_old_slices.len());
        for a in spec.actor_old_slices {
            if let Err(word_idx) = validate_no_match_ctx_in_old_slice(a.old_words) {
                return Err(SnapshotDecodeError::InvalidOldSpaceSlice {
                    actor_index: a.actor_index,
                    word_idx,
                });
            }
            if old_map.insert(a.actor_index, a.old_words).is_some() {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "duplicate static old_words for actor #{}",
                    a.actor_index
                )));
            }
        }
        for (idx, actor) in image.actors.iter_mut().enumerate() {
            let Some(&old_words) = old_map.get(&idx) else {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "missing static old_words for actor #{idx}"
                )));
            };
            actor.old_words = WordsBacking::Static(old_words);
        }
        image.boot_bins = spec
            .boot_bins
            .iter()
            .map(|&b| BytesBacking::Static(b))
            .collect();
        let _ = image.ensure_template()?;
        Ok(image)
    }

    /// Serializes this [`PrevalidatedBootImage`] into a self-contained binary image with SHA-256 integrity verification.
    ///
    /// # Panics
    ///
    /// Panics when the payload exceeds [`MAX_SNAPSHOT_PAYLOAD_BYTES`]; use
    /// [`Self::try_to_bytes`] to receive that as an error.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.try_to_bytes()
            .unwrap_or_else(|error| panic!("cannot serialize boot snapshot: {error}"))
    }

    /// [`Self::to_bytes`] that reports a payload too large for the format.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotEncodeError::PayloadTooLarge`] when the encoded payload
    /// exceeds [`MAX_SNAPSHOT_PAYLOAD_BYTES`], so no length prefix was narrowed.
    pub fn try_to_bytes(&self) -> Result<Vec<u8>, SnapshotEncodeError> {
        const HEADER_LEN: usize = 12 + 4 + 32;
        let mut payload = SnapWriter::with_header(HEADER_LEN);
        payload.buf.reserve(64 * 1024);
        self.encode_envelope_into(&mut payload);
        write_words(&mut payload, self.literal_words.as_slice());
        write_u32(&mut payload, self.modules.len() as u32);
        for m in &self.modules {
            write_u32(&mut payload, m.mod_id);
            write_insns(&mut payload, m.insns.as_slice());
        }
        write_u32(&mut payload, self.actors.len() as u32);
        for a in &self.actors {
            write_words(&mut payload, a.old_words.as_slice());
        }
        write_u32(&mut payload, self.boot_bins.len() as u32);
        for b in &self.boot_bins {
            write_bytes(&mut payload, b.as_slice());
        }

        let mut out = payload.finish()?;
        let digest = Sha256::digest(&out[HEADER_LEN..]);
        out[..12].copy_from_slice(SNAPSHOT_MAGIC);
        out[12..16].copy_from_slice(&SNAPSHOT_FORMAT_VERSION.to_le_bytes());
        out[16..HEADER_LEN].copy_from_slice(&digest);
        Ok(out)
    }

    /// Validates and decodes a binary [`PrevalidatedBootImage`] produced by [`Self::to_bytes`].
    /// The reference watermark must be positive and leave at least half of
    /// the reference ID space above it.
    ///
    /// # Errors
    /// Returns [`SnapshotDecodeError`] on bad magic, version or SHA-256 mismatch, or invalid
    /// payload data, including reference watermarks, module generations, and `SPACE_OLD` words.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SnapshotDecodeError> {
        if bytes.len() < 48 || &bytes[..12] != SNAPSHOT_MAGIC {
            return Err(SnapshotDecodeError::BadMagic);
        }
        let version = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        if version != SNAPSHOT_FORMAT_VERSION {
            return Err(SnapshotDecodeError::UnsupportedVersion {
                found: version,
                expected: SNAPSHOT_FORMAT_VERSION,
            });
        }
        let expected_digest = &bytes[16..48];
        let payload = &bytes[48..];
        let actual_digest = Sha256::digest(payload);
        if actual_digest.as_slice() != expected_digest {
            return Err(SnapshotDecodeError::DigestMismatch);
        }

        let mut cur = SnapReader::new(payload);
        let mut image = Self::decode_envelope_from_reader(&mut cur)?;
        let lit_words = cur.read_words()?;
        image.literal_words = WordsBacking::Shared(Arc::from(lit_words));

        let mod_count = cur.read_u32()? as usize;
        if mod_count != image.modules.len() {
            return Err(SnapshotDecodeError::CorruptPayload(
                "module count mismatch".to_owned(),
            ));
        }
        for rec in &mut image.modules {
            let id = cur.read_u32()?;
            if id != rec.mod_id {
                return Err(SnapshotDecodeError::CorruptPayload(
                    "module id order mismatch".to_owned(),
                ));
            }
            rec.insns = InsnsBacking::Shared(cur.read_code_slice_insns()?);
        }

        let actor_count = cur.read_u32()? as usize;
        if actor_count != image.actors.len() {
            return Err(SnapshotDecodeError::CorruptPayload(
                "actor count mismatch".to_owned(),
            ));
        }
        for (idx, actor) in image.actors.iter_mut().enumerate() {
            let words = cur.read_words()?;
            if let Err(word_idx) = validate_no_match_ctx_in_old_slice(&words) {
                return Err(SnapshotDecodeError::InvalidOldSpaceSlice {
                    actor_index: idx,
                    word_idx,
                });
            }
            actor.old_words = WordsBacking::Shared(Arc::from(words));
        }

        let bin_count = cur.read_len(4)?;
        let mut bins = Vec::with_capacity(bin_count);
        for _ in 0..bin_count {
            let b = cur.read_bytes()?;
            bins.push(BytesBacking::Shared(Arc::from(b)));
        }
        image.boot_bins = bins;
        reject_trailing_bytes(&cur, "binary pool")?;
        let _ = image.ensure_template()?;
        Ok(image)
    }

    /// Emits a self-contained safe-Rust module defining `64 B`-aligned `.rodata` arrays and
    /// `pub static BOOT_SNAPSHOT: std::sync::LazyLock<PrevalidatedBootImage>` for `dreamvm build --snapshot`.
    ///
    /// # Panics
    ///
    /// Panics when the envelope exceeds [`MAX_SNAPSHOT_PAYLOAD_BYTES`]; use
    /// [`Self::try_emit_rust_rodata_module`] to receive that as an error.
    #[must_use]
    pub fn emit_rust_rodata_module(&self, crate_prefix: &str) -> String {
        self.try_emit_rust_rodata_module(crate_prefix)
            .unwrap_or_else(|error| panic!("cannot emit boot snapshot module: {error}"))
    }

    /// [`Self::emit_rust_rodata_module`] that reports an envelope too large for the format.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotEncodeError::PayloadTooLarge`] when the envelope
    /// exceeds [`MAX_SNAPSHOT_PAYLOAD_BYTES`], so no length prefix was narrowed.
    pub fn try_emit_rust_rodata_module(
        &self,
        crate_prefix: &str,
    ) -> Result<String, SnapshotEncodeError> {
        use std::fmt::Write as _;

        let mut env_writer = SnapWriter::default();
        self.encode_envelope_into(&mut env_writer);
        let env_bytes = env_writer.finish()?;

        let mut out = String::with_capacity(128 * 1024);
        let _ = writeln!(
            out,
            "// @generated by `dreamvm build --snapshot` — DO NOT EDIT."
        );
        let _ = writeln!(out, "#![forbid(unsafe_code)]");
        let _ = writeln!(out, "#![allow(clippy::all, missing_docs)]");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "use {crate_prefix}::{{AlignedBytes, AlignedInsns, AlignedWords, Insn, PrevalidatedBootImage, RawWord, StaticActorOldSpec, StaticBootImageSpec, StaticModuleSpec}};"
        );
        let _ = writeln!(out);

        write_rust_aligned_bytes(&mut out, "ENVELOPE_BYTES", &env_bytes);
        write_rust_aligned_words(&mut out, "LITERAL_WORDS", self.literal_words.as_slice());

        for (i, m) in self.modules.iter().enumerate() {
            write_rust_aligned_insns(&mut out, &format!("MOD_INSNS_{i}"), m.insns.as_slice());
            write_rust_aligned_bytes(&mut out, &format!("MOD_META_{i}"), &m.meta_bytes);
        }
        let _ = writeln!(
            out,
            "static STATIC_MODULES: [StaticModuleSpec; {}] = [",
            self.modules.len()
        );
        for (i, m) in self.modules.iter().enumerate() {
            let _ = writeln!(
                out,
                "    StaticModuleSpec {{ mod_id: {}, insns: &MOD_INSNS_{i}.0, meta_bytes: &MOD_META_{i}.0 }},",
                m.mod_id
            );
        }
        let _ = writeln!(out, "];\n");

        for (i, a) in self.actors.iter().enumerate() {
            write_rust_aligned_words(&mut out, &format!("ACTOR_OLD_{i}"), a.old_words.as_slice());
        }
        let _ = writeln!(
            out,
            "static STATIC_ACTORS: [StaticActorOldSpec; {}] = [",
            self.actors.len()
        );
        for i in 0..self.actors.len() {
            let _ = writeln!(
                out,
                "    StaticActorOldSpec {{ actor_index: {i}, old_words: &ACTOR_OLD_{i}.0 }},"
            );
        }
        let _ = writeln!(out, "];\n");

        for (i, b) in self.boot_bins.iter().enumerate() {
            write_rust_aligned_bytes(&mut out, &format!("BOOT_BIN_{i}"), b.as_slice());
        }
        let _ = writeln!(
            out,
            "static STATIC_BINS: [&[u8]; {}] = [",
            self.boot_bins.len()
        );
        for i in 0..self.boot_bins.len() {
            let _ = writeln!(out, "    &BOOT_BIN_{i}.0,");
        }
        let _ = writeln!(out, "];\n");

        let _ = writeln!(
            out,
            "pub static BOOT_SNAPSHOT: std::sync::LazyLock<PrevalidatedBootImage> = std::sync::LazyLock::new(|| {{"
        );
        let _ = writeln!(
            out,
            "    PrevalidatedBootImage::from_static_rodata(StaticBootImageSpec {{"
        );
        let _ = writeln!(out, "        format_version: {SNAPSHOT_FORMAT_VERSION},");
        let _ = writeln!(out, "        envelope_bytes: &ENVELOPE_BYTES.0,");
        let _ = writeln!(out, "        literal_words: &LITERAL_WORDS.0,");
        let _ = writeln!(out, "        modules: &STATIC_MODULES,");
        let _ = writeln!(out, "        actor_old_slices: &STATIC_ACTORS,");
        let _ = writeln!(out, "        boot_bins: &STATIC_BINS,");
        let _ = writeln!(
            out,
            "    }}).expect(\"valid compile-time PrevalidatedBootImage\")"
        );
        let _ = writeln!(out, "}});");
        Ok(out)
    }

    fn decode_envelope_only(bytes: &[u8]) -> Result<Self, SnapshotDecodeError> {
        let mut cur = SnapReader::new(bytes);
        let image = Self::decode_envelope_from_reader(&mut cur)?;
        reject_trailing_bytes(&cur, "envelope")?;
        Ok(image)
    }

    fn encode_envelope_into(&self, out: &mut SnapWriter) {
        write_u64(out, self.min_next_ref_id);
        write_u64(out, self.min_next_unique);
        write_u64(out, self.min_elapsed_monotonic_ns);
        write_bool(out, self.kernel_io_ready);
        write_bool(out, self.unicode_stdio);
        write_u64(out, self.epoch);
        write_u32(out, self.max_mod_id as u32);

        write_u32(out, self.atoms.len() as u32);
        for a in &self.atoms {
            write_str(out, a);
        }

        write_u32(out, self.modules.len() as u32);
        for m in &self.modules {
            write_u32(out, m.mod_id);
            write_bytes(out, &m.meta_bytes);
        }

        write_u32(out, self.module_atoms_by_id.len() as u32);
        for &a in &self.module_atoms_by_id {
            write_u32(out, a);
        }

        write_u32(out, self.slots.len() as u32);
        for s in &self.slots {
            write_u32(out, s.mod_atom);
            write_u64(out, s.epoch);
            write_opt_u32(out, s.curr_mod_id);
            write_opt_u32(out, s.old_mod_id);
            write_bool(out, s.was_loaded);
            match &s.origin {
                None => out.push(0),
                Some(LoadOrigin::File(path)) => {
                    out.push(1);
                    write_str(out, path);
                }
                Some(LoadOrigin::Marker(atom)) => {
                    out.push(2);
                    write_u32(out, *atom);
                }
                Some(LoadOrigin::IntList(ints)) => {
                    out.push(3);
                    write_u32(out, ints.len() as u32);
                    for int in ints {
                        write_bytes(out, &int.to_signed_bytes_le());
                    }
                }
                Some(LoadOrigin::Preloaded) => out.push(4),
            }
        }

        let mut stubs: Vec<(u32, u32, u8)> = self.active_export_stubs.iter().copied().collect();
        stubs.sort_unstable();
        write_u32(out, stubs.len() as u32);
        for (m, f, a) in stubs {
            write_u32(out, m);
            write_u32(out, f);
            out.push(a);
        }

        write_u32(out, self.fun_entries.len() as u32);
        for ((m, uniq), id) in &self.fun_entries {
            write_u32(out, *m);
            out.extend_from_slice(uniq);
            write_u32(out, *id);
        }

        write_u32(out, self.fun_identities.len() as u32);
        for (mod_id, fi) in &self.fun_identities {
            write_u32(out, *mod_id);
            write_u32(out, fi.module_atom);
            out.extend_from_slice(&fi.uniq);
            write_u32(out, fi.lambdas.len() as u32);
            for lambda in &fi.lambdas {
                write_i32(out, lambda.index);
                write_i32(out, lambda.old_uniq);
                out.push(lambda.arity);
            }
        }

        write_u32(out, self.retired_lambdas.len() as u32);
        for (mod_id, rl) in &self.retired_lambdas {
            write_u32(out, *mod_id);
            write_u32(out, rl.module);
            out.extend_from_slice(&rl.md5);
            write_u32(out, rl.lambdas.len() as u32);
            for d in &rl.lambdas {
                write_u32(out, d.fun_atom);
                out.push(d.arity);
                out.extend_from_slice(&d.num_free.to_le_bytes());
                write_u32(out, d.entry_pc);
                write_u32(out, d.index);
                write_u32(out, d.old_index);
                write_u32(out, d.old_uniq);
            }
        }

        write_u32(out, self.literal_blocks.len() as u32);
        for (base, len, cids) in &self.literal_blocks {
            write_u32(out, *base as u32);
            write_u32(out, *len as u32);
            write_cold_ids(out, cids);
        }

        write_u32(out, self.persistent_terms.len() as u32);
        for pt in &self.persistent_terms {
            write_u64(out, pt.hash);
            write_u64(out, pt.key.0);
            write_u64(out, pt.value.0);
            write_u32(out, pt.words_len as u32);
            write_u32(out, pt.base as u32);
            write_cold_ids(out, &pt.cold_ids);
        }

        write_u32(out, self.app_env.len() as u32);
        for (k, kr, vr) in &self.app_env {
            write_u64(out, *k);
            write_detached_row_rec(out, kr);
            write_detached_row_rec(out, vr);
        }

        write_u32(out, self.started_apps.len() as u32);
        for &a in &self.started_apps {
            write_u32(out, a);
        }

        write_bool(out, self.code_server_started);
        write_bool(out, self.boot_started);

        match &self.export_redirect {
            None => write_bool(out, false),
            Some(er) => {
                write_bool(out, true);
                write_u32(out, er.module);
                write_u32(out, er.target_module);
                write_u32(out, er.functions.len() as u32);
                for &(f, a) in &er.functions {
                    write_u32(out, f);
                    out.push(a);
                }
            }
        }
        write_opt_u64(out, self.boot_init.map(|w| w.0));
        write_opt_u64(out, self.literal_area_collector.map(|w| w.0));
        write_u64(out, self.system_logger);

        write_u32(out, self.init_args.len() as u32);
        for (flag, groups) in &self.init_args {
            write_str(out, flag);
            write_u32(out, groups.len() as u32);
            for g in groups {
                write_u32(out, g.len() as u32);
                for s in g {
                    write_str(out, s);
                }
            }
        }
        write_u32(out, self.plain_args.len() as u32);
        for s in &self.plain_args {
            write_str(out, s);
        }

        write_u32(out, self.cold_descriptors.len() as u32);
        for (id, desc) in &self.cold_descriptors {
            write_u32(out, id.slot_idx);
            write_u32(out, id.generation);
            out.push(id.kind as u8);
            encode_cold_descriptor(out, desc);
        }

        write_u64(out, self.ets_next_id);
        write_u32(out, self.ets_tables.len() as u32);
        for t in &self.ets_tables {
            encode_ets_table_rec(out, t);
        }

        write_u32(out, self.registered_names.len() as u32);
        for &(a, p) in &self.registered_names {
            write_u32(out, a);
            write_u64(out, p.0);
        }

        write_u32(out, self.actors.len() as u32);
        for a in &self.actors {
            encode_actor_meta(out, a);
        }
    }

    fn decode_envelope_from_reader(cur: &mut SnapReader<'_>) -> Result<Self, SnapshotDecodeError> {
        let min_next_ref_id = cur.read_u64()?;
        // Restoring a file can advance the process-wide mint for all VMs.
        if !(1..=REF_ID_LIMIT / 2).contains(&min_next_ref_id) {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "invalid reference watermark {min_next_ref_id}"
            )));
        }
        let min_next_unique = cur.read_u64()?;
        if !(1..=i64::MAX as u64 / 2).contains(&min_next_unique) {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "invalid unique-integer watermark {min_next_unique}"
            )));
        }
        let min_elapsed_monotonic_ns = cur.read_u64()?;
        if !(1..=i64::MAX as u64 / 2).contains(&min_elapsed_monotonic_ns) {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "invalid monotonic-clock watermark {min_elapsed_monotonic_ns}"
            )));
        }
        let kernel_io_ready = cur.read_bool()?;
        let unicode_stdio = cur.read_bool()?;
        let epoch = cur.read_u64()?;
        let max_mod_id = cur.read_u32()? as usize;

        let atom_len = cur.read_len(4)?;
        let mut atoms = Vec::with_capacity(atom_len);
        for _ in 0..atom_len {
            atoms.push(cur.read_str()?);
        }

        let mod_len = cur.read_len(8)?;
        if max_mod_id > mod_len.saturating_add(1024) {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "max_mod_id ({max_mod_id}) exceeds module_count + 1024 ({})",
                mod_len.saturating_add(1024)
            )));
        }
        let mut modules = Vec::with_capacity(mod_len);
        let mut module_generations = vec![false; max_mod_id];
        for _ in 0..mod_len {
            let mod_id = cur.read_u32()?;
            let present = module_generations.get_mut(mod_id as usize).ok_or_else(|| {
                SnapshotDecodeError::CorruptPayload(format!(
                    "module generation {mod_id} exceeds the module table"
                ))
            })?;
            if std::mem::replace(present, true) {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "duplicate module id {mod_id}"
                )));
            }
            let meta_bytes = cur.read_bytes()?;
            modules.push(ModuleBootRecord {
                mod_id,
                insns: InsnsBacking::Static(&[]),
                meta_bytes,
            });
        }

        let ma_len = cur.read_len(4)?;
        let mut module_atoms_by_id = Vec::with_capacity(ma_len);
        for _ in 0..ma_len {
            module_atoms_by_id.push(cur.read_u32()?);
        }

        let slot_len = cur.read_len(16)?;
        let mut slots = Vec::with_capacity(slot_len);
        for _ in 0..slot_len {
            let slot = BootSlotEntry {
                mod_atom: cur.read_u32()?,
                epoch: cur.read_u64()?,
                curr_mod_id: cur.read_opt_u32()?,
                old_mod_id: cur.read_opt_u32()?,
                was_loaded: cur.read_bool()?,
                origin: match cur.read_u8()? {
                    0 => None,
                    1 => Some(LoadOrigin::File(cur.read_str()?)),
                    2 => Some(LoadOrigin::Marker(cur.read_u32()?)),
                    3 => {
                        let len = cur.read_len(4)?;
                        let ints = (0..len)
                            .map(|_| {
                                cur.read_bytes().map(|bytes| {
                                    dreamvm_core_heap::bigint::BigInt::from_signed_bytes_le(&bytes)
                                })
                            })
                            .collect::<Result<_, _>>()?;
                        Some(LoadOrigin::IntList(ints))
                    }
                    4 => Some(LoadOrigin::Preloaded),
                    tag => {
                        return Err(SnapshotDecodeError::CorruptPayload(format!(
                            "unknown module origin tag {tag}"
                        )));
                    }
                },
            };
            if (slot.curr_mod_id.is_some() && !slot.was_loaded)
                || (slot.curr_mod_id.is_none() && slot.origin.is_some())
            {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "invalid module slot for atom {}: current code disagrees with load history or origin",
                    slot.mod_atom
                )));
            }
            slots.push(slot);
        }

        let stub_len = cur.read_len(9)?;
        let mut active_export_stubs = HashSet::with_capacity(stub_len);
        for _ in 0..stub_len {
            let m = cur.read_u32()?;
            let f = cur.read_u32()?;
            let a = cur.read_u8()?;
            active_export_stubs.insert((m, f, a));
        }

        let fe_len = cur.read_len(24)?;
        let mut fun_entries = Vec::with_capacity(fe_len);
        let mut fun_entry_ids = HashSet::with_capacity(fe_len);
        for _ in 0..fe_len {
            let m = cur.read_u32()?;
            let uniq = cur.read_arr16()?;
            let id = cur.read_u32()?;
            fun_entry_ids.insert(id);
            fun_entries.push(((m, uniq), id));
        }

        let fi_len = cur.read_len(28)?;
        let mut fun_identities = Vec::with_capacity(fi_len);
        for _ in 0..fi_len {
            let mod_id = cur.read_u32()?;
            if (mod_id as usize) >= max_mod_id {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "fun identity generation {mod_id} has no module record"
                )));
            }
            let module_atom = cur.read_u32()?;
            let uniq = cur.read_arr16()?;
            let l_len = cur.read_len(9)?;
            let mut lambdas = Vec::with_capacity(l_len);
            for _ in 0..l_len {
                lambdas.push(FunLambda {
                    index: cur.read_i32()?,
                    old_uniq: cur.read_i32()?,
                    arity: cur.read_u8()?,
                });
            }
            fun_identities.push((
                mod_id,
                FunIdentity {
                    module_atom,
                    uniq,
                    lambdas: lambdas.into_boxed_slice(),
                },
            ));
        }

        let rl_len = cur.read_len(28)?;
        let mut retired_lambdas = Vec::with_capacity(rl_len);
        let mut retired_lambda_ids = HashSet::with_capacity(rl_len);
        for _ in 0..rl_len {
            let mod_id = cur.read_u32()?;
            if (mod_id as usize) >= max_mod_id {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "retired lambda generation {mod_id} exceeds the module table"
                )));
            }
            let module = cur.read_u32()?;
            let md5 = cur.read_arr16()?;
            let l_len = cur.read_len(23)?;
            let mut descs = Vec::with_capacity(l_len);
            for _ in 0..l_len {
                let fun_atom = cur.read_u32()?;
                let arity = cur.read_u8()?;
                let num_free = u16::from_le_bytes([cur.read_u8()?, cur.read_u8()?]);
                let entry_pc = cur.read_u32()?;
                let index = cur.read_u32()?;
                let old_index = cur.read_u32()?;
                let old_uniq = cur.read_u32()?;
                descs.push(dreamvm_core_code::LambdaDesc {
                    fun_atom,
                    arity,
                    num_free,
                    entry_pc,
                    index,
                    old_index,
                    old_uniq,
                });
            }
            retired_lambda_ids.insert(mod_id);
            retired_lambdas.push((
                mod_id,
                Arc::new(dreamvm_core_code::RetiredLambdas {
                    module,
                    md5,
                    lambdas: descs.into_boxed_slice(),
                }),
            ));
        }

        for &(mod_id, _) in &fun_identities {
            if module_generations.get(mod_id as usize) != Some(&true)
                && !fun_entry_ids.contains(&mod_id)
                && !retired_lambda_ids.contains(&mod_id)
            {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "fun identity generation {mod_id} has no module record"
                )));
            }
        }

        let lb_len = cur.read_len(12)?;
        let mut literal_blocks = Vec::with_capacity(lb_len);
        for _ in 0..lb_len {
            let base = cur.read_u32()? as usize;
            let len = cur.read_u32()? as usize;
            let cids = cur.read_cold_ids()?;
            literal_blocks.push((base, len, cids));
        }

        let pt_len = cur.read_len(36)?;
        let mut persistent_terms = Vec::with_capacity(pt_len);
        for _ in 0..pt_len {
            persistent_terms.push(PersistentSnapshotEntry {
                hash: cur.read_u64()?,
                key: RawWord(cur.read_u64()?),
                value: RawWord(cur.read_u64()?),
                words_len: cur.read_u32()? as usize,
                base: cur.read_u32()? as usize,
                cold_ids: cur.read_cold_ids()?,
            });
        }

        let ae_len = cur.read_len(24)?;
        let mut app_env = Vec::with_capacity(ae_len);
        for _ in 0..ae_len {
            let k = cur.read_u64()?;
            let kr = read_detached_row_rec(cur)?;
            let vr = read_detached_row_rec(cur)?;
            app_env.push((k, kr, vr));
        }

        let sa_len = cur.read_len(4)?;
        let mut started_apps = Vec::with_capacity(sa_len);
        for _ in 0..sa_len {
            started_apps.push(cur.read_u32()?);
        }

        let code_server_started = cur.read_bool()?;
        let boot_started = cur.read_bool()?;

        let export_redirect = if cur.read_bool()? {
            let module = cur.read_u32()?;
            let target_module = cur.read_u32()?;
            let f_len = cur.read_len(5)?;
            let mut functions = Vec::with_capacity(f_len);
            for _ in 0..f_len {
                functions.push((cur.read_u32()?, cur.read_u8()?));
            }
            Some(ExportRedirect {
                module,
                functions,
                target_module,
            })
        } else {
            None
        };
        let boot_init = cur.read_opt_u64()?.map(RawWord);
        let literal_area_collector = cur.read_opt_u64()?.map(RawWord);
        let system_logger = cur.read_u64()?;
        // `erlang:system_flag(system_logger, _)` stores only the default (`0`), a
        // local pid, `logger` or `undefined`; atom ids are 1-based in `atoms`.
        let logger_word = RawWord(system_logger);
        let logger_ok = system_logger == 0
            || logger_word.as_pid().is_some()
            || logger_word
                .as_atom()
                .and_then(|id| atoms.get((id as usize).checked_sub(1)?))
                .is_some_and(|name| name == "logger" || name == "undefined");
        if !logger_ok {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "system_logger {system_logger:#x} is not a local pid, logger or undefined"
            )));
        }

        let ia_len = cur.read_len(8)?;
        let mut init_args = Vec::with_capacity(ia_len);
        for _ in 0..ia_len {
            let flag = cur.read_str()?;
            let g_len = cur.read_len(4)?;
            let mut groups = Vec::with_capacity(g_len);
            for _ in 0..g_len {
                let s_len = cur.read_len(4)?;
                let mut g = Vec::with_capacity(s_len);
                for _ in 0..s_len {
                    g.push(cur.read_str()?);
                }
                groups.push(g);
            }
            init_args.push((flag, groups));
        }
        let pa_len = cur.read_len(4)?;
        let mut plain_args = Vec::with_capacity(pa_len);
        for _ in 0..pa_len {
            plain_args.push(cur.read_str()?);
        }

        let cd_len = cur.read_len(10)?;
        let mut cold_descriptors = Vec::with_capacity(cd_len);
        // One physical slot has one owner, whatever its generation or kind.
        let mut seen_cold_slots = HashSet::with_capacity(cd_len);
        for _ in 0..cd_len {
            let slot_idx = cur.read_u32()?;
            let generation = cur.read_u32()?;
            let kind_byte = cur.read_u8()?;
            let kind = dreamvm_core_heap::cold_resources::ColdKind::from_u8(kind_byte).ok_or_else(
                || SnapshotDecodeError::CorruptPayload(format!("invalid ColdKind {kind_byte}")),
            )?;
            let id = ColdHandleId {
                slot_idx,
                generation,
                kind,
            };
            let desc = decode_cold_descriptor(cur)?;
            if !seen_cold_slots.insert(slot_idx) {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "duplicate cold descriptor (slot={slot_idx}, gen={generation})"
                )));
            }
            cold_descriptors.push((id, desc));
        }

        let ets_next_id = cur.read_u64()?;
        let et_len = cur.read_len(48)?;
        let mut ets_tables = Vec::with_capacity(et_len);
        for _ in 0..et_len {
            ets_tables.push(decode_ets_table_rec(cur)?);
        }

        let rn_len = cur.read_len(12)?;
        let mut registered_names = Vec::with_capacity(rn_len);
        // A name has one binding and a process one name, as in the directory
        // this table was exported from.
        let mut seen_names = HashSet::with_capacity(rn_len);
        let mut seen_named_pids = HashSet::with_capacity(rn_len);
        for _ in 0..rn_len {
            let name = cur.read_u32()?;
            let pid = RawWord(cur.read_u64()?);
            if !seen_names.insert(name) {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "duplicate registered name (atom={name})"
                )));
            }
            if !seen_named_pids.insert(pid.0) {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "process registered under two names (atom={name})"
                )));
            }
            registered_names.push((name, pid));
        }

        let ac_len = cur.read_len(64)?;
        let mut actors = Vec::with_capacity(ac_len);
        let mut seen_actor_slots: std::collections::HashSet<(u16, u32)> =
            std::collections::HashSet::with_capacity(ac_len);
        for actor_index in 0..ac_len {
            let actor = decode_actor_meta(cur, actor_index)?;
            if !seen_actor_slots.insert((actor.sched_id, actor.slot_idx)) {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "duplicate actor slot (sched_id={}, slot_idx={})",
                    actor.sched_id, actor.slot_idx
                )));
            }
            actors.push(actor);
        }

        Ok(Self {
            atoms,
            min_next_ref_id,
            min_next_unique,
            min_elapsed_monotonic_ns,
            kernel_io_ready,
            unicode_stdio,
            epoch,
            max_mod_id,
            modules,
            module_atoms_by_id,
            slots,
            active_export_stubs,
            fun_entries,
            fun_identities,
            retired_lambdas,
            literal_words: WordsBacking::Static(&[]),
            literal_blocks,
            persistent_terms,
            app_env,
            started_apps,
            code_server_started,
            boot_started,
            export_redirect,
            boot_init,
            literal_area_collector,
            system_logger,
            init_args,
            plain_args,
            cold_descriptors,
            boot_bins: Vec::new(),
            ets_next_id,
            ets_tables,
            registered_names,
            actors,
            template_cache: OnceLock::new(),
        })
    }
}

impl VmIsolate {
    /// Captures a [`PrevalidatedBootImage`] at the pre-I/O readiness barrier (`before_listen`).
    ///
    /// Capture compacts each resident process's heap in place, whether it
    /// succeeds or fails. Nothing a process can observe changes, so this VM
    /// keeps running afterwards. The image leaves out each process's cached
    /// `rand_seed`, so every VM restored from it seeds `rand` afresh.
    ///
    /// # Errors
    /// Returns [`SnapshotCaptureError`] if external sockets/ports/files are open, if `MultiSchedulerPool`
    /// is active, if any resident actor holds a live `HDR_MATCH_CTX` or non-BEAM home, or if any
    /// retained `ColdEntry::Resource` lacks a registered [`BootColdDescriptor`] serializer.
    pub fn capture_snapshot_before_listen(
        &mut self,
    ) -> Result<PrevalidatedBootImage, SnapshotCaptureError> {
        let _ = crate::core_vm::retain_core_bif_registrations();
        #[cfg(feature = "net")]
        let open_sockets = self.socket_registry().open_socket_count();
        #[cfg(not(feature = "net"))]
        let open_sockets = 0u64;
        #[cfg(feature = "ports")]
        let open_ports = self.port_host().active_external_port_count();
        #[cfg(not(feature = "ports"))]
        let open_ports = 0usize;
        #[cfg(feature = "fs")]
        let open_files = self.file_registry().open_handle_count();
        #[cfg(not(feature = "fs"))]
        let open_files = 0u64;
        if open_sockets > 0 || open_ports > 0 || open_files > 0 {
            return Err(SnapshotCaptureError::ExternalIoOpenBeforeSnapshot {
                open_sockets,
                open_ports,
                open_files,
            });
        }

        let actor_snaps = match self.sim_cluster_mut() {
            Some(sim) => sim
                .compact_and_export_snapshot_actors()
                .map_err(|err| match err {
                    SnapshotActorError::NonBeamHome { pid } => {
                        SnapshotCaptureError::ActorCompactionFailed {
                            pid,
                            detail: "non-BEAM execution home cannot be frozen into .rodata"
                                .to_owned(),
                        }
                    }
                    SnapshotActorError::LiveMatchContextOnHeap { pid, word_idx } => {
                        SnapshotCaptureError::ActorCompactionFailed {
                            pid,
                            detail: format!(
                                "live HDR_MATCH_CTX bitstring cursor on heap at word {word_idx}"
                            ),
                        }
                    }
                    SnapshotActorError::TransientSuspensionActive { pid } => {
                        SnapshotCaptureError::ActorCompactionFailed {
                            pid,
                            detail: "transient ParkedBif or same-pid continuation active"
                                .to_owned(),
                        }
                    }
                    SnapshotActorError::MigratedSlotUnsupported { pid } => {
                        SnapshotCaptureError::ActorCompactionFailed {
                            pid,
                            detail: "process migrated off home scheduler shard".to_owned(),
                        }
                    }
                })?,
            None => return Err(SnapshotCaptureError::MultiSchedulerActive),
        };

        let cs = self.code_server();
        let cs_snap = cs.export_boot_snapshot();
        #[cfg(feature = "ets")]
        let (ets_next_id, ets_snaps) = self.ets_registry().export_boot_snapshot();
        #[cfg(not(feature = "ets"))]
        let ets_next_id = 1u64;
        let registered_names = self.dir().export_registered_names();
        let frozen_base = self.atoms().seal_to_frozen_base().map_err(|e| {
            SnapshotCaptureError::ActorCompactionFailed {
                pid: RawWord::NIL,
                detail: e.to_string(),
            }
        })?;
        let atoms: Vec<String> = frozen_base.iter().map(|(_, s)| s.to_owned()).collect();

        let mut bin_interner = BinInterner::new();
        let mut cold_owners: HashMap<ColdHandleId, String> = HashMap::new();

        for (_, _, cids) in &cs_snap.literal_blocks {
            for &id in cids {
                cold_owners
                    .entry(id)
                    .or_insert_with(|| "literal_pool".to_owned());
            }
        }
        for pt in &cs_snap.persistent_terms {
            for &id in &pt.cold_ids {
                cold_owners
                    .entry(id)
                    .or_insert_with(|| "persistent_term".to_owned());
            }
        }

        let mut app_env = Vec::with_capacity(cs_snap.app_env.len());
        for (k, kr, vr) in &cs_snap.app_env {
            let kr_rec = bin_interner.record_detached_row(kr, &mut cold_owners, "application_env");
            let vr_rec = bin_interner.record_detached_row(vr, &mut cold_owners, "application_env");
            app_env.push((*k, kr_rec, vr_rec));
        }

        #[cfg(feature = "ets")]
        let ets_tables = {
            let mut tables = Vec::with_capacity(ets_snaps.len());
            for t in ets_snaps {
                let owner_label = format!("ets(owner={})", format_pid_label(t.owner_pid));
                let heir = t.heir.map(|(hp, opt_row)| {
                    (
                        hp,
                        opt_row.map(|r| {
                            bin_interner.record_detached_row(&r, &mut cold_owners, &owner_label)
                        }),
                    )
                });
                let rows = t
                    .rows
                    .iter()
                    .map(|r| bin_interner.record_detached_row(r, &mut cold_owners, &owner_label))
                    .collect();
                let table_type_code = match t.table_type {
                    TableType::Set => 0,
                    TableType::OrderedSet => 1,
                    TableType::Bag => 2,
                    TableType::DuplicateBag => 3,
                };
                let access_code = match t.access {
                    AccessMode::Public => 0,
                    AccessMode::Protected => 1,
                    AccessMode::Private => 2,
                };
                let write_concurrency_code = match t.write_concurrency {
                    WriteConcurrency::Off => (0, 0),
                    WriteConcurrency::On => (1, 0),
                    WriteConcurrency::Auto => (2, 0),
                    WriteConcurrency::ExplicitLocks(n) => (3, n),
                };
                let fixation = EtsFixationRecord {
                    processes: t
                        .fixation
                        .processes
                        .into_iter()
                        .map(|(pid, cnt)| (pid, u32::try_from(cnt).unwrap_or(u32::MAX)))
                        .collect(),
                    first_fix_unix_micros: t.fixation.first_fix_unix_micros,
                    first_fix_monotonic_nanos: t.fixation.first_fix_monotonic_nanos,
                };
                tables.push(EtsTableRecord {
                    id_num: t.id_num,
                    tid_ref_id: t.tid_ref_id,
                    table_type_code,
                    named_table: t.named_table,
                    name_atom: t.name_atom,
                    owner_pid: t.owner_pid,
                    access_code,
                    initial_private: t.initial_private,
                    keypos_1based: t.keypos_1based,
                    read_concurrency: t.read_concurrency,
                    write_concurrency_code,
                    compressed: t.compressed,
                    decentralized_counters: t.decentralized_counters,
                    heir,
                    fixation,
                    rows,
                });
            }
            tables
        };
        #[cfg(not(feature = "ets"))]
        let ets_tables = Vec::new();

        let mut actors = Vec::with_capacity(actor_snaps.len());
        for a in actor_snaps {
            let pid_label = format_pid_label(a.pid);
            for &cid in &a.cold_handles {
                cold_owners.insert(cid, pid_label.clone());
            }
            let bin_slots = a
                .bins
                .iter()
                .map(|opt| opt.as_ref().map(|arc| bin_interner.intern(&arc[..])))
                .collect();
            actors.push(ActorBootRecord {
                sched_id: a.sched_id,
                slot_idx: a.slot_idx,
                generation: a.generation,
                initial_call: a.initial_call,
                pid: a.pid,
                status: a.status,
                trap_exit: a.trap_exit,
                gates: a.gates,
                pc: a.pc,
                reds: a.reds,
                total_reds: a.total_reds,
                timer_remaining_ms: a.timer_remaining_ms,
                reply_alias_token: a.reply_alias_token,
                msg_head: a.msg_head,
                save_cursor: a.save_cursor,
                x: a.x,
                y_top: a.y_top,
                x_live: a.x_live,
                x_ext: a.x_ext,
                old_words: WordsBacking::Shared(Arc::from(a.old_words)),
                bin_slots,
                cold_handles: a.cold_handles,
                group_leader: a.group_leader,
                process_dict: a.process_dict,
                mailbox_entries: a.mailbox_entries,
                mailbox_markers: a.mailbox_markers,
                mailbox_unread_count: a.mailbox_unread_count,
                mailbox_prio_count: a.mailbox_prio_count,
                monitors: a.monitors,
                links: a.links,
                active_mod_id: a.active_mod_id,
                call_frames: a.call_frames,
                catch_frames: a.catch_frames,
                saved_words: a.saved_words,
                cold_meta: a.cold_meta,
            });
        }

        let mut sorted_cold_ids: Vec<ColdHandleId> = cold_owners.keys().copied().collect();
        sorted_cold_ids.sort_unstable_by_key(|id| (id.slot_idx, id.generation));
        let mut cold_descriptors = Vec::with_capacity(sorted_cold_ids.len());
        for id in sorted_cold_ids {
            let owner = cold_owners
                .get(&id)
                .cloned()
                .unwrap_or_else(|| "unknown".to_owned());
            match cs.resources.capture_boot_descriptor(id) {
                Ok(desc) => cold_descriptors.push((id, desc)),
                Err(ColdSnapshotError::UnsupportedResource {
                    handle_id,
                    type_name,
                }) => {
                    return Err(SnapshotCaptureError::UnsupportedLiveResource {
                        slot_idx: handle_id.slot_idx,
                        generation: handle_id.generation,
                        type_name: type_name.to_owned(),
                        owner,
                    });
                }
                Err(ColdSnapshotError::UnsupportedMagicRef { handle_id, kind }) => {
                    return Err(SnapshotCaptureError::UnsupportedLiveResource {
                        slot_idx: handle_id.slot_idx,
                        generation: handle_id.generation,
                        type_name: format!("MagicRef::{kind}"),
                        owner,
                    });
                }
                Err(ColdSnapshotError::DeadHandle(handle_id)) => {
                    return Err(SnapshotCaptureError::MissingColdHandle {
                        slot_idx: handle_id.slot_idx,
                        generation: handle_id.generation,
                        owner,
                    });
                }
            }
        }

        let mut modules = Vec::new();
        for (mod_id, opt_mod) in cs_snap.modules_by_id.iter().enumerate() {
            if let Some(m) = opt_mod {
                modules.push(ModuleBootRecord {
                    mod_id: mod_id as u32,
                    insns: InsnsBacking::Shared(m.insns.clone()),
                    meta_bytes: encode_module_meta(m),
                });
            }
        }

        let min_next_ref_id = current_ref_id_watermark();
        let image = PrevalidatedBootImage {
            atoms,
            min_next_ref_id,
            min_next_unique: dreamvm_core_heap::clock::unique_watermark() as u64,
            min_elapsed_monotonic_ns: dreamvm_core_heap::clock::monotonic_elapsed_watermark_ns(),
            kernel_io_ready: self.is_kernel_io_ready(),
            unicode_stdio: self.config().unicode_stdio,
            epoch: cs_snap.epoch,
            max_mod_id: cs_snap.modules_by_id.len(),
            modules,
            module_atoms_by_id: cs_snap.module_atoms_by_id,
            slots: cs_snap.slots,
            active_export_stubs: cs_snap.active_export_stubs,
            fun_entries: cs_snap.fun_entries,
            fun_identities: cs_snap.fun_identities,
            retired_lambdas: cs_snap.retired_lambdas,
            literal_words: WordsBacking::Shared(Arc::from(cs_snap.literal_words)),
            literal_blocks: cs_snap.literal_blocks,
            persistent_terms: cs_snap.persistent_terms,
            app_env,
            started_apps: cs_snap.started_apps,
            code_server_started: cs_snap.code_server_started,
            boot_started: cs_snap.boot_started,
            export_redirect: cs_snap.export_redirect,
            boot_init: cs_snap.boot_init,
            literal_area_collector: cs_snap.literal_area_collector,
            system_logger: cs_snap.system_logger,
            init_args: cs_snap.init_args,
            plain_args: cs_snap.plain_args,
            cold_descriptors,
            boot_bins: bin_interner.bins,
            ets_next_id,
            ets_tables,
            registered_names,
            actors,
            template_cache: OnceLock::new(),
        };
        Ok(image)
    }

    /// Instantiates a fresh [`VmIsolate`] from a [`PrevalidatedBootImage`] in `< 200 us` with
    /// default single-scheduler configuration, advancing `alloc_ref_id()` past `min_next_ref_id`
    /// and `erlang:unique_integer/0,1` past `min_next_unique`, reseeding fresh OS CSPRNG
    /// entropy, and starting with an empty guest environment.
    ///
    /// # Errors
    /// Returns [`SnapshotDecodeError`] if snapshot validation or subsystem rehydration fails.
    pub fn from_snapshot(image: &PrevalidatedBootImage) -> Result<Self, SnapshotDecodeError> {
        let cfg = VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            max_turns: 2_000_000,
            unicode_stdio: image.unicode_stdio,
            seed: fresh_os_csprng_u64(),
            process_limit: crate::sdk::ProcessLimit::DEFAULT,
            atom_limit: crate::sdk::AtomLimit::DEFAULT,
            environment: Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                core::iter::empty::<(&str, &str)>(),
            )),
            slice_policy: crate::core_vm::SlicePolicy::default(),
        };
        Self::restore_from_snapshot_inner(image, cfg, None)
    }

    /// Instantiates a [`crate::VmIsolate`] from `image` with explicit [`crate::VmIsolateConfig`].
    ///
    /// Preserves an explicit non-default `config.seed`; when `config.seed` equals
    /// [`crate::VmIsolateConfig::DEFAULT_SEED`], reseeds fresh OS CSPRNG entropy so cloned VMs do
    /// not accidentally share default PRNG trajectories.
    ///
    /// # Errors
    /// Returns [`SnapshotDecodeError`] if snapshot validation or subsystem rehydration fails.
    pub fn from_snapshot_with_config(
        image: &PrevalidatedBootImage,
        config: VmIsolateConfig,
    ) -> Result<Self, SnapshotDecodeError> {
        Self::from_snapshot_with_config_and_memory_limit(image, config, None)
    }

    /// Instantiates a [`crate::VmIsolate`] from `image` with explicit [`crate::VmIsolateConfig`]
    /// and an optional VM-wide `max_memory` byte ceiling (enforced via `CoreVmSubsystems::memory_quota`
    /// without imposing sandbox I/O realm restrictions).
    ///
    /// # Errors
    /// Returns [`SnapshotDecodeError`] if snapshot validation or subsystem rehydration fails.
    #[doc(hidden)]
    pub fn from_snapshot_with_config_and_memory_limit(
        image: &PrevalidatedBootImage,
        mut config: VmIsolateConfig,
        max_memory: Option<u64>,
    ) -> Result<Self, SnapshotDecodeError> {
        if config.seed == VmIsolateConfig::DEFAULT_SEED {
            config.seed = fresh_os_csprng_u64();
        }
        let vm_quota =
            max_memory.map(dreamvm_core_heap::quota::IsolateQuotaAccount::with_max_total_bytes);
        let atom_limit = config.atom_limit.0;
        Self::restore_from_snapshot_impl(
            image,
            config,
            None,
            vm_quota,
            Some(atom_limit),
            false,
            &[],
            false,
            Default::default(),
        )
        .map_err(|err| match err {
            crate::core_vm::IsolateBootError::SnapshotDecode(e) => e,
            other => SnapshotDecodeError::RehydrateFailed(other.to_string()),
        })
    }

    pub(crate) fn restore_from_snapshot_inner(
        image: &PrevalidatedBootImage,
        config: VmIsolateConfig,
        isolate_cfg: Option<crate::isolate::IsolateConfig>,
    ) -> Result<Self, SnapshotDecodeError> {
        let atom_limit = config.atom_limit.0;
        Self::restore_from_snapshot_with_host_modules(
            image,
            config,
            isolate_cfg,
            Some(atom_limit),
            false,
            &[],
            Default::default(),
        )
        .map_err(|err| match err {
            crate::core_vm::IsolateBootError::SnapshotDecode(e) => e,
            other => SnapshotDecodeError::RehydrateFailed(other.to_string()),
        })
    }

    pub(crate) fn restore_from_snapshot_with_host_modules(
        image: &PrevalidatedBootImage,
        config: VmIsolateConfig,
        isolate_cfg: Option<crate::isolate::IsolateConfig>,
        explicit_atom_limit: Option<dreamvm_core_word::AtomLimit>,
        preload_boot_support: bool,
        host_beam_modules: &[(Vec<u8>, String)],
        extensions: crate::extensions::InitialExtensions,
    ) -> Result<Self, crate::core_vm::IsolateBootError> {
        Self::restore_from_snapshot_impl(
            image,
            config,
            isolate_cfg,
            None,
            explicit_atom_limit,
            preload_boot_support,
            host_beam_modules,
            true,
            extensions,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn restore_from_snapshot_impl(
        image: &PrevalidatedBootImage,
        config: VmIsolateConfig,
        mut isolate_cfg: Option<crate::isolate::IsolateConfig>,
        vm_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
        explicit_atom_limit: Option<dreamvm_core_word::AtomLimit>,
        preload_boot_support: bool,
        host_beam_modules: &[(Vec<u8>, String)],
        apply_realm: bool,
        extensions: crate::extensions::InitialExtensions,
    ) -> Result<Self, crate::core_vm::IsolateBootError> {
        let mut initial = isolate_cfg
            .as_mut()
            .map_or_else(Default::default, |config| {
                std::mem::take(&mut config.extensions)
            });
        initial.append(extensions);
        let _ = crate::core_vm::retain_core_bif_registrations();
        let tpl = image.ensure_template()?;
        let effective_limit = explicit_atom_limit.unwrap_or(config.atom_limit.0);

        let frozen_atoms = if preload_boot_support || !host_beam_modules.is_empty() {
            Self::preintern_support_and_host_beams(
                Arc::clone(&tpl.frozen_atoms),
                effective_limit,
                preload_boot_support,
                host_beam_modules,
            )?
        } else {
            Arc::clone(&tpl.frozen_atoms)
        };

        let cap = effective_limit.capacity() as usize;
        if frozen_atoms.len() > cap {
            return Err(crate::core_vm::IsolateBootError::InvalidConfig(format!(
                "snapshot frozen atoms ({}) exceed atom_limit ({cap})",
                frozen_atoms.len()
            )));
        }

        let is_isolate = isolate_cfg.is_some();
        let (atoms, isolate_state) = if let Some(mut iso) = isolate_cfg {
            iso.max_delta_atoms = iso.max_delta_atoms.min(cap - frozen_atoms.len());
            let (at, st) = crate::isolate::build_isolate_atoms_and_state(frozen_atoms, iso);
            (at, Some(st))
        } else {
            let at = dreamvm_core_heap::quota::with_isolate_quota(vm_quota.as_ref(), || {
                Arc::new(AtomTable::with_frozen_base_and_limit(
                    frozen_atoms,
                    effective_limit,
                ))
            });
            (at, None)
        };

        let run_in_scope = |f: &mut dyn FnMut()
            -> Result<Self, crate::core_vm::IsolateBootError>| {
            if let Some(ref st) = isolate_state {
                st.enter_scope(f)
            } else {
                dreamvm_core_heap::quota::with_isolate_quota(vm_quota.as_ref(), f)
            }
        };

        let mut initial = Some(initial);
        run_in_scope(&mut || {
            let resources = SharedColdResourceTable::new();
            let mut cold_map: HashMap<ColdHandleId, ColdRef> =
                HashMap::with_capacity(image.cold_descriptors.len());
            for (idx, (id, desc)) in image.cold_descriptors.iter().enumerate() {
                let cref = if let Some(Some((arc, bytes, ty))) = tpl.cached_immutable_cold.get(idx)
                {
                    resources.restore_cached_immutable_at(*id, Arc::clone(arc), *bytes, ty)
                } else {
                    resources
                        .restore_boot_descriptor_at(*id, desc)
                        .ok_or_else(|| {
                            crate::core_vm::IsolateBootError::SnapshotDecode(
                                SnapshotDecodeError::RehydrateFailed(format!(
                                    "failed to restore BootColdDescriptor at {:?}",
                                    id
                                )),
                            )
                        })?
                };
                cold_map.insert(*id, cref);
            }

            let rehydrated_bins: Vec<Arc<TrackedBinBox>> = image
                .boot_bins
                .iter()
                .enumerate()
                .map(|(idx, b)| {
                    if let Some(Some(arc)) = tpl.static_bins.get(idx) {
                        Arc::clone(arc)
                    } else {
                        b.to_tracked_bin_box()
                    }
                })
                .collect();

            // Every binary index and cold handle the image declares must resolve:
            // a term's words address its backing by position, so a dropped entry
            // would leave a restored term pointing at the wrong one.
            let bin_at = |bi: u32| {
                rehydrated_bins.get(bi as usize).cloned().ok_or_else(|| {
                    rehydrate_failed(format!("binary pool index {bi} is out of range"))
                })
            };
            let cold_at = |id: &ColdHandleId| {
                cold_map.get(id).cloned().ok_or_else(|| {
                    rehydrate_failed(format!("cold handle {id:?} has no descriptor"))
                })
            };
            let resolve_row =
                |rec: &DetachedRowRecord| -> Result<DetachedRow, crate::core_vm::IsolateBootError> {
                    let mut words: EtsWordVec =
                        Vec::with_capacity_in(rec.words.len(), OriginAlloc::<Ets>::new());
                    words.extend_from_slice(&rec.words);
                    let mut shared_bins: EtsBinVec =
                        Vec::with_capacity_in(rec.bin_indices.len(), OriginAlloc::<Ets>::new());
                    for &bi in &rec.bin_indices {
                        shared_bins.push(bin_at(bi)?);
                    }
                    let mut cold_refs: EtsColdVec =
                        Vec::with_capacity_in(rec.cold_ids.len(), OriginAlloc::<Ets>::new());
                    for cid in &rec.cold_ids {
                        cold_refs.push(cold_at(cid)?);
                    }
                    Ok(DetachedRow::from_parts(
                        words,
                        shared_bins,
                        cold_refs,
                        rec.root,
                    ))
                };

            let literal_blocks = image
                .literal_blocks
                .iter()
                .map(|(base, len, cids)| {
                    let crefs = cids.iter().map(cold_at).collect::<Result<Vec<_>, _>>()?;
                    Ok((*base, *len, Arc::from(crefs)))
                })
                .collect::<Result<_, crate::core_vm::IsolateBootError>>()?;
            for pt in &image.persistent_terms {
                for id in &pt.cold_ids {
                    cold_at(id)?;
                }
            }

            let app_env = image
                .app_env
                .iter()
                .map(|(k, kr, vr)| Ok((*k, resolve_row(kr)?, resolve_row(vr)?)))
                .collect::<Result<_, crate::core_vm::IsolateBootError>>()?;

            let cs_input = CodeServerRestoreInput {
                epoch: image.epoch,
                modules_by_id: &tpl.modules_by_id,
                module_atoms_by_id: &image.module_atoms_by_id,
                slots: &image.slots,
                active_export_stubs: &image.active_export_stubs,
                fun_entries: &image.fun_entries,
                fun_identities: &image.fun_identities,
                retired_lambdas: &image.retired_lambdas,
                literal_source: image.literal_words.to_literal_source(),
                literal_blocks,
                persistent_terms: &image.persistent_terms,
                app_env,
                started_apps: &image.started_apps,
                code_server_started: image.code_server_started,
                boot_started: image.boot_started,
                export_redirect: image.export_redirect.clone(),
                boot_init: image.boot_init,
                literal_area_collector: image.literal_area_collector,
                system_logger: image.system_logger,
                init_args: image.init_args.clone(),
                plain_args: image.plain_args.clone(),
                isolate_fresh_ics: is_isolate,
            };

            let mut cs = CodeServer::from_boot_snapshot(cs_input, resources, |id| {
                cold_map.get(&id).cloned()
            });
            crate::support_modules::register_dirty_typed_park(&mut cs, &atoms).map_err(|e| {
                crate::core_vm::IsolateBootError::BeamLoad {
                    label: "__dreamvm_dirty_typed_park.beam".to_owned(),
                    detail: format!("{e:?}"),
                }
            })?;
            if atoms
                .lookup("application_controller")
                .is_some_and(|ac_atom| {
                    registered_to_resident_actor(
                        &image.registered_names,
                        ac_atom,
                        image.actors.iter().map(|a| a.pid),
                    )
                })
            {
                cs.real_application_controller
                    .store(true, core::sync::atomic::Ordering::Release);
            }
            let code_path = Arc::new(RwLock::new(dreamvm_core_code::CodePath::new()));
            atoms.attach_node_table(Arc::clone(&cs.nodes));
            atoms.attach_fun_table(Arc::clone(&cs.fun_identities));
            crate::core_vm::install_code_path_hooks(&mut cs, &code_path);

            #[cfg(feature = "ets")]
            let ets_registry = {
                let reg = Arc::new(dreamvm_ets::registry::CoreEtsRegistry::with_atoms(
                    Arc::clone(&atoms),
                ));
                let ets_snaps: Vec<EtsTableSnapshot> = image
                    .ets_tables
                    .iter()
                    .map(|t| {
                        Ok(EtsTableSnapshot {
                            id_num: t.id_num,
                            tid_ref_id: t.tid_ref_id,
                            table_type: match t.table_type_code {
                                1 => TableType::OrderedSet,
                                2 => TableType::Bag,
                                3 => TableType::DuplicateBag,
                                _ => TableType::Set,
                            },
                            named_table: t.named_table,
                            name_atom: t.name_atom,
                            owner_pid: t.owner_pid,
                            access: match t.access_code {
                                0 => AccessMode::Public,
                                2 => AccessMode::Private,
                                _ => AccessMode::Protected,
                            },
                            initial_private: t.initial_private,
                            keypos_1based: t.keypos_1based,
                            read_concurrency: t.read_concurrency,
                            write_concurrency: match t.write_concurrency_code {
                                (1, _) => WriteConcurrency::On,
                                (2, _) => WriteConcurrency::Auto,
                                (3, n) => WriteConcurrency::ExplicitLocks(n),
                                _ => WriteConcurrency::Off,
                            },
                            compressed: t.compressed,
                            decentralized_counters: t.decentralized_counters,
                            heir: match &t.heir {
                                Some((hp, row)) => {
                                    Some((*hp, row.as_ref().map(&resolve_row).transpose()?))
                                }
                                None => None,
                            },
                            fixation: EtsFixationSnapshot {
                                processes: t
                                    .fixation
                                    .processes
                                    .iter()
                                    .map(|&(pid, cnt)| (pid, cnt as usize))
                                    .collect(),
                                first_fix_unix_micros: t.fixation.first_fix_unix_micros,
                                first_fix_monotonic_nanos: t.fixation.first_fix_monotonic_nanos,
                            },
                            rows: t.rows.iter().map(&resolve_row).collect::<Result<
                                _,
                                crate::core_vm::IsolateBootError,
                            >>(
                            )?,
                        })
                    })
                    .collect::<Result<_, crate::core_vm::IsolateBootError>>()?;
                reg.restore_boot_snapshot(image.ets_next_id, ets_snaps)
                    .map_err(|e| {
                        crate::core_vm::IsolateBootError::SnapshotDecode(
                            SnapshotDecodeError::RehydrateFailed(format!(
                                "ETS restore failed: {e:?}"
                            )),
                        )
                    })?;
                reg
            };
            #[cfg(not(feature = "ets"))]
            if !image.ets_tables.is_empty() {
                return Err(crate::core_vm::IsolateBootError::SnapshotDecode(
                    SnapshotDecodeError::RehydrateFailed(
                        "snapshot contains ETS tables, which require feature `ets`".to_owned(),
                    ),
                ));
            }

            let max_actor_sched = image
                .actors
                .iter()
                .map(|a| usize::from(a.sched_id) + 1)
                .max()
                .unwrap_or(1);
            let mut effective_cfg = config.clone();
            effective_cfg.schedulers = effective_cfg.schedulers.max(max_actor_sched);
            if is_isolate {
                effective_cfg.multi_threaded = false;
            }

            let cs_arc = Arc::new(cs);
            let mut sim = SimCluster::with_code_and_atoms(
                effective_cfg.schedulers,
                effective_cfg.seed,
                Arc::clone(&cs_arc),
                Arc::clone(&atoms),
            );
            let fallback_mod = tpl.modules_by_id.iter().flatten().next().cloned();
            let mut restored_actors = Vec::with_capacity(image.actors.len());
            for a in &image.actors {
                // `u32::MAX` marks an actor with no code-server module (a
                // transient trampoline actor); every other recorded id must
                // resolve, or the actor would run another module's code.
                let mod_arc = if a.active_mod_id == u32::MAX {
                    fallback_mod.clone()
                } else {
                    cs_arc.get_arc_by_id(a.active_mod_id).cloned()
                }
                .ok_or_else(|| {
                    crate::core_vm::IsolateBootError::SnapshotDecode(
                        SnapshotDecodeError::RehydrateFailed(format!(
                            "missing active_mod_id={} for actor {:?}",
                            a.active_mod_id, a.pid
                        )),
                    )
                })?;
                // `None` is a free slot; a declared index must resolve.
                let bins = a
                    .bin_slots
                    .iter()
                    .map(|opt| opt.map(bin_at).transpose())
                    .collect::<Result<_, _>>()?;
                let cold_carriers = a
                    .cold_handles
                    .iter()
                    .map(cold_at)
                    .collect::<Result<_, _>>()?;
                restored_actors.push(RestoredActorInput {
                    sched_id: a.sched_id,
                    slot_idx: a.slot_idx,
                    generation: a.generation,
                    initial_call: a.initial_call,
                    pid: a.pid,
                    status: a.status,
                    trap_exit: a.trap_exit,
                    gates: a.gates,
                    pc: a.pc,
                    reds: a.reds,
                    total_reds: a.total_reds,
                    timer_remaining_ms: a.timer_remaining_ms,
                    reply_alias_token: a.reply_alias_token,
                    msg_head: a.msg_head,
                    save_cursor: a.save_cursor,
                    x: a.x,
                    y_top: a.y_top,
                    x_live: a.x_live,
                    x_ext: a.x_ext.clone(),
                    old_space: a.old_words.to_old_space(),
                    bins,
                    cold_carriers,
                    group_leader: a.group_leader,
                    process_dict: a.process_dict.clone(),
                    mailbox_entries: a.mailbox_entries.clone(),
                    mailbox_markers: a.mailbox_markers,
                    mailbox_unread_count: a.mailbox_unread_count,
                    mailbox_prio_count: a.mailbox_prio_count,
                    monitors: a.monitors.clone(),
                    links: a.links.clone(),
                    module: mod_arc,
                    active_mod_id: a.active_mod_id,
                    call_frames: a.call_frames.clone(),
                    catch_frames: a.catch_frames.clone(),
                    saved_words: a.saved_words.clone(),
                    cold_meta: a.cold_meta.clone(),
                });
            }
            // Seed the cluster's initial virtual clock against the max of current monotonic
            // elapsed time and the image's watermark without mutating process-wide watermarks
            // yet, so restored timers do not expire prematurely and a failed restore leaves
            // process-wide watermarks untouched.
            let current_elapsed_ns =
                u64::try_from(dreamvm_core_heap::clock::monotonic_elapsed_duration().as_nanos())
                    .unwrap_or(u64::MAX);
            let now_ms = current_elapsed_ns.max(image.min_elapsed_monotonic_ns) / 1_000_000;
            sim.seed_initial_clock_ms(now_ms);
            sim.restore_snapshot_actors(restored_actors, &image.registered_names)
                .map_err(|e| {
                    crate::core_vm::IsolateBootError::SnapshotDecode(
                        SnapshotDecodeError::RehydrateFailed(format!(
                            "actor coordinate restore failed: {e:?}"
                        )),
                    )
                })?;

            if let Some(ref q) = vm_quota {
                let proc_table = sim.dir.process_table_bytes().0;
                let atom_alloc = atoms.memory().allocated;
                q.record_cat_alloc(
                    dreamvm_core_heap::quota::QuotaCategory::Processes,
                    proc_table,
                );
                q.record_cat_alloc(dreamvm_core_heap::quota::QuotaCategory::Atom, atom_alloc);
            }

            let mut vm = Self::assemble_from_restored_parts(
                sim,
                Arc::clone(&atoms),
                cs_arc,
                code_path,
                #[cfg(feature = "ets")]
                ets_registry,
                effective_cfg,
                image.kernel_io_ready,
                isolate_state.clone(),
                vm_quota.clone(),
            );
            vm.install_initial_extensions(initial.take().unwrap_or_default())?;
            if preload_boot_support {
                vm.preload_boot_support_modules()?;
            }
            for (bytes, label) in host_beam_modules {
                vm.load_bytes(bytes, label)?;
            }
            if apply_realm && let Some(ref st) = isolate_state {
                st.apply_realm_policies(&mut vm)?;
            }
            // All fallible restore steps succeeded. Advance process-wide watermarks so
            // references, unique integers, and monotonic timestamps minted from here on
            // never collide with or move backward relative to the restored image.
            advance_ref_id_past(image.min_next_ref_id);
            dreamvm_core_heap::clock::advance_unique_past(image.min_next_unique as i64);
            dreamvm_core_heap::clock::advance_monotonic_past_ns(image.min_elapsed_monotonic_ns);
            Ok(vm)
        })
    }
}

pub(crate) fn fresh_os_csprng_u64() -> u64 {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        let mut buf = [0u8; 8];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom")
            && f.read_exact(&mut buf).is_ok()
        {
            return u64::from_le_bytes(buf);
        }
    }
    use std::hash::{BuildHasher as _, Hasher as _};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(0x9E37_79B9_7F4A_7C15);
    h.finish()
}

// ============================================================================
// Compact Binary Reader / Writer & Rust `.rodata` Codegen Helpers
// ============================================================================

/// Whether `name` is registered to a pid that one of `resident_pids` owns.
///
/// A registration the image records for a pid that is not restored with it
/// would otherwise mark a controller the restored VM does not have.
fn registered_to_resident_actor(
    registered_names: &[(u32, RawWord)],
    name: u32,
    resident_pids: impl Iterator<Item = RawWord> + Clone,
) -> bool {
    registered_names
        .iter()
        .any(|&(candidate, pid)| candidate == name && resident_pids.clone().any(|p| p == pid))
}

fn write_bool(out: &mut SnapWriter, v: bool) {
    out.push(u8::from(v));
}

fn write_u32(out: &mut SnapWriter, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_i32(out: &mut SnapWriter, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_u64(out: &mut SnapWriter, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_opt_u32(out: &mut SnapWriter, v: Option<u32>) {
    match v {
        None => write_bool(out, false),
        Some(n) => {
            write_bool(out, true);
            write_u32(out, n);
        }
    }
}

fn write_opt_u64(out: &mut SnapWriter, v: Option<u64>) {
    match v {
        None => write_bool(out, false),
        Some(n) => {
            write_bool(out, true);
            write_u64(out, n);
        }
    }
}

fn write_bytes(out: &mut SnapWriter, b: &[u8]) {
    write_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}

fn write_str(out: &mut SnapWriter, s: &str) {
    write_bytes(out, s.as_bytes());
}

fn write_words(out: &mut SnapWriter, words: &[RawWord]) {
    write_u32(out, words.len() as u32);
    if !out.fits(8 * words.len() as u64) {
        return;
    }
    for &w in words {
        write_u64(out, w.0);
    }
}

fn write_insns(out: &mut SnapWriter, insns: &[Insn]) {
    write_u32(out, insns.len() as u32);
    if !out.fits(8 * insns.len() as u64) {
        return;
    }
    for &i in insns {
        write_u64(out, i.0);
    }
}

fn rehydrate_failed(detail: String) -> crate::core_vm::IsolateBootError {
    crate::core_vm::IsolateBootError::SnapshotDecode(SnapshotDecodeError::RehydrateFailed(detail))
}

/// Fails when bytes remain after `section`, the last one the writer emits.
fn reject_trailing_bytes(cur: &SnapReader<'_>, section: &str) -> Result<(), SnapshotDecodeError> {
    match cur.remaining() {
        0 => Ok(()),
        n => Err(SnapshotDecodeError::CorruptPayload(format!(
            "{n} trailing bytes after the {section}"
        ))),
    }
}

fn write_cold_ids(out: &mut SnapWriter, ids: &[ColdHandleId]) {
    write_u32(out, ids.len() as u32);
    for id in ids {
        write_u32(out, id.slot_idx);
        write_u32(out, id.generation);
        out.push(id.kind as u8);
    }
}

fn write_detached_row_rec(out: &mut SnapWriter, rec: &DetachedRowRecord) {
    write_words(out, &rec.words);
    write_u32(out, rec.bin_indices.len() as u32);
    for &bi in &rec.bin_indices {
        write_u32(out, bi);
    }
    write_cold_ids(out, &rec.cold_ids);
    write_u64(out, rec.root.0);
}

fn read_detached_row_rec(
    cur: &mut SnapReader<'_>,
) -> Result<DetachedRowRecord, SnapshotDecodeError> {
    let words = cur.read_words()?;
    let b_len = cur.read_len(4)?;
    let mut bin_indices = Vec::with_capacity(b_len);
    for _ in 0..b_len {
        bin_indices.push(cur.read_u32()?);
    }
    let cold_ids = cur.read_cold_ids()?;
    let root = RawWord(cur.read_u64()?);
    Ok(DetachedRowRecord {
        words,
        bin_indices,
        cold_ids,
        root,
    })
}

fn encode_cold_descriptor(out: &mut SnapWriter, desc: &BootColdDescriptor) {
    match desc {
        BootColdDescriptor::Counters {
            size,
            stripes,
            values,
        } => {
            out.push(1);
            write_u32(out, *size as u32);
            write_u32(out, *stripes as u32);
            write_u32(out, values.len() as u32);
            for &v in values {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        BootColdDescriptor::Atomics { signed, words } => {
            out.push(2);
            write_bool(out, *signed);
            write_u32(out, words.len() as u32);
            for &v in words {
                write_u64(out, v);
            }
        }
        BootColdDescriptor::CompiledRegex { spec_bytes } => {
            out.push(3);
            write_bytes(out, spec_bytes);
        }
        BootColdDescriptor::PrimBuffer { bytes, locked } => {
            out.push(4);
            write_bool(out, *locked);
            write_bytes(out, bytes);
        }
        BootColdDescriptor::Tty { spec_bytes } => {
            out.push(5);
            write_bytes(out, spec_bytes);
        }
        BootColdDescriptor::CompiledPattern { is_bm, patterns } => {
            out.push(6);
            write_bool(out, *is_bm);
            write_u32(out, patterns.len() as u32);
            for p in patterns {
                write_bytes(out, p);
            }
        }
        BootColdDescriptor::MagicCounters { values } => {
            out.push(7);
            write_u32(out, values.len() as u32);
            for &v in values {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        BootColdDescriptor::MagicAtomics { signed, words } => {
            out.push(8);
            write_bool(out, *signed);
            write_u32(out, words.len() as u32);
            for &v in words {
                write_u64(out, v);
            }
        }
    }
}

fn decode_cold_descriptor(
    cur: &mut SnapReader<'_>,
) -> Result<BootColdDescriptor, SnapshotDecodeError> {
    match cur.read_u8()? {
        1 => {
            let size = cur.read_u32()? as usize;
            let stripes = cur.read_u32()? as usize;
            let n = cur.read_len(8)?;
            let mut values = Vec::with_capacity(n);
            for _ in 0..n {
                values.push(cur.read_u64()? as i64);
            }
            Ok(BootColdDescriptor::Counters {
                size,
                stripes,
                values,
            })
        }
        2 => {
            let signed = cur.read_bool()?;
            let n = cur.read_len(8)?;
            let mut words = Vec::with_capacity(n);
            for _ in 0..n {
                words.push(cur.read_u64()?);
            }
            Ok(BootColdDescriptor::Atomics { signed, words })
        }
        3 => Ok(BootColdDescriptor::CompiledRegex {
            spec_bytes: cur.read_bytes()?,
        }),
        4 => {
            let locked = cur.read_bool()?;
            Ok(BootColdDescriptor::PrimBuffer {
                locked,
                bytes: cur.read_bytes()?,
            })
        }
        5 => Ok(BootColdDescriptor::Tty {
            spec_bytes: cur.read_bytes()?,
        }),
        6 => {
            let is_bm = cur.read_bool()?;
            let n = cur.read_len(4)?;
            let mut patterns = Vec::with_capacity(n);
            for _ in 0..n {
                patterns.push(cur.read_bytes()?);
            }
            Ok(BootColdDescriptor::CompiledPattern { is_bm, patterns })
        }
        7 => {
            let n = cur.read_len(8)?;
            let mut values = Vec::with_capacity(n);
            for _ in 0..n {
                values.push(cur.read_u64()? as i64);
            }
            Ok(BootColdDescriptor::MagicCounters { values })
        }
        8 => {
            let signed = cur.read_bool()?;
            let n = cur.read_len(8)?;
            let mut words = Vec::with_capacity(n);
            for _ in 0..n {
                words.push(cur.read_u64()?);
            }
            Ok(BootColdDescriptor::MagicAtomics { signed, words })
        }
        tag => Err(SnapshotDecodeError::CorruptPayload(format!(
            "unknown BootColdDescriptor tag {tag}"
        ))),
    }
}

fn encode_ets_table_rec(out: &mut SnapWriter, t: &EtsTableRecord) {
    write_u64(out, t.id_num);
    write_u64(out, t.tid_ref_id);
    out.push(t.table_type_code);
    write_bool(out, t.named_table);
    write_u32(out, t.name_atom);
    write_u64(out, t.owner_pid.0);
    out.push(t.access_code);
    write_bool(out, t.initial_private);
    write_u64(out, t.keypos_1based as u64);
    write_bool(out, t.read_concurrency);
    let (wc_tag, wc_locks) = t.write_concurrency_code;
    out.push(wc_tag);
    if wc_tag == 3 {
        write_u32(out, wc_locks);
    }
    write_bool(out, t.compressed);
    write_bool(out, t.decentralized_counters);
    match &t.heir {
        None => write_bool(out, false),
        Some((hp, opt_r)) => {
            write_bool(out, true);
            write_u64(out, hp.0);
            match opt_r {
                None => write_bool(out, false),
                Some(r) => {
                    write_bool(out, true);
                    write_detached_row_rec(out, r);
                }
            }
        }
    }
    write_u32(out, t.fixation.processes.len() as u32);
    for &(pid, cnt) in &t.fixation.processes {
        write_u64(out, pid.0);
        write_u32(out, cnt);
    }
    match t.fixation.first_fix_unix_micros {
        None => write_bool(out, false),
        Some(v) => {
            write_bool(out, true);
            write_u64(out, v);
        }
    }
    match t.fixation.first_fix_monotonic_nanos {
        None => write_bool(out, false),
        Some(v) => {
            write_bool(out, true);
            write_u64(out, v as u64);
        }
    }
    write_u32(out, t.rows.len() as u32);
    for r in &t.rows {
        write_detached_row_rec(out, r);
    }
}

fn decode_ets_table_rec(cur: &mut SnapReader<'_>) -> Result<EtsTableRecord, SnapshotDecodeError> {
    let id_num = cur.read_u64()?;
    let tid_ref_id = cur.read_u64()?;
    let table_type_code = match cur.read_u8()? {
        v @ 0..=3 => v,
        v => {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "bad EtsTableType {v}"
            )));
        }
    };
    let named_table = cur.read_bool()?;
    let name_atom = cur.read_u32()?;
    let owner_pid = RawWord(cur.read_u64()?);
    let access_code = match cur.read_u8()? {
        v @ 0..=2 => v,
        v => {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "bad AccessMode {v}"
            )));
        }
    };
    let initial_private = cur.read_bool()?;
    let keypos_1based = usize::try_from(cur.read_u64()?).map_err(|_| {
        SnapshotDecodeError::CorruptPayload("ETS key position exceeds usize".to_owned())
    })?;
    let read_concurrency = cur.read_bool()?;
    let write_concurrency_code = match cur.read_u8()? {
        v @ 0..=2 => (v, 0),
        3 => (3, cur.read_u32()?),
        v => {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "bad WriteConcurrency {v}"
            )));
        }
    };
    let compressed = cur.read_bool()?;
    let decentralized_counters = cur.read_bool()?;
    let heir = if cur.read_bool()? {
        let hp = RawWord(cur.read_u64()?);
        let r = if cur.read_bool()? {
            Some(read_detached_row_rec(cur)?)
        } else {
            None
        };
        Some((hp, r))
    } else {
        None
    };
    let fix_len = cur.read_len(12)?;
    let mut fix_procs = Vec::with_capacity(fix_len);
    for _ in 0..fix_len {
        let pid = RawWord(cur.read_u64()?);
        if pid.as_pid().is_none() {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "ETS fixation entry is not a valid local PID: {:#x}",
                pid.0
            )));
        }
        let cnt = cur.read_u32()?;
        fix_procs.push((pid, cnt));
    }
    let first_fix_unix_micros = if cur.read_bool()? {
        Some(cur.read_u64()?)
    } else {
        None
    };
    let first_fix_monotonic_nanos = if cur.read_bool()? {
        Some(cur.read_u64()? as i64)
    } else {
        None
    };
    let fixation = EtsFixationRecord {
        processes: fix_procs,
        first_fix_unix_micros,
        first_fix_monotonic_nanos,
    };
    let r_len = cur.read_len(20)?;
    let mut rows = Vec::with_capacity(r_len);
    for _ in 0..r_len {
        rows.push(read_detached_row_rec(cur)?);
    }
    Ok(EtsTableRecord {
        id_num,
        tid_ref_id,
        table_type_code,
        named_table,
        name_atom,
        owner_pid,
        access_code,
        initial_private,
        keypos_1based,
        read_concurrency,
        write_concurrency_code,
        compressed,
        decentralized_counters,
        heir,
        fixation,
        rows,
    })
}

fn encode_actor_meta(out: &mut SnapWriter, a: &ActorBootRecord) {
    out.extend_from_slice(&a.sched_id.to_le_bytes());
    write_u32(out, a.slot_idx);
    out.extend_from_slice(&a.generation.to_le_bytes());
    match a.initial_call {
        None => write_bool(out, false),
        Some((m, f, ar)) => {
            write_bool(out, true);
            write_u32(out, m);
            write_u32(out, f);
            out.push(ar);
        }
    }
    write_u64(out, a.pid.0);
    out.push(match a.status {
        ActorStatus::Runnable => 0,
        ActorStatus::WaitingRecv => 1,
        ActorStatus::WaitingTimer => 2,
        ActorStatus::Suspended => 3,
        ActorStatus::Completed => 4,
        ActorStatus::Faulted => 5,
        ActorStatus::WaitingNative => 6,
    });
    write_bool(out, a.trap_exit);
    write_u32(out, a.gates);
    write_u32(out, a.pc);
    write_u32(out, a.reds);
    write_u64(out, a.total_reds);
    write_opt_u64(out, a.timer_remaining_ms);
    write_u64(out, a.reply_alias_token);
    write_u32(out, a.msg_head);
    write_u32(out, a.save_cursor);
    for &xw in &a.x {
        write_u64(out, xw.0);
    }
    write_u32(out, a.y_top);
    out.extend_from_slice(&a.x_live.to_le_bytes());
    write_words(out, &a.x_ext);

    write_u32(out, a.bin_slots.len() as u32);
    for opt in &a.bin_slots {
        write_opt_u32(out, *opt);
    }
    write_cold_ids(out, &a.cold_handles);
    write_u64(out, a.group_leader.0);
    write_u32(out, a.process_dict.len() as u32);
    for &(k, v) in &a.process_dict {
        write_u64(out, k.0);
        write_u64(out, v.0);
    }
    write_words(out, &a.mailbox_entries);
    for m in &a.mailbox_markers {
        write_u32(out, m.abs_idx);
        write_u32(out, m.flags_and_hi);
        write_u64(out, m.ref_id);
    }
    write_u32(out, a.mailbox_unread_count);
    write_u32(out, a.mailbox_prio_count);

    write_u32(out, a.monitors.len() as u32);
    for m in &a.monitors {
        write_u64(out, m.monitor_ref);
        write_u64(out, m.observer_pid.0);
        write_u32(out, m.named_target_atom);
    }
    write_words(out, &a.links);
    write_u32(out, a.active_mod_id);

    write_u32(out, a.call_frames.len() as u32);
    for cf in &a.call_frames {
        write_u32(out, cf.caller_mod_id);
        write_u32(out, cf.ret_pc);
        write_u32(out, cf.saved_base);
        out.push(cf.ret_dst);
        out.push(cf.saved_count);
    }
    write_u32(out, a.catch_frames.len() as u32);
    for kf in &a.catch_frames {
        write_u32(out, kf.handler_pc);
        write_u32(out, kf.y_stack_depth);
        write_u32(out, kf.call_depth);
        write_u32(out, kf.mod_id);
        out.push(match kf.kind {
            dreamvm_core_code::CatchKind::LegacyCatch => 0,
            dreamvm_core_code::CatchKind::StructuredTry => 1,
        });
    }
    write_words(out, &a.saved_words);

    match &a.cold_meta {
        None => write_bool(out, false),
        Some(cm) => {
            write_bool(out, true);
            out.extend_from_slice(&cm.bound_scheduler.to_le_bytes());
            out.push(match cm.priority {
                dreamvm_core_actor::ProcessPriority::Max => 0,
                dreamvm_core_actor::ProcessPriority::High => 1,
                dreamvm_core_actor::ProcessPriority::Normal => 2,
                dreamvm_core_actor::ProcessPriority::Low => 3,
            });
            write_bool(out, cm.system_process);
            write_u32(out, cm.outbound_monitors.len() as u32);
            for om in &cm.outbound_monitors {
                write_u64(out, om.monitor_ref);
                write_u64(out, om.target.0);
                write_u32(out, om.name);
            }
            write_u32(out, cm.active_aliases.len() as u32);
            for &al in &cm.active_aliases {
                write_u64(out, al);
            }
            write_u64(out, cm.max_heap.size);
            write_bool(out, cm.max_heap.kill);
            write_bool(out, cm.max_heap.error_logger);
            write_bool(out, cm.max_heap.include_shared_binaries);
            write_bool(out, cm.off_heap_message_queue);
            write_u64(out, cm.min_heap_size);
            write_opt_u32(out, cm.fullsweep_after);
            write_u64(out, cm.min_bin_vheap_size);
            out.push(match cm.hibernated {
                None => 0,
                Some(Hibernation::KeepStack) => 1,
                Some(Hibernation::DiscardStack) => 2,
            });
            write_opt_u32(out, cm.error_handler);
            write_bool(out, cm.sensitive);
        }
    }
}

fn decode_actor_meta(
    cur: &mut SnapReader<'_>,
    actor_index: usize,
) -> Result<ActorBootRecord, SnapshotDecodeError> {
    let sched_id = cur.read_u16()?;
    let slot_idx = cur.read_u32()?;
    let generation = cur.read_u16()?;
    let initial_call = if cur.read_bool()? {
        Some((cur.read_u32()?, cur.read_u32()?, cur.read_u8()?))
    } else {
        None
    };
    let pid = RawWord(cur.read_u64()?);
    let status = match cur.read_u8()? {
        0 => ActorStatus::Runnable,
        1 => ActorStatus::WaitingRecv,
        2 => ActorStatus::WaitingTimer,
        3 => ActorStatus::Suspended,
        4 => ActorStatus::Completed,
        5 => ActorStatus::Faulted,
        6 => ActorStatus::WaitingNative,
        v => {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "bad ActorStatus {v}"
            )));
        }
    };
    let trap_exit = cur.read_bool()?;
    let gates = cur.read_u32()?;
    let pc = cur.read_u32()?;
    let reds = cur.read_u32()?;
    let total_reds = cur.read_u64()?;
    let timer_remaining_ms = cur.read_opt_u64()?;
    let reply_alias_token = cur.read_u64()?;
    let msg_head = cur.read_u32()?;
    let save_cursor = cur.read_u32()?;
    let mut x = [RawWord::NIL; 6];
    for slot in &mut x {
        *slot = RawWord(cur.read_u64()?);
    }
    let y_top = cur.read_u32()?;
    let x_live = cur.read_u16()?;
    let x_ext = cur.read_words()?;
    // The restored process loads these into its scheduler's register file.
    let max = MAX_X_REGS - INLINE_X_REGS;
    if x_ext.len() > max {
        return Err(SnapshotDecodeError::XRegisterWindowTooWide {
            actor_index,
            words: x_ext.len(),
            max,
        });
    }

    let bs_len = cur.read_len(1)?;
    let mut bin_slots = Vec::with_capacity(bs_len);
    for _ in 0..bs_len {
        bin_slots.push(cur.read_opt_u32()?);
    }
    let cold_handles = cur.read_cold_ids()?;
    let group_leader = RawWord(cur.read_u64()?);
    let pd_len = cur.read_len(16)?;
    let mut process_dict = Vec::with_capacity(pd_len);
    for _ in 0..pd_len {
        process_dict.push((RawWord(cur.read_u64()?), RawWord(cur.read_u64()?)));
    }
    let mailbox_entries = cur.read_words()?;
    let mut mailbox_markers = [RecvMarkerSlot::default(); RECV_MARKER_SLOTS];
    for m in &mut mailbox_markers {
        m.abs_idx = cur.read_u32()?;
        m.flags_and_hi = cur.read_u32()?;
        m.ref_id = cur.read_u64()?;
    }
    let mailbox_unread_count = cur.read_u32()?;
    let mailbox_prio_count = cur.read_u32()?;

    let mon_len = cur.read_len(20)?;
    let mut monitors = Vec::with_capacity(mon_len);
    for _ in 0..mon_len {
        monitors.push(MonitorEntry {
            monitor_ref: cur.read_u64()?,
            observer_pid: RawWord(cur.read_u64()?),
            named_target_atom: cur.read_u32()?,
        });
    }
    let links = cur.read_words()?;
    let active_mod_id = cur.read_u32()?;

    let cf_len = cur.read_len(14)?;
    let mut call_frames = Vec::with_capacity(cf_len);
    for _ in 0..cf_len {
        call_frames.push(CallFrame {
            caller_mod_id: cur.read_u32()?,
            ret_pc: cur.read_u32()?,
            saved_base: cur.read_u32()?,
            ret_dst: cur.read_u8()?,
            saved_count: cur.read_u8()?,
        });
    }
    let kf_len = cur.read_len(17)?;
    let mut catch_frames = Vec::with_capacity(kf_len);
    for _ in 0..kf_len {
        catch_frames.push(CatchFrame {
            handler_pc: cur.read_u32()?,
            y_stack_depth: cur.read_u32()?,
            call_depth: cur.read_u32()?,
            mod_id: cur.read_u32()?,
            kind: match cur.read_u8()? {
                0 => dreamvm_core_code::CatchKind::LegacyCatch,
                1 => dreamvm_core_code::CatchKind::StructuredTry,
                v => {
                    return Err(SnapshotDecodeError::CorruptPayload(format!(
                        "bad catch kind {v}"
                    )));
                }
            },
        });
    }
    let saved_words = cur.read_words()?;

    let cold_meta = if cur.read_bool()? {
        let bound_scheduler = cur.read_u16()?;
        let priority = match cur.read_u8()? {
            0 => dreamvm_core_actor::ProcessPriority::Max,
            1 => dreamvm_core_actor::ProcessPriority::High,
            2 => dreamvm_core_actor::ProcessPriority::Normal,
            3 => dreamvm_core_actor::ProcessPriority::Low,
            v => {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "bad process priority {v}"
                )));
            }
        };
        let system_process = cur.read_bool()?;
        let om_len = cur.read_len(20)?;
        let mut outbound_monitors = Vec::with_capacity(om_len);
        for _ in 0..om_len {
            outbound_monitors.push(OriginMonitor {
                monitor_ref: cur.read_u64()?,
                target: RawWord(cur.read_u64()?),
                name: cur.read_u32()?,
            });
        }
        let al_len = cur.read_len(8)?;
        let mut active_aliases = Vec::with_capacity(al_len);
        for _ in 0..al_len {
            active_aliases.push(cur.read_u64()?);
        }
        let max_heap = MaxHeapSize {
            size: cur.read_u64()?,
            kill: cur.read_bool()?,
            error_logger: cur.read_bool()?,
            include_shared_binaries: cur.read_bool()?,
        };
        let off_heap_message_queue = cur.read_bool()?;
        let min_heap_size = cur.read_u64()?;
        let fullsweep_after = cur.read_opt_u32()?;
        let min_bin_vheap_size = cur.read_u64()?;
        let hibernated = match cur.read_u8()? {
            0 => None,
            1 => Some(Hibernation::KeepStack),
            2 => Some(Hibernation::DiscardStack),
            other => {
                return Err(SnapshotDecodeError::CorruptPayload(format!(
                    "unknown hibernation kind {other}"
                )));
            }
        };
        let error_handler = cur.read_opt_u32()?;
        let sensitive = cur.read_bool()?;
        Some(ActorColdSnapshotMeta {
            bound_scheduler,
            priority,
            system_process,
            outbound_monitors,
            active_aliases,
            max_heap,
            off_heap_message_queue,
            min_heap_size,
            fullsweep_after,
            min_bin_vheap_size,
            hibernated,
            error_handler,
            sensitive,
        })
    } else {
        None
    };

    Ok(ActorBootRecord {
        sched_id,
        slot_idx,
        generation,
        initial_call,
        pid,
        status,
        trap_exit,
        gates,
        pc,
        reds,
        total_reds,
        timer_remaining_ms,
        reply_alias_token,
        msg_head,
        save_cursor,
        x,
        y_top,
        x_live,
        x_ext,
        old_words: WordsBacking::Static(&[]),
        bin_slots,
        cold_handles,
        group_leader,
        process_dict,
        mailbox_entries,
        mailbox_markers,
        mailbox_unread_count,
        mailbox_prio_count,
        monitors,
        links,
        active_mod_id,
        call_frames,
        catch_frames,
        saved_words,
        cold_meta,
    })
}

struct SnapReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> SnapReader<'a> {
    const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], SnapshotDecodeError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| SnapshotDecodeError::CorruptPayload("offset overflow".to_owned()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| SnapshotDecodeError::CorruptPayload("unexpected EOF".to_owned()))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, SnapshotDecodeError> {
        Ok(self.take(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool, SnapshotDecodeError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(SnapshotDecodeError::CorruptPayload(format!(
                "bad boolean byte {v}"
            ))),
        }
    }

    fn read_u16(&mut self) -> Result<u16, SnapshotDecodeError> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, SnapshotDecodeError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, SnapshotDecodeError> {
        let s = self.take(4)?;
        Ok(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, SnapshotDecodeError> {
        let s = self.take(8)?;
        Ok(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn read_opt_u32(&mut self) -> Result<Option<u32>, SnapshotDecodeError> {
        if self.read_bool()? {
            Ok(Some(self.read_u32()?))
        } else {
            Ok(None)
        }
    }

    fn read_opt_u64(&mut self) -> Result<Option<u64>, SnapshotDecodeError> {
        if self.read_bool()? {
            Ok(Some(self.read_u64()?))
        } else {
            Ok(None)
        }
    }

    fn read_arr16(&mut self) -> Result<[u8; 16], SnapshotDecodeError> {
        let s = self.take(16)?;
        let mut out = [0u8; 16];
        out.copy_from_slice(s);
        Ok(out)
    }

    fn read_bytes(&mut self) -> Result<Vec<u8>, SnapshotDecodeError> {
        let len = self.read_u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }

    fn read_str(&mut self) -> Result<String, SnapshotDecodeError> {
        let bytes = self.read_bytes()?;
        String::from_utf8(bytes)
            .map_err(|e| SnapshotDecodeError::CorruptPayload(format!("invalid UTF-8: {e}")))
    }

    fn read_words(&mut self) -> Result<Vec<RawWord>, SnapshotDecodeError> {
        let len = self.read_u32()? as usize;
        let bytes = self.take(len.checked_mul(8).ok_or_else(|| {
            SnapshotDecodeError::CorruptPayload("words length overflow".to_owned())
        })?)?;
        let mut out = Vec::with_capacity(len);
        for chunk in bytes.as_chunks::<8>().0 {
            out.push(RawWord(u64::from_le_bytes(*chunk)));
        }
        Ok(out)
    }

    fn read_code_slice_insns(&mut self) -> Result<CodeSlice<Insn>, SnapshotDecodeError> {
        let len = self.read_u32()? as usize;
        let bytes = self.take(len.checked_mul(8).ok_or_else(|| {
            SnapshotDecodeError::CorruptPayload("insns length overflow".to_owned())
        })?)?;
        let mut out: Vec<Insn, OriginAlloc<dreamvm_core_heap::origin_alloc::Code>> =
            Vec::with_capacity_in(
                len,
                OriginAlloc::<dreamvm_core_heap::origin_alloc::Code>::new(),
            );
        for chunk in bytes.as_chunks::<8>().0 {
            out.push(Insn(u64::from_le_bytes(*chunk)));
        }
        Ok(CodeSlice::from_boxed(out.into_boxed_slice()))
    }

    #[inline]
    const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    #[inline]
    fn read_len(&mut self, min_elem_bytes: usize) -> Result<usize, SnapshotDecodeError> {
        let n = self.read_u32()? as usize;
        let needed = n.checked_mul(min_elem_bytes.max(1)).ok_or_else(|| {
            SnapshotDecodeError::CorruptPayload("collection length overflow".to_owned())
        })?;
        if needed > self.remaining() {
            return Err(SnapshotDecodeError::CorruptPayload(format!(
                "collection length {n} (min {needed} bytes) exceeds remaining {} bytes",
                self.remaining()
            )));
        }
        Ok(n)
    }

    fn read_cold_ids(&mut self) -> Result<Vec<ColdHandleId>, SnapshotDecodeError> {
        let len = self.read_len(9)?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let slot_idx = self.read_u32()?;
            let generation = self.read_u32()?;
            let kind_byte = self.read_u8()?;
            let kind = dreamvm_core_heap::cold_resources::ColdKind::from_u8(kind_byte).ok_or_else(
                || SnapshotDecodeError::CorruptPayload(format!("invalid ColdKind {kind_byte}")),
            )?;
            out.push(ColdHandleId {
                slot_idx,
                generation,
                kind,
            });
        }
        Ok(out)
    }
}

fn write_rust_aligned_bytes(out: &mut String, name: &str, bytes: &[u8]) {
    use std::fmt::Write as _;
    let _ = writeln!(
        out,
        "static {name}: AlignedBytes<{}> = AlignedBytes([",
        bytes.len()
    );
    for chunk in bytes.chunks(24) {
        out.push_str("    ");
        for b in chunk {
            let _ = write!(out, "{b},");
        }
        out.push('\n');
    }
    let _ = writeln!(out, "]);\n");
}

fn write_rust_aligned_words(out: &mut String, name: &str, words: &[RawWord]) {
    use std::fmt::Write as _;
    let _ = writeln!(
        out,
        "static {name}: AlignedWords<{}> = AlignedWords([",
        words.len()
    );
    for chunk in words.chunks(6) {
        out.push_str("    ");
        for w in chunk {
            let _ = write!(out, "RawWord({:#x}),", w.0);
        }
        out.push('\n');
    }
    let _ = writeln!(out, "]);\n");
}

fn write_rust_aligned_insns(out: &mut String, name: &str, insns: &[Insn]) {
    use std::fmt::Write as _;
    let _ = writeln!(
        out,
        "static {name}: AlignedInsns<{}> = AlignedInsns([",
        insns.len()
    );
    for chunk in insns.chunks(6) {
        out.push_str("    ");
        for i in chunk {
            let _ = write!(out, "Insn({:#x}),", i.0);
        }
        out.push('\n');
    }
    let _ = writeln!(out, "]);\n");
}

fn alloc_code_slice_copy<T: Copy>(items: &[T]) -> Box<[T], OriginAlloc<Code>> {
    let mut vec = Vec::with_capacity_in(items.len(), OriginAlloc::new());
    vec.extend_from_slice(items);
    vec.into_boxed_slice()
}

/// Symmetrically reconciles NIF/BIF function-entry stubs in one restored
/// [`CodeModule`] against `is_linked(fun_name, arity)`:
///
/// 1. Reverts any previously patched [`NifStubEntry`] whose native function is
///    no longer linked (or declines to Erlang) in this executable, restoring
///    its original Erlang entry instruction.
/// 2. Patches any function entry whose native function IS linked in this
///    executable (for example, user `[rust]` `#[bif]` / `#[rustler::nif]`
///    exports that were not linked into the build host during snapshot capture)
///    so local calls and local funs route through the live native export
///    instead of running an unpatched `erlang:nif_error/1` stub.
///
/// Updating `code.nif_stub_entries` automatically updates `code.aot_key()`.
fn reconcile_nif_stubs_with(
    code: &mut CodeModule,
    module_name: &str,
    atoms: &FrozenAtomBase,
    is_linked: impl Fn(&str, u8) -> bool,
) {
    if !code.nif_stub_entries.is_empty() {
        code.unpatch_unlinked_nif_stubs(|fun_atom, arity| {
            atoms.get_str(fun_atom).is_some_and(|name| {
                is_linked(name, arity)
                    && !dreamvm_core_bif::CoreBifRegistry::declines_to_erlang(
                        module_name,
                        name,
                        arity,
                    )
            })
        });
    }

    if module_name == "erlang" {
        return;
    }

    let mut to_patch: Vec<(u32, u8, u32)> = Vec::new();
    for fd in code.functions.iter() {
        if code.on_load_entry_pc == Some(fd.entry_pc) {
            continue;
        }
        let Some(fun_name) = atoms.get_str(fd.fun_atom) else {
            continue;
        };
        if dreamvm_core_bif::CoreBifRegistry::declines_to_erlang(module_name, fun_name, fd.arity) {
            continue;
        }
        if !is_linked(fun_name, fd.arity) {
            continue;
        }
        if code
            .nif_stub_entries
            .iter()
            .any(|e| e.fun_atom == fd.fun_atom && e.arity == fd.arity)
        {
            continue;
        }
        let ep = fd.entry_pc as usize;
        let patch_pc = if code
            .insns
            .as_ref()
            .get(ep)
            .is_some_and(|i| i.op_byte() == Opcode::BCoverageFunc as u8)
        {
            ep + 1
        } else {
            ep
        };
        if let Some(existing) = code.insns.as_ref().get(patch_pc) {
            // Skip entries already rewritten as kernel BIF stubs at load time.
            if existing.op_byte() == Opcode::BCallExtOnly as u8 {
                let ext_idx = existing.imm_i32() as usize;
                if code.ext_calls.get(ext_idx).is_some_and(|d| {
                    d.mod_atom == code.name_atom && d.fun_atom == fd.fun_atom && d.arity == fd.arity
                }) {
                    continue;
                }
            }
            to_patch.push((fd.fun_atom, fd.arity, patch_pc as u32));
        }
    }

    if to_patch.is_empty() {
        return;
    }

    let mut insns = code.insns.as_ref().to_vec();
    let mut ext_calls = code.ext_calls.to_vec();
    let mut ext_call_inline_kinds = code.ext_call_inline_kinds.to_vec();
    let mut export_ics_len = code.export_ics.len();
    let mut bif_ic_keys: Vec<u64> = code.bif_ics.iter().map(|ic| ic.arity_and_name).collect();
    let mut nif_stub_entries = code.nif_stub_entries.to_vec();
    let mut added_ext = false;

    for (fun_atom, arity, patch_pc) in to_patch {
        let Some(slot) = insns.get_mut(patch_pc as usize) else {
            continue;
        };
        let ext_idx = if let Some(pos) = ext_calls.iter().position(|d| {
            d.mod_atom == code.name_atom && d.fun_atom == fun_atom && d.arity == arity
        }) {
            pos as u32
        } else {
            let export_ic_idx = export_ics_len as u32;
            export_ics_len += 1;
            let bif_ic_idx = bif_ic_keys.len() as u32;
            let mfa_packed =
                ((code.name_atom as u64) << 32) | ((fun_atom as u64) << 8) | (arity as u64);
            bif_ic_keys.push(mfa_packed);
            let idx = ext_calls.len() as u32;
            ext_calls.push(ExtCallDesc {
                mod_atom: code.name_atom,
                fun_atom,
                arity,
                export_ic_idx,
                bif_ic_idx,
            });
            ext_call_inline_kinds.push(ExtCallInlineKind::None);
            added_ext = true;
            idx
        };

        nif_stub_entries.push(NifStubEntry {
            pc: patch_pc,
            fun_atom,
            arity,
            original: *slot,
        });
        *slot = Insn::pack_ri32(Opcode::BCallExtOnly, 0, u16::from(arity), ext_idx);
    }

    nif_stub_entries.sort_by_key(|entry| entry.pc);
    code.insns = CodeSlice::from_slice(&insns);
    code.nif_stub_entries = alloc_code_slice_copy(&nif_stub_entries);
    if added_ext {
        code.ext_calls = alloc_code_slice_copy(&ext_calls);
        code.ext_call_inline_kinds = alloc_code_slice_copy(&ext_call_inline_kinds);
        let mut export_ics = Vec::with_capacity_in(export_ics_len, OriginAlloc::new());
        for _ in 0..export_ics_len {
            export_ics.push(ExportIC::new());
        }
        code.export_ics = export_ics.into_boxed_slice();
        code.ic_count = export_ics_len;
        let mut bif_ics = Vec::with_capacity_in(bif_ic_keys.len(), OriginAlloc::new());
        for key in bif_ic_keys {
            bif_ics.push(BifIC::new(key));
        }
        code.bif_ics = bif_ics.into_boxed_slice();
    }
}

/// Symmetrically reconciles NIF/BIF function-entry stubs across all restored
/// snapshot modules against the live [`dreamvm_core_bif::CoreBifRegistry`].
fn reconcile_nif_stubs(modules: &mut [Option<Arc<CodeModule>>], atoms: &FrozenAtomBase) {
    for module in modules.iter_mut().flatten() {
        let Some(module_name) = atoms.get_str(module.name_atom) else {
            continue;
        };
        // The template decoded these modules and holds their only references.
        if let Some(code) = Arc::get_mut(module) {
            reconcile_nif_stubs_with(code, module_name, atoms, |fun_name, arity| {
                dreamvm_core_bif::CoreBifRegistry::resolve_by_names(module_name, fun_name, arity)
                    .is_some()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope_with_fun_generation(watermark: u64, module_id: u32, fun_id: u32) -> Vec<u8> {
        let mut envelope = SnapWriter::default();
        write_u64(&mut envelope, watermark);
        write_u64(&mut envelope, 1); // Unique-integer watermark
        write_u64(&mut envelope, 1); // Monotonic-clock watermark
        envelope.extend_from_slice(&[0, 0]); // I/O flags
        write_u64(&mut envelope, 0); // Code epoch
        write_u32(&mut envelope, 2); // Generation 1 may be a hole.
        write_u32(&mut envelope, 0); // Atoms
        write_u32(&mut envelope, 1); // Modules
        write_u32(&mut envelope, module_id);
        write_u32(&mut envelope, 0); // Module metadata bytes
        for _ in 0..4 {
            write_u32(&mut envelope, 0); // Module atoms, slots, export stubs, fun entries
        }
        write_u32(&mut envelope, 1); // Fun identities
        write_u32(&mut envelope, fun_id);
        write_u32(&mut envelope, 0); // Fun module atom
        envelope.extend_from_slice(&[0; 16]); // Fun module MD5
        write_u32(&mut envelope, 0); // Lambdas
        // Empty remaining collections, unset flags and options, the default
        // `system_logger`, and zero ETS next ID.
        envelope.extend_from_slice(&[0; 5 * 4 + 5 + 8 + 3 * 4 + 8 + 3 * 4]);
        envelope.finish().unwrap()
    }

    #[test]
    fn snapshot_roundtrips_current_origins_and_deleted_slots() {
        use crate::core_vm::ExecOutcome;

        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..VmIsolateConfig::default()
        });
        let atom = |name| erly_etf::Term::Atom(erly_symbols::Atom::known(name));
        let list = |elements| erly_etf::Term::List {
            elements,
            tail: Box::new(erly_etf::Term::Nil),
        };
        let large = dreamvm_core_heap::bigint::BigInt::from(-1) << 80usize;
        let entries = [
            (
                "bundle_calc",
                "bundle_calc",
                list(vec![erly_etf::Term::SmallInteger(b'a')]),
            ),
            ("iso_probe", "iso_probe_a", atom("cover_compiled")),
            (
                "arith",
                "arith",
                list(vec![erly_etf::Term::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Negative,
                    digits: large.to_bytes_le().1,
                })]),
            ),
        ];
        for (module, fixture, name) in entries {
            let beam = dreamvm_test_support::fixtures::fixture_bytes(fixture);
            assert_eq!(
                vm.run_scheduled_etf(
                    "code",
                    "load_binary",
                    &[atom(module), name, erly_etf::Term::Binary(beam.to_vec())],
                )
                .unwrap(),
                ExecOutcome::Value(erly_etf::Term::Tuple(vec![atom("module"), atom(module)])),
            );
        }
        let deleted = "dreamvm_user_io";
        vm.load_bytes(
            dreamvm_core_exec::DREAMVM_USER_IO_BEAM,
            "dreamvm_user_io.beam",
        )
        .unwrap();
        assert_eq!(
            vm.run_scheduled_etf("erlang", "delete_module", &[atom(deleted)])
                .unwrap(),
            ExecOutcome::Value(atom("true")),
        );

        let image = vm.capture_snapshot_before_listen().unwrap();
        let mut bytes = image.to_bytes();
        let decoded = PrevalidatedBootImage::from_bytes(&bytes).unwrap();
        assert_eq!(decoded.slots, image.slots);
        let restored = VmIsolate::from_snapshot(&decoded).unwrap();
        let cs = restored.code_server();
        let atom_id = |name| restored.atoms().intern(name);
        assert_eq!(
            cs.load_origin(atom_id("bundle_calc")),
            Some(LoadOrigin::File("a".into()))
        );
        assert_eq!(
            cs.load_origin(atom_id("iso_probe")),
            Some(LoadOrigin::Marker(atom_id("cover_compiled")))
        );
        assert_eq!(
            cs.load_origin(atom_id("arith")),
            Some(LoadOrigin::IntList(vec![large]))
        );
        let deleted = atom_id(deleted);
        assert!(cs.was_loaded(deleted));
        assert!(cs.get_active(deleted).is_none());
        assert_eq!(cs.load_origin(deleted), None);

        let previous_version = SNAPSHOT_FORMAT_VERSION - 1;
        bytes[12..16].copy_from_slice(&previous_version.to_le_bytes());
        assert!(matches!(
            PrevalidatedBootImage::from_bytes(&bytes),
            Err(SnapshotDecodeError::UnsupportedVersion {
                found,
                expected: SNAPSHOT_FORMAT_VERSION
            }) if found == previous_version
        ));
    }

    #[test]
    fn snapshot_validates_reference_watermark_range() {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..VmIsolateConfig::default()
        });
        let captured = vm.capture_snapshot_before_listen().unwrap();
        let watermark = captured.min_next_ref_id();
        let valid = captured.to_bytes();
        let decoded = PrevalidatedBootImage::from_bytes(&valid).unwrap();
        assert_eq!(decoded.min_next_ref_id(), watermark);
        assert!(VmIsolate::from_snapshot(&decoded).is_ok());
        let decode_with_watermark = |watermark: u64| {
            let mut bytes = valid.clone();
            bytes[48..56].copy_from_slice(&watermark.to_le_bytes());
            let digest = Sha256::digest(&bytes[48..]);
            bytes[16..48].copy_from_slice(&digest);
            PrevalidatedBootImage::from_bytes(&bytes)
        };
        let unaligned = decode_with_watermark(watermark + 1).unwrap();
        assert_eq!(unaligned.min_next_ref_id(), watermark + 1);
        assert!(VmIsolate::from_snapshot(&unaligned).is_ok());

        // Restoring an image whose floor lies past this thread's cached
        // allocator block moves the next reference past the floor.
        let primed = dreamvm_core_word::alloc_ref_id();
        let floor = current_ref_id_watermark() + 1;
        assert!(primed < floor);
        let raised = decode_with_watermark(floor).unwrap();
        assert!(VmIsolate::from_snapshot(&raised).is_ok());
        let next = dreamvm_core_word::alloc_ref_id();
        assert!(
            next >= floor,
            "reference {next} is below the restored floor {floor}"
        );
        for watermark in [0, REF_ID_LIMIT / 2 + 1, REF_ID_LIMIT, u64::MAX] {
            let result = decode_with_watermark(watermark);
            assert!(
                matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                    if reason.contains("reference watermark")),
                "watermark {watermark}: {result:?}",
            );
        }
    }

    /// Restored processes hold unique integers issued before the capture, so a
    /// restored VM issues only integers past the image's watermark.
    #[test]
    fn snapshot_restore_moves_unique_integers_past_the_image() {
        use dreamvm_core_heap::clock::{next_monotonic_unique, unique_watermark};
        let valid = small_capture().to_bytes();
        assert!(
            PrevalidatedBootImage::from_bytes(&valid)
                .unwrap()
                .min_next_unique
                >= 1
        );
        let decode_with_watermark = |watermark: u64| {
            let mut bytes = valid.clone();
            bytes[56..64].copy_from_slice(&watermark.to_le_bytes());
            let digest = Sha256::digest(&bytes[48..]);
            bytes[16..48].copy_from_slice(&digest);
            PrevalidatedBootImage::from_bytes(&bytes)
        };

        let floor = unique_watermark() + 4096;
        let raised = decode_with_watermark(floor as u64).unwrap();
        assert_eq!(raised.min_next_unique, floor as u64);
        assert!(VmIsolate::from_snapshot(&raised).is_ok());
        let next = next_monotonic_unique();
        assert!(
            next >= floor,
            "unique integer {next} is below the restored floor {floor}"
        );
        for watermark in [0, i64::MAX as u64 / 2 + 1, u64::MAX] {
            let result = decode_with_watermark(watermark);
            assert!(
                matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                    if reason.contains("unique-integer watermark")),
                "watermark {watermark}: {result:?}",
            );
        }
    }

    /// A capture holding one loaded module and no resident processes.
    fn small_capture() -> PrevalidatedBootImage {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..VmIsolateConfig::default()
        });
        vm.load_bytes(
            dreamvm_core_exec::DREAMVM_USER_IO_BEAM,
            "dreamvm_user_io.beam",
        )
        .unwrap();
        vm.capture_snapshot_before_listen().unwrap()
    }

    #[test]
    fn snapshot_decode_rejects_inconsistent_module_slots() {
        let mut image = small_capture();
        let index = image
            .slots
            .iter()
            .position(|slot| slot.curr_mod_id.is_some())
            .expect("captured a loaded module");
        let current = image.slots[index].curr_mod_id;
        for (curr_mod_id, was_loaded, origin) in [
            (current, false, None),
            (None, true, Some(LoadOrigin::File("stale.beam".into()))),
        ] {
            let slot = &mut image.slots[index];
            slot.curr_mod_id = curr_mod_id;
            slot.was_loaded = was_loaded;
            slot.origin = origin;
            let result = PrevalidatedBootImage::from_bytes(&image.to_bytes());
            assert!(
                matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                    if reason.contains("invalid module slot")),
                "{result:?}",
            );
        }
    }

    #[test]
    fn snapshot_decode_rejects_a_repeated_cold_descriptor_identity() {
        let mut image = small_capture();
        let id = ColdHandleId {
            slot_idx: 3,
            generation: 1,
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
        };
        let descriptor = BootColdDescriptor::PrimBuffer {
            bytes: Vec::new(),
            locked: false,
        };
        image.cold_descriptors = vec![(id, descriptor.clone()), (id, descriptor)];
        let result = PrevalidatedBootImage::from_bytes(&image.to_bytes());
        assert!(
            matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                if reason.contains("duplicate cold descriptor (slot=3, gen=1)")),
            "{result:?}",
        );
    }

    #[test]
    fn snapshot_decode_rejects_two_cold_owners_of_one_slot() {
        use dreamvm_core_heap::cold_resources::ColdKind;
        let descriptor = BootColdDescriptor::PrimBuffer {
            bytes: Vec::new(),
            locked: false,
        };
        let id = |generation, kind| ColdHandleId {
            slot_idx: 3,
            generation,
            kind,
        };
        let mut image = small_capture();
        image.cold_descriptors = vec![
            (id(1, ColdKind::Resource), descriptor.clone()),
            (id(2, ColdKind::Resource), descriptor.clone()),
        ];
        let result = PrevalidatedBootImage::from_bytes(&image.to_bytes());
        assert!(
            matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                if reason.contains("duplicate cold descriptor (slot=3, gen=2)")),
            "{result:?}",
        );
        image.cold_descriptors = vec![
            (id(1, ColdKind::Resource), descriptor.clone()),
            (id(1, ColdKind::MagicRef), descriptor),
        ];
        assert!(PrevalidatedBootImage::from_bytes(&image.to_bytes()).is_err());
    }

    #[test]
    fn snapshot_decode_rejects_a_repeated_module_id_on_both_input_paths() {
        let mut image = small_capture();
        let repeated = image.modules[0].clone();
        let reason = format!("duplicate module id {}", repeated.mod_id);
        image.modules.push(repeated);
        let from_bytes = PrevalidatedBootImage::from_bytes(&image.to_bytes());
        let mut envelope = SnapWriter::default();
        image.encode_envelope_into(&mut envelope);
        let from_envelope = PrevalidatedBootImage::decode_envelope_only(&envelope);
        for result in [from_bytes, from_envelope] {
            assert!(
                matches!(&result, Err(SnapshotDecodeError::CorruptPayload(r)) if r.contains(&reason)),
                "{result:?}",
            );
        }
    }

    #[test]
    fn snapshot_decode_rejects_conflicting_registered_name_bindings() {
        let mut image = small_capture();
        image.registered_names = vec![(7, RawWord(0x10)), (7, RawWord(0x20))];
        let result = PrevalidatedBootImage::from_bytes(&image.to_bytes());
        assert!(
            matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                if reason.contains("duplicate registered name (atom=7)")),
            "{result:?}",
        );
        image.registered_names = vec![(7, RawWord(0x10)), (8, RawWord(0x10))];
        let result = PrevalidatedBootImage::from_bytes(&image.to_bytes());
        assert!(
            matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                if reason.contains("two names")),
            "{result:?}",
        );
    }

    #[test]
    fn a_registered_controller_needs_a_resident_actor_with_that_pid() {
        let (name, other) = (7_u32, 8_u32);
        let (resident, absent) = (RawWord(0x10), RawWord(0x20));
        let registered = [(name, absent), (other, resident)];
        let resident_pids = [resident];
        // The name is registered, but to a pid the image does not restore; and
        // a resident pid is registered under a different name.
        assert!(!registered_to_resident_actor(
            &registered,
            name,
            resident_pids.iter().copied()
        ));
        assert!(registered_to_resident_actor(
            &[(name, resident)],
            name,
            resident_pids.iter().copied()
        ));
    }

    #[test]
    fn payload_extent_is_bounded_by_the_length_prefix_width() {
        assert_eq!(check_payload_extent(0), Ok(()));
        assert_eq!(check_payload_extent(u64::from(u32::MAX)), Ok(()));
        assert_eq!(
            check_payload_extent(u64::from(u32::MAX) + 1),
            Err(SnapshotEncodeError::PayloadTooLarge {
                bytes: u64::from(u32::MAX) + 1
            })
        );
    }

    #[test]
    fn the_payload_writer_refuses_an_oversized_write_without_allocating_it() {
        let mut out = SnapWriter::default();
        out.extend_from_slice(b"abc");
        // A bulk write that cannot fit is refused from its length alone.
        assert!(!out.fits(MAX_SNAPSHOT_PAYLOAD_BYTES));
        out.extend_from_slice(b"def");
        assert_eq!(out.buf, b"abc");
        assert_eq!(
            out.finish(),
            Err(SnapshotEncodeError::PayloadTooLarge {
                bytes: MAX_SNAPSHOT_PAYLOAD_BYTES + 3
            })
        );
        let mut exact = SnapWriter::default();
        assert!(exact.fits(MAX_SNAPSHOT_PAYLOAD_BYTES));
        assert_eq!(exact.finish(), Ok(Vec::new()));
    }

    #[test]
    fn snapshot_decode_rejects_bytes_after_the_last_section() {
        let captured = small_capture();
        let mut bytes = captured.to_bytes();
        assert!(PrevalidatedBootImage::from_bytes(&bytes).is_ok());
        bytes.push(0);
        let digest = Sha256::digest(&bytes[48..]);
        bytes[16..48].copy_from_slice(&digest);
        let result = PrevalidatedBootImage::from_bytes(&bytes);
        assert!(
            matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                if reason.contains("1 trailing bytes after the binary pool")),
            "{result:?}",
        );

        let mut envelope = SnapWriter::default();
        captured.encode_envelope_into(&mut envelope);
        assert!(PrevalidatedBootImage::decode_envelope_only(&envelope).is_ok());
        envelope.push(0);
        let result = PrevalidatedBootImage::decode_envelope_only(&envelope);
        assert!(
            matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                if reason.contains("1 trailing bytes after the envelope")),
            "{result:?}",
        );
    }

    #[test]
    fn snapshot_restore_rejects_backing_the_image_does_not_hold() {
        let bytes = small_capture().to_bytes();
        let restore_with = |edit: &dyn Fn(&mut PrevalidatedBootImage)| {
            let mut image = PrevalidatedBootImage::from_bytes(&bytes).unwrap();
            assert!(image.boot_bins.is_empty() && image.cold_descriptors.is_empty());
            // A valid floor above this process's: a rejected image must not raise it.
            let watermark = current_ref_id_watermark();
            image.min_next_ref_id = watermark + 4096;
            edit(&mut image);
            let restored = VmIsolate::from_snapshot(&image);
            assert_eq!(current_ref_id_watermark(), watermark);
            match restored {
                Err(SnapshotDecodeError::RehydrateFailed(reason)) => reason,
                Err(other) => panic!("expected a rehydrate failure, got {other:?}"),
                Ok(_) => panic!("restore must reject an unresolved reference"),
            }
        };
        let missing_cold = ColdHandleId {
            slot_idx: 9,
            generation: 1,
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
        };
        let row = |bin_indices: Vec<u32>, cold_ids: Vec<ColdHandleId>| DetachedRowRecord {
            words: Vec::new(),
            bin_indices,
            cold_ids,
            root: RawWord::NIL,
        };
        let empty_row = row(Vec::new(), Vec::new());

        let reason = restore_with(&|image| {
            image
                .app_env
                .push((0, empty_row.clone(), row(vec![7], Vec::new())));
        });
        assert!(reason.contains("binary pool index 7"), "{reason}");
        let reason = restore_with(&|image| {
            image
                .app_env
                .push((0, row(Vec::new(), vec![missing_cold]), empty_row.clone()));
        });
        assert!(reason.contains("has no descriptor"), "{reason}");
        let reason = restore_with(&|image| image.literal_blocks.push((0, 0, vec![missing_cold])));
        assert!(reason.contains("has no descriptor"), "{reason}");

        // A resident process: a free binary slot is fine, a declared index or
        // cold handle the image does not hold is not.
        let mod_id = PrevalidatedBootImage::from_bytes(&bytes).unwrap().modules[0].mod_id;
        let actor_with =
            |bin_slots: Vec<Option<u32>>, cold_handles: Vec<ColdHandleId>| ActorBootRecord {
                active_mod_id: mod_id,
                bin_slots,
                cold_handles,
                ..idle_actor()
            };
        let reason = restore_with(&|image| {
            image
                .actors
                .push(actor_with(vec![None, Some(7)], Vec::new()))
        });
        assert!(reason.contains("binary pool index 7"), "{reason}");
        let reason = restore_with(&|image| {
            image
                .actors
                .push(actor_with(Vec::new(), vec![missing_cold]))
        });
        assert!(reason.contains("has no descriptor"), "{reason}");
    }

    /// A `prim_buffer` image carries its queued bytes and its `try_lock/1` state as separate
    /// fields, through both the self-contained byte image and the generated static envelope.
    #[test]
    fn snapshot_round_trips_prim_buffer_bytes_and_lock_state() {
        use dreamvm_core_heap::cold_resources::ColdKind;

        let buffers = [
            (b"abc".to_vec(), false),
            (b"abc".to_vec(), true),
            (Vec::new(), true),
            (vec![0, 1, 0], false),
        ];
        let mut captured = small_capture();
        captured.cold_descriptors = buffers
            .iter()
            .enumerate()
            .map(|(slot_idx, (bytes, locked))| {
                let id = ColdHandleId {
                    slot_idx: slot_idx as u32,
                    generation: 0,
                    kind: ColdKind::Resource,
                };
                let desc = BootColdDescriptor::PrimBuffer {
                    bytes: bytes.clone(),
                    locked: *locked,
                };
                (id, desc)
            })
            .collect();

        let from_bytes = PrevalidatedBootImage::from_bytes(&captured.to_bytes()).unwrap();
        assert_eq!(from_bytes.cold_descriptors, captured.cold_descriptors);

        let mut envelope = SnapWriter::default();
        captured.encode_envelope_into(&mut envelope);
        let from_envelope = PrevalidatedBootImage::decode_envelope_only(&envelope).unwrap();
        assert_eq!(from_envelope.cold_descriptors, captured.cold_descriptors);
    }

    /// The previous format stored a `prim_buffer`'s lock state in the last payload byte, which a
    /// current reader would take for queue data, so that image is refused by version.
    #[test]
    fn a_snapshot_from_the_untyped_prim_buffer_format_is_rejected() {
        let mut bytes = small_capture().to_bytes();
        bytes[12..16].copy_from_slice(&10u32.to_le_bytes());
        assert_eq!(
            PrevalidatedBootImage::from_bytes(&bytes).err(),
            Some(SnapshotDecodeError::UnsupportedVersion {
                found: 10,
                expected: SNAPSHOT_FORMAT_VERSION,
            })
        );
        let spec = StaticBootImageSpec {
            format_version: 10,
            envelope_bytes: &[],
            literal_words: &[],
            modules: &[],
            actor_old_slices: &[],
            boot_bins: &[],
        };
        assert_eq!(
            PrevalidatedBootImage::from_static_rodata(spec).err(),
            Some(SnapshotDecodeError::UnsupportedVersion {
                found: 10,
                expected: SNAPSHOT_FORMAT_VERSION,
            })
        );
    }

    #[test]
    fn a_generated_snapshot_for_another_format_is_rejected_before_decoding() {
        // A short envelope that a decoder would overrun.
        let spec = StaticBootImageSpec {
            format_version: SNAPSHOT_FORMAT_VERSION - 1,
            envelope_bytes: &[0, 0, 1, 0],
            literal_words: &[],
            modules: &[],
            actor_old_slices: &[],
            boot_bins: &[],
        };
        assert_eq!(
            PrevalidatedBootImage::from_static_rodata(spec).err(),
            Some(SnapshotDecodeError::UnsupportedVersion {
                found: SNAPSHOT_FORMAT_VERSION - 1,
                expected: SNAPSHOT_FORMAT_VERSION,
            })
        );
    }

    fn idle_actor() -> ActorBootRecord {
        ActorBootRecord {
            sched_id: 0,
            slot_idx: 0,
            generation: 0,
            initial_call: None,
            pid: RawWord::local_pid(0, 0, 1),
            status: ActorStatus::WaitingRecv,
            trap_exit: false,
            gates: 0,
            pc: 0,
            reds: 0,
            total_reds: 0,
            timer_remaining_ms: None,
            reply_alias_token: 0,
            msg_head: 0,
            save_cursor: 0,
            x: [RawWord::NIL; 6],
            y_top: 0,
            x_live: 0,
            x_ext: Vec::new(),
            old_words: WordsBacking::Static(&[]),
            bin_slots: Vec::new(),
            cold_handles: Vec::new(),
            group_leader: RawWord::NIL,
            process_dict: Vec::new(),
            mailbox_entries: Vec::new(),
            mailbox_markers: [RecvMarkerSlot::default(); RECV_MARKER_SLOTS],
            mailbox_unread_count: 0,
            mailbox_prio_count: 0,
            monitors: Vec::new(),
            links: Vec::new(),
            active_mod_id: 0,
            call_frames: Vec::new(),
            catch_frames: Vec::new(),
            saved_words: Vec::new(),
            cold_meta: None,
        }
    }

    #[test]
    fn snapshot_rejects_an_extended_register_window_wider_than_a_process() {
        let max = MAX_X_REGS - INLINE_X_REGS;
        let decode_with = |words: usize| {
            let actor = ActorBootRecord {
                x_ext: vec![RawWord::NIL; words],
                ..idle_actor()
            };
            let mut bytes = SnapWriter::default();
            encode_actor_meta(&mut bytes, &actor);
            decode_actor_meta(&mut SnapReader::new(&bytes), 3).map(|a| a.x_ext.len())
        };
        assert_eq!(decode_with(max), Ok(max));
        assert_eq!(
            decode_with(max + 1).err(),
            Some(SnapshotDecodeError::XRegisterWindowTooWide {
                actor_index: 3,
                words: max + 1,
                max,
            })
        );
    }

    #[test]
    fn snapshot_rejects_a_system_logger_outside_the_flag_domain() {
        let vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..VmIsolateConfig::default()
        });
        let decode_with = |vm: &mut VmIsolate, setting: RawWord| {
            vm.code_server()
                .system_logger
                .store(setting.0, core::sync::atomic::Ordering::Release);
            let bytes = vm.capture_snapshot_before_listen().unwrap().to_bytes();
            PrevalidatedBootImage::from_bytes(&bytes)
        };
        let mut vm = vm;
        let logger = RawWord::atom(vm.atoms().intern("logger"));
        for valid in [
            RawWord(0),
            logger,
            RawWord::local_pid(0, 0, 3),
            RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
        ] {
            assert!(decode_with(&mut vm, valid).is_ok(), "{valid:?}");
        }
        for invalid in [RawWord::small(5), RawWord::atom(dreamvm_core_word::ATOM_OK)] {
            let result = decode_with(&mut vm, invalid);
            assert!(
                matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                    if reason.contains("system_logger")),
                "{invalid:?}: {result:?}",
            );
        }
    }

    #[test]
    fn snapshot_rejects_fun_identity_without_a_module_generation() {
        let watermark = current_ref_id_watermark();
        let valid = envelope_with_fun_generation(watermark, 0, 0);
        assert!(PrevalidatedBootImage::decode_envelope_only(&valid).is_ok());
        for (mod_id, fun_id, expected) in [
            (0, 1, "fun identity generation 1"),
            (0, u32::MAX, "has no module record"),
            (u32::MAX, u32::MAX, "exceeds the module table"),
        ] {
            let envelope = envelope_with_fun_generation(watermark, mod_id, fun_id);
            let result = PrevalidatedBootImage::decode_envelope_only(&envelope);
            assert!(
                matches!(&result, Err(SnapshotDecodeError::CorruptPayload(reason))
                    if reason.contains(expected)),
                "{result:?}",
            );
        }
    }

    fn corrupt_reason(result: Result<(), SnapshotDecodeError>) -> String {
        match result {
            Err(SnapshotDecodeError::CorruptPayload(reason)) => reason,
            other => panic!("expected a corrupt payload, got {other:?}"),
        }
    }

    #[test]
    fn snapshot_rejects_actor_codes_outside_the_writer_domain() {
        let decode = |bytes: &[u8]| decode_actor_meta(&mut SnapReader::new(bytes), 0).map(|_| ());
        let catching = ActorBootRecord {
            catch_frames: vec![CatchFrame {
                handler_pc: 0,
                y_stack_depth: 0,
                call_depth: 0,
                mod_id: 0,
                kind: dreamvm_core_code::CatchKind::StructuredTry,
            }],
            ..idle_actor()
        };
        let mut plain = SnapWriter::default();
        encode_actor_meta(&mut plain, &catching);
        assert_eq!(decode(&plain), Ok(()));
        // The encoding ends with the catch kind, an empty saved-word count,
        // and the cold-metadata presence flag.
        let flag = plain.len() - 1;
        let kind = flag - 5;
        let mut bytes = plain.clone();
        bytes[kind] = 2;
        assert!(corrupt_reason(decode(&bytes)).contains("catch kind 2"));
        let mut bytes = plain.clone();
        bytes[flag] = 2;
        assert!(corrupt_reason(decode(&bytes)).contains("boolean byte 2"));

        let cold = ActorBootRecord {
            cold_meta: Some(ActorColdSnapshotMeta {
                bound_scheduler: 0,
                priority: dreamvm_core_actor::ProcessPriority::Low,
                system_process: false,
                outbound_monitors: Vec::new(),
                active_aliases: Vec::new(),
                max_heap: MaxHeapSize {
                    size: 0,
                    kill: true,
                    error_logger: true,
                    include_shared_binaries: false,
                },
                off_heap_message_queue: false,
                min_heap_size: 0,
                fullsweep_after: None,
                min_bin_vheap_size: 0,
                hibernated: None,
                error_handler: None,
                sensitive: false,
            }),
            ..catching
        };
        let mut bytes = SnapWriter::default();
        encode_actor_meta(&mut bytes, &cold);
        assert_eq!(decode(&bytes), Ok(()));
        // The priority follows the presence flag and the bound scheduler.
        let priority = flag + 3;
        assert_eq!(bytes[priority], 3);
        bytes[priority] = 4;
        assert!(corrupt_reason(decode(&bytes)).contains("process priority 4"));
    }

    #[test]
    fn snapshot_round_trips_every_admitted_ets_key_position() {
        let row = DetachedRowRecord {
            words: Vec::new(),
            bin_indices: Vec::new(),
            cold_ids: Vec::new(),
            root: RawWord::NIL,
        };
        let table = |keypos_1based: usize, rows: usize| EtsTableRecord {
            id_num: 1,
            tid_ref_id: 1,
            table_type_code: 0,
            named_table: false,
            name_atom: 0,
            owner_pid: RawWord::local_pid(0, 0, 1),
            access_code: 0,
            initial_private: false,
            keypos_1based,
            read_concurrency: false,
            write_concurrency_code: (0, 0),
            compressed: false,
            decentralized_counters: false,
            heir: None,
            fixation: EtsFixationRecord::default(),
            rows: vec![row.clone(); rows],
        };
        for keypos in [1, 1 << 31, 1 << 32, (1 << 40) + 3] {
            let mut bytes = SnapWriter::default();
            encode_ets_table_rec(&mut bytes, &table(keypos, 0));
            let decoded = decode_ets_table_rec(&mut SnapReader::new(&bytes)).unwrap();
            assert_eq!(decoded.keypos_1based, keypos);
        }

        // A row needs at least 20 bytes, so a declared count the remaining
        // bytes cannot hold is refused before rows are reserved.
        let mut bytes = SnapWriter::default();
        encode_ets_table_rec(&mut bytes, &table(1, 4));
        let count = bytes.len() - 4 * 20 - 4;
        bytes[count..count + 4].copy_from_slice(&5u32.to_le_bytes());
        bytes.extend_from_slice(&[0; 16]);
        assert!(
            corrupt_reason(decode_ets_table_rec(&mut SnapReader::new(&bytes)).map(|_| ()))
                .contains("collection length 5")
        );
    }

    #[cfg(feature = "ets")]
    #[test]
    fn snapshot_round_trips_ets_initial_private_and_active_fixation() {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..VmIsolateConfig::default()
        });
        let owner = RawWord::local_pid(0, 0, 1);
        let fixer = RawWord::local_pid(0, 0, 2);
        let atoms = Arc::clone(vm.atoms());
        let reg = Arc::clone(vm.ets_registry());
        let mut scratch = dreamvm_core_heap::RegionOwner::with_capacity(1024, 256);
        let (tbl, handle) = scratch
            .with_heap_mut(|h| {
                reg.create_table(
                    h,
                    &atoms,
                    owner,
                    atoms.intern("snap_priv_fixed"),
                    dreamvm_ets::CoreEtsCreateOptions {
                        named_table: true,
                        access: AccessMode::Private,
                        ..Default::default()
                    },
                    None,
                )
                .unwrap()
            })
            .unwrap()
            .0;
        scratch
            .with_heap_mut(|h| {
                let opt = h.alloc_tuple2(
                    RawWord::atom(atoms.intern("protection")),
                    RawWord::atom(atoms.intern("public")),
                );
                reg.setopts_in_heap(h, &atoms, owner, handle, opt, None)
                    .unwrap();
            })
            .unwrap();
        tbl.safe_fixtable(owner, true);
        tbl.safe_fixtable(fixer, true);

        let image = vm.capture_snapshot_before_listen().unwrap();
        let bytes = image.to_bytes();
        let decoded = PrevalidatedBootImage::from_bytes(&bytes).unwrap();
        let restored = VmIsolate::from_snapshot_with_config(
            &decoded,
            VmIsolateConfig {
                schedulers: 1,
                multi_threaded: false,
                ..VmIsolateConfig::default()
            },
        )
        .unwrap();
        let r_atoms = restored.atoms();
        let tab_atom = RawWord::atom(r_atoms.lookup("snap_priv_fixed").unwrap());
        let r_tbl = scratch
            .with_heap_mut(|h| restored.ets_registry().resolve_table(h, tab_atom))
            .unwrap()
            .0
            .expect("restored ETS table");
        assert_eq!(r_tbl.access(), AccessMode::Public);
        assert!(r_tbl.is_backend_private());
        assert!(r_tbl.is_fixed());
        r_tbl.safe_fixtable(owner, false);
        assert!(r_tbl.is_fixed());
        r_tbl.safe_fixtable(fixer, false);
        assert!(!r_tbl.is_fixed());

        // Corrupt the fixation PID to a forged heap pointer and verify decode rejects it.
        let mut forged = image;
        forged.ets_tables[0].fixation.processes[0].0 =
            RawWord::direct(dreamvm_core_word::TAG_TUPLE, 0, 0);
        let forged_bytes = forged.to_bytes();
        let err = PrevalidatedBootImage::from_bytes(&forged_bytes).unwrap_err();
        assert!(
            matches!(err, SnapshotDecodeError::CorruptPayload(ref msg) if msg.contains("ETS fixation")),
            "expected CorruptPayload for non-PID ETS fixation, got {err:?}"
        );
    }

    #[test]
    fn monotonic_clock_watermark_advances_monotonically_without_regressing() {
        let before = dreamvm_core_heap::clock::monotonic_elapsed_watermark_ns();
        let target = before.saturating_add(5_000_000);
        dreamvm_core_heap::clock::advance_monotonic_past_ns(target);
        let after = dreamvm_core_heap::clock::monotonic_elapsed_watermark_ns();
        assert!(
            after >= target,
            "advance_monotonic_past_ns must raise watermark to at least {target}, got {after}"
        );
        // Advancing to an older watermark must never move the clock backward.
        dreamvm_core_heap::clock::advance_monotonic_past_ns(1);
        assert!(dreamvm_core_heap::clock::monotonic_elapsed_watermark_ns() >= after);
    }

    #[test]
    fn reconcile_nif_stubs_patches_newly_linked_and_unpatches_absent_bifs() {
        let atoms = AtomTable::with_bootstrap();
        let mut module = dreamvm_core_code::beam_loader::load_beam_module_with(
            crate::support_modules::DREAMVM_SIM_MODULE_BEAM,
            &atoms,
            dreamvm_core_code::beam_loader::LoadOptions::default(),
        )
        .expect("real support .beam loads");
        let target_fn = module.functions[0];
        let fun_name = atoms
            .resolve(target_fn.fun_atom)
            .expect("function atom resolves");
        let mod_name = atoms
            .resolve(module.name_atom)
            .expect("module atom resolves");
        let ordered: Vec<String> = (1..=atoms.len() as u32)
            .map(|id| atoms.resolve(id).expect("1-based atom id resolves"))
            .collect();
        let frozen = FrozenAtomBase::from_ordered_atoms(&ordered).expect("frozen atoms");

        // Start clean with no linked native overrides.
        reconcile_nif_stubs_with(&mut module, &mod_name, &frozen, |_, _| false);
        assert!(module.nif_stub_entries.is_empty());
        let key_unpatched = module.aot_key();

        // Symmetrically patch when a newly linked user `#[bif]` matches this export.
        reconcile_nif_stubs_with(&mut module, &mod_name, &frozen, |f, a| {
            f == fun_name && a == target_fn.arity
        });
        assert_eq!(module.nif_stub_entries.len(), 1);
        assert_eq!(module.nif_stub_entries[0].fun_atom, target_fn.fun_atom);
        assert_eq!(module.nif_stub_entries[0].arity, target_fn.arity);
        let key_patched = module.aot_key();
        assert_ne!(
            key_unpatched, key_patched,
            "patching a newly linked user BIF must change aot_key"
        );

        // And symmetrically unpatch when the BIF is no longer linked.
        reconcile_nif_stubs_with(&mut module, &mod_name, &frozen, |_, _| false);
        assert!(module.nif_stub_entries.is_empty());
        assert_eq!(
            module.aot_key(),
            key_unpatched,
            "unpatching must restore the original aot_key"
        );
    }

    #[test]
    fn duplicate_actor_slot_rejected_at_decode_and_failed_restore_preserves_watermarks() {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..VmIsolateConfig::default()
        });
        vm.load_bytes(
            crate::support_modules::DREAMVM_SIM_MODULE_BEAM,
            "dreamvm_sim.beam",
        )
        .expect("load real support module");
        let mut image = vm.capture_snapshot_before_listen().unwrap();
        let active_mod_id = image
            .modules
            .first()
            .expect("captured snapshot has at least one module")
            .mod_id;

        let actor_a = ActorBootRecord {
            sched_id: 0,
            slot_idx: 1,
            generation: 0,
            pid: RawWord::local_pid(0, 0, 1),
            active_mod_id,
            ..idle_actor()
        };
        let actor_b = ActorBootRecord {
            sched_id: 0,
            slot_idx: 1,
            generation: 1,
            pid: RawWord::local_pid(0, 1, 1),
            active_mod_id,
            ..idle_actor()
        };
        image.actors = vec![actor_a, actor_b];

        // 1. Decoding a serialized snapshot with duplicate `(sched_id, slot_idx)` fails.
        let bytes = image.to_bytes();
        let decode_err = PrevalidatedBootImage::from_bytes(&bytes).unwrap_err();
        assert!(
            matches!(decode_err, SnapshotDecodeError::CorruptPayload(ref msg) if msg.contains("duplicate actor slot")),
            "expected CorruptPayload for duplicate actor slot, got {decode_err:?}"
        );

        // 2. A failed `from_snapshot_with_config` restore must not advance process-wide
        //    ref, unique-integer, or monotonic-clock watermarks.
        let before_ref = dreamvm_core_word::current_ref_id_watermark();
        let before_unique = dreamvm_core_heap::clock::unique_watermark();
        let before_mono = dreamvm_core_heap::clock::monotonic_elapsed_watermark_ns();

        let sentinel_ref = before_ref.saturating_add(10_000_000);
        let sentinel_unique = (before_unique.max(0) as u64).saturating_add(10_000_000);
        let sentinel_mono = before_mono.saturating_add(10_000_000_000_000);
        image.min_next_ref_id = sentinel_ref;
        image.min_next_unique = sentinel_unique;
        image.min_elapsed_monotonic_ns = sentinel_mono;

        let restore_err = VmIsolate::from_snapshot_with_config(
            &image,
            VmIsolateConfig {
                schedulers: 1,
                multi_threaded: false,
                ..VmIsolateConfig::default()
            },
        )
        .err()
        .expect("duplicate actor slot restore must fail");
        assert!(
            matches!(
                restore_err,
                SnapshotDecodeError::RehydrateFailed(ref msg)
                    if msg.contains("DuplicateActorSlot")
            ),
            "expected DuplicateActorSlot RehydrateFailed, got {restore_err:?}"
        );
        assert!(
            dreamvm_core_word::current_ref_id_watermark() < sentinel_ref,
            "failed restore must not advance ref_id watermark"
        );
        assert!(
            dreamvm_core_heap::clock::unique_watermark() < sentinel_unique as i64,
            "failed restore must not advance unique watermark"
        );
        assert!(
            dreamvm_core_heap::clock::monotonic_elapsed_watermark_ns() < sentinel_mono,
            "failed restore must not advance monotonic watermark"
        );
    }

    #[test]
    fn restore_refuses_an_actor_whose_active_module_is_not_in_the_image() {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            ..VmIsolateConfig::default()
        });
        vm.load_bytes(
            crate::support_modules::DREAMVM_SIM_MODULE_BEAM,
            "dreamvm_sim.beam",
        )
        .expect("load real support module");
        let mut image = vm.capture_snapshot_before_listen().unwrap();
        let unknown_mod_id = image.max_mod_id as u32 + 7;
        image.actors = vec![ActorBootRecord {
            sched_id: 0,
            slot_idx: 1,
            generation: 0,
            pid: RawWord::local_pid(0, 0, 1),
            active_mod_id: unknown_mod_id,
            ..idle_actor()
        }];

        let restore_err = VmIsolate::from_snapshot_with_config(
            &image,
            VmIsolateConfig {
                schedulers: 1,
                multi_threaded: false,
                ..VmIsolateConfig::default()
            },
        )
        .err()
        .expect("an unresolvable active module must fail the restore");

        assert!(
            matches!(
                restore_err,
                SnapshotDecodeError::RehydrateFailed(ref msg)
                    if msg.contains(&format!("missing active_mod_id={unknown_mod_id}"))
            ),
            "expected a missing-module RehydrateFailed, got {restore_err:?}"
        );
    }
}
