//! The `sys`-protocol system message a host handles, plus the pure
//! sans-io decoder shared by `erly-node-blocking` and `erly-node-tokio`.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// A decoded inbound `sys` system message.
///
/// Lifted here (ADR 0034) so a single canonical definition serves the
/// [`SubstrateEvent::SysCall`](crate::SubstrateEvent::SysCall) contract and
/// every implementor; `erly-node-blocking` `pub use`s it so existing consumer
/// import paths (`erly_node_blocking::SystemMessage`) keep working unchanged.
/// The node-side `SystemMessageHandler` / `SystemMessageKind` (Node config /
/// event-classifier types) stay in `erly-node-blocking`.
///
/// Wire shape per `sys.erl:748-758`:
/// `{system, {FromPid, Tag}, Request}`.
///
/// `Clone` because [`SubstrateEvent`](crate::SubstrateEvent), which carries it
/// in its `SysCall` variant, is `Clone`; every payload (`Term`, `Atom`) is
/// already `Clone`.
#[derive(Debug, Clone)]
pub enum SystemMessage {
    /// `sys:get_state/1,2`.
    GetState,
    /// `sys:get_status/1,2`.
    GetStatus,
    /// `sys:resume/1,2`.
    Resume,
    /// `sys:suspend/1,2`.
    Suspend,
    /// `sys:terminate/2,3`.
    Terminate {
        /// The requested exit reason.
        reason: Term,
    },
    /// `sys:replace_state/2,3`.
    ReplaceState(Term),
    /// `sys:change_code/4,5`.
    ChangeCode {
        /// The module being upgraded.
        module: Atom,
        /// The old-version term.
        vsn: Term,
        /// Extra argument.
        extra: Term,
    },
    /// `sys:trace/2,3` / `sys:log/2,3` / `sys:log_to_file/2,3` /
    /// `sys:statistics/2,3` / `sys:no_debug/1,2` / `sys:install/2,3` /
    /// `sys:remove/2,3`.
    ///
    /// All seven sys-debug APIs send the wire envelope `{debug, What}`
    /// (`sys.erl:577,598,605,617,624,637,652,671,676,686,696,698,720,722,730,742`)
    /// and are dispatched through `do_cmd(_, {debug, What}, ...)` ->
    /// `debug_cmd/2` (`sys.erl:943-1070`).
    Debug(DebugCmd),
    /// Any `Request` shape that the decoder did not recognise.
    Other(Term),
}

/// The `What` payload of a `{debug, What}` sys message.
///
/// Each variant maps to a clause of `sys.erl:debug_cmd/2`
/// (`sys.erl:1025-1070`). `Install`/`Remove` carry the inner term verbatim
/// because their payload shape varies (`{Func, FuncState}` vs
/// `{FuncId, Func, FuncState}` for install; `Func | FuncId` for remove);
/// the host inspects it as needed rather than the decoder coercing to one
/// shape. `Other` preserves any unknown `{debug, X}` payload (the
/// `debug_cmd(_Unknown, Debug)` catch-all at `sys.erl:1069-1070`).
#[derive(Debug, Clone)]
pub enum DebugCmd {
    /// `{debug, {trace, true | false}}` -- `sys.erl:1025-1028`.
    Trace(bool),
    /// `{debug, {log, true | {true, N} | false | print | get}}` --
    /// `sys.erl:1029-1042`.
    Log(LogCmd),
    /// `{debug, {log_to_file, false | FileName}}` -- `sys.erl:1043-1052`.
    /// `false` disables, a charlist or binary filename enables.
    LogToFile(LogToFileCmd),
    /// `{debug, {statistics, true | false | get}}` -- `sys.erl:1054-1058`.
    Statistics(StatsCmd),
    /// `{debug, no_debug}` -- `sys.erl:1060-1062`.
    NoDebug,
    /// `{debug, {install, {Func, FuncState} | {FuncId, Func, FuncState}}}`
    /// -- `sys.erl:1063-1066`. Payload kept as `Term` (the inner tuple)
    /// because the two arities use the same wire tag.
    Install(Term),
    /// `{debug, {remove, FuncOrFuncId}}` -- `sys.erl:1067-1068`.
    Remove(Term),
    /// `{debug, _Unknown}` -- the catch-all at `sys.erl:1069-1070`. The
    /// raw payload is preserved so a host that knows an extension shape
    /// can still inspect it.
    Other(Term),
}

/// The `Flag` of a `{debug, {log, Flag}}` sys message
/// (`sys.erl:1029-1042`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogCmd {
    /// `true` -- enable logging at the default depth.
    True,
    /// `{true, N}` -- enable logging at depth `N` (`1 <= N`).
    TrueN(u64),
    /// `false` -- disable logging.
    False,
    /// `print` -- print accumulated log entries.
    Print,
    /// `get` -- return accumulated log entries.
    Get,
}

/// The argument of a `{debug, {log_to_file, _}}` sys message
/// (`sys.erl:1043-1052`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogToFileCmd {
    /// `false` -- disable file logging.
    Disable,
    /// A filename. OTP `FileName` is `file:name()` -- a charlist or a
    /// binary -- and is decoded here via [`erly_etf::decode_string`].
    Enable(String),
}

/// The `Flag` of a `{debug, {statistics, Flag}}` sys message
/// (`sys.erl:1054-1058`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsCmd {
    /// `true` -- enable statistics collection.
    True,
    /// `false` -- disable statistics collection.
    False,
    /// `get` -- return collected statistics.
    Get,
}

// ---------------------------------------------------------------------------
// Shared sans-io decoder (used by both erly-node-blocking and erly-node-tokio)
// ---------------------------------------------------------------------------

/// The decoded header fields from a `{system, {FromPid, Tag}, Request}` wire
/// message. The `request` is kept as a raw `Term` so `classify_system_message`
/// can pattern-match on it separately, which lets callers run only one of the
/// two decode passes if needed.
pub struct SystemMessageEnvelope {
    /// The pid the sys reply is addressed to.
    pub from_pid: Pid,
    /// The reply tag (same shape as a gen_call tag).
    pub tag: crate::value_types::GenCallTag,
    /// The raw `Request` term.
    pub request: Term,
}

/// Try to decode `message` as a `{system, {FromPid, Tag}, Request}` envelope.
///
/// Returns `None` if the shape does not match. The caller is responsible for
/// deciding whether to deliver a `SysCall` (subscribed mailbox) or route to the
/// node-level `SystemMessageHandler` (unsubscribed).
///
/// Wire shape per `sys.erl:748-758`.
pub fn try_decode_system_message(message: &Term) -> Option<SystemMessageEnvelope> {
    let els = match message {
        Term::Tuple(e) if e.len() == 3 => e,
        _ => return None,
    };
    if !matches!(&els[0], Term::Atom(a) if a.as_str() == "system") {
        return None;
    }
    let from_tag = match &els[1] {
        Term::Tuple(e) if e.len() == 2 => e,
        _ => return None,
    };
    let from_pid = match &from_tag[0] {
        Term::Pid(p) => p.clone(),
        _ => return None,
    };
    // Tag has the same shape as a gen_call tag: bare Mref or [alias | Mref].
    let tag = crate::value_types::decode_gen_call_tag(&from_tag[1])?;
    let request = els[2].clone();
    Some(SystemMessageEnvelope {
        from_pid,
        tag,
        request,
    })
}

/// Map a `Request` term from a `{system, ...}` envelope to a [`SystemMessage`].
///
/// Called after [`try_decode_system_message`] with the envelope's `request`
/// field. Unknown shapes are preserved as [`SystemMessage::Other`] so nothing
/// is silently discarded.
///
/// Atom and tuple shapes per `sys.erl` (`send_system_msg/2` and the public API
/// functions in `lib/stdlib/src/sys.erl`). `{debug, What}` shapes route into
/// [`classify_debug_cmd`].
pub fn classify_system_message(request: Term) -> SystemMessage {
    // Bare-atom shapes: get_state / get_status / resume / suspend.
    if let Term::Atom(a) = &request {
        return match a.as_str() {
            "get_state" => SystemMessage::GetState,
            "get_status" => SystemMessage::GetStatus,
            "resume" => SystemMessage::Resume,
            "suspend" => SystemMessage::Suspend,
            _ => SystemMessage::Other(request),
        };
    }
    // Tuple shapes: terminate, replace_state, change_code, debug carry payload.
    // Read by reference to keep the tag check cheap, only clone the element
    // the chosen variant carries.
    let els = match &request {
        Term::Tuple(e) if !e.is_empty() => e,
        _ => return SystemMessage::Other(request),
    };
    let tag = match &els[0] {
        Term::Atom(a) => a.as_str(),
        _ => return SystemMessage::Other(request),
    };
    match tag {
        "terminate" => {
            let reason = els.get(1).cloned().unwrap_or(Term::Nil);
            SystemMessage::Terminate { reason }
        }
        "replace_state" => {
            let state = els.get(1).cloned().unwrap_or(Term::Nil);
            SystemMessage::ReplaceState(state)
        }
        "change_code" if els.len() >= 4 => {
            let module = match &els[1] {
                Term::Atom(a) => a.clone(),
                _ => return SystemMessage::Other(request),
            };
            let vsn = els[2].clone();
            let extra = els[3].clone();
            SystemMessage::ChangeCode { module, vsn, extra }
        }
        "debug" if els.len() == 2 => SystemMessage::Debug(classify_debug_cmd(els[1].clone())),
        _ => SystemMessage::Other(request),
    }
}

/// Map the `What` of a `{debug, What}` sys message to a [`DebugCmd`].
///
/// Shapes per `sys.erl:debug_cmd/2` (`sys.erl:1025-1070`). An unrecognised
/// payload becomes [`DebugCmd::Other`] -- the canonical-decoder discipline:
/// preserve, never coerce.
fn classify_debug_cmd(what: Term) -> DebugCmd {
    // `no_debug` is the only bare-atom shape (`sys.erl:1060`).
    if let Term::Atom(a) = &what {
        return match a.as_str() {
            "no_debug" => DebugCmd::NoDebug,
            _ => DebugCmd::Other(what),
        };
    }
    let els = match &what {
        Term::Tuple(e) if !e.is_empty() => e,
        _ => return DebugCmd::Other(what),
    };
    let tag = match &els[0] {
        Term::Atom(a) => a.as_str(),
        _ => return DebugCmd::Other(what),
    };
    match tag {
        "trace" if els.len() == 2 => match decode_bool(&els[1]) {
            Some(b) => DebugCmd::Trace(b),
            None => DebugCmd::Other(what),
        },
        "log" if els.len() == 2 => match decode_log_cmd(&els[1]) {
            Some(cmd) => DebugCmd::Log(cmd),
            None => DebugCmd::Other(what),
        },
        "log_to_file" if els.len() == 2 => match decode_log_to_file_cmd(&els[1]) {
            Some(cmd) => DebugCmd::LogToFile(cmd),
            None => DebugCmd::Other(what),
        },
        "statistics" if els.len() == 2 => match decode_stats_cmd(&els[1]) {
            Some(cmd) => DebugCmd::Statistics(cmd),
            None => DebugCmd::Other(what),
        },
        // `install` and `remove` keep their inner payload verbatim: the
        // wire-tag matches across the two `install` arities and the user-
        // supplied `FuncId` for `remove` can be any term.
        "install" if els.len() == 2 => DebugCmd::Install(els[1].clone()),
        "remove" if els.len() == 2 => DebugCmd::Remove(els[1].clone()),
        _ => DebugCmd::Other(what),
    }
}

fn decode_bool(term: &Term) -> Option<bool> {
    match term {
        Term::Atom(a) => match a.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn decode_log_cmd(term: &Term) -> Option<LogCmd> {
    // Bare-atom shapes: true | false | print | get.
    if let Term::Atom(a) = term {
        return match a.as_str() {
            "true" => Some(LogCmd::True),
            "false" => Some(LogCmd::False),
            "print" => Some(LogCmd::Print),
            "get" => Some(LogCmd::Get),
            _ => None,
        };
    }
    // `{true, N}` where `N >= 1` is an integer (`sys.erl:1032-1033`).
    if let Term::Tuple(e) = term
        && e.len() == 2
        && matches!(&e[0], Term::Atom(a) if a.as_str() == "true")
    {
        return decode_positive_integer(&e[1]).map(LogCmd::TrueN);
    }
    None
}

fn decode_log_to_file_cmd(term: &Term) -> Option<LogToFileCmd> {
    // `false` disables (`sys.erl:1043`).
    if matches!(term, Term::Atom(a) if a.as_str() == "false") {
        return Some(LogToFileCmd::Disable);
    }
    // Anything else is a filename: `file:name()` is a charlist or binary.
    erly_etf::decode_string(term).ok().map(LogToFileCmd::Enable)
}

fn decode_stats_cmd(term: &Term) -> Option<StatsCmd> {
    let Term::Atom(a) = term else { return None };
    match a.as_str() {
        "true" => Some(StatsCmd::True),
        "false" => Some(StatsCmd::False),
        "get" => Some(StatsCmd::Get),
        _ => None,
    }
}

fn decode_positive_integer(term: &Term) -> Option<u64> {
    match term {
        Term::SmallInteger(n) if *n >= 1 => Some(*n as u64),
        Term::Integer(n) if *n >= 1 => Some(*n as u64),
        _ => None,
    }
}

#[cfg(test)]
mod debug_cmd_tests {
    use super::*;

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn tup(els: Vec<Term>) -> Term {
        Term::Tuple(els)
    }

    fn classify_debug(payload: Term) -> DebugCmd {
        let request = tup(vec![atom("debug"), payload]);
        match classify_system_message(request) {
            SystemMessage::Debug(cmd) => cmd,
            other => panic!("expected Debug, got {other:?}"),
        }
    }

    #[test]
    fn classifies_trace_true() {
        match classify_debug(tup(vec![atom("trace"), atom("true")])) {
            DebugCmd::Trace(true) => {}
            other => panic!("expected Trace(true), got {other:?}"),
        }
    }

    #[test]
    fn classifies_trace_false() {
        match classify_debug(tup(vec![atom("trace"), atom("false")])) {
            DebugCmd::Trace(false) => {}
            other => panic!("expected Trace(false), got {other:?}"),
        }
    }

    #[test]
    fn classifies_log_true_bare() {
        match classify_debug(tup(vec![atom("log"), atom("true")])) {
            DebugCmd::Log(LogCmd::True) => {}
            other => panic!("expected Log(True), got {other:?}"),
        }
    }

    #[test]
    fn classifies_log_true_with_depth() {
        // `{log, {true, N}}` -- `sys.erl:1032-1033`.
        let payload = tup(vec![
            atom("log"),
            tup(vec![atom("true"), Term::SmallInteger(7)]),
        ]);
        match classify_debug(payload) {
            DebugCmd::Log(LogCmd::TrueN(7)) => {}
            other => panic!("expected Log(TrueN(7)), got {other:?}"),
        }
    }

    #[test]
    fn classifies_log_print_get_false() {
        for (variant, expected) in [
            ("print", LogCmd::Print),
            ("get", LogCmd::Get),
            ("false", LogCmd::False),
        ] {
            match classify_debug(tup(vec![atom("log"), atom(variant)])) {
                DebugCmd::Log(cmd) if cmd == expected => {}
                other => panic!("expected Log({expected:?}), got {other:?}"),
            }
        }
    }

    #[test]
    fn classifies_log_to_file_disable_and_enable() {
        // `{log_to_file, false}` -- `sys.erl:1043`.
        match classify_debug(tup(vec![atom("log_to_file"), atom("false")])) {
            DebugCmd::LogToFile(LogToFileCmd::Disable) => {}
            other => panic!("expected LogToFile(Disable), got {other:?}"),
        }
        // A binary filename (`sys.erl:1046` -- `file:name()`).
        let payload = tup(vec![
            atom("log_to_file"),
            Term::Binary(b"/tmp/sys.log".to_vec()),
        ]);
        match classify_debug(payload) {
            DebugCmd::LogToFile(LogToFileCmd::Enable(s)) if s == "/tmp/sys.log" => {}
            other => panic!("expected LogToFile(Enable(...)), got {other:?}"),
        }
    }

    #[test]
    fn classifies_statistics_get() {
        match classify_debug(tup(vec![atom("statistics"), atom("get")])) {
            DebugCmd::Statistics(StatsCmd::Get) => {}
            other => panic!("expected Statistics(Get), got {other:?}"),
        }
    }

    #[test]
    fn classifies_no_debug() {
        // Bare atom `no_debug` (`sys.erl:1060`).
        let request = tup(vec![atom("debug"), atom("no_debug")]);
        match classify_system_message(request) {
            SystemMessage::Debug(DebugCmd::NoDebug) => {}
            other => panic!("expected Debug(NoDebug), got {other:?}"),
        }
    }

    #[test]
    fn install_and_remove_keep_payload_verbatim() {
        // `{install, {Func, FuncState}}` -- `sys.erl:1063`.
        let payload = tup(vec![atom("fun_placeholder"), Term::SmallInteger(99)]);
        match classify_debug(tup(vec![atom("install"), payload.clone()])) {
            DebugCmd::Install(inner) => assert_eq!(inner, payload),
            other => panic!("expected Install(payload), got {other:?}"),
        }
        // `{remove, FuncId}` -- `sys.erl:1067`.
        match classify_debug(tup(vec![atom("remove"), atom("my_func_id")])) {
            DebugCmd::Remove(inner) => assert_eq!(inner, atom("my_func_id")),
            other => panic!("expected Remove(...), got {other:?}"),
        }
    }

    #[test]
    fn unknown_debug_shape_preserved_as_other() {
        // `debug_cmd(_Unknown, Debug)` catch-all -- `sys.erl:1069-1070`.
        let weird = tup(vec![atom("trace"), atom("maybe")]);
        match classify_debug(weird.clone()) {
            DebugCmd::Other(t) => assert_eq!(t, weird),
            other => panic!("expected Other, got {other:?}"),
        }
    }
}
