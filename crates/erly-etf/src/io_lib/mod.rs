//! Render [`Term`] values to text the way OTP's `io_lib` does.
//!
//! Matches OTP observable `io_lib` output formatting across:
//! `io_lib:format/2` (the `~` control-sequence interpreter, also called
//! `fwrite/2`), `io_lib:write/1,2` (the `~w` term form), and the
//! single-line `~p` pretty form. Pass a term in, get the text OTP would
//! print on that surface, within the documented control and output
//! limits; "Runtime stance and limitations" below records the
//! exceptions, among them the multi-line `~p` layout, `chars_limit`
//! truncation, runtime identity channels, and the retained-output cap.
//!
//! This module requires the `io-lib` Cargo feature (and the default
//! `std` feature).
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::Term;
//! use erly_etf::io_lib::{format, write};
//!
//! // io_lib:format/2: interpret a control string against term arguments.
//! let args = [Term::Integer(2), Term::Integer(3), Term::Integer(5)];
//! let rendered = format("~p + ~p = ~p", &args).unwrap();
//! assert_eq!(rendered, "2 + 3 = 5");
//!
//! // io_lib:write/1: canonical (non-pretty) term rendering.
//! let term = Term::Tuple(vec![Term::Integer(1), Term::Integer(2)]);
//! assert_eq!(write(&term), "{1,2}");
//! ```
//!
//! ## Background
//!
//! OTP's `io_lib` module is Erlang's text formatting library. `format/2`
//! is the function behind `io:format/2` (the `~`-prefixed control
//! sequences such as `~p`, `~s`, `~B`), and `write/1` renders a single
//! term the way the Erlang shell prints it. This crate is **sans-io**:
//! the functions take terms and return strings, with no socket, runtime,
//! or I/O. Your code owns where the terms come from and where the text
//! goes.
//!
//! ## Main entry points
//!
//! - [`format`](fn@format): an owned-`String` convenience surface over
//!   `io_lib:format/2` / `fwrite/2`. Interprets a
//!   format string against a slice of term arguments. The full
//!   control-sequence set is supported (`~c ~f ~e ~g ~s ~w ~p ~W ~P ~B ~b
//!   ~x ~X ~# ~+ ~n ~i ~~`) with field-width, precision, pad-char, and
//!   left-adjust modifiers, the `~*` argument-supplied numeric modifier,
//!   and the `t` (unicode) and `l` modifiers. The `k` modifier (`~kp`)
//!   renders map entries sorted by Erlang term order; the custom-ordering
//!   `K` modifier (`~Kp`, OTP's reversed ordering) is not supported.
//!   Defaults the host printable range to [`PrintableRange::Latin1`].
//! - [`format_chardata`](fn@format_chardata): the OTP-boundary form. Returns
//!   flattened Erlang chardata and preserves non-scalar integers emitted by
//!   unicode `~tc` and arbitrary non-list leaves repeated from a dynamic pad
//!   slot, while recursively flattening list pads and dropping empty-list pads
//!   like OTP's `lists:flatten/1`. A downstream unicode io device can then
//!   validate the leaves as OTP does. The `String`
//!   surface returns [`IoLibError::InvalidUnicodeCodepoint`] or
//!   [`IoLibError::InvalidOutputChardata`] when such output cannot be
//!   represented instead of fabricating replacement text.
//!   Both formatting APIs share a budget of 16,777,216 retained output
//!   units. Scalar text costs one unit per element. Retained terms are
//!   charged for their nodes and owned payloads before cloning. A float
//!   field checks its retained length before expanding large precisions.
//!   The budget counts logical output units. Rendering scratch and final
//!   String or list assembly consume additional storage.
//! - [`format_with_node_channels`](fn@format_with_node_channels): as
//!   [`format()`], but a runtime-owned resolver supplies the current-node
//!   channel `0` and each remote node's dist-table atom index. This makes
//!   nested pid, port, and reference text exact. An unknown node returns
//!   [`IoLibError::MissingIdentityNodeChannel`].
//! - [`format_with_printable_range`](fn@format_with_printable_range): as
//!   [`format()`], but the caller supplies the host [`PrintableRange`]
//!   (`io:printable_range/0`, set by the `+pc` emulator flag) that the
//!   `t`-modified `~tp`/`~tP` controls consult.
//! - [`format_chardata_with_printable_range`](fn@format_chardata_with_printable_range):
//!   as [`format_chardata()`], but the caller supplies the host
//!   [`PrintableRange`], combining both options above.
//! - [`write`](fn@write): `io_lib:write/1`. Canonical non-pretty term
//!   rendering (lists always render as `[..]`, with no printable-string
//!   detection). Unlimited compound traversal is stack-safe.
//! - [`write_unicode`](fn@write_unicode): `write` in the unicode output
//!   encoding (`~tw`), so atoms outside Latin-1 print as themselves rather
//!   than as `\x{...}` escapes.
//! - [`write_with_node_channels`](fn@write_with_node_channels): the runtime-
//!   aware `write` form with the same exact identity-channel contract.
//! - [`write_limited`](fn@write_limited): `io_lib:write/2`. Depth-limited
//!   `write`. A negative depth selects the same stack-safe unlimited path;
//!   non-negative depths retain OTP's explicit countdown and `...`
//!   truncation.
//!
//! ## Related crates
//!
//! - `erly-etf` supplies the `Term` values this crate renders.
//! - `erly-symbols` supplies the atom type carried by `Term::Atom`.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io. Pure functions over [`crate::Term`]; no I/O, no threads,
//! no logging. Errors from a malformed format string or an argument
//! mismatch come back as [`IoLibError`] values rather than panics.
//! Unlimited `~w` and single-line `~p` term traversal uses heap-backed
//! continuation frames, so valid deeply nested compounds do not consume the
//! native call stack. The API returns an owned `String` or flattened chardata;
//! it does not write partial output through a fallible caller-provided writer.
//!
//! Two `io_lib` features are out of scope: the `~p`/`~P` multi-line
//! column-breaking layout (only the single-line form is rendered), and
//! `chars_limit` soft truncation. The context-free `format` and `write`
//! surfaces cannot recover runtime identity channels: pid and port text uses
//! the creation as a stable marker, while reference text keeps erly-etf's
//! channel-free ID-word debug form. Use the context-bearing entry points when
//! output must match a live VM.

mod error;
mod float;
mod format;
mod write;

pub use error::IoLibError;

// `format` / `write` take `Term` arguments, and
// `IoLibError::WrongArgumentType` carries a `TermDescription`.
pub use crate::{Term, TermDescription};
pub use format::{
    format, format_chardata, format_chardata_with_printable_range, format_with_node_channels,
    format_with_printable_range,
};
pub use write::{PrintableRange, write, write_limited, write_unicode, write_with_node_channels};
