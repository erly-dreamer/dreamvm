//! RPC envelope encoding for the fprof BIF calls.
//!
//! Each function returns an `RpcEnvelope` ready to feed to
//! `erly_dist::rpc::Rpc::call`. Args follow the OTP wire convention:
//! a proper Erlang list of the positional arguments.
//!
//! References (`fprof.erl`):
//! - `trace/1` start form: `[{start, [start, {file, Filename}]}]`.
//! - `trace/1` stop form: atom `stop`.
//! - `profile/0`: no args; profiles `fprof.trace`.
//! - `profile/1` file form: one arg, `{file, Filename}`.
//! - `timer:sleep/1`: integer milliseconds; used by the `sample` sugar.
//! - `start/0`: no args; spawns and registers the fprof server.
//! - `stop/0`: no args; stops the fprof server.
//!
//! fprof uses a server process that must be running. `trace/1` and
//! `profile/0,1` start it automatically if absent, so an explicit
//! `start/0` is optional; `stop/0` is the only way to shut the server
//! down (and clear its raw profile data) between sessions.
//!
//! `trace/1` and `profile/0,1` return `ok` on success and may return
//! `{error, Reason}` or `{'EXIT', Pid, Reason}` on failure. `start/0`
//! returns `{ok, Pid}` or `{error, {already_started, Pid}}`; `stop/0`
//! returns the atom `ok`.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::fprof::blocking::procs::FprofProcs;

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// trace/1 start form
// ---------------------------------------------------------------------------

/// Encode a `fprof:trace([start, {file, Filename}, {procs, Procs}])` RPC envelope.
///
/// Starts fprof tracing on the processes described by `procs` and writes
/// the trace to `filename` on the remote node's filesystem.
///
/// `FprofProcs::CallerSpawned` omits the `{procs, ...}` option entirely,
/// falling back to fprof's default (the remote RPC caller process and
/// its spawned descendants). For cross-process profiling use
/// `FprofProcs::All`.
///
/// When `cpu_time` is `true` the bare atom `cpu_time` is appended to the
/// options list, so the trace timestamps are taken in CPU time rather
/// than the default wallclock time. fprof's `getopts` accepts the bare
/// atom `cpu_time` as an alias for `{cpu_time, true}`
/// (`fprof.erl` `trace/1`, `getopts` at lines 897-898 recognises the
/// atom, the `CT = case CpuTime` block at lines 924-928 maps `[cpu_time]`
/// to CPU-time mode). `cpu_time` is only valid with the `start` option,
/// which this encoder always emits.
///
/// Reference: `fprof.erl` `trace/1` list clause (line 896), `pid_spec()`
/// type (line 500), `trace_option()` type (lines 501-506).
pub fn encode_trace_start_call(filename: &str, procs: &FprofProcs, cpu_time: bool) -> RpcEnvelope {
    // Arg list: `[[ start, {file, Filename} [, {procs, PidSpec}] [, cpu_time] ]]`
    // trace/1 takes a single argument which is a list of options.
    let start_atom = Atom::known("start");
    let file_atom = Atom::known("file");
    let filename_term = binary_or_list_term(filename);
    let file_tuple = Term::Tuple(vec![Term::Atom(file_atom), filename_term]);

    let mut elements = vec![Term::Atom(start_atom), file_tuple];

    // Append {procs, PidSpec} unless CallerSpawned (fprof's built-in default).
    if let Some(procs_tuple) = encode_procs_option(procs) {
        elements.push(procs_tuple);
    }

    // Append the bare `cpu_time` atom to select CPU-time timestamps.
    if cpu_time {
        elements.push(Term::Atom(Atom::known("cpu_time")));
    }

    let options_list = Term::List {
        elements,
        tail: Box::new(Term::Nil),
    };
    RpcEnvelope {
        module: Atom::known("fprof"),
        function: Atom::known("trace"),
        args: one_arg(options_list),
        label: "fprof:trace/1 start",
    }
}

/// Encode the `{procs, PidSpec}` tuple for the `FprofProcs` variant,
/// or `None` for `CallerSpawned` (which uses the fprof default).
fn encode_procs_option(procs: &FprofProcs) -> Option<Term> {
    let pid_spec: Term = match procs {
        FprofProcs::CallerSpawned => return None,
        FprofProcs::All => Term::Atom(Atom::known("all")),
        FprofProcs::Existing => Term::Atom(Atom::known("existing")),
        FprofProcs::New => Term::Atom(Atom::known("new")),
        FprofProcs::Listed(pids) => {
            if pids.is_empty() {
                Term::Nil
            } else {
                Term::List {
                    elements: pids.iter().map(|p| Term::Pid(p.clone())).collect(),
                    tail: Box::new(Term::Nil),
                }
            }
        }
    };
    Some(Term::Tuple(vec![
        Term::Atom(Atom::known("procs")),
        pid_spec,
    ]))
}

// ---------------------------------------------------------------------------
// trace/1 stop form
// ---------------------------------------------------------------------------

/// Encode a `fprof:trace(stop)` RPC envelope.
///
/// Stops fprof tracing and clears all tracing from the node.
/// Returns `ok` on success.
///
/// Reference: `fprof.erl` `trace/1` (line 882).
pub fn encode_trace_stop_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("fprof"),
        function: Atom::known("trace"),
        args: one_arg(Term::Atom(Atom::known("stop"))),
        label: "fprof:trace/1 stop",
    }
}

// ---------------------------------------------------------------------------
// start/0
// ---------------------------------------------------------------------------

/// Encode a `fprof:start()` RPC envelope.
///
/// Spawns and registers the fprof server process. Returns `{ok, Pid}`
/// on a fresh start or `{error, {already_started, Pid}}` when a server
/// is already registered under `?FPROF_SERVER`. Both carry the live
/// server pid.
///
/// `trace/1` and `profile/0,1` auto-start the server, so this call is
/// optional; it is surfaced for symmetry with `erly-eprof`'s
/// `eprof:start/0` wrapper and as an explicit liveness/priming step.
///
/// Reference: `fprof.erl` `start/0` (lines 1457-1484).
pub fn encode_start_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("fprof"),
        function: Atom::known("start"),
        args: Term::Nil,
        label: "fprof:start/0",
    }
}

// ---------------------------------------------------------------------------
// stop/0
// ---------------------------------------------------------------------------

/// Encode a `fprof:stop()` RPC envelope.
///
/// Stops the fprof server process. `fprof:stop/0` is `stop(normal)`
/// and always returns the atom `ok`, even when no server is running
/// (`fprof:stop/1` discards the server reply and returns `ok`
/// unconditionally). Stopping the server discards its raw profile data,
/// so `stop/0` is the way to clear fprof's ETS state between sessions.
///
/// Reference: `fprof.erl` `stop/0` (lines 1488-1491), `stop/1`
/// (lines 1507-1520).
pub fn encode_stop_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("fprof"),
        function: Atom::known("stop"),
        args: Term::Nil,
        label: "fprof:stop/0",
    }
}

// ---------------------------------------------------------------------------
// profile/0
// ---------------------------------------------------------------------------

/// Encode a `fprof:profile()` RPC envelope.
///
/// Reads the default trace file (`fprof.trace` on the remote node) and
/// creates raw profile data held by the `fprof` server on the remote
/// node. Returns `ok` on success.
///
/// Reference: `fprof.erl` `profile/0` (line 958).
pub fn encode_profile0_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("fprof"),
        function: Atom::known("profile"),
        args: Term::Nil,
        label: "fprof:profile/0",
    }
}

// ---------------------------------------------------------------------------
// profile/1 with {file, Filename}
// ---------------------------------------------------------------------------

/// Encode a `fprof:profile([{file, Filename}])` RPC envelope.
///
/// Reads a named trace file and creates raw profile data held by the
/// `fprof` server on the remote node. Returns `ok` on success.
///
/// Reference: `fprof.erl` `profile/1` (line 1056), option `{file, F}`.
pub fn encode_profile1_call(filename: &str) -> RpcEnvelope {
    let file_atom = Atom::known("file");
    let filename_term = binary_or_list_term(filename);
    let file_tuple = Term::Tuple(vec![Term::Atom(file_atom), filename_term]);
    let options_list = Term::List {
        elements: vec![file_tuple],
        tail: Box::new(Term::Nil),
    };
    RpcEnvelope {
        module: Atom::known("fprof"),
        function: Atom::known("profile"),
        args: one_arg(options_list),
        label: "fprof:profile/1",
    }
}

// ---------------------------------------------------------------------------
// timer:sleep/1 (used by sample sugar)
// ---------------------------------------------------------------------------

/// Encode a `timer:sleep(Tmo)` RPC envelope.
///
/// Blocks the remote process for `duration_ms` milliseconds. Used by the
/// `sample` sugar to create a trace measurement window between
/// `trace/1 start` and `trace/1 stop`.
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

/// Encode a filename string as a flat Erlang charlist (list of Unicode codepoints).
///
/// fprof uses `file:open/2` with the filename; OTP's file driver interprets
/// integer-list filenames as Unicode codepoints, not as UTF-8 byte sequences.
/// Each character maps to one integer element whose value is the character's
/// Unicode scalar value (`char as u32`).
///
/// For ASCII characters (codepoint <= 255) we use `Term::SmallInteger` to
/// keep the wire representation compact. For codepoints 256-1114111
/// (all non-BMP and most non-ASCII) we use `Term::Integer` (i32), which
/// covers the full Unicode range (max codepoint 0x10FFFF = 1114111 <= i32::MAX).
///
/// References:
/// - OTP `file:open/2` filename type: `file_name()` = `string() | binary()`.
/// - `string()` = `[char()]`, `char()` = Unicode codepoint (not UTF-8 byte).
/// - `fprof.erl` uses standard `file:open/2` internally (`fprof.erl:1056`).
fn binary_or_list_term(s: &str) -> Term {
    let elements: Vec<Term> = s
        .chars()
        .map(|c| {
            let cp = c as u32;
            if cp <= 255 {
                Term::SmallInteger(cp as u8)
            } else {
                Term::Integer(cp as i32)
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
