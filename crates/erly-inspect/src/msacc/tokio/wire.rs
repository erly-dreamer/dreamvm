//! RPC envelope encoding for the three msacc BIF calls.
//!
//! Each function returns an `RpcEnvelope` ready to feed to
//! `erly_dist::rpc::Rpc::call`. Args follow the OTP wire convention:
//! a proper Erlang list of the positional arguments.
//!
//! Reference: `lib/runtime_tools/src/msacc.erl`
//! - `available/0` (line 148): no arguments.
//! - `start/1` (line 190): one argument, `Tmo :: timeout()`.
//!   Only the integer form is encoded; the `infinity` atom is not
//!   supported.
//! - `stats/0` (line 307): no arguments.

use erly_etf::Term;
use erly_symbols::Atom;

pub use crate::deps::erly_rpc::RpcEnvelope;

/// Encode an `msacc:available()` RPC envelope.
///
/// `available/0` takes no arguments; the args list is `[]`.
pub fn encode_available_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("msacc"),
        function: Atom::known("available"),
        args: Term::Nil,
        label: "msacc:available",
    }
}

/// Encode an `msacc:start(Tmo)` RPC envelope.
///
/// `Tmo` is the window duration in milliseconds. Values <= 255 are
/// encoded as `SmallInteger`; larger values as `Integer`. The
/// `infinity` atom form is not encoded.
pub fn encode_start_call(duration_ms: u64) -> RpcEnvelope {
    let tmo_term = if duration_ms <= 255 {
        Term::SmallInteger(duration_ms as u8)
    } else if duration_ms <= i32::MAX as u64 {
        Term::Integer(duration_ms as i32)
    } else {
        // Extremely long window: encode as BigInt. In practice
        // no caller will pass a window larger than i32::MAX ms
        // (~25 days), but we stay correct rather than panicking.
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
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
        module: Atom::known("msacc"),
        function: Atom::known("start"),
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
        module: Atom::known("msacc"),
        function: Atom::known("stats"),
        args: Term::Nil,
        label: "msacc:stats",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------
