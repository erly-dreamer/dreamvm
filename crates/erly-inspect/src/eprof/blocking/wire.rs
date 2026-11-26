//! RPC envelope encoding for the eprof BIF calls.
//!
//! Each function returns an `RpcEnvelope` ready to feed to
//! `erly_dist::rpc::Rpc::call`. Args follow the OTP wire convention:
//! a proper Erlang list of the positional arguments.
//!
//! References (OTP `tools/eprof.erl`):
//! - `start/0`           (line 93): starts the eprof gen_server;
//!   returns `{ok, Pid}` or `{error, already_started}`.
//! - `stop/0`            (line 98): stops the gen_server; returns `stopped`.
//! - `log/1`             (line 323): open an additional report output;
//!   arg is `File :: atom() | file:filename()`.
//! - `start_profiling/2` (line 345): `(Rootset, Pattern)` where Rootset is
//!   `[atom() | pid()]` and Pattern is `trace_pattern_mfa()` i.e.
//!   `{Module, Function, Arity}` with `'_'` wildcards; returns `profiling`
//!   or `{error, Reason}`.
//! - `stop_profiling/0`  (line 379): returns `profiling_stopped` or
//!   `profiling_already_stopped`.
//! - `analyze/2`         (line 145): `analyze(Type, Opts)` where
//!   `Type :: procs | total`; returns `ok` or `nothing_to_analyze`.
//!
//! The file:read_file/1 and file:delete/1 RPCs are standard OTP
//! BIFs used to retrieve and clean up the analysis temp file.
//!
//! The `EprofScope` argument maps Rust variants to rootset lists:
//! - `Empty`             -> `start_profiling([], Pattern)` (empty list)
//! - `Named(names)`      -> `start_profiling([name1, name2, ...], Pattern)`
//! - `Pids(pids)`        -> `start_profiling([pid1, pid2, ...], Pattern)`
//! - `AllProcesses`      -> caller must supply expanded pid list (see `client.rs`)
//!
//! `erlang:processes/0` expansion for `AllProcesses` is handled in
//! `client.rs` via a pre-call that fetches the pid list and then
//! calls `encode_start_profiling_call` with a `Named`-equivalent rootset.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::eprof::blocking::scope::{EprofPattern, EprofScope, PatternArity, PatternPart};

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// eprof:start/0
// ---------------------------------------------------------------------------

/// Encode an `eprof:start/0` RPC envelope.
///
/// Starts the eprof gen_server. Returns `{ok, Pid}` if it was not
/// already running, or `{error, {already_started, Pid}}` if it was.
/// Both are treated as success by the caller: the server is running.
///
/// Reference: `eprof.erl` `start/0` (line 93).
pub fn encode_eprof_start_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("eprof"),
        function: Atom::known("start"),
        args: Term::Nil,
        label: "eprof:start/0",
    }
}

// ---------------------------------------------------------------------------
// eprof:stop/0
// ---------------------------------------------------------------------------

/// Encode an `eprof:stop/0` RPC envelope.
///
/// Stops the eprof gen_server. Returns the atom `stopped`.
///
/// Reference: `eprof.erl` `stop/0` (line 98).
pub fn encode_eprof_stop_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("eprof"),
        function: Atom::known("stop"),
        args: Term::Nil,
        label: "eprof:stop/0",
    }
}

// ---------------------------------------------------------------------------
// eprof:log/1
// ---------------------------------------------------------------------------

/// Encode an `eprof:log(File)` RPC envelope.
///
/// Opens an additional report output: eprof formats each analysis to this
/// file *in addition to* the ordinary output device while the handle is
/// installed (`eprof.erl` formats to both). `file_path` is encoded as an
/// Erlang string (`file:filename()`), matching `eprof:log/1`'s spec.
///
/// Reference: `eprof.erl` `log/1` (line 323): `File :: atom() | file:filename()`.
pub fn encode_log_call(file_path: &str) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("eprof"),
        function: Atom::known("log"),
        args: one_arg(string_term(file_path)),
        label: "eprof:log/1",
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2
// ---------------------------------------------------------------------------

/// Encode an `eprof:start_profiling(Rootset, Pattern)` RPC envelope.
///
/// Maps `EprofScope` to the rootset list:
/// - `Empty`          -> `eprof:start_profiling([], Pattern)` (empty list)
/// - `Named(names)`   -> `eprof:start_profiling([name1, ...], Pattern)`
/// - `Pids(pids)`     -> `eprof:start_profiling([pid1, ...], Pattern)`
/// - `AllProcesses`   -> caller must pre-expand via `encode_erlang_processes_call`
///   and supply the resulting pid list as `Named`; this variant panics
///   to prevent accidentally encoding an unresolved `AllProcesses`.
///
/// Returns `profiling` on success or `{error, Reason}` on failure.
///
/// Reference: `eprof.erl` `start_profiling/2` (line 345).
pub fn encode_start_profiling_call(scope: &EprofScope, pattern: &EprofPattern) -> RpcEnvelope {
    let rootset = match scope {
        EprofScope::Empty => Term::Nil,
        EprofScope::Named(names) => atom_list(names),
        EprofScope::Pids(pids) => pid_list(pids),
        EprofScope::AllProcesses => {
            // AllProcesses must be resolved to a pid list before encoding.
            // See `client.rs` `start_profiling_inner` for the expansion.
            panic!("EprofScope::AllProcesses must be expanded by client.rs before encoding");
        }
    };
    let pattern_term = encode_pattern(pattern);
    RpcEnvelope {
        module: Atom::known("eprof"),
        function: Atom::known("start_profiling"),
        args: two_args(rootset, pattern_term),
        label: "eprof:start_profiling/2",
    }
}

/// Encode an `eprof:start_profiling(Pids, Pattern)` RPC envelope with a
/// pre-resolved pid list (used by the `AllProcesses` expansion in `client.rs`).
///
/// Reference: `eprof.erl` `start_profiling/2` (line 345).
pub fn encode_start_profiling_pids_call(pids: &[Pid], pattern: &EprofPattern) -> RpcEnvelope {
    let rootset = if pids.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: pids.iter().map(|p| Term::Pid(p.clone())).collect(),
            tail: Box::new(Term::Nil),
        }
    };
    let pattern_term = encode_pattern(pattern);
    RpcEnvelope {
        module: Atom::known("eprof"),
        function: Atom::known("start_profiling"),
        args: two_args(rootset, pattern_term),
        label: "eprof:start_profiling/2",
    }
}

// ---------------------------------------------------------------------------
// erlang:processes/0
// ---------------------------------------------------------------------------

/// Encode an `erlang:processes()` RPC envelope.
///
/// Returns the list of all pids currently alive on the remote node.
/// Used by the `AllProcesses` expansion in `client.rs` before calling
/// `eprof:start_profiling/2`.
///
/// Reference: OTP `erlang:processes/0`.
pub fn encode_erlang_processes_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("processes"),
        args: Term::Nil,
        label: "erlang:processes/0",
    }
}

// ---------------------------------------------------------------------------
// eprof:stop_profiling/0
// ---------------------------------------------------------------------------

/// Encode an `eprof:stop_profiling/0` RPC envelope.
///
/// Returns `profiling_stopped` or `profiling_already_stopped`.
///
/// Reference: `eprof.erl` `stop_profiling/0` (line 379).
pub fn encode_stop_profiling_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("eprof"),
        function: Atom::known("stop_profiling"),
        args: Term::Nil,
        label: "eprof:stop_profiling/0",
    }
}

// ---------------------------------------------------------------------------
// eprof:analyze/2
// ---------------------------------------------------------------------------

/// Encode an `eprof:analyze(total, [])` RPC envelope.
///
/// Writes the aggregated (total-mode) analysis to the log file set
/// by `eprof:log/1`. Returns `ok` or `nothing_to_analyze`.
///
/// Total mode produces a single aggregate block that maps cleanly to a
/// single `EprofProcess` in `EprofAnalysis`. Use
/// `encode_analyze_procs_call` for per-process attribution.
///
/// Reference: `eprof.erl` `analyze/2` (line 145).
pub fn encode_analyze_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("eprof"),
        function: Atom::known("analyze"),
        args: two_args(Term::Atom(Atom::known("total")), Term::Nil),
        label: "eprof:analyze/2",
    }
}

/// Encode an `eprof:analyze(procs, [])` RPC envelope.
///
/// Writes per-process attribution to the log file set by `eprof:log/1`.
/// Returns `ok` or `nothing_to_analyze`. The resulting file starts with
/// one `****** Process <Pid> ...` block per traced pid; `erly_trace::eprof::parse`
/// produces an `EprofAnalysis` with `mode() == EprofMode::Procs` and
/// one `EprofProcess` entry per traced process.
///
/// Use `encode_analyze_call` for a single aggregate total block.
///
/// Reference: `eprof.erl` `analyze/2` (line 145).
pub fn encode_analyze_procs_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("eprof"),
        function: Atom::known("analyze"),
        args: two_args(Term::Atom(Atom::known("procs")), Term::Nil),
        label: "eprof:analyze/2",
    }
}

// ---------------------------------------------------------------------------
// file:delete/1
// ---------------------------------------------------------------------------

/// Encode a `file:delete(Path)` RPC envelope.
///
/// Request builder only: the caller sends the envelope after collecting
/// the report and ignores the reply (best-effort cleanup). OTP's
/// `file:delete/1` returns `ok` or `{error, Reason}` on its own; the
/// deletion result is never inspected here.
pub fn encode_delete_file_call(file_path: &[u8]) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("file"),
        function: Atom::known("delete"),
        args: one_arg(Term::Binary(file_path.to_vec())),
        label: "file:delete/1",
    }
}

// ---------------------------------------------------------------------------
// timer:sleep/1 (used by sample sugar)
// ---------------------------------------------------------------------------

/// Encode a `timer:sleep(Tmo)` RPC envelope.
///
/// Blocks the remote process for `duration_ms` milliseconds. Used by the
/// `sample` sugar to create a measurement window between `start_profiling`
/// and `stop_profiling`: the remote sleeps while the BEAM accumulates
/// call-time data against the active traces.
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

/// Encode a Rust string as an Erlang string (a proper list of code points).
fn string_term(value: &str) -> Term {
    let elements: Vec<Term> = value
        .chars()
        .map(|ch| {
            let codepoint = ch as u32;
            if codepoint <= u8::MAX as u32 {
                Term::SmallInteger(codepoint as u8)
            } else {
                Term::Integer(codepoint as i32)
            }
        })
        .collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Encode an `EprofPattern` as a 3-tuple `{Module, Function, Arity}`.
///
/// Each part is either the atom `'_'` (wildcard) or a specific value.
/// Matches the `trace_pattern_mfa()` type expected by `eprof:start_profiling/2`.
///
/// Reference: `eprof.erl` `?default_pattern` (line 66): `{'_','_','_'}`.
fn encode_pattern(pattern: &EprofPattern) -> Term {
    let module_term = match &pattern.module {
        PatternPart::Any => Term::Atom(Atom::known("_")),
        PatternPart::Atom(a) => Term::Atom(a.clone()),
    };
    let function_term = match &pattern.function {
        PatternPart::Any => Term::Atom(Atom::known("_")),
        PatternPart::Atom(a) => Term::Atom(a.clone()),
    };
    let arity_term = match &pattern.arity {
        PatternArity::Any => Term::Atom(Atom::known("_")),
        // u8 is always 0..=255, so SMALL_INTEGER_EXT is always sufficient.
        PatternArity::Exact(n) => Term::SmallInteger(*n),
    };
    Term::Tuple(vec![module_term, function_term, arity_term])
}

/// Encode a list of atoms as a proper Erlang list.
fn atom_list(names: &[Atom]) -> Term {
    if names.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: names.iter().map(|a| Term::Atom(a.clone())).collect(),
            tail: Box::new(Term::Nil),
        }
    }
}

/// Encode a list of pids as a proper Erlang list.
fn pid_list(pids: &[Pid]) -> Term {
    if pids.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: pids.iter().map(|p| Term::Pid(p.clone())).collect(),
            tail: Box::new(Term::Nil),
        }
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
