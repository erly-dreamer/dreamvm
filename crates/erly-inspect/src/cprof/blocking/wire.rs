//! RPC envelope encoding for the cprof BIF calls.
//!
//! Each function returns an `RpcEnvelope` ready to feed to
//! `erly_dist::rpc::Rpc::call`. Args follow the OTP wire convention:
//! a proper Erlang list of the positional arguments.
//!
//! Reference: `lib/tools/src/cprof.erl`.
//! - `start/0`    (line 72): no args; enables all modules + on_load.
//! - `start/1`    (line 90): one arg, `module()` atom.
//! - `start/2`    (line 102): two args, `Mod :: module()`, `Func :: atom()`.
//! - `start/3`    (line 119): three args, `Mod`, `Func`, `Arity`.
//! - `stop/0`     (line 133): no args.
//! - `stop/1`     (line 150): one arg, `module()` atom (or `{on_load}`).
//! - `stop/2`     (line 162): two args, `Mod :: module()`, `Func :: atom()`.
//! - `stop/3`     (line 180): three args, `Mod`, `Func`, `Arity`.
//! - `restart/0`  (line 187): no args; zero-resets running counters.
//! - `restart/1`  (line 205): one arg, `module()` atom (or `{on_load}`).
//! - `restart/2`  (line 217): two args, `Mod :: module()`, `Func :: atom()`.
//! - `restart/3`  (line 236): three args, `Mod`, `Func`, `Arity`.
//! - `pause/0`    (line 249): no args; pauses all loaded modules and
//!   stops tracing of future loads (`tr(on_load, false)`).
//! - `pause/1`    (line 266): one arg, `module()` atom (or `{on_load}`).
//! - `pause/2`    (line 278): two args, `Mod :: module()`, `Func :: atom()`.
//! - `pause/3`    (line 296): three args, `Mod`, `Func`, `Arity`.
//! - `analyse/0`  (line 310): no args; delegates to `analyse(1)`.
//! - `analyse/1`  (line 333): one arg, integer `Limit`.
//! - `analyse/2`  (line 373): two args, `Mod :: module()`, `Limit`.
//!
//! The `CprofScope` argument to the start* encoders maps Rust variants to
//! OTP arities: `All` -> `start/0`; `OnLoad` -> `start/1` (`{on_load}`);
//! `Module` -> `start/1` (atom); `Function` -> `start/2`; `Mfa` -> `start/3`.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::cprof::blocking::scope::CprofScope;

pub use crate::deps::erly_rpc::RpcEnvelope;

/// Encode-side error from the wire layer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WireEncodeError {
    /// cprof control requests (`start`, `stop`, `restart`, `pause`)
    /// carry the MFA arity as a one-byte `SMALL_INTEGER`, which covers
    /// exactly OTP's `arity()` domain (0..=255). Values outside that
    /// domain cannot name an Erlang function and are surfaced as a
    /// typed error rather than silently truncated.
    #[error("cprof MFA arity {arity} outside the 0..=255 arity domain")]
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
// pause/*
// ---------------------------------------------------------------------------

/// Encode a `cprof:pause(scope)` RPC envelope.
///
/// `pause` shares `start`'s scope-argument shape exactly (OTP `cprof.erl`
/// `pause/0` line 249, `pause/1` line 266, `pause/2` line 278, `pause/3`
/// line 296): the only difference from `start` is the third argument to
/// the internal `tr/2` (`pause` instead of `true`), which is not visible
/// on the RPC wire. Pausing freezes counters at their current value
/// without removing breakpoints, and returns the count of matching
/// functions -- the same integer shape `start` returns.
///
/// One semantic difference from `start`: the `cprof:pause/0` envelope
/// used for [`CprofScope::All`] pauses all currently-loaded functions
/// *and* turns off call-count tracing for modules loaded afterwards
/// (OTP runs `tr(on_load, false)`), whereas `cprof:start/0` enables
/// both. The `Module`, `Function`, and `Mfa` scoped `pause` calls leave
/// the on-load selector alone; `OnLoad` pauses it (OTP's
/// `pause({on_load})` runs `tr(on_load, pause)`).
///
/// Maps `CprofScope` to the appropriate arity:
/// - `All`              -> `cprof:pause/0`  (no args)
/// - `OnLoad`           -> `cprof:pause/1`  (`[{on_load}]`)
/// - `Module(m)`        -> `cprof:pause/1`  (`[m]`)
/// - `Function(m, f)`   -> `cprof:pause/2`  (`[m, f]`)
/// - `Mfa(m, f, a)`     -> `cprof:pause/3`  (`[m, f, a]`)
pub fn encode_pause_call(scope: &CprofScope) -> Result<RpcEnvelope, WireEncodeError> {
    Ok(match scope {
        CprofScope::All => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("pause"),
            args: Term::Nil,
            label: "cprof:pause/0",
        },
        // OTP `cprof.erl:268-269`: `pause({FuncSpec}) -> tr(FuncSpec, pause)`.
        // The `{on_load}` singleton tuple is passed as-is: the arg list
        // is `[{on_load}]`, i.e. a 1-element list whose element is a
        // 1-tuple containing the atom `on_load`.
        CprofScope::OnLoad => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("pause"),
            args: one_arg(Term::Tuple(vec![Term::Atom(Atom::known("on_load"))])),
            label: "cprof:pause/1",
        },
        CprofScope::Module(m) => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("pause"),
            args: one_arg(Term::Atom(m.clone())),
            label: "cprof:pause/1",
        },
        CprofScope::Function(m, f) => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("pause"),
            args: two_args(Term::Atom(m.clone()), Term::Atom(f.clone())),
            label: "cprof:pause/2",
        },
        CprofScope::Mfa(m, f, a) => {
            // `cprof:pause/3` carries the arity as a `SMALL_INTEGER` on the
            // wire (0..=255), identical to `start/3`. Fail loud rather than
            // silently truncate via `as u8`; surfacing a typed error keeps
            // the "wire truncates means the call is wrong" contract.
            let arity_u8: u8 =
                u8::try_from(*a).map_err(|_| WireEncodeError::ArityOutOfRange { arity: *a })?;
            RpcEnvelope {
                module: Atom::known("cprof"),
                function: Atom::known("pause"),
                args: three_args(
                    Term::Atom(m.clone()),
                    Term::Atom(f.clone()),
                    Term::SmallInteger(arity_u8),
                ),
                label: "cprof:pause/3",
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

/// Encode a scoped `cprof:stop(scope)` RPC envelope.
///
/// `stop` shares `start`'s scope-argument shape exactly (OTP `cprof.erl`
/// `stop/0` line 133, `stop/1` line 150, `stop/2` line 162, `stop/3` line
/// 180): the only difference from `start` is the third argument to the
/// internal `tr/2` (`false` instead of `true`), which is not visible on
/// the RPC wire. Stopping removes the call-count breakpoints for the
/// matching functions and returns the count of functions that can have
/// breakpoints -- the same integer shape `start` returns.
///
/// `CprofScope::All` maps to `cprof:stop/0` (no args), identical to the
/// unscoped [`encode_stop_call`], mirroring how `CprofScope::All` maps to
/// `start/0` in [`encode_start_call`].
///
/// Maps `CprofScope` to the appropriate arity:
/// - `All`              -> `cprof:stop/0`  (no args)
/// - `OnLoad`           -> `cprof:stop/1`  (`[{on_load}]`)
/// - `Module(m)`        -> `cprof:stop/1`  (`[m]`)
/// - `Function(m, f)`   -> `cprof:stop/2`  (`[m, f]`)
/// - `Mfa(m, f, a)`     -> `cprof:stop/3`  (`[m, f, a]`)
pub fn encode_stop_scoped_call(scope: &CprofScope) -> Result<RpcEnvelope, WireEncodeError> {
    Ok(match scope {
        CprofScope::All => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("stop"),
            args: Term::Nil,
            label: "cprof:stop/0",
        },
        // OTP `cprof.erl:152-153`: `stop({FuncSpec}) -> tr(FuncSpec, false)`.
        // The `{on_load}` singleton tuple is passed as-is: the arg list
        // is `[{on_load}]`, i.e. a 1-element list whose element is a
        // 1-tuple containing the atom `on_load`.
        CprofScope::OnLoad => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("stop"),
            args: one_arg(Term::Tuple(vec![Term::Atom(Atom::known("on_load"))])),
            label: "cprof:stop/1",
        },
        CprofScope::Module(m) => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("stop"),
            args: one_arg(Term::Atom(m.clone())),
            label: "cprof:stop/1",
        },
        CprofScope::Function(m, f) => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("stop"),
            args: two_args(Term::Atom(m.clone()), Term::Atom(f.clone())),
            label: "cprof:stop/2",
        },
        CprofScope::Mfa(m, f, a) => {
            // `cprof:stop/3` carries the arity as a `SMALL_INTEGER` on the
            // wire (0..=255), identical to `start/3`. Fail loud rather than
            // silently truncate via `as u8`; surfacing a typed error keeps
            // the "wire truncates means the call is wrong" contract.
            let arity_u8: u8 =
                u8::try_from(*a).map_err(|_| WireEncodeError::ArityOutOfRange { arity: *a })?;
            RpcEnvelope {
                module: Atom::known("cprof"),
                function: Atom::known("stop"),
                args: three_args(
                    Term::Atom(m.clone()),
                    Term::Atom(f.clone()),
                    Term::SmallInteger(arity_u8),
                ),
                label: "cprof:stop/3",
            }
        }
    })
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

/// Encode a scoped `cprof:restart(scope)` RPC envelope.
///
/// `restart` shares `start`'s scope-argument shape exactly (OTP `cprof.erl`
/// `restart/0` line 187, `restart/1` line 205, `restart/2` line 217,
/// `restart/3` line 236): the only difference from `start` is the third
/// argument to the internal `tr/2` (the atom `restart` instead of `true`),
/// which is not visible on the RPC wire. Restarting zeroes the running
/// counters for the matching functions without removing breakpoints and
/// returns the count of functions that can have breakpoints -- the same
/// integer shape `start` returns.
///
/// `CprofScope::All` maps to `cprof:restart/0` (no args), identical to the
/// unscoped [`encode_restart_call`], mirroring how `CprofScope::All` maps
/// to `start/0` in [`encode_start_call`].
///
/// Maps `CprofScope` to the appropriate arity:
/// - `All`              -> `cprof:restart/0`  (no args)
/// - `OnLoad`           -> `cprof:restart/1`  (`[{on_load}]`)
/// - `Module(m)`        -> `cprof:restart/1`  (`[m]`)
/// - `Function(m, f)`   -> `cprof:restart/2`  (`[m, f]`)
/// - `Mfa(m, f, a)`     -> `cprof:restart/3`  (`[m, f, a]`)
pub fn encode_restart_scoped_call(scope: &CprofScope) -> Result<RpcEnvelope, WireEncodeError> {
    Ok(match scope {
        CprofScope::All => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("restart"),
            args: Term::Nil,
            label: "cprof:restart/0",
        },
        // OTP `cprof.erl:207-208`: `restart({FuncSpec}) -> tr(FuncSpec, restart)`.
        // The `{on_load}` singleton tuple is passed as-is: the arg list
        // is `[{on_load}]`, i.e. a 1-element list whose element is a
        // 1-tuple containing the atom `on_load`.
        CprofScope::OnLoad => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("restart"),
            args: one_arg(Term::Tuple(vec![Term::Atom(Atom::known("on_load"))])),
            label: "cprof:restart/1",
        },
        CprofScope::Module(m) => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("restart"),
            args: one_arg(Term::Atom(m.clone())),
            label: "cprof:restart/1",
        },
        CprofScope::Function(m, f) => RpcEnvelope {
            module: Atom::known("cprof"),
            function: Atom::known("restart"),
            args: two_args(Term::Atom(m.clone()), Term::Atom(f.clone())),
            label: "cprof:restart/2",
        },
        CprofScope::Mfa(m, f, a) => {
            // `cprof:restart/3` carries the arity as a `SMALL_INTEGER` on the
            // wire (0..=255), identical to `start/3`. Fail loud rather than
            // silently truncate via `as u8`; surfacing a typed error keeps
            // the "wire truncates means the call is wrong" contract.
            let arity_u8: u8 =
                u8::try_from(*a).map_err(|_| WireEncodeError::ArityOutOfRange { arity: *a })?;
            RpcEnvelope {
                module: Atom::known("cprof"),
                function: Atom::known("restart"),
                args: three_args(
                    Term::Atom(m.clone()),
                    Term::Atom(f.clone()),
                    Term::SmallInteger(arity_u8),
                ),
                label: "cprof:restart/3",
            }
        }
    })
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
