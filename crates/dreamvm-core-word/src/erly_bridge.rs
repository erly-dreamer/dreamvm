#![forbid(unsafe_code)]

//! Canonical `erly-symbols` identity bridge for `dreamvm-core-word`.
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
/// Compact external reference payload mask for the node slot (payload bits
/// `0..17`). The third reference ID occupies payload bits `17..49`.
pub const EXT_REF_NODE_SLOT_MASK: u64 = (1 << 17) - 1;

const EXT_ID_KIND_MASK: u8 = 0b11;
const EXT_REF_LEN_SHIFT: u8 = 2;
const EXT_REF_LEN_MASK: u8 = 0b111;
const EXT_REF_FLAG_WIDE: u8 = 1 << 5;

const MAX_PACKED_LOCAL_PID_SERIAL: u32 = 0x00FF_FFFF;
const MAX_PACKED_LOCAL_PORT_ID: u64 = (1_u64 << 46) - 1;

/// Total words, including the header, of a boxed external identity.
///
/// Expects a validated `HDR_EXTERNAL_ID` header. PIDs, ports and compact
/// references take two words. Wide references store their IDs two per body word.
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

#[inline]
fn external_node_slot(hdr: HeaderWord) -> Option<NodeSlot> {
    u32::try_from(hdr.payload_bits()).ok().map(NodeSlot)
}

/// The node slot, stored IDs and ID count of an external reference in either
/// layout. Returns `None` for malformed or truncated records.
#[must_use]
pub fn external_ref_parts(words: &[RawWord]) -> Option<(NodeSlot, [u32; REF_MAX_IDS], usize)> {
    decode_external_ref(words).ok()
}

fn decode_external_ref(
    words: &[RawWord],
) -> Result<(NodeSlot, [u32; REF_MAX_IDS], usize), BridgeError> {
    let hdr = HeaderWord(words.first().ok_or(BridgeError::TruncatedIdentity)?.0);
    let flags = hdr.flags();
    const REF_FLAGS_MASK: u8 =
        EXT_ID_KIND_MASK | (EXT_REF_LEN_MASK << EXT_REF_LEN_SHIFT) | EXT_REF_FLAG_WIDE;
    if hdr.subtag_raw() != HDR_EXTERNAL_ID
        || flags & EXT_ID_KIND_MASK != EXT_ID_KIND_REF
        || flags & !REF_FLAGS_MASK != 0
    {
        return Err(BridgeError::ExpectedRef);
    }
    let len_field = usize::from((flags >> EXT_REF_LEN_SHIFT) & EXT_REF_LEN_MASK);
    let wide = flags & EXT_REF_FLAG_WIDE != 0;
    let payload = hdr.payload_bits();
    let (slot, len) = if wide {
        if !(1..=REF_MAX_IDS).contains(&len_field) {
            return Err(BridgeError::InvalidRefLen);
        }
        (
            external_node_slot(hdr).ok_or(BridgeError::ExpectedRef)?,
            len_field,
        )
    } else {
        let len = match len_field {
            0 => 3,
            1..=3 => len_field,
            _ => return Err(BridgeError::InvalidRefLen),
        };
        (NodeSlot((payload & EXT_REF_NODE_SLOT_MASK) as u32), len)
    };

    let mut ids = [0u32; REF_MAX_IDS];
    let w1 = words.get(1).ok_or(BridgeError::TruncatedIdentity)?.0;
    ids[0] = w1 as u32;
    ids[1] = (w1 >> 32) as u32;
    if wide {
        if len > 2 {
            let w2 = words.get(2).ok_or(BridgeError::TruncatedIdentity)?.0;
            ids[2] = w2 as u32;
            ids[3] = (w2 >> 32) as u32;
        }
        if len > 4 {
            ids[4] = words.get(3).ok_or(BridgeError::TruncatedIdentity)?.0 as u32;
        }
    } else {
        ids[2] = (payload >> 17) as u32;
    }
    Ok((slot, ids, len))
}

/// The words of an external reference to `slot` with `ids`: the compact two-word
/// layout when up to three ids and the slot fit, the wide layout otherwise.
///
/// # Errors
///
/// Returns [`BridgeError::InvalidRefLen`] when `ids` is empty or longer than five.
pub fn external_ref_words(slot: NodeSlot, ids: &[u32]) -> Result<EncodedIdentity, BridgeError> {
    let len = ids.len();
    if len == 0 || len > REF_MAX_IDS {
        return Err(BridgeError::InvalidRefLen);
    }
    let id = |i| u64::from(ids.get(i).copied().unwrap_or(0));
    let first = RawWord(id(0) | (id(1) << 32));
    let flags = EXT_ID_KIND_REF | ((len as u8) << EXT_REF_LEN_SHIFT);
    if len <= 3 && u64::from(slot.0) <= EXT_REF_NODE_SLOT_MASK {
        let payload = (id(2) << 17) | u64::from(slot.0);
        let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, flags, payload).0);
        return Ok(EncodedIdentity::boxed2(hdr, first));
    }
    let flags = flags | EXT_REF_FLAG_WIDE;
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, flags, u64::from(slot.0)).0);
    let second = RawWord(id(2) | (id(3) << 32));
    Ok(match len {
        1 | 2 => EncodedIdentity::boxed2(hdr, first),
        3 | 4 => EncodedIdentity::boxed3(hdr, first, second),
        _ => EncodedIdentity::boxed4(hdr, first, second, RawWord(id(4))),
    })
}

/// Errors returned by lossless `RawWord` / table conversions against `erly-symbols`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum BridgeError {
    /// Atom or node name exceeds OTP's 255-character limit.
    AtomTooLong = 1,
    /// `RawWord` does not carry an immediate atom tag.
    ExpectedAtom = 3,
    /// Atom index is absent from [`AtomTable`] (including reserved index `0`).
    UnknownAtomId = 4,
    /// [`AtomTable`] refused a new atom under its configured limits.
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
            Self::ExpectedAtom => f.write_str("expected immediate atom RawWord"),
            Self::UnknownAtomId => f.write_str("atom index is not present in AtomTable"),
            Self::AtomTableOverflow => f.write_str("atom table cannot admit a new atom"),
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
    /// Keeps the low 10 bits of `sched_home` and the low 14 bits of `generation`.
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
    /// Keeps the low 14 bits of `generation`.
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

/// Returns whether `name` fits OTP's `MAX_ATOM_CHARACTERS = 255` codepoint cap.
#[inline]
pub(crate) fn atom_name_fits(name: &str) -> bool {
    name.len() <= MAX_ATOM_CHARACTERS || name.chars().nth(MAX_ATOM_CHARACTERS).is_none()
}

/// Interns a raw atom name subject to OTP's 255-character limit and the table's admission policy.
///
/// # Errors
///
/// Returns [`BridgeError::AtomTooLong`] if `name` contains more than 255 Unicode
/// scalar values, or [`BridgeError::AtomTableOverflow`] if the table refuses a new atom.
#[inline]
pub fn intern_atom_checked(atoms: &AtomTable, name: &str) -> Result<RawWord, BridgeError> {
    if !atom_name_fits(name) {
        return Err(BridgeError::AtomTooLong);
    }
    atoms
        .try_intern(name)
        .map(RawWord::atom)
        .map_err(|_| BridgeError::AtomTableOverflow)
}

/// Interns a canonical [`erly_symbols::Atom`] into `atoms`, returning its immediate `RawWord`.
///
/// Preserves `AtomTable`'s O(1) read/hash lookup and enforces OTP's 255-character limit.
///
/// # Errors
///
/// Returns [`BridgeError::AtomTooLong`] if the atom exceeds 255 Unicode scalar values,
/// or [`BridgeError::AtomTableOverflow`] if the table refuses a new atom.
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
    atoms
        .with_str(idx, |name| Atom::from_utf8(name.as_bytes()))
        .ok_or(BridgeError::UnknownAtomId)?
        .map_err(|_| BridgeError::AtomTooLong)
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
    let [hdr, payload] = erly_pid_to_external_words(nodes, pid);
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
    if hdr.subtag_raw() != HDR_EXTERNAL_ID || hdr.flags() != EXT_ID_KIND_PID {
        return Err(BridgeError::ExpectedPid);
    }
    let w1 = *words.get(1).ok_or(BridgeError::TruncatedIdentity)?;
    let slot = external_node_slot(hdr).ok_or(BridgeError::ExpectedPid)?;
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
    if hdr.subtag_raw() != HDR_EXTERNAL_ID || hdr.flags() != EXT_ID_KIND_PORT {
        return Err(BridgeError::ExpectedPort);
    }
    let w1 = *words.get(1).ok_or(BridgeError::TruncatedIdentity)?;
    let slot = external_node_slot(hdr).ok_or(BridgeError::ExpectedPort)?;
    let (node, creation) = resolve_node_atom(nodes, slot)?;
    Ok(Port::new(node, w1.0, creation))
}

// ============================================================================
// Ref: Local (`HDR_LOCAL_REF`) & External (`HDR_EXTERNAL_ID`) 96-bit / V4-NC
// ============================================================================

/// Encodes a [`Ref`] into boxed `RawWord`s. Local references use the first
/// three IDs, zero-filled when shorter, as in OTP's ordinary local ETF decoder.
/// Remote references preserve their node, creation, and full ID sequence.
///
/// # Errors
///
/// Returns [`BridgeError::InvalidRefLen`] if `reference.ids()` is outside `1..=5`,
/// or [`BridgeError::LocalRefOutOfRange`] if a local first ID exceeds 18 bits.
pub fn erly_ref_to_identity(
    nodes: &NodeIdentityTable,
    local_node: &str,
    local_creation: u32,
    reference: &Ref,
) -> Result<EncodedIdentity, BridgeError> {
    if reference.node().as_str() == local_node && reference.creation() == local_creation {
        let ids = reference.ids();
        let numbers = [
            ids.first().copied().unwrap_or(0),
            ids.get(1).copied().unwrap_or(0),
            ids.get(2).copied().unwrap_or(0),
        ];
        let (payload, word1) =
            crate::local_ref_from_numbers(numbers).ok_or(BridgeError::LocalRefOutOfRange)?;
        let hdr = RawWord(HeaderWord::new(HeaderSubtag::LocalRef, 0, payload).0);
        return Ok(EncodedIdentity::boxed2(hdr, RawWord(word1)));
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
    external_ref_words(
        nodes.intern(reference.node().as_str(), reference.creation()),
        ids,
    )
}

/// Decodes a boxed reference into a [`Ref`]. Local references return all three
/// IDs. External references retain their encoded ID count, node, and creation.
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
            let w1 = words.get(1).ok_or(BridgeError::TruncatedIdentity)?.0;
            let ids = crate::local_ref_numbers(hdr.payload_bits(), w1);
            Ref::new(local_node.clone(), local_creation, &ids)
                .map_err(|_| BridgeError::InvalidRefLen)
        }
        HDR_EXTERNAL_ID => {
            let (slot, ids, len) = decode_external_ref(words)?;
            let (node, creation) = resolve_node_atom(nodes, slot)?;
            Ref::new(node, creation, &ids[..len]).map_err(|_| BridgeError::InvalidRefLen)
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
/// Returns [`BridgeError::AtomTooLong`] if either atom exceeds 255 Unicode scalar values,
/// or [`BridgeError::AtomTableOverflow`] if the table refuses a new atom.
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

// To inspect the immediate conversion ABI on x86-64, emit assembly with
// `mise exec -- cargo rustc -p dreamvm-core-word --release --lib -- --emit=asm`
// and inspect the asm_probe_* bodies for indirect returns and panic calls.

/// Non-generic `--emit=asm` verification probe for immediate local atom encoding (`0` `sret`).
#[doc(hidden)]
#[inline(never)]
pub fn asm_probe_atom_index_to_raw(index: u32) -> RawWord {
    atom_index_to_raw_word(index)
}

/// Non-generic `--emit=asm` verification probe for immediate local atom decoding (`0` `sret`).
#[doc(hidden)]
#[inline(never)]
pub fn asm_probe_raw_to_atom_index(word: RawWord) -> Option<u32> {
    raw_word_to_atom_index(word)
}

/// Non-generic `--emit=asm` verification probe for immediate local PID encoding (`0` `sret`).
#[doc(hidden)]
#[inline(never)]
pub fn asm_probe_local_pid_to_raw(sched_home: u16, generation: u16, local_id: u32) -> RawWord {
    local_pid_to_raw_word(sched_home, generation, local_id)
}

/// Non-generic `--emit=asm` verification probe for immediate local PID decoding (`0` `sret`).
#[doc(hidden)]
#[inline(never)]
pub fn asm_probe_raw_to_local_pid(word: RawWord) -> Option<LocalPidParts> {
    raw_word_to_local_pid(word)
}

/// Non-generic `--emit=asm` verification probe for immediate local port encoding (`0` `sret`).
#[doc(hidden)]
#[inline(never)]
pub fn asm_probe_local_port_to_raw(local_id: u32, generation: u16) -> RawWord {
    local_port_to_raw_word(local_id, generation)
}

/// Non-generic `--emit=asm` verification probe for immediate local port decoding (`0` `sret`).
#[doc(hidden)]
#[inline(never)]
pub fn asm_probe_raw_to_local_port(word: RawWord) -> Option<LocalPortParts> {
    raw_word_to_local_port(word)
}

/// Non-generic `--emit=asm` verification probe for `erly_symbols::Pid` -> local `RawWord` (`0` `sret`).
#[doc(hidden)]
#[inline(never)]
pub fn asm_probe_erly_pid_to_local_raw(
    pid: &Pid,
    local_node: &str,
    local_creation: u32,
) -> Option<RawWord> {
    erly_pid_to_local_raw_word(pid, local_node, local_creation)
}

/// Non-generic `--emit=asm` verification probe for `erly_symbols::Port` -> local `RawWord` (`0` `sret`).
#[doc(hidden)]
#[inline(never)]
pub fn asm_probe_erly_port_to_local_raw(
    port: &Port,
    local_node: &str,
    local_creation: u32,
) -> Option<RawWord> {
    erly_port_to_local_raw_word(port, local_node, local_creation)
}
