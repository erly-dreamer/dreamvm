//! RPC envelope encoding for the cprof BIF calls.
//!
//! Each function returns an `RpcEnvelope` ready to feed to
//! `erly_rpc::Rpc::call`. Args follow the OTP wire convention:
//! a proper Erlang list of the positional arguments.
//!
//! References (`~/github/erlang/otp/lib/tools/src/cprof.erl`):
//! - `start/0`    (line 72): no args; enables all modules + on_load.
//! - `start/1`    (line 84): one arg -- `module()` atom.
//! - `start/2`    (line 107): two args -- `Mod :: module()`, `Func :: atom()`.
//! - `start/3`    (line 122): three args -- `Mod`, `Func`, `Arity`.
//! - `stop/0`     (line 133): no args.
//! - `restart/0`  (line 187): no args; zero-resets running counters.
//! - `analyse/0`  (line 310): no args; delegates to `analyse(1)`.
//! - `analyse/1`  (line 333): one arg -- integer `Limit`.
//! - `analyse/2`  (line 373): two args -- `Mod :: module()`, `Limit`.
//!
//! The `CprofScope` argument to the start* encoders maps Rust variants to
//! OTP arities: `All` -> `start/0`; `OnLoad` -> `start/1` (`{on_load}`);
//! `Module` -> `start/1` (atom); `Function` -> `start/2`; `Mfa` -> `start/3`.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::scope::CprofScope;

pub use erly_rpc::RpcEnvelope;

/// Encode-side error from the wire layer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WireEncodeError {
    /// `cprof:start/3` encodes the function arity as a `SMALL_INTEGER`
    /// (0..=255). An OTP function arity can in principle be any
    /// non-negative integer; values > 255 cannot be expressed in the
    /// BIF's typed argument and must be surfaced as a typed error
    /// rather than silently truncated.
    #[error("cprof:start/3 arity {arity} exceeds u8 wire range")]
    ArityOutOfRange {
        /// The offending arity.
        arity: u32,
    },
}

// ---------------------------------------------------------------------------
// start/*
// ---------------------------------------------------------------------------

/// Encode a `cprof:start(scope)` RPC envelope.
///
/// Maps `CprofScope` to the appropriate arity:
/// - `All`              -> `cprof:start/0`  (no args)
/// - `OnLoad`           -> `cprof:start/1`  (`[{on_load}]`)
/// - `Module(m)`        -> `cprof:start/1`  (`[m]`)
/// - `Function(m, f)`   -> `cprof:start/2`  (`[m, f]`)
/// - `Mfa(m, f, a)`     -> `cprof:start/3`  (`[m, f, a]`)
pub fn encode_start_call(scope: &CprofScope) -> Result<RpcEnvelope, WireEncodeError> {
    Ok(match scope {
        CprofScope::All => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("start"),
            args: Term::Nil,
            label: "cprof:start/0",
        },
        // OTP `cprof.erl:92-93`: `start({FuncSpec}) -> tr(FuncSpec, true)`.
        // The `{on_load}` singleton tuple is passed as-is: the arg list
        // is `[{on_load}]`, i.e. a 1-element list whose element is a
        // 1-tuple containing the atom `on_load`.
        CprofScope::OnLoad => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("start"),
            args: one_arg(Term::Tuple(vec![Term::Atom(Atom::known("on_load"))])),
            label: "cprof:start/1",
        },
        CprofScope::Module(m) => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("start"),
            args: one_arg(Term::Atom(m.clone())),
            label: "cprof:start/1",
        },
        CprofScope::Function(m, f) => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("start"),
            args: two_args(Term::Atom(m.clone()), Term::Atom(f.clone())),
            label: "cprof:start/2",
        },
        CprofScope::Mfa(m, f, a) => {
            // `cprof:start/3` carries the arity as a `SMALL_INTEGER` on the
            // wire (0..=255). Fail loud rather than silently truncate via
            // `as u8`; the brief's "wire truncates means the call is wrong"
            // contract is preserved by surfacing a typed error.
            let arity_u8: u8 =
                u8::try_from(*a).map_err(|_| WireEncodeError::ArityOutOfRange { arity: *a })?;
            RpcEnvelope {
                module: Atom::known("cprof"),
                function: Atom::known("start"),
                args: three_args(
                    Term::Atom(m.clone()),
                    Term::Atom(f.clone()),
                    Term::SmallInteger(arity_u8),
                ),
                label: "cprof:start/3",
            }
        }
    })
}

// ---------------------------------------------------------------------------
// stop/0
// ---------------------------------------------------------------------------

/// Encode a `cprof:stop/0` RPC envelope.
///
/// Removes all call-count breakpoints, returning the count of functions
/// that had breakpoints.
pub fn encode_stop_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("cprof"),
        function: Atom::known("stop"),
        args: Term::Nil,
        label: "cprof:stop/0",
    }
}

// ---------------------------------------------------------------------------
// restart/0
// ---------------------------------------------------------------------------

/// Encode a `cprof:restart/0` RPC envelope.
///
/// Zeroes all running call-count counters without disabling breakpoints.
pub fn encode_restart_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("cprof"),
        function: Atom::known("restart"),
        args: Term::Nil,
        label: "cprof:restart/0",
    }
}

// ---------------------------------------------------------------------------
// analyse/*
// ---------------------------------------------------------------------------

/// Encode a `cprof:analyse/0` RPC envelope.
///
/// Equivalent to `analyse(1)` on the remote: collects all modules with at
/// least one call, sorted by descending call count.
pub fn encode_analyse0_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("cprof"),
        function: Atom::known("analyse"),
        args: Term::Nil,
        label: "cprof:analyse/0",
    }
}

/// Encode a `cprof:analyse(Limit)` RPC envelope.
///
/// Collects all modules whose total call count >= 1 and omits individual
/// functions with fewer than `Limit` calls from the function list.
pub fn encode_analyse1_call(limit: u32) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("cprof"),
        function: Atom::known("analyse"),
        args: one_arg(u32_term(limit)),
        label: "cprof:analyse/1",
    }
}

/// Encode a `cprof:analyse(Mod, Limit)` RPC envelope.
///
/// Collects call counts for a single module. Functions with fewer than
/// `limit` calls are excluded from the function list but counted in
/// `mod_call_count`.
pub fn encode_analyse2_call(module: &Atom, limit: u32) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("cprof"),
        function: Atom::known("analyse"),
        args: two_args(Term::Atom(module.clone()), u32_term(limit)),
        label: "cprof:analyse/2",
    }
}

// ---------------------------------------------------------------------------
// timer:sleep/1 (used by sample sugar)
// ---------------------------------------------------------------------------

/// Encode a `timer:sleep(Tmo)` RPC envelope.
///
/// Blocks the remote process for `duration_ms` milliseconds. Used by the
/// `sample` sugar to create a measurement window between `start` and
/// `analyse`: the remote sleeps while the rest of the BEAM accumulates
/// call counts against the active breakpoints.
pub fn encode_sleep_call(duration_ms: u64) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("timer"),
        function: Atom::known("sleep"),
        args: one_arg(u64_ms_term(duration_ms)),
        label: "timer:sleep/1",
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn one_arg(t: Term) -> Term {
    Term::List {
        elements: vec![t],
        tail: Box::new(Term::Nil),
    }
}

fn two_args(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

fn three_args(a: Term, b: Term, c: Term) -> Term {
    Term::List {
        elements: vec![a, b, c],
        tail: Box::new(Term::Nil),
    }
}

/// Encode a `u32` as the smallest fitting integer term.
fn u32_term(v: u32) -> Term {
    if v <= 255 {
        Term::SmallInteger(v as u8)
    } else if v <= i32::MAX as u32 {
        Term::Integer(v as i32)
    } else {
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: {
                let mut d = Vec::new();
                let mut r = v;
                while r > 0 {
                    d.push((r & 0xff) as u8);
                    r >>= 8;
                }
                d
            },
        })
    }
}

/// Encode a `u64` millisecond count as the smallest fitting integer term.
///
/// Values above `i32::MAX` are encoded as `BigInt`; in practice no caller
/// passes a window longer than ~25 days, but correctness beats a panic.
fn u64_ms_term(ms: u64) -> Term {
    if ms <= 255 {
        Term::SmallInteger(ms as u8)
    } else if ms <= i32::MAX as u64 {
        Term::Integer(ms as i32)
    } else {
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: {
                let mut d = Vec::new();
                let mut v = ms;
                while v > 0 {
                    d.push((v & 0xff) as u8);
                    v >>= 8;
                }
                d
            },
        })
    }
}
