//! ETF encoding for `sys` RPC envelopes.
//!
//! One entry point per public `SysClient` method:
//!
//! - [`encode_get_status_call`] -- `sys:get_status(Name)`
//! - [`encode_get_state_call`] -- `sys:get_state(Name)`
//! - [`encode_log_call`] -- `sys:log(Name, Flag)`
//! - [`encode_trace_call`] -- `sys:trace(Name, Flag)`
//! - [`encode_trace_with_timeout_call`] -- `sys:trace(Name, Flag, Timeout)`
//! - [`encode_get_log_call`] -- `sys:get_log(Debug)`
//! - [`encode_statistics_call`] -- `sys:statistics(Name, Flag)`
//! - [`encode_suspend_call`] -- `sys:suspend(Name)` (destructive)
//! - [`encode_resume_call`] -- `sys:resume(Name)` (destructive)
//! - [`encode_terminate_call`] -- `sys:terminate(Name, Reason)` (destructive)
//! - [`encode_no_debug_call`] -- `sys:no_debug(Name)` (destructive)
//! - [`encode_change_code_call`] -- `sys:change_code(Name, Module, OldVsn,
//!   Extra)` (destructive)
//! - [`encode_remove_call`] -- `sys:remove(Name, FuncOrFuncId)` (destructive)
//!
//! Helper constructors:
//!
//! - [`name_local`] -- encode a locally-registered process name.
//! - [`name_pid`] -- encode a process by pid.
//!
//! All entry points take `Name :: name()` as their first argument.
//! `name()` is an open type per `sys.erl` lines 102-104
//! (`pid() | atom() | {global, term()} | {via, module(), term()}`).
//! Encoders accept `Term` directly so all four wire forms compose
//! without conversion noise.

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, Pid};

use crate::sys::types::{LogFlag, StatisticsFlag, SysTimeout, TraceFlag};

pub use crate::deps::erly_rpc::RpcEnvelope;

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
        module: Atom::known("sys"),
        function: Atom::known("get_status"),
        args: list1(name),
        label: "sys:get_status",
    }
}

/// Encode `sys:get_status(Name, Timeout)`.
pub fn encode_get_status_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope {
    rpc_call(
        "get_status",
        list2(name, timeout_term(timeout)),
        "sys:get_status",
    )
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
        module: Atom::known("sys"),
        function: Atom::known("get_state"),
        args: list1(name),
        label: "sys:get_state",
    }
}

/// Encode `sys:get_state(Name, Timeout)`.
pub fn encode_get_state_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope {
    rpc_call(
        "get_state",
        list2(name, timeout_term(timeout)),
        "sys:get_state",
    )
}

/// Encode a `sys:log(Name, Flag)` envelope.
///
/// Returns `ok` for the `On`, `OnLast`, `Off`, and `Print` flags; returns
/// `{ok, [system_event()]}` for the `Get` flag.
///
/// Reference: `lib/stdlib/src/sys.erl::log/2` spec, lines 570-577.
pub fn encode_log_call(name: Term, flag: LogFlag) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("log"),
        args: list2(name, log_flag_term(flag)),
        label: "sys:log",
    }
}

/// Encode `sys:log(Name, Flag, Timeout)`.
pub fn encode_log_with_timeout_call(name: Term, flag: LogFlag, timeout: SysTimeout) -> RpcEnvelope {
    rpc_call(
        "log",
        list3(name, log_flag_term(flag), timeout_term(timeout)),
        "sys:log",
    )
}

/// Encode `sys:trace(Name, Flag)`.
///
/// Enables or disables printing system events to `standard_io` on the target
/// node. Returns `ok`.
pub fn encode_trace_call(name: Term, flag: TraceFlag) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("trace"),
        args: list2(name, trace_flag_term(flag)),
        label: "sys:trace",
    }
}

/// Encode `sys:trace(Name, Flag, Timeout)`.
///
/// This is the timeout-bearing companion to [`encode_trace_call`].
pub fn encode_trace_with_timeout_call(
    name: Term,
    flag: TraceFlag,
    timeout: SysTimeout,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("trace"),
        args: list3(name, trace_flag_term(flag), timeout_term(timeout)),
        label: "sys:trace",
    }
}

/// Encode `sys:get_log(Debug)`.
///
/// `Debug` is the opaque debug-options term returned in [`crate::sys::SysStatus`],
/// not a process name. OTP extracts and returns the logged system events.
pub fn encode_get_log_call(debug: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("get_log"),
        args: list1(debug),
        label: "sys:get_log",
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
        module: Atom::known("sys"),
        function: Atom::known("statistics"),
        args: list2(name, statistics_flag_term(flag)),
        label: "sys:statistics",
    }
}

/// Encode `sys:statistics(Name, Flag, Timeout)`.
pub fn encode_statistics_with_timeout_call(
    name: Term,
    flag: StatisticsFlag,
    timeout: SysTimeout,
) -> RpcEnvelope {
    rpc_call(
        "statistics",
        list3(name, statistics_flag_term(flag), timeout_term(timeout)),
        "sys:statistics",
    )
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
        module: Atom::known("sys"),
        function: Atom::known("suspend"),
        args: list1(name),
        label: "sys:suspend",
    }
}

/// Encode `sys:suspend(Name, Timeout)`.
pub fn encode_suspend_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope {
    rpc_call("suspend", list2(name, timeout_term(timeout)), "sys:suspend")
}

/// Encode a `sys:resume(Name)` envelope.
///
/// **Destructive.** Resumes a previously-suspended sys-behaviour process.
/// Returns `ok`.
///
/// Reference: `lib/stdlib/src/sys.erl::resume/1` spec.
pub fn encode_resume_call(name: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("resume"),
        args: list1(name),
        label: "sys:resume",
    }
}

/// Encode `sys:resume(Name, Timeout)`.
pub fn encode_resume_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope {
    rpc_call("resume", list2(name, timeout_term(timeout)), "sys:resume")
}

/// Encode a `sys:terminate(Name, Reason)` envelope.
///
/// **Destructive.** Orders the target process to terminate with `Reason`.
/// Termination is asynchronous: OTP returns `ok` once the terminate message
/// has been delivered to the target, not once the process has actually
/// exited (there is no guarantee of the latter by the time the reply
/// arrives).
///
/// `reason` is an arbitrary `term()` per the OTP spec -- no fun is involved,
/// so (unlike `replace_state` / `install`) this call crosses the RPC wire
/// cleanly.
///
/// Reference: `lib/stdlib/src/sys.erl::terminate/2` spec, lines 547-551.
pub fn encode_terminate_call(name: Term, reason: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("terminate"),
        args: list2(name, reason),
        label: "sys:terminate",
    }
}

/// Encode `sys:terminate(Name, Reason, Timeout)`.
pub fn encode_terminate_with_timeout_call(
    name: Term,
    reason: Term,
    timeout: SysTimeout,
) -> RpcEnvelope {
    rpc_call(
        "terminate",
        list3(name, reason, timeout_term(timeout)),
        "sys:terminate",
    )
}

/// Encode a `sys:no_debug(Name)` envelope.
///
/// **Destructive.** Cancels all debugging for the target process: any debug
/// function installed via `sys:install/2,3`, and any state set up by `log`,
/// `trace`, or `statistics`. Returns `ok`.
///
/// Reference: `lib/stdlib/src/sys.erl::no_debug/1` spec, lines 673-676.
pub fn encode_no_debug_call(name: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("no_debug"),
        args: list1(name),
        label: "sys:no_debug",
    }
}

/// Encode `sys:no_debug(Name, Timeout)`.
pub fn encode_no_debug_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope {
    rpc_call(
        "no_debug",
        list2(name, timeout_term(timeout)),
        "sys:no_debug",
    )
}

/// Encode a `sys:change_code(Name, Module, OldVsn, Extra)` envelope.
///
/// **Destructive.** Tells the target process to hot-code-swap via
/// `Module:system_code_change/4` on the peer. The target must already be
/// suspended (`sys:suspend/1`) for the peer to accept the change; OTP does
/// not enforce this from the caller side.
///
/// `old_vsn` and `extra` are arbitrary `term()`s per the OTP spec (`extra`
/// is reserved for the callback module's own use); neither is a fun, so
/// this call crosses the RPC wire cleanly.
///
/// Reference: `lib/stdlib/src/sys.erl::change_code/4` spec, lines 517-524.
pub fn encode_change_code_call(
    name: Term,
    module: Atom,
    old_vsn: Term,
    extra: Term,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("change_code"),
        args: list4(name, Term::Atom(module), old_vsn, extra),
        label: "sys:change_code",
    }
}

/// Encode `sys:change_code(Name, Module, OldVsn, Extra, Timeout)`.
pub fn encode_change_code_with_timeout_call(
    name: Term,
    module: Atom,
    old_vsn: Term,
    extra: Term,
    timeout: SysTimeout,
) -> RpcEnvelope {
    rpc_call(
        "change_code",
        list5(
            name,
            Term::Atom(module),
            old_vsn,
            extra,
            timeout_term(timeout),
        ),
        "sys:change_code",
    )
}

/// Encode a `sys:remove(Name, FuncOrFuncId)` envelope.
///
/// **Destructive.** Removes a previously-installed debug function from the
/// target process. Returns `ok`.
///
/// OTP's spec is `Func | FuncId` where `Func :: dbg_fun()`. OTP keys
/// each debug entry by the value chosen at install time and deletes by
/// that slot (`sys.erl` `remove_debug/2`, line 1114): an install of
/// `{Func, FuncState}` uses the fun itself as the key
/// (`sys.erl` lines 1063-1064); an install of
/// `{FuncId, Func, FuncState}` uses the `FuncId`. Pass the explicit
/// `FuncId` when one was supplied, and the installed fun otherwise: an
/// external fun (`fun M:F/A`) round-trips over ETF as an `Export` term
/// the peer resolves to the same fun. A value that matches no entry
/// returns `ok` and leaves the hook installed. The encoder does not
/// constrain the shape.
///
/// Reference: `lib/stdlib/src/sys.erl::remove/2` spec, lines 724-730.
pub fn encode_remove_call(name: Term, func_or_func_id: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known("remove"),
        args: list2(name, func_or_func_id),
        label: "sys:remove",
    }
}

/// Encode `sys:remove(Name, FuncOrFuncId, Timeout)`.
pub fn encode_remove_with_timeout_call(
    name: Term,
    func_or_func_id: Term,
    timeout: SysTimeout,
) -> RpcEnvelope {
    rpc_call(
        "remove",
        list3(name, func_or_func_id, timeout_term(timeout)),
        "sys:remove",
    )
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

fn trace_flag_term(flag: TraceFlag) -> Term {
    match flag {
        TraceFlag::On => known_atom_term("true"),
        TraceFlag::Off => known_atom_term("false"),
    }
}

fn timeout_term(timeout: SysTimeout) -> Term {
    match timeout {
        SysTimeout::Infinity => known_atom_term("infinity"),
        SysTimeout::Millis(value) if value <= i32::MAX as u64 => Term::Integer(value as i32),
        SysTimeout::Millis(value) => {
            let mut digits = value.to_le_bytes().to_vec();
            while digits.last() == Some(&0) {
                digits.pop();
            }
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits,
            })
        }
    }
}

/// Encode a positive `u32` as either `Integer` (when it fits `i32`) or
/// `BigInt`. Used by `LogFlag::OnLast` so values across the full `u32`
/// range round-trip without panicking. (We do not bias towards
/// `SmallInteger` for `0..=255`: OTP's own `term_to_binary` does that
/// during the wire encode; the erly-etf encoder picks the narrowest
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

/// Build a three-element proper list.
fn list3(a: Term, b: Term, c: Term) -> Term {
    Term::List {
        elements: vec![a, b, c],
        tail: Box::new(Term::Nil),
    }
}

/// Build a four-element proper list.
fn list4(a: Term, b: Term, c: Term, d: Term) -> Term {
    Term::List {
        elements: vec![a, b, c, d],
        tail: Box::new(Term::Nil),
    }
}

/// Build a five-element proper list.
fn list5(a: Term, b: Term, c: Term, d: Term, e: Term) -> Term {
    Term::List {
        elements: vec![a, b, c, d, e],
        tail: Box::new(Term::Nil),
    }
}

fn rpc_call(function: &'static str, args: Term, label: &'static str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("sys"),
        function: Atom::known(function),
        args,
        label,
    }
}

/// Intern a statically-known UTF-8 atom and wrap in `Term::Atom`.
fn known_atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}
