//! ETF encoding for `sys` BIF RPC envelopes.
//!
//! One entry point per public `SysClient` method:
//!
//! - [`encode_get_status_call`] -- `sys:get_status(Name)`
//! - [`encode_get_state_call`] -- `sys:get_state(Name)`
//! - [`encode_log_call`] -- `sys:log(Name, Flag)`
//! - [`encode_statistics_call`] -- `sys:statistics(Name, Flag)`
//! - [`encode_suspend_call`] -- `sys:suspend(Name)` (destructive)
//! - [`encode_resume_call`] -- `sys:resume(Name)` (destructive)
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

use rizer_etf::{BigInt, Sign, Term};
use rizer_symbols::{Atom, Pid};

use crate::types::{LogFlag, StatisticsFlag};

pub use rizer_rpc::RpcEnvelope;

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

/// Encode a `sys:suspend(Name)` envelope.
///
/// **Destructive.** Suspends the target sys-behaviour process; while
/// suspended the process only handles system messages (introspection,
/// resume, terminate). Returns `ok`.
///
/// Reference: `lib/stdlib/src/sys.erl::suspend/1` spec.
pub fn encode_suspend_call(name: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("sys"),
        function: known_atom("suspend"),
        args: list1(name),
        label: "sys:suspend",
    }
}

/// Encode a `sys:resume(Name)` envelope.
///
/// **Destructive.** Resumes a previously-suspended sys-behaviour process.
/// Returns `ok`.
///
/// Reference: `lib/stdlib/src/sys.erl::resume/1` spec.
pub fn encode_resume_call(name: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("sys"),
        function: known_atom("resume"),
        args: list1(name),
        label: "sys:resume",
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
            // OTP's `pos_integer()` is unbounded. NonZeroU32 admits the full
            // u32 range, so the encoder selects the narrowest ETF integer
            // shape that fits: SmallInteger (<=255), Integer (<=i32::MAX),
            // or BigInt for the remaining u32 range. Practical N is 1-100.
            Term::Tuple(vec![known_atom_term("true"), pos_u32_term(n.get())])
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

/// Encode a positive `u32` as either `Integer` (when it fits `i32`) or
/// `BigInt`. Used by `LogFlag::OnLast` so values across the full `u32`
/// range round-trip without panicking. (We do not bias towards
/// `SmallInteger` for `0..=255`: OTP's own `term_to_binary` does that
/// during the wire encode; the rizer-etf encoder picks the narrowest
/// wire tag.) OTP's practical N is single/double-digit so the BigInt
/// path rarely fires.
fn pos_u32_term(n: u32) -> Term {
    if let Ok(i) = i32::try_from(n) {
        Term::Integer(i)
    } else {
        let mut digits = n.to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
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
