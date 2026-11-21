#![forbid(unsafe_code)]

//! Canonical `erly-symbols` identity bridge for `dreamvm-core-word` (`ADR 0004`).
//!
//! Identity types (`Atom`, `Pid`, `Port`, `Ref`, `NodeName`, `Mfa`) live once in
//! `erly-symbols`; `dreamvm-core-word` wraps them in compact 64-bit `RawWord`
//! immediates and `HDR_LOCAL_REF` / `HDR_EXTERNAL_ID` boxed word sequences
//! paired with [`AtomTable`] and [`NodeIdentityTable`].

use core::fmt;

use erly_symbols::{Atom, Mfa, NodeName, Pid, Port, REF_MAX_IDS, Ref};

use crate::{
    AtomTable, HDR_EXTERNAL_ID, HDR_LOCAL_REF, HeaderSubtag, HeaderWord, NodeIdentityTable,
    NodeSlot, RawWord,
};

/// Maximum number of Unicode scalar values permitted in an OTP atom.
pub const MAX_ATOM_CHARACTERS: usize = 255;

/// `HeaderWord` flag bits `0..2` discriminant for external (remote) PIDs.
pub const EXT_ID_KIND_PID: u8 = 0;
/// `HeaderWord` flag bits `0..2` discriminant for external (remote) ports.
pub const EXT_ID_KIND_PORT: u8 = 1;
/// `HeaderWord` flag bits `0..2` discriminant for external (remote) references.
pub const EXT_ID_KIND_REF: u8 = 2;
/// 17-bit `NodeSlot` mask inside `HeaderWord::payload` (`bits 15..32`) when a 96-bit
/// external reference packs `id2` into the upper 32 bits of `payload` (`bits 32..64`),
/// matching `dreamvm-core-heap::etf_wire` and 2-word `RegionOwner` GC layout.
pub const EXT_REF_NODE_SLOT_MASK: u64 = (1 << 17) - 1;

const EXT_ID_KIND_MASK: u8 = 0b11;
const EXT_REF_LEN_SHIFT: u8 = 2;
const EXT_REF_LEN_MASK: u8 = 0b111;
const EXT_REF_FLAG_WIDE: u8 = 1 << 5;

const MAX_PACKED_LOCAL_PID_SERIAL: u32 = 0x00FF_FFFF;
const MAX_PACKED_LOCAL_PORT_ID: u64 = (1_u64 << 46) - 1;

/// Total words (header included) of a boxed `HDR_EXTERNAL_ID` object with header `hdr`.
///
/// Pids, ports and references of up to three ids take two words. A reference with
/// four or five ids (an OTP pid reference, such as an alias) uses the wide layout:
/// the header, then the ids two per word.
#[inline]
#[must_use]
pub const fn external_id_words(hdr: u64) -> usize {
    let flags = HeaderWord(hdr).flags();
    if flags & EXT_ID_KIND_MASK == EXT_ID_KIND_REF && flags & EXT_REF_FLAG_WIDE != 0 {
        let len = ((flags >> EXT_REF_LEN_SHIFT) & EXT_REF_LEN_MASK) as usize;
        1 + len.div_ceil(2)
    } else {
        2
    }
}

/// The id count of an external reference with header `hdr`, in either layout. The
/// compact layout's length of zero, which `dreamvm-core-heap` writes, means three.
#[inline]
#[must_use]
pub const fn external_ref_id_count(hdr: u64) -> usize {
    let flags = HeaderWord(hdr).flags();
    let len = ((flags >> EXT_REF_LEN_SHIFT) & EXT_REF_LEN_MASK) as usize;
    if flags & EXT_REF_FLAG_WIDE != 0 {
        len
    } else if len == 0 || len > 3 {
        3
    } else {
        len
    }
}

/// The node slot and ids (zero-padded to five) of an external reference in either
/// layout, with its id count. `None` for anything that is not one.
#[must_use]
pub fn external_ref_parts(words: &[RawWord]) -> Option<(NodeSlot, [u32; REF_MAX_IDS], usize)> {
    let hdr = HeaderWord(words.first()?.0);
    if hdr.subtag_raw() != HDR_EXTERNAL_ID || hdr.flags() & EXT_ID_KIND_MASK != EXT_ID_KIND_REF {
        return None;
    }
    let flags = hdr.flags();
    let len_field = usize::from((flags >> EXT_REF_LEN_SHIFT) & EXT_REF_LEN_MASK);
    let mut ids = [0u32; REF_MAX_IDS];
    let w1 = words.get(1)?.0;
    ids[0] = w1 as u32;
    ids[1] = (w1 >> 32) as u32;
    if flags & EXT_REF_FLAG_WIDE != 0 {
        if len_field == 0 || len_field > REF_MAX_IDS {
            return None;
        }
        if len_field > 2 {
            let w2 = words.get(2)?.0;
            ids[2] = w2 as u32;
            ids[3] = (w2 >> 32) as u32;
        }
        if len_field > 4 {
            ids[4] = words.get(3)?.0 as u32;
        }
        return Some((NodeSlot(hdr.payload() as u32), ids, len_field));
    }
    let payload = hdr.payload() as u64;
    ids[2] = (payload >> 17) as u32;
    Some((
        NodeSlot((payload & EXT_REF_NODE_SLOT_MASK) as u32),
        ids,
        external_ref_id_count(hdr.0),
    ))
}

/// The words of an external reference to `slot` with `ids`: the compact two-word
/// layout when three ids and the slot fit, the wide layout otherwise.
///
/// # Errors
///
/// Returns [`BridgeError::InvalidRefLen`] when `ids` is empty or longer than five.
pub fn external_ref_words(slot: NodeSlot, ids: &[u32]) -> Result<EncodedIdentity, BridgeError> {
    let len = ids.len();
    if len == 0 || len > REF_MAX_IDS {
        return Err(BridgeError::InvalidRefLen);
    }
    if len <= 3 && u64::from(slot.0) <= EXT_REF_NODE_SLOT_MASK {
        let id = |i: usize| ids.get(i).copied().unwrap_or(0);
        let flags = EXT_ID_KIND_REF | ((len as u8) << EXT_REF_LEN_SHIFT);
        let payload = (u64::from(id(2)) << 17) | u64::from(slot.0);
        let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, flags, payload).0);
        let w1 = RawWord((u64::from(id(1)) << 32) | u64::from(id(0)));
        return Ok(EncodedIdentity::boxed2(hdr, w1));
    }
    let flags = EXT_ID_KIND_REF | EXT_REF_FLAG_WIDE | ((len as u8) << EXT_REF_LEN_SHIFT);
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, flags, u64::from(slot.0)).0);
    pack_wide_ref_ids(hdr, ids)
}

/// Errors returned by lossless `RawWord` / table conversions against `erly-symbols`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum BridgeError {
    /// Atom or node name exceeds OTP's 255-character limit.
    AtomTooLong = 1,
    /// Stored or supplied bytes are not valid UTF-8.
    InvalidUtf8 = 2,
    /// `RawWord` does not carry an immediate atom tag.
    ExpectedAtom = 3,
    /// Atom index is absent from [`AtomTable`] (including reserved index `0`).
    UnknownAtomId = 4,
    /// [`AtomTable`] index space (`u32::MAX`) is exhausted.
    AtomTableOverflow = 5,
    /// Word sequence is not a valid local or external PID representation.
    ExpectedPid = 6,
    /// Word sequence is not a valid local or external port representation.
    ExpectedPort = 7,
    /// Word sequence is not a valid local or external reference representation.
    ExpectedRef = 8,
    /// [`NodeSlot`] is absent from [`NodeIdentityTable`].
    UnknownNodeSlot = 9,
    /// String or atom is not a valid `name@host` [`NodeName`].
    InvalidNodeName = 10,
    /// Reference ID-word count is outside `1..=REF_MAX_IDS`.
    InvalidRefLen = 11,
    /// MFA arity word is not a non-negative `u32` small integer.
    ExpectedSmallArity = 12,
    /// Boxed identity word slice is shorter than its header requires.
    TruncatedIdentity = 13,
    /// A reference of this node has a first number of `2^18` or more, which OTP
    /// never creates and its decoder rejects ([`crate::MAX_REFERENCE`]).
    LocalRefOutOfRange = 14,
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AtomTooLong => f.write_str("atom exceeds OTP's 255-character cap"),
            Self::InvalidUtf8 => f.write_str("atom bytes are not valid UTF-8"),
            Self::ExpectedAtom => f.write_str("expected immediate atom RawWord"),
            Self::UnknownAtomId => f.write_str("atom index is not present in AtomTable"),
            Self::AtomTableOverflow => f.write_str("AtomTable index space exhausted"),
            Self::ExpectedPid => f.write_str("expected local or external PID identity words"),
            Self::ExpectedPort => f.write_str("expected local or external port identity words"),
            Self::ExpectedRef => f.write_str("expected local or external reference identity words"),
            Self::UnknownNodeSlot => f.write_str("NodeSlot is not present in NodeIdentityTable"),
            Self::InvalidNodeName => f.write_str("invalid OTP name@host node name"),
            Self::InvalidRefLen => f.write_str("reference word count must be in 1..=5"),
            Self::LocalRefOutOfRange => {
                f.write_str("a local reference's first number must be below 2^18")
            }
            Self::ExpectedSmallArity => f.write_str("MFA arity must be a u32 small integer"),
            Self::TruncatedIdentity => f.write_str("boxed identity word slice is truncated"),
        }
    }
}

impl std::error::Error for BridgeError {}

/// Compact unpacked local PID fields extracted from an immediate `RawWord`.
///
/// Stored as a single `u64` scalar so `Option<LocalPidParts>` passes in `(rax, rdx)`
/// with zero `sret` stack spills under the System V AMD64 ABI.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(transparent)]
pub struct LocalPidParts(u64);

impl LocalPidParts {
    /// Constructs a [`LocalPidParts`] from `(sched_home, generation, local_id)`.
    #[inline(always)]
    pub const fn new(sched_home: u16, generation: u16, local_id: u32) -> Self {
        Self(
            (((sched_home as u64) & 0x3FF) << 46)
                | (((generation as u64) & 0x3FFF) << 32)
                | (local_id as u64),
        )
    }

    /// Returns the 10-bit scheduler home index.
    #[inline(always)]
    pub const fn sched_home(self) -> u16 {
        ((self.0 >> 46) & 0x3FF) as u16
    }

    /// Returns the 14-bit generation counter.
    #[inline(always)]
    pub const fn generation(self) -> u16 {
        ((self.0 >> 32) & 0x3FFF) as u16
    }

    /// Returns the 32-bit process identifier.
    #[inline(always)]
    pub const fn local_id(self) -> u32 {
        self.0 as u32
    }

    /// Packs `(sched_home, generation)` into a 24-bit OTP-compatible serial number.
    #[inline(always)]
    pub const fn packed_serial(self) -> u32 {
        ((self.0 >> 32) & 0xFF_FFFF) as u32
    }

    /// Unpacks a 24-bit serial number into `(sched_home, generation)`.
    #[inline(always)]
    pub const fn from_id_and_serial(id: u32, serial: u32) -> Option<Self> {
        if serial > MAX_PACKED_LOCAL_PID_SERIAL {
            return None;
        }
        Some(Self((((serial as u64) & 0xFF_FFFF) << 32) | (id as u64)))
    }
}

/// Compact unpacked local port fields extracted from an immediate `RawWord`.
///
/// Stored as a single `u64` scalar so `Option<LocalPortParts>` passes in `(rax, rdx)`
/// with zero `sret` stack spills under the System V AMD64 ABI.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(transparent)]
pub struct LocalPortParts(u64);

impl LocalPortParts {
    /// Constructs a [`LocalPortParts`] from `(local_id, generation)`.
    #[inline(always)]
    pub const fn new(local_id: u32, generation: u16) -> Self {
        Self((((generation as u64) & 0x3FFF) << 32) | (local_id as u64))
    }

    /// Returns the 32-bit port identifier.
    #[inline(always)]
    pub const fn local_id(self) -> u32 {
        self.0 as u32
    }

    /// Returns the 14-bit generation counter.
    #[inline(always)]
    pub const fn generation(self) -> u16 {
        ((self.0 >> 32) & 0x3FFF) as u16
    }

    /// Packs `(generation, local_id)` into a 46-bit `u64` port identifier.
    #[inline(always)]
    pub const fn packed_port_id(self) -> u64 {
        self.0 & MAX_PACKED_LOCAL_PORT_ID
    }

    /// Unpacks a 46-bit `u64` port identifier into `(local_id, generation)`.
    #[inline(always)]
    pub const fn from_port_id(id: u64) -> Option<Self> {
        if id > MAX_PACKED_LOCAL_PORT_ID {
            return None;
        }
        Some(Self(id))
    }
}

/// Allocation-free fixed buffer holding either one immediate `RawWord` (`len == 1`)
/// or `2..=4` boxed identity words (`HDR_LOCAL_REF` / `HDR_EXTERNAL_ID`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct EncodedIdentity {
    words: [RawWord; 4],
    len: u8,
}

impl EncodedIdentity {
    #[inline(always)]
    const fn immediate(word: RawWord) -> Self {
        Self {
            words: [word, RawWord::NIL, RawWord::NIL, RawWord::NIL],
            len: 1,
        }
    }

    #[inline(always)]
    const fn boxed2(w0: RawWord, w1: RawWord) -> Self {
        Self {
            words: [w0, w1, RawWord::NIL, RawWord::NIL],
            len: 2,
        }
    }

    #[inline(always)]
    const fn boxed3(w0: RawWord, w1: RawWord, w2: RawWord) -> Self {
        Self {
            words: [w0, w1, w2, RawWord::NIL],
            len: 3,
        }
    }

    #[inline(always)]
    const fn boxed4(w0: RawWord, w1: RawWord, w2: RawWord, w3: RawWord) -> Self {
        Self {
            words: [w0, w1, w2, w3],
            len: 4,
        }
    }

    /// Returns `true` when the identity fits in a single immediate `RawWord`.
    #[inline(always)]
    pub const fn is_immediate(&self) -> bool {
        self.len == 1
    }

    /// Returns the immediate `RawWord` when `len == 1`.
    #[inline(always)]
    pub const fn as_immediate(&self) -> Option<RawWord> {
        if self.len == 1 {
            Some(self.words[0])
        } else {
            None
        }
    }

    /// Returns the active slice of encoded `RawWord`s (`1..=4` words).
    #[inline(always)]
    pub fn as_words(&self) -> &[RawWord] {
        self.words
            .get(..usize::from(self.len))
            .unwrap_or(&self.words)
    }
}

/// Compact `RawWord`-backed MFA triple (`module`, `function` as immediate atoms, `arity` as `Small`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(C)]
pub struct RawMfa {
    pub module: RawWord,
    pub function: RawWord,
    pub arity: RawWord,
}

// ============================================================================
// Zero-Allocation Immediate `Atom` / `Pid` / `Port` Register-Only Helpers
// ============================================================================

/// Encodes an atom table index as an immediate `RawWord`.
#[inline(always)]
pub const fn atom_index_to_raw_word(index: u32) -> RawWord {
    RawWord::atom(index)
}

/// Decodes an immediate atom `RawWord` into its `u32` [`AtomTable`] index.
#[inline(always)]
pub const fn raw_word_to_atom_index(word: RawWord) -> Option<u32> {
    word.as_atom()
}

/// Encodes local PID components as an immediate `RawWord`.
#[inline(always)]
pub const fn local_pid_to_raw_word(sched_home: u16, generation: u16, local_id: u32) -> RawWord {
    RawWord::local_pid(sched_home, generation, local_id)
}

/// Decodes an immediate local PID `RawWord` into [`LocalPidParts`].
#[inline(always)]
pub const fn raw_word_to_local_pid(word: RawWord) -> Option<LocalPidParts> {
    match word.as_pid() {
        Some((sched_home, generation, local_id)) => {
            Some(LocalPidParts::new(sched_home, generation, local_id))
        }
        None => None,
    }
}

/// Encodes local port components as an immediate `RawWord`.
#[inline(always)]
pub const fn local_port_to_raw_word(local_id: u32, generation: u16) -> RawWord {
    RawWord::port(local_id, generation)
}

/// Decodes an immediate local port `RawWord` into [`LocalPortParts`].
#[inline(always)]
pub const fn raw_word_to_local_port(word: RawWord) -> Option<LocalPortParts> {
    match word.as_port() {
        Some((local_id, generation)) => Some(LocalPortParts::new(local_id, generation)),
        None => None,
    }
}

// ============================================================================
// AtomTable <-> erly_symbols::Atom
// ============================================================================

/// Validates that `name` fits OTP's `MAX_ATOM_CHARACTERS = 255` codepoint cap.
#[inline]
fn validate_atom_char_limit(name: &str) -> Result<(), BridgeError> {
    if name.len() > MAX_ATOM_CHARACTERS && name.chars().nth(MAX_ATOM_CHARACTERS).is_some() {
        return Err(BridgeError::AtomTooLong);
    }
    Ok(())
}

/// Interns a raw atom name into `atoms` after enforcing OTP's 255-character limit.
///
/// # Errors
///
/// Returns [`BridgeError::AtomTooLong`] if `name` contains more than 255 Unicode
/// scalar values.
#[inline]
pub fn intern_atom_checked(atoms: &AtomTable, name: &str) -> Result<RawWord, BridgeError> {
    validate_atom_char_limit(name)?;
    Ok(RawWord::atom(atoms.intern(name)))
}

/// Interns a canonical [`erly_symbols::Atom`] into `atoms`, returning its immediate `RawWord`.
///
/// Preserves `AtomTable`'s O(1) read/hash lookup and enforces OTP's 255-character limit.
///
/// # Errors
///
/// Returns [`BridgeError::AtomTooLong`] if the atom exceeds 255 Unicode scalar values.
#[inline]
pub fn intern_erly_atom(atoms: &AtomTable, atom: &Atom) -> Result<RawWord, BridgeError> {
    intern_atom_checked(atoms, atom.as_str())
}

/// Resolves an immediate atom `RawWord` from `atoms` into a canonical [`erly_symbols::Atom`].
///
/// # Errors
///
/// Returns [`BridgeError::ExpectedAtom`] if `word` is not an immediate atom,
/// [`BridgeError::UnknownAtomId`] if its index is not interned (or is `0`), or
/// [`BridgeError::AtomTooLong`] if the stored entry exceeds 255 characters.
#[inline]
pub fn resolve_erly_atom(atoms: &AtomTable, word: RawWord) -> Result<Atom, BridgeError> {
    let idx = word.as_atom().ok_or(BridgeError::ExpectedAtom)?;
    if idx == 0 {
        return Err(BridgeError::UnknownAtomId);
    }
    // Single-lock O(1) lookup via `with_read_slice` avoids cloning a transient `String`.
    atoms.with_read_slice(|slice| {
        let name = slice.get(idx as usize).ok_or(BridgeError::UnknownAtomId)?;
        Atom::from_utf8(name.as_bytes()).map_err(|_| BridgeError::AtomTooLong)
    })
}

// ============================================================================
// NodeIdentityTable <-> erly_symbols::NodeName
// ============================================================================

/// Interns an [`erly_symbols::NodeName`] and `creation` pair into `nodes`.
#[inline]
pub fn intern_erly_node(nodes: &NodeIdentityTable, node: &NodeName, creation: u32) -> NodeSlot {
    nodes.intern(node.as_str(), creation)
}

/// Resolves a [`NodeSlot`] from `nodes` back into `(NodeName, creation)`.
///
/// # Errors
///
/// Returns [`BridgeError::UnknownNodeSlot`] if `slot` is out of range or
/// [`BridgeError::InvalidNodeName`] if the stored string is not a valid `name@host` node name.
#[inline]
pub fn resolve_erly_node(
    nodes: &NodeIdentityTable,
    slot: NodeSlot,
) -> Result<(NodeName, u32), BridgeError> {
    let (name, creation) = nodes.resolve(slot).ok_or(BridgeError::UnknownNodeSlot)?;
    let parsed = NodeName::parse(&name).map_err(|_| BridgeError::InvalidNodeName)?;
    Ok((parsed, creation))
}

#[inline]
fn resolve_node_atom(
    nodes: &NodeIdentityTable,
    slot: NodeSlot,
) -> Result<(Atom, u32), BridgeError> {
    let (name, creation) = nodes.resolve(slot).ok_or(BridgeError::UnknownNodeSlot)?;
    let atom = Atom::from_utf8(name.as_bytes()).map_err(|_| BridgeError::AtomTooLong)?;
    Ok((atom, creation))
}

// ============================================================================
// Pid: Local Immediate & External (`HDR_EXTERNAL_ID`) Conversions
// ============================================================================

/// Attempts to encode `pid` as a local immediate `RawWord` when it belongs to
/// `(local_node, local_creation)` and its serial fits the 24-bit immediate slot.
#[inline]
pub fn erly_pid_to_local_raw_word(
    pid: &Pid,
    local_node: &str,
    local_creation: u32,
) -> Option<RawWord> {
    if pid.node().as_str() != local_node || pid.creation() != local_creation {
        return None;
    }
    let parts = LocalPidParts::from_id_and_serial(pid.id(), pid.serial())?;
    Some(RawWord::local_pid(
        parts.sched_home(),
        parts.generation(),
        parts.local_id(),
    ))
}

/// Decodes a local immediate PID `RawWord` into an [`erly_symbols::Pid`].
///
/// # Errors
///
/// Returns [`BridgeError::ExpectedPid`] if `word` is not an immediate PID.
#[inline]
pub fn local_raw_word_to_erly_pid(
    word: RawWord,
    local_node: &Atom,
    local_creation: u32,
) -> Result<Pid, BridgeError> {
    let parts = raw_word_to_local_pid(word).ok_or(BridgeError::ExpectedPid)?;
    Ok(Pid::new(
        local_node.clone(),
        parts.local_id(),
        parts.packed_serial(),
        local_creation,
    ))
}

/// Encodes any [`erly_symbols::Pid`] (local or remote) into either an immediate `RawWord`
/// or a 2-word `HDR_EXTERNAL_ID` boxed identity backed by `nodes`.
#[inline]
pub fn erly_pid_to_identity(
    nodes: &NodeIdentityTable,
    local_node: &str,
    local_creation: u32,
    pid: &Pid,
) -> EncodedIdentity {
    if let Some(imm) = erly_pid_to_local_raw_word(pid, local_node, local_creation) {
        return EncodedIdentity::immediate(imm);
    }
    let slot = nodes.intern(pid.node().as_str(), pid.creation());
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, EXT_ID_KIND_PID, slot.0 as u64).0);
    let payload = RawWord(((pid.serial() as u64) << 32) | (pid.id() as u64));
    EncodedIdentity::boxed2(hdr, payload)
}

/// Encodes `pid` unconditionally as a 2-word `HDR_EXTERNAL_ID` boxed identity in `nodes`.
#[inline]
pub fn erly_pid_to_external_words(nodes: &NodeIdentityTable, pid: &Pid) -> [RawWord; 2] {
    let slot = nodes.intern(pid.node().as_str(), pid.creation());
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, EXT_ID_KIND_PID, slot.0 as u64).0);
    let payload = RawWord(((pid.serial() as u64) << 32) | (pid.id() as u64));
    [hdr, payload]
}

/// Decodes either a 1-word local immediate PID or a 2-word `HDR_EXTERNAL_ID` PID
/// back into a canonical [`erly_symbols::Pid`].
///
/// # Errors
///
/// Returns [`BridgeError::ExpectedPid`], [`BridgeError::TruncatedIdentity`],
/// [`BridgeError::UnknownNodeSlot`], or [`BridgeError::AtomTooLong`] on invalid input.
pub fn identity_to_erly_pid(
    nodes: &NodeIdentityTable,
    local_node: &Atom,
    local_creation: u32,
    words: &[RawWord],
) -> Result<Pid, BridgeError> {
    let first = *words.first().ok_or(BridgeError::TruncatedIdentity)?;
    if let Some(parts) = raw_word_to_local_pid(first) {
        return Ok(Pid::new(
            local_node.clone(),
            parts.local_id(),
            parts.packed_serial(),
            local_creation,
        ));
    }
    let hdr = HeaderWord(first.0);
    if hdr.subtag_raw() != HDR_EXTERNAL_ID || (hdr.flags() & EXT_ID_KIND_MASK) != EXT_ID_KIND_PID {
        return Err(BridgeError::ExpectedPid);
    }
    let w1 = *words.get(1).ok_or(BridgeError::TruncatedIdentity)?;
    let slot = NodeSlot(hdr.payload() as u32);
    let (node, creation) = resolve_node_atom(nodes, slot)?;
    let id = w1.0 as u32;
    let serial = (w1.0 >> 32) as u32;
    Ok(Pid::new(node, id, serial, creation))
}

// ============================================================================
// Port: Local Immediate & External (`HDR_EXTERNAL_ID`) Conversions
// ============================================================================

/// Attempts to encode `port` as a local immediate `RawWord` when it belongs to
/// `(local_node, local_creation)` and its 64-bit id fits the 46-bit local slot.
#[inline]
pub fn erly_port_to_local_raw_word(
    port: &Port,
    local_node: &str,
    local_creation: u32,
) -> Option<RawWord> {
    if port.node().as_str() != local_node || port.creation() != local_creation {
        return None;
    }
    let parts = LocalPortParts::from_port_id(port.id())?;
    Some(RawWord::port(parts.local_id(), parts.generation()))
}

/// Decodes a local immediate port `RawWord` into an [`erly_symbols::Port`].
///
/// # Errors
///
/// Returns [`BridgeError::ExpectedPort`] if `word` is not an immediate port.
#[inline]
pub fn local_raw_word_to_erly_port(
    word: RawWord,
    local_node: &Atom,
    local_creation: u32,
) -> Result<Port, BridgeError> {
    let parts = raw_word_to_local_port(word).ok_or(BridgeError::ExpectedPort)?;
    Ok(Port::new(
        local_node.clone(),
        parts.packed_port_id(),
        local_creation,
    ))
}

/// Encodes any [`erly_symbols::Port`] (local or remote) into either an immediate `RawWord`
/// or a 2-word `HDR_EXTERNAL_ID` boxed identity backed by `nodes`.
#[inline]
pub fn erly_port_to_identity(
    nodes: &NodeIdentityTable,
    local_node: &str,
    local_creation: u32,
    port: &Port,
) -> EncodedIdentity {
    if let Some(imm) = erly_port_to_local_raw_word(port, local_node, local_creation) {
        return EncodedIdentity::immediate(imm);
    }
    let [hdr, payload] = erly_port_to_external_words(nodes, port);
    EncodedIdentity::boxed2(hdr, payload)
}

/// Encodes `port` unconditionally as a 2-word `HDR_EXTERNAL_ID` boxed identity in `nodes`.
#[inline]
pub fn erly_port_to_external_words(nodes: &NodeIdentityTable, port: &Port) -> [RawWord; 2] {
    let slot = nodes.intern(port.node().as_str(), port.creation());
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, EXT_ID_KIND_PORT, slot.0 as u64).0);
    [hdr, RawWord(port.id())]
}

/// Decodes either a 1-word local immediate port or a 2-word `HDR_EXTERNAL_ID` port
/// back into a canonical [`erly_symbols::Port`].
///
/// # Errors
///
/// Returns [`BridgeError::ExpectedPort`], [`BridgeError::TruncatedIdentity`],
/// [`BridgeError::UnknownNodeSlot`], or [`BridgeError::AtomTooLong`] on invalid input.
pub fn identity_to_erly_port(
    nodes: &NodeIdentityTable,
    local_node: &Atom,
    local_creation: u32,
    words: &[RawWord],
) -> Result<Port, BridgeError> {
    let first = *words.first().ok_or(BridgeError::TruncatedIdentity)?;
    if let Some(parts) = raw_word_to_local_port(first) {
        return Ok(Port::new(
            local_node.clone(),
            parts.packed_port_id(),
            local_creation,
        ));
    }
    let hdr = HeaderWord(first.0);
    if hdr.subtag_raw() != HDR_EXTERNAL_ID || (hdr.flags() & EXT_ID_KIND_MASK) != EXT_ID_KIND_PORT {
        return Err(BridgeError::ExpectedPort);
    }
    let w1 = *words.get(1).ok_or(BridgeError::TruncatedIdentity)?;
    let slot = NodeSlot(hdr.payload() as u32);
    let (node, creation) = resolve_node_atom(nodes, slot)?;
    Ok(Port::new(node, w1.0, creation))
}

// ============================================================================
// Ref: Local (`HDR_LOCAL_REF`) & External (`HDR_EXTERNAL_ID`) 96-bit / V4-NC
// ============================================================================

#[inline]
fn pack_wide_ref_ids(hdr: RawWord, ids: &[u32]) -> Result<EncodedIdentity, BridgeError> {
    let len = ids.len();
    if len == 0 || len > REF_MAX_IDS {
        return Err(BridgeError::InvalidRefLen);
    }
    let mut padded = [0u32; REF_MAX_IDS];
    if let Some(dst) = padded.get_mut(..len) {
        dst.copy_from_slice(ids);
    }
    let w1 = RawWord((u64::from(padded[1]) << 32) | u64::from(padded[0]));
    if len <= 2 {
        return Ok(EncodedIdentity::boxed2(hdr, w1));
    }
    let w2 = RawWord((u64::from(padded[3]) << 32) | u64::from(padded[2]));
    if len <= 4 {
        return Ok(EncodedIdentity::boxed3(hdr, w1, w2));
    }
    let w3 = RawWord(u64::from(padded[4]));
    Ok(EncodedIdentity::boxed4(hdr, w1, w2, w3))
}

#[inline]
fn unpack_wide_ref_ids(
    id_len: usize,
    words: &[RawWord],
    node: Atom,
    creation: u32,
) -> Result<Ref, BridgeError> {
    if id_len == 0 || id_len > REF_MAX_IDS {
        return Err(BridgeError::InvalidRefLen);
    }
    let w1 = words.get(1).ok_or(BridgeError::TruncatedIdentity)?.0;
    let mut ids = [0u32; REF_MAX_IDS];
    ids[0] = w1 as u32;
    ids[1] = (w1 >> 32) as u32;
    if id_len > 2 {
        let w2 = words.get(2).ok_or(BridgeError::TruncatedIdentity)?.0;
        ids[2] = w2 as u32;
        ids[3] = (w2 >> 32) as u32;
    }
    if id_len > 4 {
        let w3 = words.get(3).ok_or(BridgeError::TruncatedIdentity)?.0;
        ids[4] = w3 as u32;
    }
    let slice = ids.get(..id_len).ok_or(BridgeError::InvalidRefLen)?;
    Ref::new(node, creation, slice).map_err(|_| BridgeError::InvalidRefLen)
}

/// Encodes a local or remote [`erly_symbols::Ref`] into boxed `RawWord`s (`HDR_LOCAL_REF` or
/// `HDR_EXTERNAL_ID`), losslessly preserving full 96-bit `[id0, id1, id2]` references inside
/// the canonical **2-word** (`16 B`) heap layout (`id2` in `HeaderWord::payload`, `(id1 << 32) | id0`
/// in `word1`, matching `RegionOwner` Cheney GC and `etf_wire`) as well as up to 5-word OTP 26+
/// `DFLAG_V4_NC` alias-pid-references, `creation`, and `node`.
///
/// # Errors
///
/// Returns [`BridgeError::InvalidRefLen`] if `reference.ids()` is outside `1..=5`.
pub fn erly_ref_to_identity(
    nodes: &NodeIdentityTable,
    local_node: &str,
    local_creation: u32,
    reference: &Ref,
) -> Result<EncodedIdentity, BridgeError> {
    let ids = reference.ids();
    let id_len = ids.len();
    if id_len == 0 || id_len > REF_MAX_IDS {
        return Err(BridgeError::InvalidRefLen);
    }
    if reference.node().as_str() == local_node && reference.creation() == local_creation {
        let numbers = [
            ids.first().copied().unwrap_or(0),
            ids.get(1).copied().unwrap_or(0),
            ids.get(2).copied().unwrap_or(0),
        ];
        let (payload, word1) =
            crate::local_ref_from_numbers(numbers).ok_or(BridgeError::LocalRefOutOfRange)?;
        let hdr = RawWord(HeaderWord::new(HeaderSubtag::LocalRef, id_len as u8, payload).0);
        let w1 = RawWord(word1);
        if id_len <= 3 {
            return Ok(EncodedIdentity::boxed2(hdr, w1));
        }
        let id3 = ids.get(3).copied().unwrap_or(0);
        let id4 = ids.get(4).copied().unwrap_or(0);
        let w2 = RawWord((u64::from(id4) << 32) | u64::from(id3));
        return Ok(EncodedIdentity::boxed3(hdr, w1, w2));
    }
    erly_ref_to_external_identity(nodes, reference)
}

/// Encodes any [`erly_symbols::Ref`] as an `HDR_EXTERNAL_ID` boxed identity in `nodes`,
/// preserving full 96-bit `[id0, id1, id2]` references in 2 words (`payload = (id2 << 17) | slot`,
/// `word1 = (id1 << 32) | id0` when `slot <= EXT_REF_NODE_SLOT_MASK`) and up to 5-word `V4_NC`
/// or wide-slot references losslessly.
///
/// # Errors
///
/// Returns [`BridgeError::InvalidRefLen`] if `reference.ids()` is outside `1..=5`.
pub fn erly_ref_to_external_identity(
    nodes: &NodeIdentityTable,
    reference: &Ref,
) -> Result<EncodedIdentity, BridgeError> {
    let ids = reference.ids();
    let id_len = ids.len();
    if id_len == 0 || id_len > REF_MAX_IDS {
        return Err(BridgeError::InvalidRefLen);
    }
    let slot = nodes.intern(reference.node().as_str(), reference.creation());
    if id_len <= 3 && u64::from(slot.0) <= EXT_REF_NODE_SLOT_MASK {
        let id0 = ids.first().copied().unwrap_or(0);
        let id1 = ids.get(1).copied().unwrap_or(0);
        let id2 = ids.get(2).copied().unwrap_or(0);
        let flags = EXT_ID_KIND_REF | ((id_len as u8) << EXT_REF_LEN_SHIFT);
        let payload = (u64::from(id2) << 17) | u64::from(slot.0);
        let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, flags, payload).0);
        let w1 = RawWord((u64::from(id1) << 32) | u64::from(id0));
        return Ok(EncodedIdentity::boxed2(hdr, w1));
    }
    let flags = EXT_ID_KIND_REF | EXT_REF_FLAG_WIDE | ((id_len as u8) << EXT_REF_LEN_SHIFT);
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, flags, u64::from(slot.0)).0);
    pack_wide_ref_ids(hdr, ids)
}

/// Decodes a `HDR_LOCAL_REF` or `HDR_EXTERNAL_ID` word sequence back into a canonical
/// [`erly_symbols::Ref`], preserving `[id0, id1, id2]` (or up to 5 words), `creation`, and `node`.
///
/// Supports both `erly_bridge`-encoded headers (`flags` carrying `id_len` `1..=5`) and
/// `dreamvm-core-heap` (`alloc_local_ref` / `etf_wire`) 2-word headers (`flags == 0` on
/// `HDR_LOCAL_REF` with `id2` in `HeaderWord::payload`, and `flags == EXT_KIND_REF` on
/// `HDR_EXTERNAL_ID` with `(id2 << 17) | slot` in `HeaderWord::payload`) without truncating
/// 96-bit references.
///
/// # Errors
///
/// Returns [`BridgeError::ExpectedRef`], [`BridgeError::TruncatedIdentity`],
/// [`BridgeError::InvalidRefLen`], [`BridgeError::UnknownNodeSlot`], or
/// [`BridgeError::AtomTooLong`] on malformed input.
pub fn identity_to_erly_ref(
    nodes: &NodeIdentityTable,
    local_node: &Atom,
    local_creation: u32,
    words: &[RawWord],
) -> Result<Ref, BridgeError> {
    let first = *words.first().ok_or(BridgeError::TruncatedIdentity)?;
    let hdr = HeaderWord(first.0);
    match hdr.subtag_raw() {
        HDR_LOCAL_REF => {
            let flags = hdr.flags();
            let w1 = words.get(1).ok_or(BridgeError::TruncatedIdentity)?.0;
            let [id0, id1, id2] = crate::local_ref_numbers(hdr.payload() as u64, w1);
            match flags {
                0 => {
                    if id2 != 0 {
                        Ref::new(local_node.clone(), local_creation, &[id0, id1, id2])
                            .map_err(|_| BridgeError::InvalidRefLen)
                    } else if id1 != 0 {
                        Ref::new(local_node.clone(), local_creation, &[id0, id1])
                            .map_err(|_| BridgeError::InvalidRefLen)
                    } else {
                        Ref::new(local_node.clone(), local_creation, &[id0])
                            .map_err(|_| BridgeError::InvalidRefLen)
                    }
                }
                1..=3 => {
                    let all = [id0, id1, id2];
                    let slice = all
                        .get(..usize::from(flags))
                        .ok_or(BridgeError::InvalidRefLen)?;
                    Ref::new(local_node.clone(), local_creation, slice)
                        .map_err(|_| BridgeError::InvalidRefLen)
                }
                4..=5 => {
                    let w2 = words.get(2).ok_or(BridgeError::TruncatedIdentity)?.0;
                    let id3 = w2 as u32;
                    let id4 = (w2 >> 32) as u32;
                    let all = [id0, id1, id2, id3, id4];
                    let slice = all
                        .get(..usize::from(flags))
                        .ok_or(BridgeError::InvalidRefLen)?;
                    Ref::new(local_node.clone(), local_creation, slice)
                        .map_err(|_| BridgeError::InvalidRefLen)
                }
                _ => Err(BridgeError::InvalidRefLen),
            }
        }
        HDR_EXTERNAL_ID => {
            let flags = hdr.flags();
            if (flags & EXT_ID_KIND_MASK) != EXT_ID_KIND_REF {
                return Err(BridgeError::ExpectedRef);
            }
            if (flags & EXT_REF_FLAG_WIDE) == 0 {
                let payload = hdr.payload() as u64;
                let slot = NodeSlot((payload & EXT_REF_NODE_SLOT_MASK) as u32);
                let (node, creation) = resolve_node_atom(nodes, slot)?;
                let w1 = words.get(1).ok_or(BridgeError::TruncatedIdentity)?.0;
                let id0 = w1 as u32;
                let id1 = (w1 >> 32) as u32;
                let id2 = (payload >> 17) as u32;
                let raw_len = ((flags >> EXT_REF_LEN_SHIFT) & EXT_REF_LEN_MASK) as usize;
                let all = [id0, id1, id2];
                let effective_len = if raw_len == 0 { 3 } else { raw_len };
                let slice = all.get(..effective_len).ok_or(BridgeError::InvalidRefLen)?;
                Ref::new(node, creation, slice).map_err(|_| BridgeError::InvalidRefLen)
            } else {
                let id_len = ((flags >> EXT_REF_LEN_SHIFT) & EXT_REF_LEN_MASK) as usize;
                let slot = NodeSlot(hdr.payload() as u32);
                let (node, creation) = resolve_node_atom(nodes, slot)?;
                unpack_wide_ref_ids(id_len, words, node, creation)
            }
        }
        _ => Err(BridgeError::ExpectedRef),
    }
}

// ============================================================================
// Mfa <-> RawMfa / [RawWord; 3]
// ============================================================================

/// Interns an [`erly_symbols::Mfa`] into `atoms`, returning a compact [`RawMfa`].
///
/// # Errors
///
/// Returns [`BridgeError::AtomTooLong`] if either atom exceeds 255 Unicode scalar values.
#[inline]
pub fn erly_mfa_to_raw(atoms: &AtomTable, mfa: &Mfa) -> Result<RawMfa, BridgeError> {
    let module = intern_erly_atom(atoms, &mfa.module)?;
    let function = intern_erly_atom(atoms, &mfa.function)?;
    let arity = RawWord::small(mfa.arity as i64);
    Ok(RawMfa {
        module,
        function,
        arity,
    })
}

/// Resolves a [`RawMfa`] using `atoms` back into a canonical [`erly_symbols::Mfa`].
///
/// # Errors
///
/// Returns [`BridgeError::ExpectedAtom`], [`BridgeError::UnknownAtomId`],
/// [`BridgeError::AtomTooLong`], or [`BridgeError::ExpectedSmallArity`] on invalid words.
#[inline]
pub fn raw_to_erly_mfa(atoms: &AtomTable, raw: RawMfa) -> Result<Mfa, BridgeError> {
    let module = resolve_erly_atom(atoms, raw.module)?;
    let function = resolve_erly_atom(atoms, raw.function)?;
    let arity_i64 = raw
        .arity
        .as_small()
        .ok_or(BridgeError::ExpectedSmallArity)?;
    let arity = u32::try_from(arity_i64).map_err(|_| BridgeError::ExpectedSmallArity)?;
    Ok(Mfa::new(module, function, arity))
}

// ============================================================================
// `--emit=asm` Codegen Verification Seams (0 `panic_bounds_check`, 0 `sret`)
// ============================================================================

/// Non-generic `--emit=asm` verification probe for immediate local atom encoding (`0` `sret`).
#[inline(never)]
pub fn asm_probe_atom_index_to_raw(index: u32) -> RawWord {
    atom_index_to_raw_word(index)
}

/// Non-generic `--emit=asm` verification probe for immediate local atom decoding (`0` `sret`).
#[inline(never)]
pub fn asm_probe_raw_to_atom_index(word: RawWord) -> Option<u32> {
    raw_word_to_atom_index(word)
}

/// Non-generic `--emit=asm` verification probe for immediate local PID encoding (`0` `sret`).
#[inline(never)]
pub fn asm_probe_local_pid_to_raw(sched_home: u16, generation: u16, local_id: u32) -> RawWord {
    local_pid_to_raw_word(sched_home, generation, local_id)
}

/// Non-generic `--emit=asm` verification probe for immediate local PID decoding (`0` `sret`).
#[inline(never)]
pub fn asm_probe_raw_to_local_pid(word: RawWord) -> Option<LocalPidParts> {
    raw_word_to_local_pid(word)
}

/// Non-generic `--emit=asm` verification probe for immediate local port encoding (`0` `sret`).
#[inline(never)]
pub fn asm_probe_local_port_to_raw(local_id: u32, generation: u16) -> RawWord {
    local_port_to_raw_word(local_id, generation)
}

/// Non-generic `--emit=asm` verification probe for immediate local port decoding (`0` `sret`).
#[inline(never)]
pub fn asm_probe_raw_to_local_port(word: RawWord) -> Option<LocalPortParts> {
    raw_word_to_local_port(word)
}

/// Non-generic `--emit=asm` verification probe for `erly_symbols::Pid` -> local `RawWord` (`0` `sret`).
#[inline(never)]
pub fn asm_probe_erly_pid_to_local_raw(
    pid: &Pid,
    local_node: &str,
    local_creation: u32,
) -> Option<RawWord> {
    erly_pid_to_local_raw_word(pid, local_node, local_creation)
}

/// Non-generic `--emit=asm` verification probe for `erly_symbols::Port` -> local `RawWord` (`0` `sret`).
#[inline(never)]
pub fn asm_probe_erly_port_to_local_raw(
    port: &Port,
    local_node: &str,
    local_creation: u32,
) -> Option<RawWord> {
    erly_port_to_local_raw_word(port, local_node, local_creation)
}
