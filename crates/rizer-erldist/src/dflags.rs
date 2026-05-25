//! Distribution capability flags (`DFLAG_*`).
//!
//! [`DFlag`] enumerates the named capability flags from
//! `erts/emulator/beam/dist.h`. [`DFlags`] is the typed 64-bit wrapper
//! used on the wire in the `'N'` handshake message.

/// A named distribution capability flag from `dist.h`.
///
/// Each variant carries its bit value via `as u64`. The bit values are
/// sourced verbatim from `erts/emulator/beam/dist.h` in the OTP source
/// tree; references note the specific `#define` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DFlag {
    /// Node is published (visible in EPMD `NAMES_RESP`).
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

    /// Internal-only flag related to hidden-node atom-cache state.
    ///
    /// Not set in [`DFlags::default`] and not used in the negotiated
    /// flag exchange.  Named here so that raw flag words from a peer
    /// that sets this bit can be inspected by tool builders.
    ///
    /// `dist.h`: `DFLAG_HIDDEN_ATOM_CACHE = 0x40`
    HiddenAtomCache,

    /// Peer supports `NEW_FUN_EXT` tag for fun values.
    ///
    /// `dist.h`: `DFLAG_NEW_FUN_TAGS = 0x80`
    NewFunTags,

    /// Peer wants to use the in-band atom-cache distribution header.
    ///
    /// Set in [`DFlags::default`]; the cache engages when both peers
    /// set this flag.  Consumers can clear it via
    /// `DFlags::default().clear(DFlag::DistHdrAtomCache)` for
    /// testing or for deployments that prefer the simpler
    /// `'p'` pass-through path.
    ///
    /// `dist.h`: `DFLAG_DIST_HDR_ATOM_CACHE = 0x2000`
    DistHdrAtomCache,

    /// Peer supports 32-bit creation values (OTP 19+).
    ///
    /// `dist.h`: `DFLAG_BIG_CREATION = 0x40000`
    BigCreation,

    /// Peer supports the `SEND_SENDER` control message (op 22).
    ///
    /// When negotiated, `SEND` is replaced by `SEND_SENDER` in the
    /// outbound direction.
    ///
    /// `dist.h`: `DFLAG_SEND_SENDER = 0x80000`
    SendSender,

    /// Peer supports `PAYLOAD_EXIT`, `PAYLOAD_EXIT2`, and
    /// `PAYLOAD_MONITOR_P_EXIT` control messages (ops 24, 26, 28).
    ///
    /// `dist.h`: `DFLAG_EXIT_PAYLOAD = 0x400000`
    ExitPayload,

    /// Peer supports the `'E'`/`'F'` fragment distribution header.
    ///
    /// v0.1 declares this flag *rejected* (fragments are out of scope).
    /// See `docs/crates/rizer-erldist.md` Out of scope.
    ///
    /// `dist.h`: `DFLAG_FRAGMENTS = 0x800000`
    Fragments,

    /// Peer supports the version-6 `'N'` handshake packet (OTP 23+).
    ///
    /// v0.1 targets dist version 6; this flag is mandatory.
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
    /// OTP 25. Despite the name, the digest algorithm is still MD5;
    /// see `docs/crates/rizer-erldist.md` Notes on design choices.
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
    /// Required by v0.1: OTP 28's `gen:reply` for an alias-tagged
    /// `From` lands on the wire as `ALIAS_SEND` (`gen.erl:549-550`),
    /// so any `gen_server:call` reply (`rpc:call`, `gen_statem:call`,
    /// ...) from a real BEAM peer arrives via this op. Set in
    /// [`DFlags::default`].
    ///
    /// The replacement `DFLAG_ALTACT_SIG` (op 37) is OTP-28+ only and
    /// not yet how OTP itself replies; the deprecation note in
    /// `dist.h` is forward-looking.
    ///
    /// `dist.h`: `DFLAG_ALIAS = 0x8_0000_0000` (bit 35)
    Alias,

    /// Peer supports `SPAWN_REQUEST` / `SPAWN_REPLY` family (ops
    /// 29-32).  Set in [`DFlags::default`]; encode/decode shipped in
    /// Wave 1.
    ///
    /// `dist.h`: `DFLAG_SPAWN = 0x1_0000_0000` (bit 32)
    Spawn,

    /// Peer supports the `ALTACT_SIG_SEND` signal family (op 37, OTP 28+).
    ///
    /// Set in [`DFlags::default`]. OTP 28+ includes this in
    /// `DFLAG_DIST_HOPEFULLY` / `DFLAG_DIST_DEFAULT`; OTP 26-27 defines the
    /// flag (`DFLAG_ALTACT_SIG = 0x20 << 32`) but does NOT include it in
    /// `DFLAG_DIST_HOPEFULLY` -- that addition was made in OTP 28. Setting it
    /// in our outgoing set is harmless against OTP 26-27 peers because it is a
    /// rejectable flag (masked out by the AND negotiation if the peer does not
    /// set it). When negotiated, op 37 decodes to
    /// [`crate::DistMessage::AltactSigSend`] and a modern peer delivers
    /// alias-targeted and priority signals (e.g. `gen_server:call` replies)
    /// via this op rather than `ALIAS_SEND`.
    ///
    /// `dist.h`: `DFLAG_ALTACT_SIG = 0x20 << 32` (bit 37)
    AltactSig,

    /// Peer supports native records (`DFLAG_NATIVE_RECORDS`, OTP 29+).
    ///
    /// A forward-compat flag; we do not set it in our outgoing flag set
    /// and do not decode the `RECORD_EXT` tag (`'C'`). OTP 29+ adds this
    /// to `DFLAG_DIST_HOPEFULLY`; OTP 26-27 and OTP 28 do not include it.
    /// We still leave it cleared in our outgoing set so the AND negotiation
    /// masks it out (`RECORD_EXT` is out of domain per the Cleared/out-of-domain
    /// section of the scope doc).
    ///
    /// `dist.h`: `DFLAG_NATIVE_RECORDS = 0x40 << 32` (bit 38)
    NativeRecords,
}

impl DFlag {
    /// Returns the bit value for this flag, matching the `dist.h` define.
    pub const fn bits(self) -> u64 {
        match self {
            Self::Published => 0x01,
            Self::DistMonitor => 0x08,
            Self::DistMonitorName => 0x20,
            Self::HiddenAtomCache => 0x40,
            Self::NewFunTags => 0x80,
            Self::DistHdrAtomCache => 0x2000,
            Self::BigCreation => 0x0004_0000,
            Self::SendSender => 0x0008_0000,
            Self::ExitPayload => 0x0040_0000,
            Self::Fragments => 0x0080_0000,
            Self::Handshake23 => 0x0100_0000,
            Self::UnlinkId => 0x0200_0000,
            Self::Mandatory25Digest => 0x0400_0000,
            Self::Spawn => 0x1_0000_0000,
            Self::NameMe => 0x2_0000_0000,
            Self::V4Nc => 0x4_0000_0000,
            Self::Alias => 0x8_0000_0000,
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
    /// The recommended outgoing flag set for v0.1.
    ///
    /// Mirrors `DFLAG_DIST_DEFAULT` in `dist.h` for a modern (OTP 23+) peer,
    /// minus the flags we explicitly reject or that OTP sets conditionally:
    /// - Included: `DIST_MONITOR`, `DIST_MONITOR_NAME`, `NEW_FUN_TAGS`,
    ///   `BIG_CREATION`, `HANDSHAKE_23`, `UNLINK_ID`, `MANDATORY_25_DIGEST`,
    ///   `EXIT_PAYLOAD`, `SEND_SENDER`, `V4_NC`, `ALIAS`, `ALTACT_SIG`,
    ///   `DIST_HDR_ATOM_CACHE`, `SPAWN`.
    /// - Excluded: `FRAGMENTS` (fragmentation out of scope v0.1),
    ///   `HIDDEN_ATOM_CACHE`, `NAME_ME`.
    /// - Excluded: `PUBLISHED`. OTP's `DFLAG_DIST_DEFAULT` does not include
    ///   `DFLAG_PUBLISHED`; OTP sets it conditionally in `adjust_flags` based
    ///   on the node's hidden/published policy (`dist_util.erl:adjust_flags/1`,
    ///   `publish_flag/1`). Consumers that want the legacy node-publication
    ///   marker should set it explicitly:
    ///   `DFlags::default().set(DFlag::Published)`.
    ///
    /// `ALTACT_SIG` is part of OTP-28+'s `DFLAG_DIST_HOPEFULLY` (and thus
    /// `DFLAG_DIST_DEFAULT` from OTP 28); negotiating it is what a modern node
    /// does. Once negotiated, an OTP-28+ peer delivers alias-targeted and
    /// priority signals as `ALTACT_SIG_SEND` (op 37) rather than `ALIAS_SEND`
    /// (op 33) -- in particular every `rpc:call` / `gen_server:call` reply
    /// (which is sent to an alias). Consumers that decode replies must handle
    /// [`crate::DistMessage::AltactSigSend`] accordingly (`rizer-rpc` does).
    fn default() -> Self {
        let bits = DFlag::DistMonitor.bits()
            | DFlag::DistMonitorName.bits()
            | DFlag::NewFunTags.bits()
            | DFlag::BigCreation.bits()
            | DFlag::Handshake23.bits()
            | DFlag::UnlinkId.bits()
            | DFlag::Mandatory25Digest.bits()
            | DFlag::ExitPayload.bits()
            | DFlag::SendSender.bits()
            | DFlag::V4Nc.bits()
            | DFlag::Alias.bits()
            | DFlag::AltactSig.bits()
            | DFlag::DistHdrAtomCache.bits()
            | DFlag::Spawn.bits();
        Self(bits)
    }
}
