//! RPC envelope encoding for the eprof BIF calls.
//!
//! Each function returns an `RpcEnvelope` ready to feed to
//! `rizer_rpc::Rpc::call`. Args follow the OTP wire convention:
//! a proper Erlang list of the positional arguments.
//!
//! References (`~/github/erlang/otp/lib/tools/src/eprof.erl`):
//! - `start/0`           (line 93): starts the eprof gen_server;
//!   returns `{ok, Pid}` or `{error, already_started}`.
//! - `stop/0`            (line 98): stops the gen_server; returns `stopped`.
//! - `log/1`             (line 323): redirect output to file;
//!   arg is `File :: atom() | file:filename()`.
//! - `start_profiling/1` (line 335): rootset as `[atom() | pid()]`;
//!   returns `profiling` or `{error, Reason}`.
//! - `stop_profiling/0`  (line 379): returns `profiling_stopped` or
//!   `profiling_already_stopped`.
//! - `analyze/2`         (line 145): `analyze(Type, Opts)` where
//!   `Type :: procs | total`; returns `ok` or `nothing_to_analyze`.
//!
//! The file:read_file/1 and file:delete/1 RPCs are standard OTP
//! BIFs used to retrieve and clean up the analysis temp file.
//!
//! The `EprofScope` argument maps Rust variants to rootset lists:
//! - `All`          -> `start_profiling([])` (empty list)
//! - `Named(names)` -> `start_profiling([name1, name2, ...])` (atom list)

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::scope::EprofScope;

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`eprof`, `file`, or `timer`).
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Call arguments as a proper Erlang list.
    pub args: Term,
    /// A short label used in error messages and reply parsing.
    pub label: &'static str,
}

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
        module: atom("eprof"),
        function: atom("start"),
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
        module: atom("eprof"),
        function: atom("stop"),
        args: Term::Nil,
        label: "eprof:stop/0",
    }
}

// ---------------------------------------------------------------------------
// eprof:log/1
// ---------------------------------------------------------------------------

/// Encode an `eprof:log(File)` RPC envelope.
///
/// Redirects `analyze/*` output to a file. `file_path` is the path
/// as a UTF-8 byte string; it is encoded as a binary term so it
/// survives round-trips on nodes with different default encodings.
///
/// Reference: `eprof.erl` `log/1` (line 323): `File :: atom() | file:filename()`.
pub fn encode_log_call(file_path: &[u8]) -> RpcEnvelope {
    RpcEnvelope {
        module: atom("eprof"),
        function: atom("log"),
        args: one_arg(Term::Binary(file_path.to_vec())),
        label: "eprof:log/1",
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/1
// ---------------------------------------------------------------------------

/// Encode an `eprof:start_profiling(Rootset)` RPC envelope.
///
/// Maps `EprofScope` to the rootset list:
/// - `All`     -> `eprof:start_profiling([])` (all processes)
/// - `Named(n)` -> `eprof:start_profiling([name1, name2, ...])` (atoms)
///
/// Returns `profiling` on success or `{error, Reason}` on failure.
///
/// Reference: `eprof.erl` `start_profiling/1` (line 335).
pub fn encode_start_profiling_call(scope: &EprofScope) -> RpcEnvelope {
    let rootset = match scope {
        EprofScope::All => Term::Nil,
        EprofScope::Named(names) => atom_list(names),
    };
    RpcEnvelope {
        module: atom("eprof"),
        function: atom("start_profiling"),
        args: one_arg(rootset),
        label: "eprof:start_profiling/1",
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
        module: atom("eprof"),
        function: atom("stop_profiling"),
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
/// Total mode is chosen because it produces a single aggregate block
/// that maps cleanly to a single `EprofProcess` in `EprofAnalysis`,
/// and because the procs-mode output depends on the number of traced
/// processes (non-deterministic at construction time).
///
/// Reference: `eprof.erl` `analyze/2` (line 145).
pub fn encode_analyze_call() -> RpcEnvelope {
    RpcEnvelope {
        module: atom("eprof"),
        function: atom("analyze"),
        args: two_args(Term::Atom(atom("total")), Term::Nil),
        label: "eprof:analyze/2",
    }
}

// ---------------------------------------------------------------------------
// file:read_file/1
// ---------------------------------------------------------------------------

/// Encode a `file:read_file(Path)` RPC envelope.
///
/// Retrieves the content of the file written by `eprof:analyze/2` so
/// it can be parsed locally. Returns `{ok, Binary}` or `{error, Reason}`.
pub fn encode_read_file_call(file_path: &[u8]) -> RpcEnvelope {
    RpcEnvelope {
        module: atom("file"),
        function: atom("read_file"),
        args: one_arg(Term::Binary(file_path.to_vec())),
        label: "file:read_file/1",
    }
}

// ---------------------------------------------------------------------------
// file:delete/1
// ---------------------------------------------------------------------------

/// Encode a `file:delete(Path)` RPC envelope.
///
/// Removes the temp file after parsing. Errors are ignored (best-effort).
pub fn encode_delete_file_call(file_path: &[u8]) -> RpcEnvelope {
    RpcEnvelope {
        module: atom("file"),
        function: atom("delete"),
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
        module: atom("timer"),
        function: atom("sleep"),
        args: one_arg(u64_ms_term(duration_ms)),
        label: "timer:sleep/1",
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}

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
        Term::BigInt(rizer_etf::BigInt {
            sign: rizer_etf::Sign::Positive,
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
