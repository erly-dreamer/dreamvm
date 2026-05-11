//! ETF encoding for `sys` BIF RPC envelopes.
//!
//! One entry point per public `SysLive` method:
//!
//! - [`encode_get_status_call`] -- `sys:get_status(Name)`
//! - [`encode_get_state_call`] -- `sys:get_state(Name)`
//! - [`encode_log_call`] -- `sys:log(Name, Flag)`
//! - [`encode_statistics_call`] -- `sys:statistics(Name, Flag)`
//!
//! Helper constructors:
//!
//! - [`name_local`] -- encode a locally-registered process name.
//! - [`name_pid`] -- encode a process by pid.
//!
//! All four BIFs take `Name :: name()` as their first argument.
//! `name()` is an open type per `sys.erl` lines 102-104
//! (`pid() | atom() | {global, term()} | {via, module(), term()}`).
//! Encoders accept `Term` directly so all four wire forms compose
//! without conversion noise.

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid};

use crate::types::{LogFlag, StatisticsFlag};

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`sys`).
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Call arguments as a proper Erlang list (or `Term::Nil` for no args).
    pub args: Term,
    /// A short label used in error messages.
    pub label: &'static str,
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `sys:get_status(Name)` envelope.
///
/// Returns `{status, Pid, {module, Module}, [SItem]}` where `[SItem]` is the
/// positional 5-list `[PDict, SysState, Parent, Debug, Misc]`.
///
/// `name` is an arbitrary `term()` per `sys:name()` (sys.erl lines 102-104).
/// Use [`name_local`] or [`name_pid`] for the two most common forms.
///
/// Reference: `lib/stdlib/src/sys.erl::get_status/1` spec, lines 296-305.
pub fn encode_get_status_call(name: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("sys"),
        function: known_atom("get_status"),
        args: list1(name),
        label: "sys:get_status",
    }
}

/// Encode a `sys:get_state(Name)` envelope.
///
/// Returns the callback module's state opaque `term()`. `sys:get_state/1`
/// unwraps the `{ok, State} -> State` reply internally; rex returns the bare
/// `State` value.
///
/// Reference: `lib/stdlib/src/sys.erl::get_state/1` spec, lines 336-345.
pub fn encode_get_state_call(name: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("sys"),
        function: known_atom("get_state"),
        args: list1(name),
        label: "sys:get_state",
    }
}

/// Encode a `sys:log(Name, Flag)` envelope.
///
/// Returns `ok` for the `On`, `OnLast`, `Off`, and `Print` flags; returns
/// `{ok, [system_event()]}` for the `Get` flag.
///
/// Reference: `lib/stdlib/src/sys.erl::log/2` spec, lines 570-577.
pub fn encode_log_call(name: Term, flag: LogFlag) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("sys"),
        function: known_atom("log"),
        args: list2(name, log_flag_term(flag)),
        label: "sys:log",
    }
}

/// Encode a `sys:statistics(Name, Flag)` envelope.
///
/// Returns `ok` for the `On` and `Off` flags; returns `{ok, Statistics}` for
/// the `Get` flag, where `Statistics` is `[StatTuple] | no_statistics`.
///
/// Reference: `lib/stdlib/src/sys.erl::statistics/2` spec, lines 639-652.
pub fn encode_statistics_call(name: Term, flag: StatisticsFlag) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("sys"),
        function: known_atom("statistics"),
        args: list2(name, statistics_flag_term(flag)),
        label: "sys:statistics",
    }
}

// ---------------------------------------------------------------------------
// Ergonomic name helpers
// ---------------------------------------------------------------------------

/// Encode a locally-registered process name as an atom.
///
/// This is the most common form: a gen_server registered via
/// `gen_server:start_link({local, MyName}, ...)` is addressed as the bare
/// atom `my_name`.
pub fn name_local(name: Atom) -> Term {
    Term::Atom(name)
}

/// Encode a process pid directly.
///
/// Used when a process was started without a registered name, or when the pid
/// was obtained from `which_children` / another registry query.
pub fn name_pid(pid: Pid) -> Term {
    Term::Pid(pid)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Encode a [`LogFlag`] to its OTP wire term.
fn log_flag_term(flag: LogFlag) -> Term {
    match flag {
        LogFlag::On => known_atom_term("true"),
        LogFlag::OnLast(n) => {
            // OTP's `pos_integer()` is unbounded but practical N is 1-100;
            // values above i32::MAX are an invariant violation per project
            // discipline (panic! only for invariant violations).
            let n = i32::try_from(n.get()).expect(
                "LogFlag::OnLast holds a value within i32 range; OTP's practical default is 10",
            );
            Term::Tuple(vec![known_atom_term("true"), Term::Integer(n)])
        }
        LogFlag::Off => known_atom_term("false"),
        LogFlag::Get => known_atom_term("get"),
        LogFlag::Print => known_atom_term("print"),
    }
}

/// Encode a [`StatisticsFlag`] to its OTP wire term.
fn statistics_flag_term(flag: StatisticsFlag) -> Term {
    match flag {
        StatisticsFlag::On => known_atom_term("true"),
        StatisticsFlag::Off => known_atom_term("false"),
        StatisticsFlag::Get => known_atom_term("get"),
    }
}

/// Build a one-element proper list.
fn list1(elem: Term) -> Term {
    Term::List {
        elements: vec![elem],
        tail: Box::new(Term::Nil),
    }
}

/// Build a two-element proper list.
fn list2(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

/// Intern a statically-known UTF-8 atom.
fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}

/// Intern a statically-known UTF-8 atom and wrap in `Term::Atom`.
fn known_atom_term(s: &str) -> Term {
    Term::Atom(known_atom(s))
}
