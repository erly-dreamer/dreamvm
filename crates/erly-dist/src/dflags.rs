//! Distribution capability flags (`DFLAG_*`).
//!
//! [`DFlag`] enumerates the named capability flags from
//! `erts/emulator/beam/dist.h`. [`DFlags`] is the typed 64-bit wrapper
//! used on the wire in the `'N'` handshake message.

/// A named distribution capability flag from `dist.h`.
///
/// [`DFlag::bits`] returns each variant's wire mask. The bit values are
/// sourced verbatim from `erts/emulator/beam/dist.h` in the OTP source
/// tree; references note the specific `#define` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DFlag {
    /// Publication bit. A hidden node clears it, and OTP classifies the
    /// connection from the negotiated (intersected) flags: when the bit
    /// survives negotiation the connection is visible (normal), otherwise
    /// hidden (`dist_util.erl` `publish_flag/3`, `publish_type/1`). This
    /// is a distribution handshake capability only; EPMD registration and
    /// its `NAMES_RESP` listing are separate.
    ///
    /// `dist.h`: `DFLAG_PUBLISHED = 0x01`
    Published,

    /// Peer supports process monitoring (`monitor/2`, `demonitor/1`,
    /// `MonitorP` / `DemonitorP` / `MonitorPExit` DOPs).
    ///
    /// Part of `DFLAG_DIST_HOPEFULLY`; included in [`DFlags::default`].
    /// Without this flag a connected peer will not send monitor signals.
    ///
    /// `dist.h`: `DFLAG_DIST_MONITOR = 0x08`
    DistMonitor,

    /// Peer supports monitoring by registered name
    /// (`{Name, Node}` target form of `monitor/2`).
    ///
    /// Part of `DFLAG_DIST_HOPEFULLY`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_DIST_MONITOR_NAME = 0x20`
    DistMonitorName,

    /// Atom-cache negotiation flag (internal / deprecated use).
    ///
    /// In `dist.h` this bit (`DFLAG_ATOM_CACHE = 0x02`) was historically
    /// used to negotiate the in-band atom cache.  It is now superseded by
    /// `DFLAG_DIST_HDR_ATOM_CACHE` (0x2000).  In term_to_binary contexts
    /// OTP repurposes this bit as `DFLAG_DETERMINISTIC`.  Not set in
    /// [`DFlags::default`]; named here so raw peer flag words can be
    /// inspected by tool builders.
    ///
    /// `dist.h`: `DFLAG_ATOM_CACHE = 0x02`
    AtomCache,

    /// Peer supports extended references (longer ref words).
    ///
    /// Part of `DFLAG_DIST_MANDATORY_25`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_EXTENDED_REFERENCES = 0x04`
    ExtendedReferences,

    /// Internal-only flag related to hidden-node atom-cache state.
    ///
    /// Not set in [`DFlags::default`] and not used in the negotiated
    /// flag exchange.  Named here so that raw flag words from a peer
    /// that sets this bit can be inspected by tool builders.
    ///
    /// `dist.h`: `DFLAG_HIDDEN_ATOM_CACHE = 0x40`
    HiddenAtomCache,

    /// Peer supports `FUN_EXT` tag for fun values (older fun encoding).
    ///
    /// Part of `DFLAG_DIST_MANDATORY_25`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_FUN_TAGS = 0x10`
    FunTags,

    /// Peer supports `NEW_FUN_EXT` tag for fun values.
    ///
    /// `dist.h`: `DFLAG_NEW_FUN_TAGS = 0x80`
    NewFunTags,

    /// Peer supports extended pid and port encodings.
    ///
    /// Part of `DFLAG_DIST_MANDATORY_25`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_EXTENDED_PIDS_PORTS = 0x100`
    ExtendedPidsPorts,

    /// Peer supports the export pointer tag in ETF.
    ///
    /// Part of `DFLAG_DIST_MANDATORY_25`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_EXPORT_PTR_TAG = 0x200`
    ExportPtrTag,

    /// Peer supports bit-binary (bitstring) encoding in ETF.
    ///
    /// Part of `DFLAG_DIST_MANDATORY_25`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_BIT_BINARIES = 0x400`
    BitBinaries,

    /// Peer supports the new IEEE 754 float encoding in ETF.
    ///
    /// Part of `DFLAG_DIST_MANDATORY_25`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_NEW_FLOATS = 0x800`
    NewFloats,

    /// Peer supports Unicode I/O.
    ///
    /// Part of `DFLAG_DIST_DEFAULT`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_UNICODE_IO = 0x1000`
    UnicodeIo,

    /// Peer wants to use the in-band atom-cache distribution header.
    ///
    /// Set in [`DFlags::default`]; the cache engages when both peers
    /// set this flag.  Callers can clear it via
    /// `DFlags::default().clear(DFlag::DistHdrAtomCache)` for
    /// testing or for deployments that prefer the simpler
    /// `'p'` pass-through path.
    ///
    /// `dist.h`: `DFLAG_DIST_HDR_ATOM_CACHE = 0x2000`
    DistHdrAtomCache,

    /// Peer supports small atom tags (`SMALL_ATOM_EXT`, tag 115) in ETF.
    ///
    /// Part of `DFLAG_DIST_DEFAULT`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_SMALL_ATOM_TAGS = 0x4000`
    SmallAtomTags,

    /// Internal-only flag for ETS compressed tables.
    ///
    /// Not set in [`DFlags::default`] and not used in the distribution
    /// flag exchange.  Named here so raw peer flag words can be
    /// inspected by tool builders.
    ///
    /// `dist.h`: `DFLAG_ETS_COMPRESSED = 0x8000`
    EtsCompressed,

    /// Peer supports UTF-8 atom encoding in ETF.
    ///
    /// Part of `DFLAG_DIST_MANDATORY_25`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_UTF8_ATOMS = 0x10000`
    Utf8Atoms,

    /// Peer supports map encoding in ETF (`MAP_EXT`, tag 116).
    ///
    /// Part of `DFLAG_DIST_MANDATORY_25`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_MAP_TAG = 0x20000`
    MapTag,

    /// Peer supports 32-bit creation values (OTP 19+).
    ///
    /// `dist.h`: `DFLAG_BIG_CREATION = 0x40000`
    BigCreation,

    /// Peer supports the `SEND_SENDER` control message (op 22).
    ///
    /// The caller selects [`DistMessage::SendSender`](crate::DistMessage::SendSender)
    /// over [`DistMessage::Send`](crate::DistMessage::Send);
    /// [`Connection::send`](crate::Connection::send) rejects `SendSender`
    /// unless this flag was negotiated, and never rewrites one family into
    /// the other.
    ///
    /// `dist.h`: `DFLAG_SEND_SENDER = 0x80000`
    SendSender,

    /// Peer uses big sequence-trace labels.
    ///
    /// Part of `DFLAG_DIST_DEFAULT`; included in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_BIG_SEQTRACE_LABELS = 0x100000`
    BigSeqTraceLabels,

    /// Internal-only flag indicating a pending connection attempt.
    ///
    /// Not set in [`DFlags::default`] and not used in the external flag
    /// exchange.  Named here so raw peer flag words can be inspected by
    /// tool builders.
    ///
    /// `dist.h`: `DFLAG_PENDING_CONNECT = 0x200000`
    PendingConnect,

    /// Peer supports `PAYLOAD_EXIT`, `PAYLOAD_EXIT2`, and
    /// `PAYLOAD_MONITOR_P_EXIT` control messages (ops 24, 26, 28).
    ///
    /// `dist.h`: `DFLAG_EXIT_PAYLOAD = 0x400000`
    ExitPayload,

    /// Peer supports the `'E'`/`'F'` fragment distribution header.
    ///
    /// Set in [`DFlags::default`]. When negotiated together with
    /// [`DFlag::DistHdrAtomCache`], [`Connection::send`](crate::Connection::send)
    /// splits a message body exceeding [`FRAGMENT_SIZE`](crate::FRAGMENT_SIZE)
    /// (64 KiB) into a `DIST_FRAG_HEADER` frame followed by as many
    /// `DIST_FRAG_CONT` frames as needed; its pass-through framing (no atom
    /// cache) is never fragmented. The inbound
    /// reassembler buffers `'F'` continuations by sequence id and
    /// delivers the complete message when the final fragment arrives.
    ///
    /// `dist.h`: `DFLAG_FRAGMENTS = 0x800000`
    Fragments,

    /// Peer supports the version-6 `'N'` handshake packet (OTP 23+).
    ///
    /// DREAM speaks dist version 6, so this flag is mandatory.
    ///
    /// `dist.h`: `DFLAG_HANDSHAKE_23 = 0x1000000`
    Handshake23,

    /// Peer supports the OTP-23 `UNLINK_ID` / `UNLINK_ID_ACK` protocol
    /// (ops 35 / 36). Mandatory as of OTP 26
    /// (`DFLAG_DIST_MANDATORY_26`).
    ///
    /// `dist.h`: `DFLAG_UNLINK_ID = 0x2000000`
    UnlinkId,

    /// Peer supports all capability flags that became mandatory in
    /// OTP 25. Despite the name, the digest algorithm is still MD5.
    ///
    /// `dist.h`: `DFLAG_MANDATORY_25_DIGEST = 0x4000000`
    Mandatory25Digest,

    /// Requests a dynamic node name from the acceptor (`'named:'` status
    /// branch). Set this flag (on an `undefined@host` identity) to initiate a
    /// dynamic-name handshake: [`crate::Handshake::initiate`] then sends a
    /// host-only `send_name` and adopts the acceptor-assigned name + creation
    /// when the `'named:'` status arrives. Not set in [`DFlags::default`];
    /// opt in per connection.
    ///
    /// `dist.h`: `DFLAG_NAME_ME = 0x2_0000_0000` (bit 33)
    NameMe,

    /// Peer supports v4 node containers (64-bit pid/port/ref numbers).
    /// Mandatory as of OTP 26 (`DFLAG_DIST_MANDATORY_26`).
    ///
    /// `dist.h`: `DFLAG_V4_NC = 0x4_0000_0000` (bit 34)
    V4Nc,

    /// Peer supports process aliases (`ALIAS_SEND`, op 33).
    ///
    /// Set in [`DFlags::default`]. A real BEAM peer delivers a message to
    /// an alias (such as a `gen_server:call` reply, which is tagged with
    /// the caller's alias) as `ALIAS_SEND` when only this flag is
    /// negotiated. When [`DFlag::AltactSig`] is negotiated as well, an
    /// OTP 28+ peer sends alias-targeted messages as `ALTACT_SIG_SEND`
    /// (op 37) instead (`dist.c` `erts_dsig_send_msg`).
    ///
    /// `dist.h`: `DFLAG_ALIAS = 0x8_0000_0000` (bit 35)
    Alias,

    /// Peer supports `SPAWN_REQUEST` / `SPAWN_REPLY` family (ops
    /// 29-32).  Set in [`DFlags::default`].
    ///
    /// `dist.h`: `DFLAG_SPAWN = 0x1_0000_0000` (bit 32)
    Spawn,

    /// Peer supports the `ALTACT_SIG_SEND` signal family (op 37, OTP 28+).
    ///
    /// Set in [`DFlags::default`]. Introduced in OTP 28, which defines
    /// `DFLAG_ALTACT_SIG = 0x20 << 32` and includes it in
    /// `DFLAG_DIST_HOPEFULLY` / `DFLAG_DIST_DEFAULT`. OTP 26-27 have no such
    /// flag and no op 37; setting it in our outgoing set is harmless against
    /// them because it is a rejectable flag (masked out by the AND
    /// negotiation when the peer does not set it). When negotiated, op 37
    /// decodes to
    /// [`crate::DistMessage::AltactSigSend`] and a modern peer delivers
    /// alias-targeted and priority signals (such as alias-tagged
    /// `gen_server:call` replies) via this op rather than `ALIAS_SEND`.
    ///
    /// `dist.h`: `DFLAG_ALTACT_SIG = 0x20 << 32` (bit 37)
    AltactSig,

    /// Internal-only flag for local distribution extension (node-local
    /// term encoding). Not set in [`DFlags::default`] and not used in
    /// the external flag exchange. Named here so raw peer flag words can
    /// be inspected by tool builders.
    ///
    /// `dist.h`: `DFLAG_LOCAL_EXT = 0x10 << 32` (bit 36)
    LocalExt,

    /// Peer supports native records (`DFLAG_NATIVE_RECORDS`, OTP 29+).
    ///
    /// `dist.h`: `DFLAG_NATIVE_RECORDS = 0x40 << 32` (bit 38)
    NativeRecords,
}

impl DFlag {
    /// Returns the bit value for this flag, matching the `dist.h` define.
    pub const fn bits(self) -> u64 {
        match self {
            Self::Published => 0x01,
            Self::AtomCache => 0x02,
            Self::ExtendedReferences => 0x04,
            Self::DistMonitor => 0x08,
            Self::FunTags => 0x10,
            Self::DistMonitorName => 0x20,
            Self::HiddenAtomCache => 0x40,
            Self::NewFunTags => 0x80,
            Self::ExtendedPidsPorts => 0x100,
            Self::ExportPtrTag => 0x200,
            Self::BitBinaries => 0x400,
            Self::NewFloats => 0x800,
            Self::UnicodeIo => 0x1000,
            Self::DistHdrAtomCache => 0x2000,
            Self::SmallAtomTags => 0x4000,
            Self::EtsCompressed => 0x8000,
            Self::Utf8Atoms => 0x0001_0000,
            Self::MapTag => 0x0002_0000,
            Self::BigCreation => 0x0004_0000,
            Self::SendSender => 0x0008_0000,
            Self::BigSeqTraceLabels => 0x0010_0000,
            Self::PendingConnect => 0x0020_0000,
            Self::ExitPayload => 0x0040_0000,
            Self::Fragments => 0x0080_0000,
            Self::Handshake23 => 0x0100_0000,
            Self::UnlinkId => 0x0200_0000,
            Self::Mandatory25Digest => 0x0400_0000,
            Self::Spawn => 0x1_0000_0000,
            Self::NameMe => 0x2_0000_0000,
            Self::V4Nc => 0x4_0000_0000,
            Self::Alias => 0x8_0000_0000,
            Self::LocalExt => 0x10_0000_0000,
            Self::AltactSig => 0x20_0000_0000,
            Self::NativeRecords => 0x40_0000_0000,
        }
    }
}

/// A typed 64-bit capability flag word for the Erlang distribution
/// protocol.
///
/// Wraps a `u64` bitfield whose named bits correspond to [`DFlag`]
/// variants (sourced from `dist.h`). Used in the `'N'` handshake packet.
///
/// Construct via [`DFlags::default`] for a sensible modern outgoing set,
/// then adjust with [`DFlags::set`] / [`DFlags::clear`] as needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DFlags(u64);

impl DFlags {
    /// Returns `true` if the given flag is set.
    pub fn contains(self, flag: DFlag) -> bool {
        self.0 & flag.bits() != 0
    }

    /// Returns a new `DFlags` with the given flag set.
    #[must_use]
    pub fn set(self, flag: DFlag) -> Self {
        Self(self.0 | flag.bits())
    }

    /// Returns a new `DFlags` with the given flag cleared.
    #[must_use]
    pub fn clear(self, flag: DFlag) -> Self {
        Self(self.0 & !flag.bits())
    }

    /// Returns the raw 64-bit bitfield value.
    pub fn bits(self) -> u64 {
        self.0
    }

    /// Constructs a `DFlags` from a raw 64-bit bitfield value.
    ///
    /// Bits not corresponding to any known [`DFlag`] are preserved;
    /// callers can inspect them via [`DFlags::bits`].
    pub fn from_bits(bits: u64) -> Self {
        Self(bits)
    }
}

impl Default for DFlags {
    /// The recommended outgoing flag set.
    ///
    /// Mirrors `DFLAG_DIST_DEFAULT` in `dist.h` (`dist.h:113-123`) for a
    /// modern (OTP 23+) peer, minus the flags we explicitly reject or that
    /// OTP sets conditionally:
    ///
    /// - Included (`DFLAG_DIST_MANDATORY_25`, `dist.h:80-90`):
    ///   `EXTENDED_REFERENCES`, `FUN_TAGS`, `EXTENDED_PIDS_PORTS`,
    ///   `UTF8_ATOMS`, `NEW_FUN_TAGS`, `BIG_CREATION`, `NEW_FLOATS`,
    ///   `MAP_TAG`, `EXPORT_PTR_TAG`, `BIT_BINARIES`, `HANDSHAKE_23`.
    /// - Included (`DFLAG_DIST_MANDATORY_26`, `dist.h:93-94`):
    ///   `V4_NC`, `UNLINK_ID`.
    /// - Included (`DFLAG_DIST_HOPEFULLY`, `dist.h:105-110`):
    ///   `DIST_MONITOR`, `DIST_MONITOR_NAME`, `SPAWN`, `ALTACT_SIG`,
    ///   `ALIAS`, `NATIVE_RECORDS`.
    /// - Included (additional `DFLAG_DIST_DEFAULT` bits):
    ///   `UNICODE_IO`, `DIST_HDR_ATOM_CACHE`, `SMALL_ATOM_TAGS`,
    ///   `SEND_SENDER`, `BIG_SEQTRACE_LABELS`, `EXIT_PAYLOAD`,
    ///   `FRAGMENTS`, `MANDATORY_25_DIGEST`.
    /// - Excluded: `HIDDEN_ATOM_CACHE`, `NAME_ME` (internal / opt-in only).
    /// - Excluded: `PUBLISHED`. OTP's `DFLAG_DIST_DEFAULT` does not include
    ///   `DFLAG_PUBLISHED`; OTP sets it conditionally in `adjust_flags` based
    ///   on the node's hidden/published policy (`dist_util.erl:adjust_flags/1`,
    ///   `publish_flag/1`). Callers that want the legacy node-publication
    ///   marker should set it explicitly:
    ///   `DFlags::default().set(DFlag::Published)`.
    ///
    /// `ALTACT_SIG` is part of OTP-28+'s `DFLAG_DIST_HOPEFULLY` (and thus
    /// `DFLAG_DIST_DEFAULT` from OTP 28); negotiating it is what a modern node
    /// does. Once negotiated, an OTP-28+ peer delivers alias-targeted and
    /// priority signals as `ALTACT_SIG_SEND` (op 37) rather than `ALIAS_SEND`
    /// (op 33), including alias-tagged `gen_server:call` replies. Callers that decode replies must handle
    /// [`crate::DistMessage::AltactSigSend`] accordingly ([`crate::rpc::Rpc`] does).
    ///
    /// The individual mandatory-25 flag bits (`EXTENDED_REFERENCES`,
    /// `FUN_TAGS`, etc.) are ORed in alongside `MANDATORY_25_DIGEST` so that
    /// a peer validating raw flag bits without expanding the composite digest
    /// bit sees each capability flag present independently, matching OTP's own
    /// `DFLAG_DIST_DEFAULT` layout.
    fn default() -> Self {
        let bits =
            // DFLAG_DIST_MANDATORY_25 (dist.h:80-90)
            DFlag::ExtendedReferences.bits()
            | DFlag::FunTags.bits()
            | DFlag::ExtendedPidsPorts.bits()
            | DFlag::Utf8Atoms.bits()
            | DFlag::NewFunTags.bits()
            | DFlag::BigCreation.bits()
            | DFlag::NewFloats.bits()
            | DFlag::MapTag.bits()
            | DFlag::ExportPtrTag.bits()
            | DFlag::BitBinaries.bits()
            | DFlag::Handshake23.bits()
            // DFLAG_DIST_MANDATORY_26 (dist.h:93-94)
            | DFlag::V4Nc.bits()
            | DFlag::UnlinkId.bits()
            // DFLAG_DIST_HOPEFULLY subset (dist.h:105-110)
            | DFlag::DistMonitor.bits()
            | DFlag::DistMonitorName.bits()
            | DFlag::Spawn.bits()
            | DFlag::AltactSig.bits()
            | DFlag::Alias.bits()
            | DFlag::NativeRecords.bits()
            // Additional DFLAG_DIST_DEFAULT bits (dist.h:113-123)
            | DFlag::UnicodeIo.bits()
            | DFlag::DistHdrAtomCache.bits()
            | DFlag::SmallAtomTags.bits()
            | DFlag::SendSender.bits()
            | DFlag::BigSeqTraceLabels.bits()
            | DFlag::ExitPayload.bits()
            | DFlag::Fragments.bits()
            | DFlag::Mandatory25Digest.bits();
        Self(bits)
    }
}
