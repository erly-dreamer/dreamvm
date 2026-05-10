//! RPC envelope encoding for the three msacc BIF calls.
//!
//! Each function returns an `RpcEnvelope` ready to feed to
//! `rizer_rpc::Rpc::call`. Args follow the OTP wire convention:
//! a proper Erlang list of the positional arguments.
//!
//! Reference: `lib/runtime_tools/src/msacc.erl`
//! - `available/0` (line 148): no arguments.
//! - `start/1` (line 190): one argument -- `Tmo :: timeout()`.
//!   We only support the integer case (not `infinity`) at v0.1.
//! - `stats/0` (line 307): no arguments.

use rizer_etf::Term;
use rizer_symbols::Atom;

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`msacc`).
    pub module: Atom,
    /// Function name (`available`, `start`, or `stats`).
    pub function: Atom,
    /// Call arguments as a proper Erlang list.
    pub args: Term,
    /// A short label used in error messages and reply parsing.
    pub label: &'static str,
}

/// Encode an `msacc:available()` RPC envelope.
///
/// `available/0` takes no arguments; the args list is `[]`.
pub fn encode_available_call() -> RpcEnvelope {
    RpcEnvelope {
        module: atom("msacc"),
        function: atom("available"),
        args: Term::Nil,
        label: "msacc:available",
    }
}

/// Encode an `msacc:start(Tmo)` RPC envelope.
///
/// `Tmo` is the window duration in milliseconds. Values <= 255 are
/// encoded as `SmallInteger`; larger values as `Integer`. We do not
/// expose the `infinity` atom form per the v0.1 scope.
pub fn encode_start_call(duration_ms: u64) -> RpcEnvelope {
    let tmo_term = if duration_ms <= 255 {
        Term::SmallInteger(duration_ms as u8)
    } else if duration_ms <= i32::MAX as u64 {
        Term::Integer(duration_ms as i32)
    } else {
        // Extremely long window: encode as BigInt. In practice
        // no caller will pass a window larger than i32::MAX ms
        // (~25 days), but we stay correct rather than panicking.
        Term::BigInt(rizer_etf::BigInt {
            sign: rizer_etf::Sign::Positive,
            digits: {
                let mut d = Vec::new();
                let mut v = duration_ms;
                while v > 0 {
                    d.push((v & 0xff) as u8);
                    v >>= 8;
                }
                d
            },
        })
    };
    RpcEnvelope {
        module: atom("msacc"),
        function: atom("start"),
        args: Term::List {
            elements: vec![tmo_term],
            tail: Box::new(Term::Nil),
        },
        label: "msacc:start",
    }
}

/// Encode an `msacc:stats()` RPC envelope.
///
/// `stats/0` takes no arguments; the args list is `[]`.
pub fn encode_stats_call() -> RpcEnvelope {
    RpcEnvelope {
        module: atom("msacc"),
        function: atom("stats"),
        args: Term::Nil,
        label: "msacc:stats",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

pub(crate) fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
