//! Sans-io port of OTP's output-formatting library `io_lib`.
//!
//! Renders `erly_etf::Term` values to text exactly as OTP's
//! `io_lib:format/2` (the control-sequence interpreter), `io_lib:write/1,2`
//! (the `~w` term form), and the single-line `~p` pretty path produce them.
//! Pure functions over data: no runtime, no I/O (ADR 0002).
//!
//! # Entry points
//!
//! - [`format`](fn@format) -- `io_lib:format/2` / `fwrite/2`: interpret a format string
//!   against a list of term arguments. The full control-sequence set is
//!   supported (`~c ~f ~e ~g ~s ~w ~p ~W ~P ~B ~b ~x ~X ~# ~+ ~n ~i ~~`)
//!   with field-width / precision / pad-char / left-adjust modifiers, the
//!   `~*` argument-supplied numeric modifier, and the `t` / `l` modifiers.
//!   Defaults the host printable range to [`PrintableRange::Latin1`].
//! - [`format_with_printable_range`](fn@format_with_printable_range) -- as
//!   [`format`], but the caller supplies the host [`PrintableRange`]
//!   (`io:printable_range/0`, set by the `+pc` emulator flag) that the
//!   `t`-modified `~tp`/`~tP` controls consult.
//! - [`write`](fn@write) -- `io_lib:write/1`: the canonical non-pretty term rendering.
//! - [`write_limited`] -- `io_lib:write/2`: depth-limited `write`.
//!
//! # Faithfulness
//!
//! Output is byte-for-byte against real OTP for every directive the
//! differential oracle covers (see `tests/oracle.rs`). The known gaps are
//! the `~p`/`~P` multi-line column-breaking layout and `chars_limit` soft
//! truncation -- both deferred (see `docs/crates/erly-io-lib.md`). Pids,
//! ports, references, and funs render in OTP shape but cannot be
//! byte-faithful (the runtime-assigned identifiers are not in the Term);
//! they are excluded from the oracle for that reason.

mod error;
mod float;
mod format;
mod write;

pub use error::IoLibError;
pub use format::{format, format_with_printable_range};
pub use write::{PrintableRange, write, write_limited};
