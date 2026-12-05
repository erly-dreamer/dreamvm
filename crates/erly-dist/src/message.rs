//! Distribution control-message shapes.
//!
//! [`DistMessage`] is the closed enumeration of control-message tuples
//! that v0.1 encodes and decodes, one variant per `enum dop` value in
//! `dist.h`. Each variant carries the typed fields per the
//! `erl_dist_protocol.md` control-message section.

use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};

use crate::DFlag;

/// An option element in a `SPAWN_REQUEST` Opts list.
///
/// OTP encodes spawn options as a list; each element it accepts is either
/// a bare atom (`link`, `monitor`) or a two-tuple `{Key, Value}`.  Every
/// element shape this enum does not model -- including a modelled key
/// carrying a value shape it does not model, such as the map form of
/// `{max_heap_size, _}` -- is preserved verbatim as [`SpawnOption::Other`].
///
/// Decoding an element never fails. An element is a well-formed term
/// either way; whether it is an option the receiver *accepts* is a
/// protocol-level question owned by the layer that acts on the spawn
/// request, not a framing question owned by the decoder. OTP draws the
/// same line: `erts_parse_spawn_opts`
/// (`erts/emulator/beam/erl_process.c:12222`) returns `-1` for an element
/// it does not accept, and `dist.c:2931-2935` turns that into a
/// `spawn_reply` carrying `badopt` while keeping the connection.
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
    /// `low`, `normal`, `high`, `max`. A `{priority, V}` whose `V` is not
    /// an atom decodes to [`SpawnOption::Other`].
    Priority(Atom),
    /// Spawn with a max-heap-size ceiling, in the plain-integer form.
    ///
    /// OTP also accepts a map form (`{max_heap_size, #{size => N, kill =>
    /// Bool, ...}}`, per `erts_max_heap_size` at
    /// `erts/emulator/beam/erl_gc.c:3794`). That form is not modelled here
    /// and decodes to [`SpawnOption::Other`] carrying the whole tuple.
    MaxHeapSize(u64),
    /// An option shape we do not model; preserved as-is for round-trip.
    Other(Term),
}

/// The `Opts` field of a `SPAWN_REQUEST`, exactly as it arrived.
///
/// OTP's senders always emit a proper list, but the receiver tolerates an
/// improper one: `erts_parse_spawn_opts`
/// (`erts/emulator/beam/erl_process.c:12222`) walks the list and returns
/// `1` when the tail is not `nil`
/// (`erl_process.c:12425-12427`) -- and `1` is the *only* positive value
/// it can return, every other rejection path setting `result = -1`. The
/// receiver in `dist.c:2931-2935` folds every non-zero return into a
/// `spawn_reply` carrying `badopt` and keeps the connection; its
/// `if (opts_error > 1) goto invalid_message` guard is unreachable, and
/// `invalid_message` (which *does* take the connection down) is reserved
/// for structural faults -- wrong control-tuple arity, a non-external
/// ref or pid, a malformed MFA.
///
/// A non-list `Opts` lands in the same place: the `while (is_list(ap))`
/// loop simply does not run and the `is_not_nil(ap)` check returns `1`.
/// So this type represents that case too, as an empty option sequence
/// with the whole term as the tail.
///
/// The tail is therefore carried, not dropped and not normalised away:
/// dropping it would hide a protocol error the peer must be told about,
/// and failing the decode would kill a connection OTP keeps. The fields
/// are private and [`options`](SpawnOptList::options) hands back a
/// `Result` so that reaching the option sequence forces the caller past
/// the improper case rather than letting it slip by unread.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpawnOptList {
    options: Vec<SpawnOption>,
    improper_tail: Option<Term>,
}

impl SpawnOptList {
    /// A well-formed (proper-list) option sequence.
    pub fn proper(options: Vec<SpawnOption>) -> Self {
        SpawnOptList {
            options,
            improper_tail: None,
        }
    }

    /// An option sequence whose list had a non-`nil` tail.
    ///
    /// A `Term::Nil` tail is not improper; passing one yields the same
    /// value as [`SpawnOptList::proper`]. A list-valued tail is not the
    /// terminal value either: like the wire decoder
    /// ([`Connection`](crate::Connection)), the constructor follows cons cells
    /// and decodes their elements into the option sequence, so both paths
    /// classify the same logical list identically and `improper_tail` only
    /// ever holds a terminal non-list value.
    pub fn improper(options: Vec<SpawnOption>, tail: Term) -> Self {
        // Move a non-list tail directly without cloning; for a `Term::List`,
        // walk cons cells by reference and clone only the final non-`Nil` tail.
        match tail {
            Term::Nil => SpawnOptList::proper(options),
            Term::List { .. } => Self::from_tail_ref(options, &tail),
            other => SpawnOptList {
                options,
                improper_tail: Some(other),
            },
        }
    }

    /// Walk `cur` by reference, appending decoded options from any `Term::List`
    /// cells and cloning only the final non-`Nil` tail.
    pub(crate) fn from_tail_ref(mut options: Vec<SpawnOption>, mut cur: &Term) -> Self {
        loop {
            match cur {
                Term::Nil => return SpawnOptList::proper(options),
                Term::List {
                    elements,
                    tail: next,
                } => {
                    options.extend(elements.iter().map(decode_one_spawn_opt));
                    cur = next.as_ref();
                }
                other => {
                    return SpawnOptList {
                        options,
                        improper_tail: Some(other.clone()),
                    };
                }
            }
        }
    }

    /// Borrow the decoded options, or the tail that makes the list improper.
    ///
    /// `Err` means the peer sent something OTP would answer `badopt` to;
    /// the elements decoded before the tail are deliberately not reachable
    /// through this method, matching OTP, which discards its parse when it
    /// hits a non-`nil` tail.
    pub fn options(&self) -> Result<&[SpawnOption], &Term> {
        match &self.improper_tail {
            None => Ok(&self.options),
            Some(tail) => Err(tail),
        }
    }

    /// The non-`nil` list tail, if the peer sent an improper list.
    pub fn improper_tail(&self) -> Option<&Term> {
        self.improper_tail.as_ref()
    }

    /// Whether the peer sent a proper list.
    pub fn is_proper(&self) -> bool {
        self.improper_tail.is_none()
    }

    /// Encode the original ordered option list without consuming its retry source.
    ///
    /// Unknown option terms and an improper tail are borrowed directly. The
    /// output has no ETF version byte, like [`erly_etf::encode_term`].
    ///
    /// # Errors
    ///
    /// Returns an integer-width error before appending bytes if the option
    /// count exceeds the ETF list width.
    pub fn encode_term(&self, output: &mut Vec<u8>) -> Result<(), std::num::TryFromIntError> {
        crate::connection::encode_spawn_opts_borrowed(self, output)
    }

    pub(crate) fn parts(&self) -> (&[SpawnOption], Option<&Term>) {
        (&self.options, self.improper_tail.as_ref())
    }

    /// Consume into the option sequence, or the improper tail.
    pub fn into_options(self) -> Result<Vec<SpawnOption>, Term> {
        match self.improper_tail {
            None => Ok(self.options),
            Some(tail) => Err(tail),
        }
    }

    /// The elements the encoder must re-emit, improper or not.
    pub(crate) fn into_parts(self) -> (Vec<SpawnOption>, Option<Term>) {
        (self.options, self.improper_tail)
    }
}

impl From<Vec<SpawnOption>> for SpawnOptList {
    fn from(options: Vec<SpawnOption>) -> Self {
        SpawnOptList::proper(options)
    }
}

/// Decode one wire term into a modelled option, or preserve it verbatim as
/// [`SpawnOption::Other`].
///
/// Mirrors `erts_parse_spawn_opts`' element shapes (`erts/emulator/beam/
/// erl_process.c:12222`): bare `link` / `monitor` atoms, `{priority, Atom}`,
/// and the plain-integer `{max_heap_size, N}` form. Everything else --
/// including modelled keys with unmodelled value shapes -- stays `Other`
/// for round-trip; decoding an element never fails.
pub(crate) fn decode_one_spawn_opt(term: &Term) -> SpawnOption {
    match term {
        Term::Atom(a) if a.as_bytes() == b"link" => SpawnOption::Link,
        Term::Atom(a) if a.as_bytes() == b"monitor" => SpawnOption::Monitor,
        Term::Tuple(elems) if elems.len() == 2 => match (&elems[0], &elems[1]) {
            (Term::Atom(key), Term::Atom(p)) if key.as_bytes() == b"priority" => {
                SpawnOption::Priority(p.clone())
            }
            (Term::Atom(key), value) if key.as_bytes() == b"max_heap_size" => {
                // OTP also accepts the map form here (`erts_max_heap_size`,
                // `erl_gc.c:3794`), which this variant does not model; that
                // and any other value shape falls through to `Other`.
                match erly_etf::term_to_u64(value) {
                    Some(n) => SpawnOption::MaxHeapSize(n),
                    None => SpawnOption::Other(term.clone()),
                }
            }
            _ => SpawnOption::Other(term.clone()),
        },
        _ => SpawnOption::Other(term.clone()),
    }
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
    ///
    /// The named bits always serialize from the Booleans: `reserved`'s low
    /// two bits are masked off, so a value built by field construction with
    /// dirty low bits cannot turn them into `link_setup` / `monitor_setup`
    /// wire bits. Bits 2+ round-trip unchanged.
    pub fn to_raw(self) -> u64 {
        (self.reserved & !0x3) | (self.link_setup as u64) | ((self.monitor_setup as u64) << 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_raw_serializes_named_bits_from_the_booleans_only() {
        let flags = SpawnReplyFlags {
            link_setup: true,
            monitor_setup: false,
            reserved: 0x3,
        };
        let raw = flags.to_raw();
        assert_eq!(raw & 0x1, 1, "the link bit comes from the Boolean");
        assert_eq!(raw & 0x2, 0, "the monitor bit comes from the Boolean");
        assert_eq!(raw & !0x3, 0, "dirty reserved low bits must not leak");
        assert_eq!(
            SpawnReplyFlags::from_raw(raw).reserved,
            0,
            "serialization renormalizes the reserved field"
        );
    }

    #[test]
    fn to_raw_roundtrips_high_reserved_bits() {
        let flags = SpawnReplyFlags {
            link_setup: false,
            monitor_setup: true,
            reserved: 1 << 40,
        };
        assert_eq!(SpawnReplyFlags::from_raw(flags.to_raw()), flags);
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

// MonitorTarget is defined once in erly-symbols per ADR 0004.
pub use erly_symbols::MonitorTarget;

/// The target of an [`DistMessage::AltactSigSend`] signal (op 37).
///
/// The flag bits in the control tuple select which form `To` takes:
/// neither ALIAS nor NAME => a process pid; ALIAS => a process alias
/// (reference); NAME => a registered name. Reference:
/// `erts/emulator/beam/dist.c:2649-2676`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum AltactTarget {
    /// Neither ALIAS nor NAME flag set: `To` is a process pid.
    Pid(Pid),
    /// ALIAS flag set: `To` is a process alias (a reference).
    Alias(Ref),
    /// NAME flag set: `To` is a registered name.
    Name(Atom),
}

/// A typed distribution control message.
///
/// Each variant corresponds to one `enum dop` value in
/// `erts/emulator/beam/dist.h`. v0.1 covers the OTP-22-and-earlier
/// baseline, OTP-22 `PAYLOAD_*` variants, OTP-23 unlink protocol, and
/// OTP-21 `SEND_SENDER`.
///
/// Unknown or obsolete opcodes (including the pre-OTP-26 `DOP_UNLINK`)
/// fail the connection with [`crate::error::DistError::BadOp`], matching
/// OTP's `goto invalid_message` -> `erts_kill_dist_connection`.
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

    /// Send a message to a process by `Pid`. Op 2 / 12.
    ///
    /// Op 2 (`DOP_SEND`) is used when `trace_token` is `None`;
    /// op 12 (`DOP_SEND_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Wire shape (op 2): `{2, Unused, ToPid}` + payload. The `Unused` slot
    /// is sent as the empty atom `''`, as OTP sends it; decoding rejects
    /// any other value with [`DistError::SendUnusedNotEmpty`](crate::DistError::SendUnusedNotEmpty).
    /// Wire shape (op 12): `{12, Unused, ToPid, Token}` + payload.
    /// Reference: `erl_dist_protocol.md` `SEND` / `SEND_TT`.
    Send {
        /// The destination process.
        to: Pid,
        /// The message payload (arbitrary ETF term).
        message: Term,
        /// Trace token, present when op 12 (`DOP_SEND_TT`) is in use.
        trace_token: Option<Term>,
    },

    /// Exit signal with reason (pre-`PAYLOAD_EXIT` shape). Op 3 / 13.
    ///
    /// Op 3 (`DOP_EXIT`) is used when `trace_token` is `None`;
    /// op 13 (`DOP_EXIT_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Wire shape (op 3): `{3, FromPid, ToPid, Reason}` (4-tuple).
    /// Wire shape (op 13): `{13, FromPid, ToPid, Token, Reason}` (5-tuple;
    /// the token precedes the reason).
    /// Reference: `erl_dist_protocol.md` `EXIT` / `EXIT_TT`.
    Exit {
        /// The exiting process.
        from: Pid,
        /// The process receiving the exit signal.
        to: Pid,
        /// The exit reason term.
        reason: Term,
        /// Trace token, present when op 13 (`DOP_EXIT_TT`) is in use.
        trace_token: Option<Term>,
    },

    /// Send a message to a registered name. Op 6 / 16.
    ///
    /// Op 6 (`DOP_REG_SEND`) is used when `trace_token` is `None`;
    /// op 16 (`DOP_REG_SEND_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Wire shape (op 6): `{6, FromPid, Unused, ToName}` + payload. The `Unused`
    /// slot is sent as the empty atom `''` and, as in OTP, not checked on
    /// decode.
    /// Wire shape (op 16): `{16, FromPid, Unused, ToName, Token}` + payload.
    /// Reference: `erl_dist_protocol.md` `REG_SEND` / `REG_SEND_TT`.
    RegSend {
        /// The sending process.
        from: Pid,
        /// The registered name of the destination.
        to_name: Atom,
        /// The message payload.
        message: Term,
        /// Trace token, present when op 16 (`DOP_REG_SEND_TT`) is in use.
        trace_token: Option<Term>,
    },

    /// Set the group leader of a process. Op 7.
    ///
    /// Wire shape: `{7, Leader, Member}` (3-tuple): `Leader` (position 1) is
    /// the new group leader pid; `Member` (position 2) is the process whose
    /// group leader is being updated.
    ///
    /// OTP encode: `dist.c:1831-1838` (`erts_dsig_send_group_leader`).
    /// OTP decode: `dist.c:2871-2882` (`DOP_GROUP_LEADER` handler;
    /// `from = tuple[2]` = leader, `to = tuple[3]` = member).
    GroupLeader {
        /// The new group leader pid (`tuple[2]` at `dist.c:2877`).
        from: Pid,
        /// The process whose group leader is being updated (`tuple[3]` at
        /// `dist.c:2878`).
        to: Pid,
    },

    /// Send an exit2 signal (pre-`PAYLOAD_EXIT2` shape). Op 8 / 18.
    ///
    /// Op 8 (`DOP_EXIT2`) is used when `trace_token` is `None`;
    /// op 18 (`DOP_EXIT2_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Wire shape (op 8): `{8, FromPid, ToPid, Reason}` (4-tuple).
    /// Wire shape (op 18): `{18, FromPid, ToPid, Token, Reason}` (5-tuple;
    /// the token precedes the reason).
    /// Reference: `erl_dist_protocol.md` `EXIT2` / `EXIT2_TT`.
    Exit2 {
        /// The signalling process.
        from: Pid,
        /// The process receiving the exit2 signal.
        to: Pid,
        /// The exit reason term.
        reason: Term,
        /// Trace token, present when op 18 (`DOP_EXIT2_TT`) is in use.
        trace_token: Option<Term>,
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

    /// Send a message with the sender's `Pid` included. Op 22 / 23.
    ///
    /// Op 22 (`DOP_SEND_SENDER`) is used when `trace_token` is `None`;
    /// op 23 (`DOP_SEND_SENDER_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// The caller chooses this variant over [`DistMessage::Send`];
    /// [`Connection::send`](crate::Connection::send) rejects it with
    /// [`DistError::FeatureNotNegotiated`](crate::DistError::FeatureNotNegotiated)
    /// unless `DFLAG_SEND_SENDER` was negotiated.
    /// Wire shape (op 22): `{22, FromPid, ToPid}` + payload.
    /// Wire shape (op 23): `{23, FromPid, ToPid, Token}` + payload.
    /// Reference: `erl_dist_protocol.md` `SEND_SENDER` / `SEND_SENDER_TT`.
    SendSender {
        /// The sending process.
        from: Pid,
        /// The destination process.
        to: Pid,
        /// The message payload.
        message: Term,
        /// Trace token, present when op 23 (`DOP_SEND_SENDER_TT`) is in use.
        trace_token: Option<Term>,
    },

    /// Exit signal with reason (payload variant). Op 24 / 25.
    ///
    /// Op 24 (`DOP_PAYLOAD_EXIT`) is used when `trace_token` is `None`;
    /// op 25 (`DOP_PAYLOAD_EXIT_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Selected when `DFLAG_EXIT_PAYLOAD` is negotiated.
    /// Wire shape (op 24): `{24, FromPid, ToPid}` + payload (reason as separate
    /// ETF term after the control tuple).
    /// Wire shape (op 25): `{25, FromPid, ToPid, Token}` + payload.
    /// Reference: `erl_dist_protocol.md` `PAYLOAD_EXIT` / `PAYLOAD_EXIT_TT`.
    PayloadExit {
        /// The exiting process.
        from: Pid,
        /// The process receiving the exit signal.
        to: Pid,
        /// The exit reason term.
        reason: Term,
        /// Trace token, present when op 25 (`DOP_PAYLOAD_EXIT_TT`) is in use.
        trace_token: Option<Term>,
    },

    /// Exit2 signal with reason (payload variant). Op 26 / 27.
    ///
    /// Op 26 (`DOP_PAYLOAD_EXIT2`) is used when `trace_token` is `None`;
    /// op 27 (`DOP_PAYLOAD_EXIT2_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Selected when `DFLAG_EXIT_PAYLOAD` is negotiated.
    /// Wire shape (op 26): `{26, FromPid, ToPid}` + payload.
    /// Wire shape (op 27): `{27, FromPid, ToPid, Token}` + payload.
    /// Reference: `erl_dist_protocol.md` `PAYLOAD_EXIT2` / `PAYLOAD_EXIT2_TT`.
    PayloadExit2 {
        /// The signalling process.
        from: Pid,
        /// The process receiving the exit2 signal.
        to: Pid,
        /// The exit reason term.
        reason: Term,
        /// Trace token, present when op 27 (`DOP_PAYLOAD_EXIT2_TT`) is in use.
        trace_token: Option<Term>,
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
    /// Like [`DistMessage::UnlinkId`], requires `DFLAG_UNLINK_ID` to be
    /// negotiated.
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
    /// `erlang:alias/0` on the peer node). Op 33 / 34.
    ///
    /// Op 33 (`DOP_ALIAS_SEND`) is used when `trace_token` is `None`;
    /// op 34 (`DOP_ALIAS_SEND_TT`) is used when `trace_token` is `Some`.
    /// The encoder picks the opcode automatically.
    ///
    /// Selected by the runtime when `Alias ! Msg` is evaluated and the
    /// alias's owner is on a remote node. Gated on `DFLAG_ALIAS`.
    ///
    /// Wire shape (op 33): `{33, FromPid, AliasRef}` + payload. Per
    /// `erts/emulator/beam/dist.c:1675-1681` (emit) and
    /// `dist.c:2555-2576` (receive).
    /// Wire shape (op 34): `{34, FromPid, AliasRef, Token}` + payload.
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
        /// Trace token, present when op 34 (`DOP_ALIAS_SEND_TT`) is in use.
        trace_token: Option<Term>,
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
        /// The argument list as an ETF term. OTP senders emit a proper
        /// list of `arity` elements; the codec passes the decoded term
        /// through without checking its shape.
        arg_list: Term,
        /// Spawn options list, carrying an improper tail if the peer sent one.
        options: SpawnOptList,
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

    /// Alternative-action signal (op 37, OTP 28+, `DFLAG_ALTACT_SIG`).
    ///
    /// The unified signal the modern runtime uses in place of `ALIAS_SEND`,
    /// priority sends, and some exits when `DFLAG_ALTACT_SIG` is negotiated.
    /// Wire shape: `{37, Flags, From, To}` (4-tuple) or
    /// `{37, Flags, From, To, Token}` (5-tuple when a trace token is present),
    /// followed by the payload term (the message, or the exit reason when
    /// `is_exit`). Reference: `erts/emulator/beam/dist.c:2579` (decode),
    /// `dist.c:1646` (encode), `dist.h:182` (op), `dist.h:188-192` (flag bits).
    AltactSigSend {
        /// The sending process.
        from: Pid,
        /// The signal target (pid, alias, or registered name per the flags).
        to: AltactTarget,
        /// `true` => exit signal (payload is the exit reason);
        /// `false` => message signal (payload is the message term).
        /// `ERTS_DOP_ALTACT_SIG_FLG_EXIT` (0x10).
        is_exit: bool,
        /// Priority-message flag (`ERTS_DOP_ALTACT_SIG_FLG_PRIO`, 0x01).
        prio: bool,
        /// The payload: the message term, or the exit reason when `is_exit`.
        payload: Term,
        /// Trace token, present when `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` (0x02).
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
            DistMessage::AltactSigSend { .. } => Some(DFlag::AltactSig),
            DistMessage::SendSender { .. } => Some(DFlag::SendSender),
            DistMessage::AliasSend { .. } => Some(DFlag::Alias),
            DistMessage::PayloadExit { .. }
            | DistMessage::PayloadExit2 { .. }
            | DistMessage::PayloadMonitorPExit { .. } => Some(DFlag::ExitPayload),
            // Both OTP-23 unlink operations require the negotiated unlink
            // sequence capability: the handshake lists `DFLAG_UNLINK_ID`
            // among its mandatory peer flags, and a connection established
            // from externally negotiated flags without the bit must refuse
            // these encodes the same way.
            DistMessage::UnlinkId { .. } | DistMessage::UnlinkIdAck { .. } => Some(DFlag::UnlinkId),
            _ => None,
        }
    }
}
