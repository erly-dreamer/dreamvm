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
//! The `ErrorHandler(Atom)` variant is deferred (cascade risk; see scope doc).

use erly_etf::Term;
use erly_rpc::{PendingId, Rpc};
use erly_symbols::{Atom, Pid};

use crate::error::{MutateError, ReplyParseError};
use crate::parsers::{expect_atom, expect_bool, expect_nonneg_integer, is_badrpc};
use crate::{DistMessage, ReplyParser};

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
            return Term::Integer(self.size.try_into().unwrap_or(i32::MAX));
        }
        // Otherwise encode as a map.
        let mut pairs: Vec<(Term, Term)> = Vec::new();
        pairs.push((
            Term::Atom(Atom::known("size")),
            Term::Integer(self.size.try_into().unwrap_or(i32::MAX)),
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
/// Flat enum per scope-doc Q2 resolution. Variants model all 10 documented
/// flags from `erts/preloaded/src/erlang.erl:8308-8343`; `ErrorHandler` is
/// deferred (see scope doc).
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
            Self::MinHeapSize(n) => Term::Integer((*n).try_into().unwrap_or(i32::MAX)),
            Self::MinBinVheapSize(n) => Term::Integer((*n).try_into().unwrap_or(i32::MAX)),
            Self::MaxHeapSize(opts) => opts.to_term(),
            Self::MessageQueueData(mqd) => Term::Atom(Atom::known(mqd.as_atom_str())),
            Self::SaveCalls(n) => Term::Integer(*n as i32),
            Self::Sensitive(b) => Term::Atom(Atom::known(if *b { "true" } else { "false" })),
            Self::FullsweepAfter(n) => Term::Integer(*n as i32),
            Self::AsyncDist(b) => Term::Atom(Atom::known(if *b { "true" } else { "false" })),
        }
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
/// that are explicitly set; consumers wanting to distinguish "unset"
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
    t: Term,
    flag_atom: &'static str,
    call: &'static str,
) -> Result<ProcessFlag, ReplyParseError> {
    if let Some(reason) = is_badrpc(&t) {
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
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
            Ok(ProcessFlag::SaveCalls(n as u32))
        }
        "sensitive" => {
            let b = expect_bool(&t, call)?;
            Ok(ProcessFlag::Sensitive(b))
        }
        "fullsweep_after" => {
            let n = expect_nonneg_integer(&t, call)?;
            Ok(ProcessFlag::FullsweepAfter(n as u32))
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
/// This is the only `/3` form; `erlang.erl:5517-5521`.
pub fn set_save_calls(
    rpc: &mut Rpc,
    pid: Pid,
    n: u32,
) -> Result<(PendingId, DistMessage, ReplyParser<u32>), MutateError> {
    let (id, msg) = rpc.call(
        Atom::known("erlang"),
        Atom::known("process_flag"),
        list3(
            Term::Pid(pid),
            Term::Atom(Atom::known("save_calls")),
            Term::Integer(n as i32),
        ),
    );
    let parser = ReplyParser::new(|t| {
        if let Some(reason) = is_badrpc(&t) {
            return Err(ReplyParseError::BadRpc {
                call: "erlang:process_flag/3",
                reason: Box::new(reason.clone()),
            });
        }
        let n = expect_nonneg_integer(&t, "erlang:process_flag/3")?;
        Ok(n as u32)
    });
    Ok((id, msg, parser))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_rpc::LocalCaller;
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
        // consumers can distinguish "unset" from "set to false".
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
}
