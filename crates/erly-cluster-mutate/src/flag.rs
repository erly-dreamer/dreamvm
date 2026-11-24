//! `flag` submodule -- OTP process flag mutations.
//!
//! Wraps:
//! - `erlang:process_flag/2` (self-target form, called via RPC on the
//!   remote pid's node) -- set a process flag and return the old value.
//! - `erlang:process_flag/3` (Pid, save_calls, N) -- set the `save_calls`
//!   flag on a specific pid and return the old value.
//!
//! Reference: `erts/preloaded/src/erlang.erl:8308-8343` (documented flags),
//! `erlang.erl:5517-5521` (the `/3` form `save_calls` only).
//!
//! Note: `set_flag` wraps `process_flag/2` which is the *self-targeting*
//! form; calling it via RPC runs it in the context of the `rex` worker on
//! the target node. For per-pid flag setting (which requires the process to
//! set its own flag), this maps to `process_flag/2` executing in the
//! `rex` worker -- which sets the flag on `rex`, not on the target pid.
//! The only `/3` form that accepts a `Pid` argument is `save_calls`
//! (`erlang.erl:5517-5521`), which is covered by [`set_save_calls`].
//!
//! The `error_handler` flag is not modeled in this crate.

use erly_dist::rpc::{PendingId, Rpc};
use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, Pid};

use crate::error::{MutateError, ReplyParseError};
use crate::parsers::{
    expect_atom, expect_bool, expect_nonneg_integer, extract_exit_badarg, take_badrpc_reason,
};
use crate::{DistMessage, ReplyParser};

// ---------------------------------------------------------------------------
// Integer encoding helpers
// ---------------------------------------------------------------------------

/// Encode a non-negative `u64` as an ETF `Term::Integer` when it fits in
/// `i32`, otherwise as a `Term::BigInt`.
///
/// The previous code used `n.try_into().unwrap_or(i32::MAX)` which
/// silently truncated values above `i32::MAX` -- a non-negative integer
/// flag value (`min_heap_size`, `min_bin_vheap_size`,
/// `fullsweep_after`, `max_heap_size`'s `size`) larger than 2^31-1
/// would arrive at OTP as `i32::MAX` rather than the requested value,
/// changing behaviour silently. Per OTP's wire format, non-negative
/// values outside `i32` range use `LARGE_BIG_EXT` (encoded here via
/// `Term::BigInt` with little-endian base-256 digits).
fn nonneg_u64_to_term(n: u64) -> Term {
    if let Ok(small) = i32::try_from(n) {
        Term::Integer(small)
    } else {
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: u64_to_le_digits(n),
        })
    }
}

/// Encode a `u64` as little-endian base-256 digits with no trailing zero
/// byte. Used to build `Term::BigInt`.
fn u64_to_le_digits(n: u64) -> Vec<u8> {
    if n == 0 {
        return Vec::new();
    }
    let mut digits = Vec::with_capacity(8);
    let mut v = n;
    while v != 0 {
        digits.push((v & 0xFF) as u8);
        v >>= 8;
    }
    digits
}

/// Maximum value documented for `process_flag(save_calls, N)`: 0..10000
/// per `erlang.erl:8262`, `:8336`.
const SAVE_CALLS_MAX: u32 = 10_000;

/// Error returned by validating constructors when a value falls outside
/// the OTP-documented range for a flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagOptionsError {
    /// The flag name (e.g. `"save_calls"`).
    pub flag: &'static str,
    /// A short description of the violated constraint.
    pub reason: &'static str,
}

impl std::fmt::Display for FlagOptionsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid {} value: {}", self.flag, self.reason)
    }
}

impl std::error::Error for FlagOptionsError {}

// ---------------------------------------------------------------------------
// PriorityLevel
// ---------------------------------------------------------------------------

/// Process scheduling priority level.
///
/// Reference: `erts/preloaded/src/erlang.erl::process_flag/2` priority spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriorityLevel {
    /// Low priority.
    Low,
    /// Normal priority (OTP default).
    Normal,
    /// High priority.
    High,
    /// Max priority (OTP-internal; use with caution).
    Max,
}

impl PriorityLevel {
    fn as_atom_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    fn from_atom_str(s: &str) -> Option<Self> {
        match s {
            "low" => Some(Self::Low),
            "normal" => Some(Self::Normal),
            "high" => Some(Self::High),
            "max" => Some(Self::Max),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// MessageQueueData
// ---------------------------------------------------------------------------

/// Message queue storage strategy.
///
/// Reference: `erts/preloaded/src/erlang.erl::process_flag message_queue_data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageQueueData {
    /// Store messages off the heap.
    OffHeap,
    /// Store messages on the heap.
    OnHeap,
}

impl MessageQueueData {
    fn as_atom_str(self) -> &'static str {
        match self {
            Self::OffHeap => "off_heap",
            Self::OnHeap => "on_heap",
        }
    }

    fn from_atom_str(s: &str) -> Option<Self> {
        match s {
            "off_heap" => Some(Self::OffHeap),
            "on_heap" => Some(Self::OnHeap),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// MaxHeapSizeOpts
// ---------------------------------------------------------------------------

/// Structured options for the `max_heap_size` process flag.
///
/// OTP accepts either a plain integer or a map `#{size := N, kill := bool(),
/// error_logger := bool(), include_shared_binaries := bool()}`.
/// Reference: `erts/preloaded/src/erlang.erl::process_flag max_heap_size`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaxHeapSizeOpts {
    /// Maximum heap size in words.
    pub size: u64,
    /// If `Some(true)`, kill the process when it exceeds the limit.
    pub kill: Option<bool>,
    /// If `Some(true)`, send an error_logger report when the limit is exceeded.
    pub error_logger: Option<bool>,
    /// If `Some(true)`, include shared binaries in the heap size calculation.
    pub include_shared_binaries: Option<bool>,
}

impl MaxHeapSizeOpts {
    fn to_term(&self) -> Term {
        // If all optional fields are None, encode as a plain integer per OTP's
        // accepted form for the no-opts case.
        if self.kill.is_none()
            && self.error_logger.is_none()
            && self.include_shared_binaries.is_none()
        {
            return nonneg_u64_to_term(self.size);
        }
        // Otherwise encode as a map.
        let mut pairs: Vec<(Term, Term)> = Vec::new();
        pairs.push((
            Term::Atom(Atom::known("size")),
            nonneg_u64_to_term(self.size),
        ));
        if let Some(k) = self.kill {
            pairs.push((
                Term::Atom(Atom::known("kill")),
                Term::Atom(Atom::known(if k { "true" } else { "false" })),
            ));
        }
        if let Some(el) = self.error_logger {
            pairs.push((
                Term::Atom(Atom::known("error_logger")),
                Term::Atom(Atom::known(if el { "true" } else { "false" })),
            ));
        }
        if let Some(isb) = self.include_shared_binaries {
            pairs.push((
                Term::Atom(Atom::known("include_shared_binaries")),
                Term::Atom(Atom::known(if isb { "true" } else { "false" })),
            ));
        }
        Term::Map(pairs)
    }
}

// ---------------------------------------------------------------------------
// ProcessFlag
// ---------------------------------------------------------------------------

/// A process flag for `erlang:process_flag/2`.
///
/// Models the documented flags from `erts/preloaded/src/erlang.erl:8308-8343`.
/// The `error_handler` flag is not covered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessFlag {
    /// `trap_exit`: whether the process traps exit signals.
    TrapExit(bool),
    /// `priority`: scheduling priority.
    Priority(PriorityLevel),
    /// `min_heap_size`: minimum heap size in words.
    MinHeapSize(u64),
    /// `min_bin_vheap_size`: minimum binary virtual heap size in words.
    MinBinVheapSize(u64),
    /// `max_heap_size`: maximum heap size (structured options).
    MaxHeapSize(MaxHeapSizeOpts),
    /// `message_queue_data`: where messages are stored.
    MessageQueueData(MessageQueueData),
    /// `save_calls`: how many recent calls to save (0..10000).
    ///
    /// Note: this self-target `/2` form applies to the calling process (i.e.
    /// `rex` when called via RPC). For per-pid `save_calls`, use
    /// [`set_save_calls`] which wraps the `/3` form.
    SaveCalls(u32),
    /// `sensitive`: whether the process is sensitive (hides details in
    /// crash dumps and traces).
    Sensitive(bool),
    /// `fullsweep_after`: number of young GC passes before a fullsweep.
    FullsweepAfter(u32),
    /// `async_dist`: whether dist operations are asynchronous.
    AsyncDist(bool),
}

impl ProcessFlag {
    /// Return the OTP atom name for this flag.
    fn flag_atom(&self) -> &'static str {
        match self {
            Self::TrapExit(_) => "trap_exit",
            Self::Priority(_) => "priority",
            Self::MinHeapSize(_) => "min_heap_size",
            Self::MinBinVheapSize(_) => "min_bin_vheap_size",
            Self::MaxHeapSize(_) => "max_heap_size",
            Self::MessageQueueData(_) => "message_queue_data",
            Self::SaveCalls(_) => "save_calls",
            Self::Sensitive(_) => "sensitive",
            Self::FullsweepAfter(_) => "fullsweep_after",
            Self::AsyncDist(_) => "async_dist",
        }
    }

    /// Convert the flag value to an ETF term.
    fn value_term(&self) -> Term {
        match self {
            Self::TrapExit(b) => Term::Atom(Atom::known(if *b { "true" } else { "false" })),
            Self::Priority(p) => Term::Atom(Atom::known(p.as_atom_str())),
            Self::MinHeapSize(n) => nonneg_u64_to_term(*n),
            Self::MinBinVheapSize(n) => nonneg_u64_to_term(*n),
            Self::MaxHeapSize(opts) => opts.to_term(),
            Self::MessageQueueData(mqd) => Term::Atom(Atom::known(mqd.as_atom_str())),
            // save_calls is documented 0..10000 (erlang.erl:8262); the raw
            // `SaveCalls(u32)` variant is constructible without validation.
            // Preserve even an out-of-range raw value as a non-negative ETF
            // integer so OTP can reject the value, rather than silently
            // wrapping it to a negative i32.
            Self::SaveCalls(n) => nonneg_u64_to_term(u64::from(*n)),
            Self::Sensitive(b) => Term::Atom(Atom::known(if *b { "true" } else { "false" })),
            // fullsweep_after is non_neg_integer per erlang.erl:8327
            // (no documented upper bound); fall back to bignum if it
            // overflows i32 rather than wrap silently.
            Self::FullsweepAfter(n) => nonneg_u64_to_term(u64::from(*n)),
            Self::AsyncDist(b) => Term::Atom(Atom::known(if *b { "true" } else { "false" })),
        }
    }

    /// Construct a `ProcessFlag::SaveCalls(n)` after validating that `n`
    /// is in the OTP-documented `0..=10000` range (`erlang.erl:8262`,
    /// `:8336`).
    ///
    /// The raw `ProcessFlag::SaveCalls(u32)` variant is also constructible
    /// without validation; this is the recommended entry point when you want
    /// the range checked locally rather than as a remote `BadRpc`.
    pub fn try_save_calls(n: u32) -> Result<Self, FlagOptionsError> {
        if n > SAVE_CALLS_MAX {
            return Err(FlagOptionsError {
                flag: "save_calls",
                reason: "n must be in 0..=10000 (erlang.erl:8262)",
            });
        }
        Ok(Self::SaveCalls(n))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn list2(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

fn list3(a: Term, b: Term, c: Term) -> Term {
    Term::List {
        elements: vec![a, b, c],
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// max_heap_size value parser (integer or map form)
// ---------------------------------------------------------------------------

/// Parse the `max_heap_size` flag value, accepting both wire forms.
///
/// OTP returns either a `non_neg_integer()` (legacy / size-only) or a
/// map `#{ size => non_neg_integer(), kill => boolean(), error_logger
/// => boolean(), include_shared_binaries => boolean() }`. See
/// `erts/preloaded/src/erlang.erl:10718-10724`.
///
/// Map decoding strictly enforces the documented value types: `size`
/// must be a non-negative integer and the three boolean keys must be
/// boolean atoms. Missing keys map to `None` (OTP only emits the keys
/// that are explicitly set; callers wanting to distinguish "unset"
/// from "set to system default" rely on this).
fn parse_max_heap_size_value(
    t: &Term,
    call: &'static str,
) -> Result<MaxHeapSizeOpts, ReplyParseError> {
    // Integer form: size-only.
    if let Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) = t {
        let size = expect_nonneg_integer(t, call)?;
        return Ok(MaxHeapSizeOpts {
            size,
            kill: None,
            error_logger: None,
            include_shared_binaries: None,
        });
    }
    // Map form.
    let pairs = match t {
        Term::Map(pairs) => pairs,
        other => {
            return Err(ReplyParseError::UnexpectedShape {
                context: call,
                got: erly_etf::describe_term(other),
            });
        }
    };
    let mut size: Option<u64> = None;
    let mut kill: Option<bool> = None;
    let mut error_logger: Option<bool> = None;
    let mut include_shared_binaries: Option<bool> = None;
    for (k, v) in pairs {
        let Term::Atom(ka) = k else {
            // Non-atom keys are not documented for max_heap_size; surface
            // a typed error rather than silently skipping.
            return Err(ReplyParseError::UnexpectedShape {
                context: call,
                got: erly_etf::describe_term(k),
            });
        };
        match ka.as_str() {
            "size" => size = Some(expect_nonneg_integer(v, call)?),
            "kill" => kill = Some(expect_bool(v, call)?),
            "error_logger" => error_logger = Some(expect_bool(v, call)?),
            "include_shared_binaries" => include_shared_binaries = Some(expect_bool(v, call)?),
            // Unknown keys are not documented by OTP; surface loud rather
            // than silently dropping (no coerce-on-malformed).
            _ => {
                return Err(ReplyParseError::UnexpectedShape {
                    context: call,
                    got: erly_etf::TermDescription::Atom(ka.as_str().to_owned()),
                });
            }
        }
    }
    // OTP's documented map form requires `size` to be present (it is the
    // only key that does not default; `erlang.erl:10721`).
    let size = size.ok_or(ReplyParseError::UnexpectedShape {
        context: call,
        got: erly_etf::TermDescription::Atom("size".to_owned()),
    })?;
    Ok(MaxHeapSizeOpts {
        size,
        kill,
        error_logger,
        include_shared_binaries,
    })
}

// ---------------------------------------------------------------------------
// Reply parser for process_flag/2 (returns OldValue)
// ---------------------------------------------------------------------------

/// Parse the old value of a process flag from a reply term.
///
/// OTP returns the old value as the same type as the flag value.
/// We need the flag name to know how to decode the old value.
fn parse_set_flag_reply(
    mut t: Term,
    flag_atom: &'static str,
    call: &'static str,
) -> Result<ProcessFlag, ReplyParseError> {
    if let Some(reason) = take_badrpc_reason(&mut t) {
        if let Some(reason) = extract_exit_badarg(&reason) {
            return Err(ReplyParseError::BadArg { call, reason });
        }
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    // Match on the flag atom to decode the old value.
    match flag_atom {
        "trap_exit" => {
            let b = expect_bool(&t, call)?;
            Ok(ProcessFlag::TrapExit(b))
        }
        "priority" => {
            let a = expect_atom(&t, call)?;
            match PriorityLevel::from_atom_str(a.as_str()) {
                Some(p) => Ok(ProcessFlag::Priority(p)),
                None => Err(ReplyParseError::UnexpectedShape {
                    context: call,
                    got: erly_etf::TermDescription::Atom(a.as_str().to_owned()),
                }),
            }
        }
        "min_heap_size" => {
            let n = expect_nonneg_integer(&t, call)?;
            Ok(ProcessFlag::MinHeapSize(n))
        }
        "min_bin_vheap_size" => {
            let n = expect_nonneg_integer(&t, call)?;
            Ok(ProcessFlag::MinBinVheapSize(n))
        }
        "max_heap_size" => {
            // OTP's `max_heap_size()` type is `non_neg_integer() | #{ size =>
            // non_neg_integer(), kill => boolean(), error_logger =>
            // boolean(), include_shared_binaries => boolean() }`
            // (`erts/preloaded/src/erlang.erl:10718-10724`). OTP only emits
            // the keys that are set; missing keys stay `None` in the
            // returned `MaxHeapSizeOpts`.
            let opts = parse_max_heap_size_value(&t, call)?;
            Ok(ProcessFlag::MaxHeapSize(opts))
        }
        "message_queue_data" => {
            let a = expect_atom(&t, call)?;
            match MessageQueueData::from_atom_str(a.as_str()) {
                Some(mqd) => Ok(ProcessFlag::MessageQueueData(mqd)),
                None => Err(ReplyParseError::UnexpectedShape {
                    context: call,
                    got: erly_etf::TermDescription::Atom(a.as_str().to_owned()),
                }),
            }
        }
        "save_calls" => {
            let n = expect_nonneg_integer(&t, call)?;
            // OTP-documented range is 0..=10000 so this conversion never
            // truncates for valid replies; an out-of-range value here
            // signals a malformed reply rather than silent truncation.
            let n = u32::try_from(n).map_err(|_| ReplyParseError::UnexpectedShape {
                context: call,
                got: erly_etf::describe_term(&t),
            })?;
            Ok(ProcessFlag::SaveCalls(n))
        }
        "sensitive" => {
            let b = expect_bool(&t, call)?;
            Ok(ProcessFlag::Sensitive(b))
        }
        "fullsweep_after" => {
            let n = expect_nonneg_integer(&t, call)?;
            // OTP allows non_neg_integer (erlang.erl:8327) so the reply
            // could exceed u32::MAX in principle; surface as malformed
            // reply rather than wrap.
            let n = u32::try_from(n).map_err(|_| ReplyParseError::UnexpectedShape {
                context: call,
                got: erly_etf::describe_term(&t),
            })?;
            Ok(ProcessFlag::FullsweepAfter(n))
        }
        "async_dist" => {
            let b = expect_bool(&t, call)?;
            Ok(ProcessFlag::AsyncDist(b))
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: call,
            got: erly_etf::TermDescription::Atom(other.to_owned()),
        }),
    }
}

// ---------------------------------------------------------------------------
// Public verbs
// ---------------------------------------------------------------------------

/// Build a request for `erlang:process_flag/2` (self-target form).
///
/// Sets the process flag to the value carried in `flag` and returns the
/// old value. Executes in the context of `rex` (the RPC worker) on the
/// target node.
///
/// Returns `BadArg` on unknown flag or bad value.
///
/// Reference: `erts/preloaded/src/erlang.erl:8308-8343`.
pub fn set_flag(
    rpc: &mut Rpc,
    flag: ProcessFlag,
) -> Result<(PendingId, DistMessage, ReplyParser<ProcessFlag>), MutateError> {
    let flag_atom_str = flag.flag_atom();
    let flag_term = Term::Atom(Atom::known(flag_atom_str));
    let value_term = flag.value_term();
    let (id, msg) = rpc.call(
        Atom::known("erlang"),
        Atom::known("process_flag"),
        list2(flag_term, value_term),
    );
    let parser =
        ReplyParser::new(move |t| parse_set_flag_reply(t, flag_atom_str, "erlang:process_flag/2"));
    Ok((id, msg, parser))
}

/// Build a request for `erlang:process_flag/3` (Pid, save_calls, N).
///
/// Sets the `save_calls` flag on `pid` and returns the old value as `u32`.
/// This is the only `/3` form; `erlang.erl:5517-5521`. Validates `n` is in
/// the OTP-documented `0..=10000` range (`erlang.erl:8262`, `:8336`) to
/// fail loud locally rather than as a remote `BadRpc`.
pub fn set_save_calls(
    rpc: &mut Rpc,
    pid: Pid,
    n: u32,
) -> Result<(PendingId, DistMessage, ReplyParser<u32>), MutateError> {
    if n > SAVE_CALLS_MAX {
        return Err(MutateError::InvalidArgument {
            reason: "save_calls n must be in 0..=10000 (erlang.erl:8262)",
        });
    }
    let (id, msg) = rpc.call(
        Atom::known("erlang"),
        Atom::known("process_flag"),
        list3(
            Term::Pid(pid),
            Term::Atom(Atom::known("save_calls")),
            Term::Integer(n as i32),
        ),
    );
    let parser = ReplyParser::new(|mut t| {
        if let Some(reason) = take_badrpc_reason(&mut t) {
            if let Some(reason) = extract_exit_badarg(&reason) {
                return Err(ReplyParseError::BadArg {
                    call: "erlang:process_flag/3",
                    reason,
                });
            }
            return Err(ReplyParseError::BadRpc {
                call: "erlang:process_flag/3",
                reason: Box::new(reason),
            });
        }
        let n = expect_nonneg_integer(&t, "erlang:process_flag/3")?;
        u32::try_from(n).map_err(|_| ReplyParseError::UnexpectedShape {
            context: "erlang:process_flag/3",
            got: erly_etf::describe_term(&t),
        })
    });
    Ok((id, msg, parser))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_dist::rpc::LocalCaller;
    use erly_symbols::NodeName;

    fn test_rpc() -> Rpc {
        let caller = LocalCaller::try_from_raw(NodeName::parse("test@host").expect("valid"), 7)
            .expect("nonzero");
        Rpc::new(caller, false)
    }

    fn atom_t(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn make_pid() -> Pid {
        Pid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), 0, 0, 1)
    }

    fn badrpc_term(reason: Term) -> Term {
        Term::Tuple(vec![atom_t("badrpc"), reason])
    }

    fn exit_badarg_reason() -> Term {
        Term::Tuple(vec![
            atom_t("EXIT"),
            Term::Tuple(vec![atom_t("badarg"), Term::Nil]),
        ])
    }

    // --- set_flag ---

    #[test]
    fn set_flag_trap_exit_true_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::TrapExit(true)).unwrap();
        let result = parser.parse(atom_t("false")).unwrap();
        assert_eq!(result, ProcessFlag::TrapExit(false));
    }

    #[test]
    fn set_flag_priority_high_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) =
            set_flag(&mut rpc, ProcessFlag::Priority(PriorityLevel::High)).unwrap();
        let result = parser.parse(atom_t("normal")).unwrap();
        assert_eq!(result, ProcessFlag::Priority(PriorityLevel::Normal));
    }

    #[test]
    fn set_flag_min_bin_vheap_size_reply() {
        // Per `erlang.erl:8327`, `min_bin_vheap_size` is non_neg_integer;
        // the reply parser returns the old value in the same shape.
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::MinBinVheapSize(46_422)).unwrap();
        let result = parser.parse(Term::Integer(8_192)).unwrap();
        assert_eq!(result, ProcessFlag::MinBinVheapSize(8_192));
    }

    #[test]
    fn set_flag_min_heap_size_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::MinHeapSize(4096)).unwrap();
        let result = parser.parse(Term::Integer(1024)).unwrap();
        assert_eq!(result, ProcessFlag::MinHeapSize(1024));
    }

    #[test]
    fn set_flag_save_calls_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::SaveCalls(100)).unwrap();
        let result = parser.parse(Term::Integer(0)).unwrap();
        assert_eq!(result, ProcessFlag::SaveCalls(0));
    }

    #[test]
    fn set_flag_sensitive_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::Sensitive(true)).unwrap();
        let result = parser.parse(atom_t("false")).unwrap();
        assert_eq!(result, ProcessFlag::Sensitive(false));
    }

    #[test]
    fn set_flag_async_dist_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::AsyncDist(false)).unwrap();
        let result = parser.parse(atom_t("false")).unwrap();
        assert_eq!(result, ProcessFlag::AsyncDist(false));
    }

    #[test]
    fn set_flag_fullsweep_after_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::FullsweepAfter(65535)).unwrap();
        let result = parser.parse(Term::Integer(65535)).unwrap();
        assert_eq!(result, ProcessFlag::FullsweepAfter(65535));
    }

    #[test]
    fn set_flag_message_queue_data_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(
            &mut rpc,
            ProcessFlag::MessageQueueData(MessageQueueData::OffHeap),
        )
        .unwrap();
        let result = parser.parse(atom_t("on_heap")).unwrap();
        assert_eq!(
            result,
            ProcessFlag::MessageQueueData(MessageQueueData::OnHeap)
        );
    }

    #[test]
    fn set_flag_badrpc_detection() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::TrapExit(true)).unwrap();
        let err = parser.parse(badrpc_term(atom_t("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "erlang:process_flag/2",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn set_flag_badrpc_badarg_classified() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::TrapExit(true)).unwrap();
        let err = parser.parse(badrpc_term(exit_badarg_reason())).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadArg {
                    call: "erlang:process_flag/2",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn set_flag_unexpected_shape() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(&mut rpc, ProcessFlag::TrapExit(true)).unwrap();
        let err = parser.parse(Term::Integer(42)).unwrap_err();
        // Integer for trap_exit should fail as unexpected shape
        // (expect_bool rejects integers).
        assert!(
            matches!(err, ReplyParseError::UnexpectedShape { .. }),
            "got: {err:?}"
        );
    }

    // --- set_save_calls ---

    #[test]
    fn set_save_calls_ok_reply() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = set_save_calls(&mut rpc, pid, 100).unwrap();
        let result = parser.parse(Term::Integer(0)).unwrap();
        assert_eq!(result, 0u32);
    }

    #[test]
    fn set_save_calls_badrpc_detection() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = set_save_calls(&mut rpc, pid, 100).unwrap();
        let err = parser.parse(badrpc_term(atom_t("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "erlang:process_flag/3",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn set_save_calls_badrpc_badarg_classified() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = set_save_calls(&mut rpc, pid, 100).unwrap();
        let err = parser.parse(badrpc_term(exit_badarg_reason())).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadArg {
                    call: "erlang:process_flag/3",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    // --- max_heap_size reply (integer and map forms) ---

    #[test]
    fn set_flag_max_heap_size_integer_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(
            &mut rpc,
            ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
                size: 32_768,
                kill: None,
                error_logger: None,
                include_shared_binaries: None,
            }),
        )
        .unwrap();
        // Legacy integer form: size-only, all bool keys default.
        let result = parser.parse(Term::Integer(16_384)).unwrap();
        assert_eq!(
            result,
            ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
                size: 16_384,
                kill: None,
                error_logger: None,
                include_shared_binaries: None,
            })
        );
    }

    #[test]
    fn set_flag_max_heap_size_map_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(
            &mut rpc,
            ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
                size: 32_768,
                kill: Some(true),
                error_logger: None,
                include_shared_binaries: None,
            }),
        )
        .unwrap();
        // OTP map form: every documented key set.
        let reply = Term::Map(vec![
            (Term::Atom(Atom::known("size")), Term::Integer(16_384)),
            (Term::Atom(Atom::known("kill")), atom_t("true")),
            (Term::Atom(Atom::known("error_logger")), atom_t("false")),
            (
                Term::Atom(Atom::known("include_shared_binaries")),
                atom_t("true"),
            ),
        ]);
        let result = parser.parse(reply).unwrap();
        assert_eq!(
            result,
            ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
                size: 16_384,
                kill: Some(true),
                error_logger: Some(false),
                include_shared_binaries: Some(true),
            })
        );
    }

    #[test]
    fn set_flag_max_heap_size_map_reply_partial_keys() {
        // OTP only emits keys that are set; missing keys stay None so
        // callers can distinguish "unset" from "set to false".
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(
            &mut rpc,
            ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
                size: 1,
                kill: None,
                error_logger: None,
                include_shared_binaries: None,
            }),
        )
        .unwrap();
        let reply = Term::Map(vec![
            (Term::Atom(Atom::known("size")), Term::Integer(8_192)),
            (Term::Atom(Atom::known("kill")), atom_t("true")),
        ]);
        let result = parser.parse(reply).unwrap();
        assert_eq!(
            result,
            ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
                size: 8_192,
                kill: Some(true),
                error_logger: None,
                include_shared_binaries: None,
            })
        );
    }

    #[test]
    fn set_flag_max_heap_size_map_reply_missing_size_errors() {
        // `size` is the only key OTP guarantees in the map form
        // (erlang.erl:10721); missing it is a malformed reply we
        // refuse to coerce.
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = set_flag(
            &mut rpc,
            ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
                size: 1,
                kill: None,
                error_logger: None,
                include_shared_binaries: None,
            }),
        )
        .unwrap();
        let reply = Term::Map(vec![(Term::Atom(Atom::known("kill")), atom_t("true"))]);
        let err = parser.parse(reply).unwrap_err();
        assert!(
            matches!(err, ReplyParseError::UnexpectedShape { .. }),
            "got: {err:?}"
        );
    }

    // --- Encoding: bignum fallback and range validation ---

    /// Pull `(sign, digits)` out of a `Term::BigInt`, or fail loud with the
    /// actual variant for diagnostic clarity.
    fn assert_bigint(t: &Term) -> (Sign, &Vec<u8>) {
        match t {
            Term::BigInt(bi) => (bi.sign, &bi.digits),
            other => panic!("expected Term::BigInt, got {other:?}"),
        }
    }

    #[test]
    fn min_heap_size_above_i32_encodes_as_bignum() {
        // A u64 above i32::MAX must not silently truncate to i32::MAX
        // (the previous behaviour). It encodes as Term::BigInt.
        let n: u64 = (i32::MAX as u64) + 1;
        let flag = ProcessFlag::MinHeapSize(n);
        let t = flag.value_term();
        let (sign, digits) = assert_bigint(&t);
        assert_eq!(sign, Sign::Positive);
        // Reconstruct: digits are little-endian base-256.
        let mut acc: u64 = 0;
        for (i, b) in digits.iter().enumerate() {
            acc |= u64::from(*b) << (i * 8);
        }
        assert_eq!(acc, n);
    }

    #[test]
    fn min_bin_vheap_size_above_i32_encodes_as_bignum() {
        let n: u64 = u64::from(u32::MAX);
        let flag = ProcessFlag::MinBinVheapSize(n);
        match &flag.value_term() {
            Term::BigInt(_) => {}
            other => panic!("expected BigInt, got {other:?}"),
        }
    }

    #[test]
    fn fullsweep_after_above_i32_encodes_as_bignum() {
        // u32::MAX > i32::MAX so this must fall back to BigInt rather
        // than wrap to a negative i32 (previous `as i32` cast).
        let flag = ProcessFlag::FullsweepAfter(u32::MAX);
        match flag.value_term() {
            Term::BigInt(_) => {}
            other => panic!("expected BigInt, got {other:?}"),
        }
    }

    #[test]
    fn save_calls_above_i32_encodes_as_positive_bignum() {
        // The raw variant deliberately permits any u32. Even though OTP
        // rejects values above 10000, the encoder must preserve the supplied
        // non-negative value instead of wrapping it to a negative i32.
        let flag = ProcessFlag::SaveCalls(u32::MAX);
        let t = flag.value_term();
        let (sign, digits) = assert_bigint(&t);
        assert_eq!(sign, Sign::Positive);
        assert_eq!(digits, &u32::MAX.to_le_bytes().to_vec());
    }

    #[test]
    fn max_heap_size_above_i32_encodes_as_bignum_integer_form() {
        // No structured opts -> integer form. Size above i32::MAX must
        // still arrive at OTP intact.
        let flag = ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
            size: (i32::MAX as u64) + 100,
            kill: None,
            error_logger: None,
            include_shared_binaries: None,
        });
        match flag.value_term() {
            Term::BigInt(_) => {}
            other => panic!("expected BigInt, got {other:?}"),
        }
    }

    #[test]
    fn max_heap_size_above_i32_encodes_as_bignum_in_map_form() {
        let flag = ProcessFlag::MaxHeapSize(MaxHeapSizeOpts {
            size: (i32::MAX as u64) + 100,
            kill: Some(true),
            error_logger: None,
            include_shared_binaries: None,
        });
        match &flag.value_term() {
            Term::Map(pairs) => {
                let (_k, v) = pairs
                    .iter()
                    .find(|(k, _)| matches!(k, Term::Atom(a) if a.as_str() == "size"))
                    .expect("size key present");
                assert!(
                    matches!(v, Term::BigInt(_)),
                    "size value should be BigInt, got {v:?}"
                );
            }
            other => panic!("expected map, got {other:?}"),
        }
    }

    #[test]
    fn try_save_calls_within_range_ok() {
        assert!(matches!(
            ProcessFlag::try_save_calls(0),
            Ok(ProcessFlag::SaveCalls(0))
        ));
        assert!(matches!(
            ProcessFlag::try_save_calls(SAVE_CALLS_MAX),
            Ok(ProcessFlag::SaveCalls(SAVE_CALLS_MAX))
        ));
    }

    #[test]
    fn try_save_calls_above_max_errors() {
        let err = ProcessFlag::try_save_calls(SAVE_CALLS_MAX + 1).unwrap_err();
        assert_eq!(err.flag, "save_calls");
    }

    #[test]
    fn set_save_calls_above_max_returns_invalid_argument() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let err = set_save_calls(&mut rpc, pid, SAVE_CALLS_MAX + 1).unwrap_err();
        assert!(
            matches!(err, MutateError::InvalidArgument { .. }),
            "got: {err:?}"
        );
    }

    #[test]
    fn nonneg_u64_to_term_below_i32_uses_small_int() {
        assert!(matches!(nonneg_u64_to_term(0), Term::Integer(0)));
        assert!(matches!(
            nonneg_u64_to_term(i32::MAX as u64),
            Term::Integer(i) if i == i32::MAX
        ));
    }

    #[test]
    fn u64_to_le_digits_round_trip() {
        // Spot-check the digit layout for a representative big value.
        let n: u64 = 0x0102_0304_0506_0708;
        let digits = u64_to_le_digits(n);
        assert_eq!(digits, vec![0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]);
        // Zero -> empty digits (canonical form).
        assert!(u64_to_le_digits(0).is_empty());
    }
}
