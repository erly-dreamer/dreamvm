//! Typed request and reply shapes for the OTP `supervisor` module.
//!
//! Encodes supervisor BIF calls as Erlang terms and decodes the typed
//! replies. Pure functions over [`erly_etf::Term`]; no I/O, no
//! connection management. If you want to call a live supervisor from
//! Rust, use `erly_inspect::supervisor::blocking` or
//! `erly_inspect::supervisor::tokio` instead, which drive this codec over a
//! dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::supervisor::{encode_count_children_call, sup_local};
//! use erly_symbols::Atom;
//!
//! let sup_ref = sup_local(Atom::known("my_sup"));
//! let call = encode_count_children_call(sup_ref);
//!
//! // `call` is an `RpcEnvelope` with module=supervisor, function=count_children.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_count_children_reply`.
//! assert_eq!(call.module, Atom::known("supervisor"));
//! assert_eq!(call.function, Atom::known("count_children"));
//! ```
//!
//! ## Background
//!
//! OTP's `supervisor` behaviour manages a tree of child processes. A
//! supervisor holds child specs (how to start each child, what restart
//! policy applies, what type the child is) and tracks each child's
//! current state (running, stopped, restarting).
//!
//! If you are coming from Rust and have not worked with OTP: the
//! `supervisor` module is roughly Erlang's process manager. The four
//! key queries this codec covers:
//!
//! - `which_children/1` lists every child with its id, pid, type, and
//!   modules.
//! - `count_children/1` returns four counters (specs, active, running,
//!   supervisors).
//! - `get_childspec/2` retrieves a single child spec by id.
//! - `get_callback_module/1` returns the supervisor's callback module.
//!
//! The codec also covers the mutating BIFs (`start_child/2`,
//! `restart_child/2`, `terminate_child/2`, `delete_child/2`,
//! `stop/1`, and `stop/3`).
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever
//! transport you use, and pass the reply term to `parse_*` for a typed
//! result. The codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_which_children_call`], [`encode_which_child_call`],
//!   [`encode_check_childspecs_call`],
//!   [`encode_check_childspecs_with_auto_shutdown_call`],
//!   [`encode_count_children_call`],
//!   [`encode_get_childspec_call`], [`encode_get_callback_module_call`].
//! - Mutating: [`encode_start_child_call`] (typed via
//!   [`encode_start_child_call_typed`]), [`encode_restart_child_call`],
//!   [`encode_terminate_child_call`], [`encode_delete_child_call`],
//!   [`encode_stop_call`], [`encode_stop_with_reason_call`].
//! - [`sup_local`] / [`sup_pid`] build the supervisor reference (a
//!   registered name or a pid) that the BIFs operate on.
//!
//! **Decoding** (parse reply terms):
//! - [`parse_which_children_reply`], [`parse_which_child_reply`],
//!   [`parse_check_childspecs_reply`], [`parse_count_children_reply`],
//!   [`parse_get_childspec_reply`], [`parse_get_callback_module_reply`].
//! - Mutating: [`parse_start_child_reply`], [`parse_restart_child_reply`],
//!   [`parse_terminate_child_reply`], [`parse_delete_child_reply`],
//!   [`parse_stop_reply`].
//!
//! **Types**: [`ChildSpec`] and [`ChildStart`] (the builder for
//! `start_child`), [`AutoShutdown`], [`ChildSpecValidation`],
//! [`ChildCounts`], [`ChildInfo`], [`ChildState`], [`RestartChildOk`],
//! [`StartChildResult`], [`SupervisorTimeout`].
//!
//! **Errors**: [`SupervisorError`] carries typed failures including
//! `BadRpc` (the peer's RPC layer returned an error), `UnexpectedReply`
//! (the reply did not match the expected shape), and `DecodeX` variants
//! for specific field mismatches. `BadRpc` retains the peer's reason term
//! verbatim.
//!
//! ## Related modules
//!
//! - `erly_inspect::supervisor::blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to call a
//!   live supervisor.
//! - `erly_inspect::supervisor::tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging.
mod child_spec;
mod decoding;
mod encoding;
mod error;
mod types;

pub use child_spec::{ChildSpec, ChildSpecType, ChildStart, Modules, Restart, Shutdown};
pub use decoding::{
    parse_check_childspecs_reply, parse_count_children_reply, parse_delete_child_reply,
    parse_get_callback_module_reply, parse_get_childspec_reply, parse_restart_child_reply,
    parse_start_child_reply, parse_stop_reply, parse_terminate_child_reply,
    parse_which_child_reply, parse_which_children_reply,
};
pub use encoding::{
    RpcEnvelope, encode_check_childspecs_call, encode_check_childspecs_with_auto_shutdown_call,
    encode_count_children_call, encode_delete_child_call, encode_get_callback_module_call,
    encode_get_childspec_call, encode_restart_child_call, encode_start_child_call,
    encode_start_child_call_typed, encode_stop_call, encode_stop_with_reason_call,
    encode_terminate_child_call, encode_which_child_call, encode_which_children_call, sup_local,
    sup_pid,
};
pub use error::{SupervisorError, TermDescription};
pub use types::{
    AutoShutdown, ChildCounts, ChildInfo, ChildModules, ChildMutationReason, ChildSpecValidation,
    ChildState, ChildType, RestartChildOk, StartChildResult, SupervisorTimeout,
};

// The wire vocabulary this codec's own surface hands back: `ChildSpec::id`
// and every `sup_ref` / `id` argument is a `Term`, `Modules::List` carries
// `Atom`s, and `sup_pid` takes a `Pid`. Re-exported so a caller does not
// need `erly-etf` / `erly-symbols` as direct deps to name them.
pub use erly_etf::Term;
pub use erly_symbols::{Atom, Pid};

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
