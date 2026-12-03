//! Typed request and reply shapes for the OTP `sys` module.
//!
//! Encodes `sys` module calls as Erlang terms and decodes the typed
//! replies. Pure functions over [`erly_etf::Term`]; no I/O, no
//! connection management. If you want to call a live OTP process
//! from Rust, use `erly_inspect::sys::blocking` (feature `blocking`)
//! instead, which drives this codec over a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::sys::{encode_get_status_call, name_local};
//! use erly_symbols::Atom;
//!
//! let name = name_local(Atom::known("my_server"));
//! let call = encode_get_status_call(name);
//!
//! // `call` is an `RpcEnvelope` with module=sys, function=get_status.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_get_status_reply`.
//! assert_eq!(call.module, Atom::known("sys"));
//! assert_eq!(call.function, Atom::known("get_status"));
//! ```
//!
//! ## Background
//!
//! OTP's `sys` module is the standard introspection surface for any
//! process started under a `gen_*` behaviour (`gen_server`,
//! `gen_statem`, `gen_event`, `supervisor`). Such processes honour a
//! system-message protocol: they can be suspended, resumed, queried
//! for state, and asked to log debug events. The `sys` module is the
//! user-facing entry point for those operations.
//!
//! If you are coming from Rust and have not worked with OTP: think of
//! `sys` as a remote-control surface for behaviour processes. The
//! operations this codec covers:
//!
//! - `get_status/1` returns the public status tuple (pid, module,
//!   process dictionary, sys-state, parent, debug options, and a
//!   module-specific `Misc` payload).
//! - `get_state/1` returns the callback module's state as an opaque
//!   term.
//! - `log/2` enables, disables, prints, or fetches the bounded log
//!   of debug events the process has recorded.
//! - `statistics/2` enables, disables, or fetches per-process message
//!   and reduction counters.
//! - `suspend/1` and `resume/1` pause and resume processing of
//!   non-system messages.
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever
//! transport you use, and pass the reply term to `parse_*` for a typed
//! result. The codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_get_status_call`], [`encode_get_state_call`],
//!   [`encode_log_call`], [`encode_statistics_call`].
//! - Mutating: [`encode_suspend_call`], [`encode_resume_call`],
//!   [`encode_terminate_call`], [`encode_no_debug_call`],
//!   [`encode_change_code_call`], [`encode_remove_call`].
//! - [`name_local`] / [`name_pid`] build the process reference (a
//!   registered name or a pid) that the operations operate on.
//!
//! **Decoding** (parse reply terms):
//! - [`parse_get_status_reply`], [`parse_get_state_reply`],
//!   [`parse_log_reply`], [`parse_statistics_reply`].
//! - Mutating: [`parse_suspend_reply`], [`parse_resume_reply`],
//!   [`parse_terminate_reply`], [`parse_no_debug_reply`],
//!   [`parse_change_code_reply`], [`parse_remove_reply`].
//! - [`decode_datetime`] decodes an OTP `calendar:datetime()` term
//!   returned inside the statistics reply.
//!
//! **Types**: [`SysStatus`] (the decoded `get_status` reply),
//! [`SysState`], [`LogFlag`] / [`LogReply`], [`StatisticsFlag`] /
//! [`StatisticsReply`] / [`Statistics`], [`TraceFlag`], [`SysTimeout`],
//! [`DateTime`].
//!
//! **Errors**: [`SysError`] carries typed failures including
//! `BadRpc` (the peer's RPC layer returned an error),
//! `UnexpectedReply` (the reply did not match the expected shape),
//! and `Decode*` variants for specific field mismatches.
//! `get_state` is the exception to BadRpc lifting because its opaque
//! state may legitimately be `{badrpc, Reason}`. Other decoders retain
//! the peer's badrpc reason term verbatim.
//!
//! ## Related modules
//!
//! - `erly_inspect::sys::blocking` (feature `blocking`) - blocking
//!   client that owns the dist connection and drives this codec. Start
//!   here if you want to introspect a live OTP process from Rust.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging.
mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    decode_datetime, parse_change_code_reply, parse_get_log_reply, parse_get_state_reply,
    parse_get_status_reply, parse_log_reply, parse_no_debug_reply, parse_remove_reply,
    parse_resume_reply, parse_statistics_reply, parse_suspend_reply, parse_terminate_reply,
    parse_trace_reply,
};
pub use encoding::{
    RpcEnvelope, encode_change_code_call, encode_change_code_with_timeout_call,
    encode_get_log_call, encode_get_state_call, encode_get_state_with_timeout_call,
    encode_get_status_call, encode_get_status_with_timeout_call, encode_log_call,
    encode_log_with_timeout_call, encode_no_debug_call, encode_no_debug_with_timeout_call,
    encode_remove_call, encode_remove_with_timeout_call, encode_resume_call,
    encode_resume_with_timeout_call, encode_statistics_call, encode_statistics_with_timeout_call,
    encode_suspend_call, encode_suspend_with_timeout_call, encode_terminate_call,
    encode_terminate_with_timeout_call, encode_trace_call, encode_trace_with_timeout_call,
    name_local, name_pid,
};
pub use error::{SysError, TermDescription};
pub use types::{
    DateTime, LogFlag, LogReply, Statistics, StatisticsFlag, StatisticsReply, SysState, SysStatus,
    SysTimeout, TraceFlag,
};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_symbols::{Atom, Pid};

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
