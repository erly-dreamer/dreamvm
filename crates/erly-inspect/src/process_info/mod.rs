//! Typed request and reply shapes for the OTP `erlang` BIFs
//! `process_info/1`, `process_info/2`, `processes/0`, and the
//! `save_calls` form of `process_flag/3`.
//!
//! Encodes these BIFs as Erlang terms and decodes the typed
//! replies. Pure functions over [`erly_etf::Term`]; no I/O, no
//! connection management. If you want to introspect a live node
//! from Rust, use `erly-process-info-blocking` or
//! `erly-process-info-tokio` instead, which drive this codec over
//! a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::process_info::{Item, encode_process_info_items_call};
//! use erly_symbols::{Atom, Pid};
//!
//! let pid = Pid::new(Atom::known("nonode@nohost"), 42, 0, 1);
//! let items = vec![Item::Memory, Item::Status];
//! let call = encode_process_info_items_call(pid, &items);
//!
//! // `call` is an `RpcEnvelope` with module=erlang, function=process_info.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_process_info_reply`.
//! assert_eq!(call.module, Atom::known("erlang"));
//! assert_eq!(call.function, Atom::known("process_info"));
//! ```
//!
//! ## Background
//!
//! OTP's `erlang:process_info/1,2` is the introspection surface for
//! an individual process: its heap size, current function, mailbox
//! length, GC counters, links, monitors, and so on. The default
//! arity returns a fixed proplist; the two-argument form takes an
//! explicit item list. `erlang:processes/0` lists every live pid
//! on the node. `erlang:process_flag/3` is the one mutation in this
//! family with a sensible remote form: it targets an explicit `Pid`
//! (unlike `process_flag/2`, which always mutates the *calling*
//! process -- useless over RPC, where the caller is an ephemeral
//! `rex`-spawned worker torn down right after the call completes;
//! see [`encode_process_flag_save_calls_call`]'s doc and this
//! crate's scope doc for the OTP evidence).
//!
//! If you are coming from Rust and have not worked with OTP: think
//! of these as roughly `/proc/<pid>/status` for BEAM processes.
//! The [`Item`] enum is the canonical set of keys; pass a slice of
//! it to [`encode_process_info_items_call`] to build the call, and
//! pass the reply back through [`parse_process_info_reply`] for a
//! typed result.
//!
//! **Sans-io** means these are pure encode/decode functions. You
//! call `encode_*` to build the wire term, send it through
//! whatever transport you use, and pass the reply term to
//! `parse_*` for a typed result. The codec does not own a socket
//! or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_process_info_call`] (default-item form, `process_info/1`),
//!   [`encode_process_info_items_call`] (explicit item list,
//!   `process_info/2`).
//! - [`encode_processes_call`] enumerates all pids on the node.
//! - [`encode_process_flag_save_calls_call`] sets the `save_calls`
//!   flag on an explicit peer-local `Pid` (`process_flag/3`).
//!
//! **Decoding** (parse reply terms):
//! - [`parse_process_info_reply`] (returns
//!   `Result<Option<ProcessInfo>, _>`; `None` when the BIF returned
//!   `undefined` for a dead process).
//! - [`parse_processes_reply`] (returns `Result<Vec<Pid>, _>`).
//! - [`parse_process_flag_save_calls_reply`] (returns
//!   `Result<u16, _>`, the flag's previous value).
//!
//! **Types**: [`Item`] (the query-key enum, with
//! [`Item::DictionaryKey`] for per-key dictionary queries),
//! [`QueryForm`] (distinguishes `/1` from `/2` replies),
//! [`ProcessInfo`] (the typed reply struct), and per-field types
//! like [`ProcessStatus`], [`ProcessPriority`], [`Mfa`],
//! [`StackFrame`], [`MonitorTarget`], [`GarbageCollection`],
//! [`MaxHeapSize`].
//!
//! **Errors**: [`ProcessInfoError`] carries typed failures
//! including `BadRpc` (the peer's RPC layer returned an error),
//! `UnexpectedReply` (the reply did not match the expected shape),
//! and `DecodeItem` (a specific item's value was malformed). `BadRpc`
//! retains the peer's reason term verbatim without rebuilding its
//! nested storage.
//!
//! ## Related crates
//!
//! - `erly-process-info-blocking` - blocking client that owns the
//!   dist connection and drives this codec. Start here if you want
//!   to introspect a live node from Rust.
//! - `erly-process-info-tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging. Unknown proplist
//! keys returned by a newer OTP peer than this crate was built
//! against are handled per reply form: the default `/1` summary
//! ignores them for forward-compatibility, while the explicit `/2`
//! selector form position-checks every reply entry against the
//! requested items, so a mismatched or unrecognized selector key is a
//! typed [`ProcessInfoError::UnexpectedReply`], never silently
//! dropped. Nested tagged shapes (such as the `monitors` tag atom)
//! surface typed errors instead of being dropped.
// `ProcessInfoError::DecodeItem` (and the blocking wrapping
// `ProcessInfoClientError::DecodeItem`) contains an `Item` which can hold
// an arbitrary `Term` via the `DictionaryKey(Term)` variant. Boxing
// the `Item` would change the public API shape and complicate every
// match site. The error type is only ever stored ephemerally (not in
// hot-path collections), so the size is acceptable. The lint is
// suppressed crate-wide here and in `erly-process-info-blocking`.
#![allow(clippy::result_large_err)]

mod decoding;
mod encoding;
mod error;
mod items;
mod types;

pub use decoding::{
    parse_process_flag_save_calls_reply, parse_process_info_reply, parse_processes_reply,
};
pub use encoding::{
    RpcEnvelope, encode_process_flag_save_calls_call, encode_process_info_call,
    encode_process_info_items_call, encode_processes_call,
};
pub use error::{ProcessInfoError, TermDescription};
pub use items::{Item, QueryForm};
pub use types::{
    BinaryRef, DictionaryEntry, GarbageCollection, LastCall, LastCalls, LinkTarget, MaxHeapSize,
    MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo, ProcessPriority,
    ProcessStatus, StackFrame, StackFrameArity, Suspending,
};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_symbols::{Atom, Pid, Port};

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
