//! Dense node-index table and pid/port packed-word conversions.
//!
//! This module is the SAFE substrate (narrow-Term chunk N2, ADR 0013 section 2)
//! that the tagged-`u64` `Term` flip (N3) will build on. It does NOT touch
//! the still-boxed `Repr` enum: it adds the node-index packing helpers,
//! the creation-recovery lookup, and the `Pid`/`Port` <-> packed-word
//! conversions as pure data + algorithms, validated in isolation.
//!
//! # Why a node-index table
//!
//! OTP encodes a *local* pid/port as an immediate machine word because the
//! node is implicit (the local node) and the value is just `id`+`serial`
//! bits (`erl_term.h:646-656`). An *external* pid/port carries a dense
//! integer **channel number** -- `dist_entry_channel_no`
//! (`erl_node_container_utils.h:109-113`): `ERST_INTERNAL_CHANNEL_NO` (0)
//! for the local node, otherwise `atom_val(sysname)`, the node-name atom's
//! table index. OTP reuses the atom index as the node index; it invents no
//! separate identity (`erl_node_tables.h:249` `erts_channel_no_to_dist_entry`).
//!
//! DREAM mirrors this: the in-VM node index *is* a dense small-integer
//! handle for the node-name `Atom`, assigned by this table. The local node
//! is pinned at index 0 (OTP's `ERST_INTERNAL_CHANNEL_NO`). Per ADR 0004
//! this is the exact "in-VM packed handle over a canonical identity"
//! pattern `AtomIndex` already uses for atoms, applied to the node atom
//! inside a pid/port -- identity stays canonical in `erly-symbols`,
//! representation stays dense in DREAM.
//!
//! # Creation is table-derived, not stored per value
//!
//! A live node has a single current `creation` per node index, recoverable
//! from this table the same way an atom's `Arc<str>` is recovered from the
//! atom table. The packed pid/port word therefore stores only
//! `{ node_index, serial, id }` / `{ node_index, id }`; `creation` is
//! recovered on `Term -> Pid`/`Port`. This is the lever that lets the
//! timer/monitor/alias tables key on id-words alone (the OTP posture); the
//! `normalize_*_for_lookup` shims dissolve once the packed word is the
//! in-VM representation (N3) -- see the scope doc.
//!
//! # Packed-word layout (ADR 0013 section 1)
//!
//! Both layouts use the 61 data bits that remain after the tagged-`u64`'s
//! 3-bit primary tag (`100` = pid, `101` = port). The node index is 24 bits
//! to match `AtomIndex`'s index width (`atom_index.rs` `INDEX_BITS = 24`),
//! because the node index *is* the node atom's table index.
//!
//! ```text
//! pid  word [60:0]:  node_index:24 | serial:16 | id:21
//! port word [60:0]:  node_index:24 |            id:37
//! ```
//!
//! A pid/port whose `id`/`serial` exceeds the packed field width does not
//! fit the immediate and boxes as a `000`-tagged `Pid`/`Port` at N3,
//! exactly as OTP boxes external/oversized pids. At N2 the pack helpers
//! return `None` to signal "must box"; the conversions are validated here
//! against the still-boxed enum so N3 inherits a proven packing.

use std::collections::HashMap;

use erly_symbols::Atom;

use crate::identity::{Pid, Port};

/// The local node's dense index. Mirrors OTP's `ERST_INTERNAL_CHANNEL_NO`
/// (`erl_node_container_utils.h`): the local node (and previous
/// incarnations of this node) always use channel number 0.
pub const LOCAL_NODE_INDEX: u32 = 0;

// --- Pid packed-word field layout (61 data bits) -------------------------

/// Pid id field width: bits `[20:0]`.
const PID_ID_BITS: u32 = 21;
/// Pid serial field width: bits `[36:21]`.
const PID_SER_BITS: u32 = 16;
/// Node-index field width: bits `[60:37]` (pid) / `[60:24]` boundary (port).
const NODE_INDEX_BITS: u32 = 24;

const PID_ID_SHIFT: u32 = 0;
const PID_SER_SHIFT: u32 = PID_ID_BITS;
const PID_NODE_SHIFT: u32 = PID_ID_BITS + PID_SER_BITS;

const PID_ID_MASK: u64 = (1u64 << PID_ID_BITS) - 1;
const PID_SER_MASK: u64 = (1u64 << PID_SER_BITS) - 1;

// --- Port packed-word field layout (61 data bits) ------------------------

/// Port id field width: bits `[36:0]`.
const PORT_ID_BITS: u32 = 37;
const PORT_ID_SHIFT: u32 = 0;
const PORT_NODE_SHIFT: u32 = PORT_ID_BITS;

const PORT_ID_MASK: u64 = (1u64 << PORT_ID_BITS) - 1;

const NODE_INDEX_MASK: u64 = (1u64 << NODE_INDEX_BITS) - 1;

/// The 61-bit immediate payload of a packed pid/port word.
///
/// At N2 this is the value the tag/untag layer (N3) will carry in
/// `Term`'s bits `[63:3]`. It is a plain `u64` whose high 3 bits are
/// always zero (only the 61 data bits are used), so the N3 tag flip is a
/// pure bit-or with no overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PackedWord(u64);

impl PackedWord {
    /// The raw 61-bit payload (high 3 bits always zero).
    pub fn bits(self) -> u64 {
        self.0
    }

    /// Reconstruct a `PackedWord` from a raw 61-bit payload.
    ///
    /// Used by the N3 untag layer to rebuild the payload after masking the
    /// primary tag off a `Term` word. Debug-asserts the high 3 bits are
    /// clear (an invariant the pack helpers guarantee by construction).
    pub fn from_bits(bits: u64) -> Self {
        debug_assert!(
            bits >> 61 == 0,
            "PackedWord payload overflows 61 bits: {bits:#x}"
        );
        Self(bits & ((1u64 << 61) - 1))
    }
}

/// The dense node-index table: node-name `Atom` <-> dense `u32` index +
/// current `creation`.
///
/// Index `LOCAL_NODE_INDEX` (0) is reserved for the local node, matching
/// OTP's `ERST_INTERNAL_CHANNEL_NO`. Remote node names are assigned dense
/// indices starting at 1 on first sight, monotonically, mirroring how the
/// atom table assigns atom indices (ADR 0004's "wrap with in-VM packing"
/// pattern). The table is the authority for creation-recovery: a live node
/// has one current creation per index.
///
/// This is a per-node singleton in the runtime; `dreamvm-term` owns only
/// the data structure (the foundation tier holds no runtime state), and
/// the scheduler/node layer threads one instance through the VM.
#[derive(Debug, Clone)]
pub struct NodeIndexTable {
    /// `index -> (node atom, current creation)`. Slot 0 is the local node.
    by_index: Vec<NodeEntry>,
    /// `node atom -> index`, the reverse map for packing.
    by_atom: HashMap<Atom, u32>,
}

#[derive(Debug, Clone)]
struct NodeEntry {
    node: Atom,
    creation: u32,
}

impl NodeIndexTable {
    /// Construct a table whose local-node slot (index 0) is `local_node`
    /// with `local_creation`.
    ///
    /// A non-distributed node uses `creation = 0` on OTP's local-encoding
    /// fast path (ADR 0012); a distributed node passes its EPMD-assigned
    /// creation. The creation can be updated later via
    /// [`set_local_creation`](Self::set_local_creation) when the node
    /// joins distribution.
    pub fn new(local_node: Atom, local_creation: u32) -> Self {
        let mut by_atom = HashMap::new();
        by_atom.insert(local_node.clone(), LOCAL_NODE_INDEX);
        Self {
            by_index: vec![NodeEntry {
                node: local_node,
                creation: local_creation,
            }],
            by_atom,
        }
    }

    /// The local node's atom (index 0).
    pub fn local_node(&self) -> &Atom {
        &self.by_index[LOCAL_NODE_INDEX as usize].node
    }

    /// The local node's current creation.
    pub fn local_creation(&self) -> u32 {
        self.by_index[LOCAL_NODE_INDEX as usize].creation
    }

    /// Update the local node's creation (e.g. on joining distribution).
    pub fn set_local_creation(&mut self, creation: u32) {
        self.by_index[LOCAL_NODE_INDEX as usize].creation = creation;
    }

    /// The dense node index for `node`, interning it (with `creation`) if
    /// unseen.
    ///
    /// If `node` equals the local node, returns [`LOCAL_NODE_INDEX`] and
    /// ignores `creation` (the local creation is owned by slot 0). A
    /// remote node seen before keeps its assigned index; its stored
    /// creation is refreshed to `creation` (the latest incarnation wins,
    /// mirroring OTP's `dist_entry` creation bump on node restart). A
    /// fresh remote node is assigned the next dense index.
    ///
    /// Returns `None` if the index space is exhausted (more than
    /// `2^24 - 1` distinct remote nodes -- a `node_index` that would not
    /// fit the packed word). The caller boxes the pid/port in that case,
    /// exactly as OTP boxes an external pid whose node it cannot index.
    pub fn index_of(&mut self, node: &Atom, creation: u32) -> Option<u32> {
        if let Some(&idx) = self.by_atom.get(node) {
            if idx != LOCAL_NODE_INDEX {
                self.by_index[idx as usize].creation = creation;
            }
            return Some(idx);
        }
        let idx = u32::try_from(self.by_index.len()).ok()?;
        if u64::from(idx) > NODE_INDEX_MASK {
            return None;
        }
        self.by_index.push(NodeEntry {
            node: node.clone(),
            creation,
        });
        self.by_atom.insert(node.clone(), idx);
        Some(idx)
    }

    /// The dense node index for `node` if already known, without interning.
    ///
    /// Returns `None` for an unseen remote node. The local node always
    /// resolves to [`LOCAL_NODE_INDEX`].
    pub fn lookup_index(&self, node: &Atom) -> Option<u32> {
        self.by_atom.get(node).copied()
    }

    /// Recover the node atom for a dense index.
    ///
    /// Inverse of [`index_of`](Self::index_of). `LOCAL_NODE_INDEX` maps to
    /// the local node. Returns `None` for an index not in the table (a
    /// packed word minted by a different VM instance, or corrupt).
    ///
    /// OTP analogue: `erts_channel_no_to_dist_entry`
    /// (`erl_node_tables.c`).
    pub fn node_of(&self, index: u32) -> Option<&Atom> {
        self.by_index.get(index as usize).map(|e| &e.node)
    }

    /// Recover the current creation for a dense index.
    ///
    /// This is the creation-recovery lookup: the packed pid/port word does
    /// not store `creation`, so `Term -> Pid`/`Port` reads the live value
    /// here. Returns `None` for an index not in the table.
    pub fn creation_of(&self, index: u32) -> Option<u32> {
        self.by_index.get(index as usize).map(|e| e.creation)
    }

    // --- Pid <-> packed-word ---------------------------------------------

    /// Pack a `Pid` into its 61-bit immediate payload, interning the node.
    ///
    /// Returns `None` -- "must box" -- when the node index space is
    /// exhausted, or `id` exceeds 21 bits, or `serial` exceeds 16 bits.
    /// The boxed-`Pid` fallback (N3) preserves the full identity for those
    /// values, so identity is never lost; the immediate is a storage
    /// fast path for the common case.
    ///
    /// `creation` is recorded in the node table (latest incarnation wins)
    /// but is NOT part of the packed word: it is recovered on unpack.
    pub fn pack_pid(&mut self, pid: &Pid) -> Option<PackedWord> {
        let inner = pid.inner();
        let node_index = self.index_of(inner.node(), inner.creation())?;
        pack_pid_fields(node_index, inner.serial(), inner.id())
    }

    /// Unpack a 61-bit payload into a canonical `Pid`, recovering the node
    /// atom and the current creation from the table.
    ///
    /// Returns `None` if the embedded node index is not in the table (a
    /// foreign or corrupt word). The lossy-reverse direction, exactly like
    /// recovering an atom's `Arc<str>` from its index (ADR 0004).
    pub fn unpack_pid(&self, word: PackedWord) -> Option<Pid> {
        let (node_index, serial, id) = unpack_pid_fields(word);
        let node = self.node_of(node_index)?.clone();
        let creation = self.creation_of(node_index)?;
        Some(Pid::new(erly_symbols::Pid::new(node, id, serial, creation)))
    }

    // --- Port <-> packed-word --------------------------------------------

    /// Pack a `Port` into its 61-bit immediate payload, interning the node.
    ///
    /// Returns `None` -- "must box" -- when the node index space is
    /// exhausted or `id` exceeds 37 bits.
    pub fn pack_port(&mut self, port: &Port) -> Option<PackedWord> {
        let inner = port.inner();
        let node_index = self.index_of(inner.node(), inner.creation())?;
        pack_port_fields(node_index, inner.id())
    }

    /// Unpack a 61-bit payload into a canonical `Port`, recovering the
    /// node atom and the current creation from the table.
    pub fn unpack_port(&self, word: PackedWord) -> Option<Port> {
        let (node_index, id) = unpack_port_fields(word);
        let node = self.node_of(node_index)?.clone();
        let creation = self.creation_of(node_index)?;
        Some(Port::new(erly_symbols::Port::new(node, id, creation)))
    }

    /// Build the creation-free id-word lookup key for a ref, interning its
    /// node if unseen.
    ///
    /// Returns `None` only if the node index space is exhausted (the same
    /// box-fallback condition as [`pack_pid`](Self::pack_pid)).
    pub fn ref_key(&mut self, r: &erly_symbols::Ref) -> Option<RefKey> {
        let node_index = self.index_of(r.node(), r.creation())?;
        Some(RefKey {
            node_index,
            ids: r.ids().to_vec(),
        })
    }
}

// --- Field-level pack/unpack (pure, table-independent) -------------------
//
// Split out so the bit layout is testable in isolation and the N3 tag
// layer can pack a known node index without a table round-trip.

/// Pack `{ node_index, serial, id }` into the 61-bit pid payload.
///
/// Returns `None` if any field overflows its width: `node_index` > 24
/// bits, `serial` > 16 bits, or `id` > 21 bits.
pub fn pack_pid_fields(node_index: u32, serial: u32, id: u32) -> Option<PackedWord> {
    if u64::from(node_index) > NODE_INDEX_MASK
        || u64::from(serial) > PID_SER_MASK
        || u64::from(id) > PID_ID_MASK
    {
        return None;
    }
    let bits = (u64::from(node_index) << PID_NODE_SHIFT)
        | (u64::from(serial) << PID_SER_SHIFT)
        | (u64::from(id) << PID_ID_SHIFT);
    Some(PackedWord(bits))
}

/// Unpack the 61-bit pid payload into `(node_index, serial, id)`.
pub fn unpack_pid_fields(word: PackedWord) -> (u32, u32, u32) {
    let bits = word.0;
    let node_index = ((bits >> PID_NODE_SHIFT) & NODE_INDEX_MASK) as u32;
    let serial = ((bits >> PID_SER_SHIFT) & PID_SER_MASK) as u32;
    let id = ((bits >> PID_ID_SHIFT) & PID_ID_MASK) as u32;
    (node_index, serial, id)
}

/// Pack `{ node_index, id }` into the 61-bit port payload.
///
/// Returns `None` if `node_index` > 24 bits or `id` > 37 bits.
pub fn pack_port_fields(node_index: u32, id: u64) -> Option<PackedWord> {
    if u64::from(node_index) > NODE_INDEX_MASK || id > PORT_ID_MASK {
        return None;
    }
    let bits = (u64::from(node_index) << PORT_NODE_SHIFT) | (id << PORT_ID_SHIFT);
    Some(PackedWord(bits))
}

/// Unpack the 61-bit port payload into `(node_index, id)`.
pub fn unpack_port_fields(word: PackedWord) -> (u32, u64) {
    let bits = word.0;
    let node_index = ((bits >> PORT_NODE_SHIFT) & NODE_INDEX_MASK) as u32;
    let id = (bits >> PORT_ID_SHIFT) & PORT_ID_MASK;
    (node_index, id)
}

/// The id-word lookup key for a `Ref`, with creation normalized out.
///
/// This is the table-keying primitive for the timer / monitor / alias
/// tables: OTP keys those tables on a ref's id-words alone and derives the
/// node/creation from its node tables (`erl_node_tables.c`), never storing
/// or comparing a per-value creation in the key. ADR 0013 section 2.5 folds the
/// three `normalize_*_for_lookup` shims (currently in `dreamvm-bif-erlang`
/// / `dreamvm-timer` / `dreamvm-distribution`) onto this canonical key:
/// once the in-VM ref is keyed by id-words and creation is table-derived,
/// the shims dissolve.
///
/// The key is `(node_index, ids)`. The node index normalizes the
/// `nonode@nohost` sentinel and live-local-node creations to the single
/// local slot ([`LOCAL_NODE_INDEX`]); a remote ref keys under its dense
/// node index. Creation is deliberately absent -- it is recovered from the
/// table when a canonical ref must be rebuilt.
///
/// **N2 note:** the shim *removal* in the BIF/timer/dist crates is deferred
/// to N3, when the tagged-`u64` flip makes the packed word the in-VM
/// representation; until then the `erly_symbols::Ref` value still carries a
/// creation that those shims strip. This helper is the canonical
/// destination they collapse onto. See the scope doc.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RefKey {
    /// Dense node index ([`LOCAL_NODE_INDEX`] for local/sentinel refs).
    pub node_index: u32,
    /// The significant id-words (length 1..=5), creation excluded.
    pub ids: Vec<u32>,
}

/// The OTP-faithful shell channel number for a node atom.
///
/// `LOCAL_NODE_INDEX` (0) for the local node, otherwise the dense node
/// index. This is `pid_to_list`/`port_to_list`/`ref_to_list`'s `N` slot --
/// OTP's `dist_entry_channel_no` (`erl_node_container_utils.h:109-113`):
/// `ERST_INTERNAL_CHANNEL_NO` for the local node, else `atom_val(sysname)`.
///
/// Interns `node` if unseen (with `creation`), so the channel number is
/// stable across repeated `to_list` calls within a VM instance -- the dense
/// monotonic space OTP uses, fixing `pid_to_list`/`port_to_list`
/// round-tripping (ADR 0013 section 2.4; retires the "Dense channel-number index
/// space" backlog item).
pub fn channel_no(table: &mut NodeIndexTable, node: &Atom, creation: u32) -> Option<u32> {
    table.index_of(node, creation)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        s.parse().expect("valid atom")
    }

    fn pid(node: &str, id: u32, serial: u32, creation: u32) -> Pid {
        Pid::new(erly_symbols::Pid::new(atom(node), id, serial, creation))
    }

    fn port(node: &str, id: u64, creation: u32) -> Port {
        Port::new(erly_symbols::Port::new(atom(node), id, creation))
    }

    // --- node-index table -------------------------------------------------

    #[test]
    fn local_node_is_index_zero() {
        let t = NodeIndexTable::new(atom("n1@host"), 0);
        assert_eq!(t.lookup_index(&atom("n1@host")), Some(LOCAL_NODE_INDEX));
        assert_eq!(t.node_of(LOCAL_NODE_INDEX), Some(&atom("n1@host")));
    }

    #[test]
    fn remote_nodes_get_dense_indices_starting_at_one() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 0);
        let a = t.index_of(&atom("n2@host"), 7).unwrap();
        let b = t.index_of(&atom("n3@host"), 9).unwrap();
        assert_eq!(a, 1);
        assert_eq!(b, 2);
        // Stable: re-asking returns the same index.
        assert_eq!(t.index_of(&atom("n2@host"), 7), Some(1));
        assert_eq!(t.lookup_index(&atom("n3@host")), Some(2));
    }

    #[test]
    fn creation_recovery_round_trips_per_index() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 42);
        let idx = t.index_of(&atom("n2@host"), 99).unwrap();
        assert_eq!(t.creation_of(LOCAL_NODE_INDEX), Some(42));
        assert_eq!(t.creation_of(idx), Some(99));
        // Latest incarnation wins on re-sight (OTP dist_entry creation bump).
        t.index_of(&atom("n2@host"), 100).unwrap();
        assert_eq!(t.creation_of(idx), Some(100));
    }

    #[test]
    fn local_creation_is_mutable() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 0);
        assert_eq!(t.local_creation(), 0);
        t.set_local_creation(5);
        assert_eq!(t.local_creation(), 5);
    }

    #[test]
    fn node_of_unknown_index_is_none() {
        let t = NodeIndexTable::new(atom("n1@host"), 0);
        assert_eq!(t.node_of(999), None);
        assert_eq!(t.creation_of(999), None);
    }

    // --- field pack/unpack (bit layout) -----------------------------------

    #[test]
    fn pid_fields_round_trip() {
        let w = pack_pid_fields(5, 12, 999).unwrap();
        assert_eq!(unpack_pid_fields(w), (5, 12, 999));
        // High 3 bits always clear (N3 tag flip has no overlap).
        assert_eq!(w.bits() >> 61, 0);
    }

    #[test]
    fn pid_fields_at_max_widths_round_trip() {
        let node = (1u32 << NODE_INDEX_BITS) - 1;
        let serial = (1u32 << PID_SER_BITS) - 1;
        let id = (1u32 << PID_ID_BITS) - 1;
        let w = pack_pid_fields(node, serial, id).unwrap();
        assert_eq!(unpack_pid_fields(w), (node, serial, id));
        assert_eq!(w.bits() >> 61, 0);
    }

    #[test]
    fn pid_fields_overflow_must_box() {
        // id past 21 bits.
        assert_eq!(pack_pid_fields(0, 0, 1 << PID_ID_BITS), None);
        // serial past 16 bits.
        assert_eq!(pack_pid_fields(0, 1 << PID_SER_BITS, 0), None);
        // node index past 24 bits.
        assert_eq!(pack_pid_fields(1 << NODE_INDEX_BITS, 0, 0), None);
    }

    #[test]
    fn port_fields_round_trip() {
        let w = pack_port_fields(3, 1_000_000).unwrap();
        assert_eq!(unpack_port_fields(w), (3, 1_000_000));
        assert_eq!(w.bits() >> 61, 0);
    }

    #[test]
    fn port_fields_at_max_widths_round_trip() {
        let node = (1u32 << NODE_INDEX_BITS) - 1;
        let id = (1u64 << PORT_ID_BITS) - 1;
        let w = pack_port_fields(node, id).unwrap();
        assert_eq!(unpack_port_fields(w), (node, id));
        assert_eq!(w.bits() >> 61, 0);
    }

    #[test]
    fn port_fields_overflow_must_box() {
        assert_eq!(pack_port_fields(0, 1 << PORT_ID_BITS), None);
        assert_eq!(pack_port_fields(1 << NODE_INDEX_BITS, 0), None);
    }

    #[test]
    fn packed_word_from_bits_round_trips() {
        let w = pack_pid_fields(7, 3, 42).unwrap();
        assert_eq!(PackedWord::from_bits(w.bits()), w);
    }

    // --- Pid/Port <-> word through the table ------------------------------

    #[test]
    fn local_pid_packs_to_index_zero_and_recovers_creation() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 3);
        let p = pid("n1@host", 42, 1, 3);
        let w = t.pack_pid(&p).unwrap();
        let (node_index, serial, id) = unpack_pid_fields(w);
        assert_eq!(node_index, LOCAL_NODE_INDEX);
        assert_eq!(serial, 1);
        assert_eq!(id, 42);
        // Unpack rebuilds the canonical pid with table-derived creation.
        let recovered = t.unpack_pid(w).unwrap();
        assert_eq!(recovered, p);
        assert_eq!(recovered.inner().creation(), 3);
    }

    #[test]
    fn remote_pid_packs_to_dense_index_and_recovers_identity() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 0);
        let p = pid("n2@host", 7, 2, 55);
        let w = t.pack_pid(&p).unwrap();
        let recovered = t.unpack_pid(w).unwrap();
        // Identity is preserved end-to-end (node, id, serial, creation).
        assert_eq!(recovered, p);
    }

    #[test]
    fn local_port_packs_and_recovers() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 9);
        let pt = port("n1@host", 1234, 9);
        let w = t.pack_port(&pt).unwrap();
        assert_eq!(unpack_port_fields(w).0, LOCAL_NODE_INDEX);
        let recovered = t.unpack_port(w).unwrap();
        assert_eq!(recovered, pt);
    }

    #[test]
    fn oversized_pid_id_must_box() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 0);
        // id past 21 bits cannot be immediate.
        let p = pid("n1@host", 1 << PID_ID_BITS, 0, 0);
        assert_eq!(t.pack_pid(&p), None);
    }

    #[test]
    fn unpack_unknown_node_index_is_none() {
        let t = NodeIndexTable::new(atom("n1@host"), 0);
        // node index 5 was never interned.
        let w = pack_pid_fields(5, 0, 1).unwrap();
        assert_eq!(t.unpack_pid(w), None);
    }

    // --- channel number (the to_list slot) --------------------------------

    #[test]
    fn channel_no_is_zero_for_local_node() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 0);
        assert_eq!(channel_no(&mut t, &atom("n1@host"), 0), Some(0));
    }

    #[test]
    fn channel_no_is_dense_index_for_remote_node() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 0);
        let c = channel_no(&mut t, &atom("n2@host"), 0).unwrap();
        assert_eq!(c, 1);
        // Stable across repeated to_list calls (round-trip fix).
        assert_eq!(channel_no(&mut t, &atom("n2@host"), 0), Some(1));
    }

    // --- OTP-probed oracle (ADR 0013 N2; the to_list channel-number shape) -
    //
    // Ground truth probed from live OTP 29.0.1 (mise-pinned). A remote pid /
    // port / ref's `to_list` channel number is OTP's `atom_val(sysname)` --
    // the node-name atom's dense table index -- and the LOCAL node always
    // uses channel 0 (`ERST_INTERNAL_CHANNEL_NO`). Probe transcript:
    //
    //   local self          -> <0.10.0>           (channel 0)
    //   remote pid id=7 s=2  -> <10766.7.2>        (channel = atom_val)
    //   remote port id=1234  -> #Port<10766.1234>
    //   remote ref 10,20,30  -> #Ref<10766.30.20.10>
    //
    // The node-index table reproduces this: local -> 0, remote -> a dense
    // monotonic index. The absolute value (1 here vs OTP's 10766) is
    // VM-instance-local exactly as OTP's atom index is node-local; what must
    // match OTP is the SHAPE -- local is 0, remote is a stable dense index,
    // and the (id, serial) survive the pack/unpack round-trip verbatim.

    #[test]
    fn otp_probe_local_channel_is_zero_remote_is_dense() {
        let mut t = NodeIndexTable::new(atom("n1@127.0.0.1"), 0);
        // Local: channel 0 (matches OTP `<0.10.0>` self-pid shape).
        assert_eq!(channel_no(&mut t, &atom("n1@127.0.0.1"), 0), Some(0));
        // Remote: a non-zero dense index (matches OTP `<10766...>` shape).
        let r = channel_no(&mut t, &atom("other@127.0.0.1"), 99).unwrap();
        assert_ne!(r, LOCAL_NODE_INDEX);
    }

    #[test]
    fn otp_probe_remote_pid_id_serial_survive_round_trip() {
        // OTP `<10766.7.2>`: id=7, serial=2 round-trip through pack/unpack.
        let mut t = NodeIndexTable::new(atom("n1@127.0.0.1"), 0);
        let p = pid("other@127.0.0.1", 7, 2, 99);
        let w = t.pack_pid(&p).unwrap();
        let (chan, serial, id) = unpack_pid_fields(w);
        assert_ne!(chan, LOCAL_NODE_INDEX, "remote node is non-zero channel");
        assert_eq!(id, 7, "id survives (OTP <_.7.2>)");
        assert_eq!(serial, 2, "serial survives (OTP <_._.2>)");
        assert_eq!(t.unpack_pid(w).unwrap(), p, "full identity round-trips");
    }

    // --- ref id-word keying (the shim-collapse destination) ---------------

    fn make_ref(node: &str, creation: u32, ids: &[u32]) -> erly_symbols::Ref {
        erly_symbols::Ref::new(atom(node), creation, ids).expect("valid ref")
    }

    #[test]
    fn ref_key_excludes_creation_so_incarnations_share_a_key() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 0);
        // Same node + ids, different creation -> identical lookup key.
        // This is what lets the timer/monitor tables key on id-words alone
        // (OTP posture) and dissolves the normalize_*_for_lookup shims (N3).
        let a = t.ref_key(&make_ref("n1@host", 0, &[10, 20, 30])).unwrap();
        let b = t.ref_key(&make_ref("n1@host", 7, &[10, 20, 30])).unwrap();
        assert_eq!(a, b, "creation must not appear in the lookup key");
        assert_eq!(a.node_index, LOCAL_NODE_INDEX);
        assert_eq!(a.ids, vec![10, 20, 30]);
    }

    #[test]
    fn ref_key_distinguishes_nodes_and_id_words() {
        let mut t = NodeIndexTable::new(atom("n1@host"), 0);
        let local = t.ref_key(&make_ref("n1@host", 0, &[1])).unwrap();
        let remote = t.ref_key(&make_ref("n2@host", 0, &[1])).unwrap();
        let other_ids = t.ref_key(&make_ref("n1@host", 0, &[2])).unwrap();
        assert_ne!(local, remote, "different node -> different key");
        assert_ne!(local, other_ids, "different id-words -> different key");
    }

    #[test]
    fn otp_probe_remote_port_id_survives_round_trip() {
        // OTP `#Port<10766.1234>`: id=1234 round-trips.
        let mut t = NodeIndexTable::new(atom("n1@127.0.0.1"), 0);
        let pt = port("other@127.0.0.1", 1234, 5);
        let w = t.pack_port(&pt).unwrap();
        let (chan, id) = unpack_port_fields(w);
        assert_ne!(chan, LOCAL_NODE_INDEX);
        assert_eq!(id, 1234, "id survives (OTP #Port<_.1234>)");
        assert_eq!(t.unpack_port(w).unwrap(), pt);
    }
}
