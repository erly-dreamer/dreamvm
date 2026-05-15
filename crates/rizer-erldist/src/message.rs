//! Distribution control-message shapes.
//!
//! [`DistMessage`] is the closed enumeration of control-message tuples
//! that v0.1 encodes and decodes, one variant per `enum dop` value in
//! `dist.h`. Each variant carries the typed fields per the
//! `erl_dist_protocol.md` control-message section.

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid, Ref};

use crate::DFlag;

/// An option element in a `SPAWN_REQUEST` Opts list.
///
/// OTP encodes spawn options as a proper list; each element is either a
/// bare atom (`link`, `monitor`) or a two-tuple `{Key, Value}`.  Unknown
/// options are preserved as raw `Term`s for round-trip fidelity.
///
/// Reference: `erts/emulator/beam/dist.c` spawn-request encoding and
/// `spawn_opt/4` option descriptions.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SpawnOption {
    /// Spawn with a link established.
    Link,
    /// Spawn with a monitor established.
    Monitor,
    /// Spawn with a specific scheduling priority.  Valid atoms per OTP:
    /// `low`, `normal`, `high`, `max`.
    Priority(Atom),
    /// Spawn with a specific group-leader pid.
    GroupLeader(Pid),
    /// Spawn with a max-heap-size ceiling.
    MaxHeapSize(u64),
    /// An option we do not recognise; preserved as-is for round-trip.
    Other(Term),
}

/// Flags carried in a `SPAWN_REPLY` / `SPAWN_REPLY_TT` control tuple.
///
/// Bits 0 and 1 are named (`link_setup`, `monitor_setup`) per
/// `erts/emulator/beam/dist.h:185-186`. Bits 2+ are stored opaquely in
/// `reserved` so future OTP versions that set higher bits round-trip
/// cleanly. Two `SpawnReplyFlags` values compare equal iff every named
/// bit AND the opaque tail agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpawnReplyFlags {
    /// Bit 0: a link between the spawned and requesting process was set up.
    pub link_setup: bool,
    /// Bit 1: a monitor from the requesting process was set up.
    pub monitor_setup: bool,
    /// Bits 2 and higher of the wire flag word, opaque to v0.1. The low
    /// two bits of this field are always zero.
    pub reserved: u64,
}

impl SpawnReplyFlags {
    /// Decode from the raw u64 carried in the SPAWN_REPLY control tuple.
    pub fn from_raw(raw: u64) -> Self {
        SpawnReplyFlags {
            link_setup: (raw & 0x1) != 0,
            monitor_setup: (raw & 0x2) != 0,
            reserved: raw & !0x3,
        }
    }

    /// Encode back to a u64.
    pub fn to_raw(self) -> u64 {
        self.reserved | (self.link_setup as u64) | ((self.monitor_setup as u64) << 1)
    }
}

/// The result field of a `SPAWN_REPLY` / `SPAWN_REPLY_TT` message.
///
/// A successful spawn carries the new process's `Pid`; a failed spawn
/// carries an error `Atom` (e.g. `badarg`, `system_limit`).
///
/// Reference: `erts/emulator/beam/dist.c` spawn-reply encoding.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SpawnResult {
    /// Spawn succeeded; the new process's pid.
    Spawned(Pid),
    /// Spawn failed; the error reason as an atom.
    Error(Atom),
}

// MonitorTarget is defined once in rizer-symbols per ADR 0004.
pub use rizer_symbols::MonitorTarget;

/// A typed distribution control message.
///
/// Each variant corresponds to one `enum dop` value in
/// `erts/emulator/beam/dist.h`. v0.1 covers the OTP-22-and-earlier
/// baseline, OTP-22 `PAYLOAD_*` variants, OTP-23 unlink protocol, and
/// OTP-21 `SEND_SENDER`.
///
/// Unsupported opcodes surface as [`crate::DistEvent::UnsupportedOp`]
/// rather than failing the connection.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum DistMessage {
    /// Establish a link between two processes. Op 1.
    ///
    /// Wire shape: `{1, FromPid, ToPid}` (3-tuple).
    /// Reference: `erl_dist_protocol.md` `LINK`.
    Link {
        /// The process initiating the link.
        from: Pid,
        /// The process to link to.
        to: Pid,
    },

    /// Send a message to a process by `Pid`. Op 2.
    ///
    /// Wire shape: `{2, Unused, ToPid}` + payload. The `Unused` slot
    /// is sent as `nil` and ignored on decode per the spec.
    /// Reference: `erl_dist_protocol.md` `SEND`.
    Send {
        /// The destination process.
        to: Pid,
        /// The message payload (arbitrary ETF term).
        message: Term,
    },

    /// Exit signal with reason (pre-`PAYLOAD_EXIT` shape). Op 3.
    ///
    /// Wire shape: `{3, FromPid, ToPid, Reason}` (4-tuple).
    /// Reference: `erl_dist_protocol.md` `EXIT`.
    Exit {
        /// The exiting process.
        from: Pid,
        /// The process receiving the exit signal.
        to: Pid,
        /// The exit reason term.
        reason: Term,
    },

    /// Send a message to a registered name. Op 6.
    ///
    /// Wire shape: `{6, FromPid, Unused, ToName}` + payload.  The `Unused`
    /// slot is a 4-tuple's second element; it is sent as `nil` and ignored
    /// on decode.
    /// Reference: `erl_dist_protocol.md` `REG_SEND`.
    RegSend {
        /// The sending process.
        from: Pid,
        /// The registered name of the destination.
        to_name: Atom,
        /// The message payload.
        message: Term,
    },

    /// Set the group leader of a process. Op 7.
    ///
    /// Wire shape: `{7, FromPid, ToPid}` (3-tuple).
    /// Reference: `erl_dist_protocol.md` `GROUP_LEADER`.
    GroupLeader {
        /// The process requesting the group leader change.
        from: Pid,
        /// The process whose group leader is being set.
        to: Pid,
    },

    /// Send an exit2 signal (pre-`PAYLOAD_EXIT2` shape). Op 8.
    ///
    /// Wire shape: `{8, FromPid, ToPid, Reason}` (4-tuple).
    /// Reference: `erl_dist_protocol.md` `EXIT2`.
    Exit2 {
        /// The signalling process.
        from: Pid,
        /// The process receiving the exit2 signal.
        to: Pid,
        /// The exit reason term.
        reason: Term,
    },

    /// Establish a monitor from `from` to `to`. Op 19.
    ///
    /// Wire shape: `{19, FromPid, ToProc, Ref}` (4-tuple).
    /// `ToProc` is either a `Pid` or an `Atom` registered name.
    /// Reference: `erl_dist_protocol.md` `MONITOR_P`.
    MonitorP {
        /// The monitoring process.
        from: Pid,
        /// The process being monitored (pid or registered name).
        to: MonitorTarget,
        /// The monitor reference.
        ref_: Ref,
    },

    /// Remove a monitor. Op 20.
    ///
    /// Wire shape: `{20, FromPid, ToProc, Ref}` (4-tuple).
    /// Reference: `erl_dist_protocol.md` `DEMONITOR_P`.
    DemonitorP {
        /// The monitoring process requesting demonitoring.
        from: Pid,
        /// The previously-monitored process (pid or registered name).
        to: MonitorTarget,
        /// The monitor reference to remove.
        ref_: Ref,
    },

    /// Deliver a monitor-exit signal. Op 21.
    ///
    /// Wire shape: `{21, FromProc, ToPid, Ref, Reason}` (5-tuple).
    /// Reference: `erl_dist_protocol.md` `MONITOR_P_EXIT`.
    MonitorPExit {
        /// The monitored process (pid or registered name).
        from: MonitorTarget,
        /// The monitoring process receiving the exit signal.
        to: Pid,
        /// The monitor reference.
        ref_: Ref,
        /// The exit reason term.
        reason: Term,
    },

    /// Send a message with the sender's `Pid` included. Op 22.
    ///
    /// Emitted instead of [`DistMessage::Send`] when `DFLAG_SEND_SENDER`
    /// is negotiated. Wire shape: `{22, FromPid, ToPid}` + payload.
    /// Reference: `erl_dist_protocol.md` `SEND_SENDER`.
    SendSender {
        /// The sending process.
        from: Pid,
        /// The destination process.
        to: Pid,
        /// The message payload.
        message: Term,
    },

    /// Exit signal with reason (payload variant). Op 24.
    ///
    /// Selected when `DFLAG_EXIT_PAYLOAD` is negotiated.
    /// Wire shape: `{24, FromPid, ToPid}` + payload (reason as separate
    /// ETF term after the control tuple).
    /// Reference: `erl_dist_protocol.md` `PAYLOAD_EXIT`.
    PayloadExit {
        /// The exiting process.
        from: Pid,
        /// The process receiving the exit signal.
        to: Pid,
        /// The exit reason term.
        reason: Term,
    },

    /// Exit2 signal with reason (payload variant). Op 26.
    ///
    /// Selected when `DFLAG_EXIT_PAYLOAD` is negotiated.
    /// Wire shape: `{26, FromPid, ToPid}` + payload.
    /// Reference: `erl_dist_protocol.md` `PAYLOAD_EXIT2`.
    PayloadExit2 {
        /// The signalling process.
        from: Pid,
        /// The process receiving the exit2 signal.
        to: Pid,
        /// The exit reason term.
        reason: Term,
    },

    /// Monitor-exit signal (payload variant). Op 28.
    ///
    /// Selected when `DFLAG_EXIT_PAYLOAD` is negotiated.
    /// Wire shape: `{28, FromProc, ToPid, Ref}` + payload (reason).
    /// Reference: `erl_dist_protocol.md` `PAYLOAD_MONITOR_P_EXIT`.
    PayloadMonitorPExit {
        /// The monitored process (pid or registered name).
        from: MonitorTarget,
        /// The monitoring process receiving the exit signal.
        to: Pid,
        /// The monitor reference.
        ref_: Ref,
        /// The exit reason term.
        reason: Term,
    },

    /// Initiate the OTP-23 unlink protocol. Op 35.
    ///
    /// `DFLAG_UNLINK_ID` must be negotiated (mandatory in OTP 26).
    /// Wire shape: `{35, Id, FromPid, ToPid}` (4-tuple).
    /// Reference: `erl_dist_protocol.md` `UNLINK_ID`.
    UnlinkId {
        /// The unlink sequence identifier.
        id: u64,
        /// The process initiating the unlink.
        from: Pid,
        /// The process to unlink from.
        to: Pid,
    },

    /// Acknowledge the OTP-23 unlink protocol. Op 36.
    ///
    /// Wire shape: `{36, Id, FromPid, ToPid}` (4-tuple).
    /// Reference: `erl_dist_protocol.md` `UNLINK_ID_ACK`.
    UnlinkIdAck {
        /// The unlink sequence identifier being acknowledged.
        id: u64,
        /// The process sending the acknowledgement.
        from: Pid,
        /// The process receiving the acknowledgement.
        to: Pid,
    },

    /// Send a message to a process alias (a `Reference` returned by
    /// `erlang:alias/0` on the peer node). Op 33.
    ///
    /// Selected by the runtime when `Alias ! Msg` is evaluated and the
    /// alias's owner is on a remote node. Gated on `DFLAG_ALIAS`.
    ///
    /// Wire shape: `{33, FromPid, AliasRef}` + payload. Per
    /// `erts/emulator/beam/dist.c:1675-1681` (emit) and
    /// `dist.c:2555-2576` (receive).
    ///
    /// OTP 28's `gen:reply` for an alias-tagged `From` lands here:
    /// `gen.erl:549-550` does `Alias ! {Tag, Reply}` where
    /// `Tag = [alias|Alias]`, so the `message` field arrives as a
    /// 2-tuple `{[alias|AliasRef], Reply}`.
    AliasSend {
        /// The sending process.
        from: Pid,
        /// The alias-typed reference identifying the target's alias.
        alias: Ref,
        /// The message payload (arbitrary ETF term). For OTP-style
        /// alias replies, a 2-tuple `{[alias|AliasRef], Reply}`.
        message: Term,
    },

    /// Request spawn of a new process on a remote node. Op 29 / 30.
    ///
    /// Op 29 (`DOP_SPAWN_REQUEST`) is used when `trace_token` is `None`;
    /// op 30 (`DOP_SPAWN_REQUEST_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Wire shape (op 29): `{29, Ref, From, GL, {Mod, Fun, Arity}, Opts}` + ArgList.
    /// Wire shape (op 30): `{30, Ref, From, GL, {Mod, Fun, Arity}, Opts, Token}` + ArgList.
    ///
    /// Gated on `DFLAG_SPAWN`.
    ///
    /// Reference: `erts/emulator/beam/dist.c` spawn-request emit/receive.
    SpawnRequest {
        /// The spawn correlation reference (used to match the reply).
        request_id: Ref,
        /// The requesting process pid.
        from: Pid,
        /// The group leader pid for the new process.
        group_leader: Pid,
        /// Module to spawn.
        module: Atom,
        /// Function to spawn.
        function: Atom,
        /// Arity of the function.
        arity: u32,
        /// The argument list as an ETF term (a proper list).
        arg_list: Term,
        /// Spawn options list.
        options: Vec<SpawnOption>,
        /// Trace token, present when op 30 (`_TT`) is in use.
        trace_token: Option<Term>,
    },

    /// Reply to a spawn request. Op 31 / 32.
    ///
    /// Op 31 (`DOP_SPAWN_REPLY`) is used when `trace_token` is `None`;
    /// op 32 (`DOP_SPAWN_REPLY_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Wire shape (op 31): `{31, Ref, To, Flags, Result}` (no payload).
    /// Wire shape (op 32): `{32, Ref, To, Flags, Result, Token}` (no payload).
    ///
    /// Gated on `DFLAG_SPAWN`.
    ///
    /// Reference: `erts/emulator/beam/dist.c` spawn-reply emit/receive.
    SpawnReply {
        /// The spawn correlation reference matching the original request.
        request_id: Ref,
        /// The requesting process pid to deliver the reply to.
        to: Pid,
        /// Reply flags (link/monitor setup bits + opaque reserved bits).
        flags: SpawnReplyFlags,
        /// The spawn result: either the new pid or an error atom.
        result: SpawnResult,
        /// Trace token, present when op 32 (`_TT`) is in use.
        trace_token: Option<Term>,
    },
}

impl DistMessage {
    /// The dflag whose negotiation this message requires, or `None` if
    /// the message does not depend on any optional capability.
    ///
    /// Used by adapter `send` implementations to reject encode attempts
    /// when the necessary capability was not negotiated during the
    /// handshake. Tool builders writing alternative adapters check this
    /// before calling the encoder.
    pub fn required_dflag(&self) -> Option<DFlag> {
        match self {
            DistMessage::SpawnRequest { .. } | DistMessage::SpawnReply { .. } => Some(DFlag::Spawn),
            _ => None,
        }
    }
}
