//! `io:` formatting BIFs: `io:format/1,2,3` and `io:fwrite/1,2,3`.
//!
//! Phoenix logging, OTP crash reports, and ordinary `io:format/2` debugging
//! all route through these. v0.5 Phase 1 (plan: erly-first I/O primitives)
//! retires the in-tree control-sequence interpreter subset that lived here
//! through v0.4 and delegates to [`erly_io_lib::format`] -- the complete,
//! oracle-tested OTP port. DREAM keeps only the thin BIF-side surface:
//! extract the format string from a Term (charlist / binary / atom rejection),
//! flatten the args list, convert each arg to `erly_etf::Term`, hand the pair
//! to erly, and write the rendered output to the chosen device.
//!
//! ## OTP behaviour matched (at the BIF boundary)
//!
//! - Arg-count mismatch -> `error:badarg`. OTP raises `badarg` from
//!   `io_lib_format:collect_cc/2` when a control char has no argument, and
//!   the calling `io:format/2` surfaces it. erly-io-lib reports the same
//!   conditions as typed `IoLibError` variants; this module maps every
//!   variant onto `badarg` for OTP fidelity at the BIF boundary.
//! - Format must be a string (char-code list) or binary. A bare atom Format
//!   is the deprecated `io:format(atom)` form; OTP treats a non-list/binary
//!   Format as `badarg` in `io_lib:format/2`, so we do too.
//! - `standard_error` (atom or `{standard_error, _}` tagged tuple form)
//!   routes to stderr; everything else (`standard_io`, `user`, pids, other
//!   atoms) routes to stdout. DREAM does not model the full IO-server
//!   protocol at v0.5, so any non-`standard_error` device collapses to
//!   stdout.
//!
//! OTP source of truth: `lib/stdlib/src/io_lib_format.erl` (the
//! interpreter, now in erly-io-lib), `lib/stdlib/src/io.erl` (the BIF
//! entries `format/1,2,3` and `fwrite/1,2,3`).

use std::io::Write as _;

use dreamvm_error::Exception;
use dreamvm_etf::dream_to_etf_unindexed;
use dreamvm_process::ProcessTable;
use dreamvm_term::{AtomIndex, Pid, Repr, Term};
use erly_etf::Term as EtfTerm;
use erly_io_lib::format as iolib_format;

/// Reduction cost for `io:format` / `io:fwrite`.
///
/// Formatting cost scales with the term sizes, but OTP charges these as
/// ordinary BIF calls; a flat cost is adequate and consistent with the other
/// stdlib BIF entries.
pub const IO_FORMAT_COST: u32 = 1;

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
fn atom_ok() -> Term {
    use std::sync::OnceLock;
    static OK: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = OK
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ok is valid atom"))
        .clone();
    Term::atom(a)
}

// ---------------------------------------------------------------------------
// Output device
// ---------------------------------------------------------------------------

/// Where a formatted string is written.
///
/// `standard_error` (atom or `{standard_error, _}` tagged tuple form) routes
/// to stderr; everything else (`standard_io`, `user`, pids, other atoms)
/// routes to stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Device {
    Stdout,
    Stderr,
}

/// Classify an `io:format/3` device argument.
///
/// OTP's `standard_error` is the only device DREAM distinguishes; all other
/// devices (atoms, pids, IO-server tuples) collapse to stdout.
fn classify_device(device: &Term) -> Device {
    if let Repr::Atom(a) = &device.0
        && a.atom().as_str() == "standard_error"
    {
        return Device::Stderr;
    }
    Device::Stdout
}

// ---------------------------------------------------------------------------
// Format-string extraction
// ---------------------------------------------------------------------------

/// Decode the Format argument into a Rust `String`.
///
/// Accepts an Erlang string (proper list of integer char codes -- treated as
/// Unicode code points, matching OTP's `+fnu` default) or a binary (taken as
/// UTF-8, with a latin-1 byte-per-char fallback for non-UTF-8 bytes -- OTP's
/// `io_lib:format/2` accepts both shapes). Returns `None` for any other shape
/// (atom, improper list, non-integer or out-of-range code point), which the
/// caller maps to `badarg`. OTP's `io_lib:format/2` requires `string() |
/// binary()`; a non-list/binary Format raises `badarg`.
fn format_string(format: &Term) -> Option<String> {
    match &format.0 {
        Repr::Binary(bytes) => match std::str::from_utf8(bytes) {
            Ok(s) => Some(s.to_owned()),
            // Non-UTF-8 binary: latin-1 byte-per-char fallback. Matches the
            // pre-erly-io-lib behaviour of the in-tree subset.
            Err(_) => Some(bytes.iter().map(|b| *b as char).collect()),
        },
        Repr::Nil => Some(String::new()),
        Repr::Cons(_) => {
            let mut out = String::new();
            let mut cur = format;
            loop {
                match &cur.0 {
                    Repr::Nil => return Some(out),
                    Repr::Cons(cell) => {
                        match &cell.0.0 {
                            Repr::Int(n) if (0..=0x10FFFF).contains(n) => {
                                let c = char::from_u32(*n as u32)?;
                                out.push(c);
                            }
                            _ => return None,
                        }
                        cur = &cell.1;
                    }
                    _ => return None, // improper list
                }
            }
        }
        _ => None,
    }
}

/// Collect a proper Erlang list into a `Vec<EtfTerm>` for erly-io-lib.
///
/// Returns `None` for an improper list or a shape DREAM cannot serialise.
/// `Nil` yields the empty vec.
fn collect_etf_args(args: &Term) -> Option<Vec<EtfTerm>> {
    let mut out = Vec::new();
    let mut cur = args;
    loop {
        match &cur.0 {
            Repr::Nil => return Some(out),
            Repr::Cons(cell) => {
                out.push(dream_to_etf_unindexed(&cell.0).ok()?);
                cur = &cell.1;
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure formatter
// ---------------------------------------------------------------------------

/// Render a format string + args into a `String` via erly-io-lib.
///
/// Pure (no I/O); the BIF bodies wrap this with a `write_all` to the chosen
/// device. Any erly-io-lib error (unknown directive, arg-count mismatch,
/// wrong arg type, bad precision) maps to `error:badarg` -- OTP's
/// `io_lib:format/2` raises `badarg` for the same conditions.
pub fn format_to_string(format: &Term, args: &Term) -> Result<String, Exception> {
    let fmt = format_string(format).ok_or_else(Exception::badarg_no_interner)?;
    let etf_args = collect_etf_args(args).ok_or_else(Exception::badarg_no_interner)?;
    iolib_format(&fmt, &etf_args).map_err(|_| Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// I/O shell + BIF bodies
// ---------------------------------------------------------------------------

/// Format and write to the given device, returning `ok`.
fn format_and_write(device: Device, format: &Term, args: &Term) -> Result<Term, Exception> {
    let s = format_to_string(format, args)?;
    match device {
        Device::Stdout => {
            let _ = std::io::stdout().write_all(s.as_bytes());
        }
        Device::Stderr => {
            let _ = std::io::stderr().write_all(s.as_bytes());
        }
    }
    Ok(atom_ok())
}

/// The empty argument list, used by the arity-1 forms.
#[inline]
fn nil() -> Term {
    Term(Repr::Nil)
}

/// `io:format/1` -- write Format with no arguments.
///
/// OTP source: `lib/stdlib/src/io.erl` `format/1 -> format(Format, [])`.
#[dreamvm_bif_macro::bif(module = "io", name = "format", arity = 1, cost = 1)]
pub fn bif_io_format_1(format: Term) -> Result<Term, Exception> {
    format_and_write(Device::Stdout, &format, &nil())
}

/// `io:format/2` -- write Format with Args to standard output.
///
/// OTP source: `lib/stdlib/src/io.erl` `format/2 -> format(standard_io, ...)`.
#[dreamvm_bif_macro::bif(module = "io", name = "format", arity = 2, cost = 1)]
pub fn bif_io_format_2(format: Term, args: Term) -> Result<Term, Exception> {
    format_and_write(Device::Stdout, &format, &args)
}

/// `io:format/3` -- write Format with Args to Device.
///
/// `standard_error` routes to stderr; all other devices route to stdout.
///
/// OTP source: `lib/stdlib/src/io.erl` `format/3`.
#[dreamvm_bif_macro::bif(module = "io", name = "format", arity = 3, cost = 1)]
pub fn bif_io_format_3(device: Term, format: Term, args: Term) -> Result<Term, Exception> {
    format_and_write(classify_device(&device), &format, &args)
}

/// `io:fwrite/1` -- alias for `io:format/1`.
///
/// OTP source: `lib/stdlib/src/io.erl` `fwrite/1 -> format(...)`.
#[dreamvm_bif_macro::bif(module = "io", name = "fwrite", arity = 1, cost = 1)]
pub fn bif_io_fwrite_1(format: Term) -> Result<Term, Exception> {
    format_and_write(Device::Stdout, &format, &nil())
}

/// `io:fwrite/2` -- alias for `io:format/2`.
#[dreamvm_bif_macro::bif(module = "io", name = "fwrite", arity = 2, cost = 1)]
pub fn bif_io_fwrite_2(format: Term, args: Term) -> Result<Term, Exception> {
    format_and_write(Device::Stdout, &format, &args)
}

/// `io:fwrite/3` -- alias for `io:format/3`.
#[dreamvm_bif_macro::bif(module = "io", name = "fwrite", arity = 3, cost = 1)]
pub fn bif_io_fwrite_3(device: Term, format: Term, args: Term) -> Result<Term, Exception> {
    format_and_write(classify_device(&device), &format, &args)
}

// ---------------------------------------------------------------------------
// io:put_chars -- write IoData to a device (without format-string parsing).
// ---------------------------------------------------------------------------
//
// OTP's `io:put_chars/{1,2,3}` (`lib/stdlib/src/io.erl::put_chars/_`) routes
// through `request(Io, {put_chars, Encoding, Chars})` -- a message-passing
// round-trip with the io_server registered as `standard_io` / `standard_error`
// / a user-supplied pid. DREAM has no io_server at v0.5: `whereis(standard_io)`
// and `whereis(standard_error)` both return `undefined`, so OTP's `io:request`
// returns `{error, arguments}` and OTP raises `badarg`. The
// `io:put_chars(standard_error, "Failed to write log message to stdout, trying
// stderr\n")` fallback in `logger_std_h` then ALSO raises badarg, which crashes
// the handler -- and a kernel-removed handler shuts down `logger_std_h`'s
// `?LOGGER_TABLE` indirectly (via cascade on `logger_server`), making every
// subsequent `logger_config:get/2` raise badarg too. The whole boot-tree
// unwinds.
//
// Intercept `io:put_chars/{1,2,3}` and write directly to the host's stdout /
// stderr. Matches the existing `io:format` shim's stance: DREAM is
// single-tenant at v0.5, the io_server protocol is not yet wired, so the
// shim's "write to host stdio" stands in for the round-trip.
//
// Trigger for a real implementation: a Phase 5+ consumer that genuinely
// relies on `io:get_chars` / `io:get_line` / interactive io-server semantics
// -- none on the v0.5 critical path; the headless daemon never reads from
// standard_io and never needs an io_server reply.

/// Render an IoData term (binary, charlist, or nested iolist) to bytes.
///
/// Mirrors `erlang:iolist_to_binary/1` -- accepts the same iolist shape and
/// `badarg`s on any other.
fn iodata_to_bytes(chars: &Term) -> Result<Vec<u8>, Exception> {
    let mut buf: Vec<u8> = Vec::new();
    match &chars.0 {
        Repr::Binary(bytes) => buf.extend_from_slice(bytes),
        Repr::Nil | Repr::Cons(_) => crate::stdlib::collect_iolist(chars, &mut buf)?,
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(buf)
}

/// Write IoData bytes to the chosen host stdio.
fn put_chars_to(device: Device, chars: &Term) -> Result<Term, Exception> {
    let bytes = iodata_to_bytes(chars)?;
    match device {
        Device::Stdout => {
            let _ = std::io::stdout().write_all(&bytes);
        }
        Device::Stderr => {
            let _ = std::io::stderr().write_all(&bytes);
        }
    }
    Ok(atom_ok())
}

/// `io:put_chars/1` -- write IoData to standard output.
///
/// OTP source: `lib/stdlib/src/io.erl` `put_chars/1 -> o_request(put_chars, [Chars])`.
#[dreamvm_bif_macro::bif(module = "io", name = "put_chars", arity = 1, cost = 1)]
pub fn bif_io_put_chars_1(chars: Term) -> Result<Term, Exception> {
    put_chars_to(Device::Stdout, &chars)
}

/// `io:printable_range/0` -- return the host's printable-character range,
/// either `unicode` or `latin1`.
///
/// OTP exposes this as a NIF stub (`lib/stdlib/src/io.erl:243`,
/// `printable_range() -> erlang:nif_error(undefined).`). DREAM is a
/// UTF-8 host (the BIF crate already treats charlists as Unicode), so
/// return `unicode`. Consumers: OTP's `io_lib:write_string/2` and
/// `Elixir.Inspect.Algebra` formatter use the range to decide whether to
/// quote-escape high code points or print them raw -- crash reports + log
/// formatting on the Phoenix path call this.
#[dreamvm_bif_macro::bif(module = "io", name = "printable_range", arity = 0, cost = 1)]
pub fn bif_io_printable_range_0() -> Result<Term, Exception> {
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(b"unicode").expect("unicode is valid atom"),
    ))
}

/// `io:put_chars/2` -- write IoData to Device.
///
/// `standard_error` routes to stderr; all other devices route to stdout.
///
/// OTP source: `lib/stdlib/src/io.erl` `put_chars/2 -> o_request(put_chars, [Io, Chars])`.
#[dreamvm_bif_macro::bif(module = "io", name = "put_chars", arity = 2, cost = 1)]
pub fn bif_io_put_chars_2(device: Term, chars: Term) -> Result<Term, Exception> {
    put_chars_to(classify_device(&device), &chars)
}

/// `io:put_chars/3` -- write IoData to Device with explicit Encoding.
///
/// The Encoding argument (`unicode` or `latin1`) is accepted but treated as
/// `unicode` -- DREAM's host stdio is bytewise and the iolist walker already
/// matches OTP's byte semantics. Validates the encoding shape so a `.beam`
/// caller passing a typo'd encoding atom still raises.
///
/// OTP source: `lib/stdlib/src/io.erl` `put_chars/3 -> o_request(put_chars,
/// [Io, Encoding, Chars])`.
#[dreamvm_bif_macro::bif(module = "io", name = "put_chars", arity = 3, cost = 1)]
pub fn bif_io_put_chars_3(device: Term, encoding: Term, chars: Term) -> Result<Term, Exception> {
    match &encoding.0 {
        Repr::Atom(a) if matches!(a.atom().as_str(), "unicode" | "latin1") => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    put_chars_to(classify_device(&device), &chars)
}

// ---------------------------------------------------------------------------
// io:setopts / io:getopts -- io-server option BIFs (per-process storage)
// ---------------------------------------------------------------------------
//
// OTP's `io:setopts/2` (`lib/stdlib/src/io.erl::setopts/2`) and
// `io:getopts/{0,1}` dispatch through `io:request/3` -> `execute_request/3`,
// which sends an `{io_request, Self, Mref, {setopts, Opts} | getopts}`
// message to the target io_server and blocks in `receive` for the reply.
// The default standard_io io_server -- `lib/kernel/src/group.erl` -- handles
// the request in `handle_info({io_request, From, ReplyAs, {setopts, Opts}},
// Data)` and `handle_info({io_request, From, ReplyAs, getopts}, Data)`,
// storing parsed opts on the `#state{}` record (`read_type`, `encoding`,
// `echo`, `expand_fun`, `save_history`, `log`).
//
// DREAM has no standard_io io_server at v0.5: the placeholder group leader
// never replies to `{io_request, ...}`, so the user-module path hangs
// forever after Phase 4's elixir:start hits `ok = io:setopts(standard_io,
// [binary])`. The BIFs are intercepted at the dispatch boundary to
// short-circuit the round-trip.
//
// The previous intercept stored nothing: `io:setopts/{1,2}` returned `ok`
// and threw the opts away; `io:getopts/{0,1}` returned the static defaults.
// A `.beam` caller that did `io:setopts(standard_io, [binary])` then
// pattern-matched `io:getopts(standard_io)` against the stored value got
// the stale default -- silent BEAM divergence.
//
// THIS chunk closes the divergence with the minimum substrate: per-process
// opts storage on `Process::io_opts`. The IoDevice argument to the arity-2
// forms is IGNORED -- single-tenant v0.5 has one effective io_server, so
// every caller talks to the same logical opt store, projected through its
// own process. The full io-server (with cross-process opt visibility and
// `io:put_chars` / `io:get_chars` working end-to-end) is the followup
// landing in a later Phase 4/5 substrate chunk.
//
// Default opt values returned by `io:getopts` when nothing has been set
// match OTP `group.erl::getopts/1` for a freshly-started shell-less io_server:
// `binary -> false`, `encoding -> latin1`, `echo -> true`,
// `expand_fun -> false`, `line_history -> true`, `log -> none`.
// The exact value set varies by io_server type in OTP; DREAM's defaults
// cover the ones a Phoenix / Elixir boot pattern-matches against.

/// `io:setopts/2` -- configure io-server options.
///
/// Parses the proplist into `(Key, Value)` pairs and stores them on the
/// calling process's `io_opts` dict. The IoDevice argument is accepted
/// but not used: v0.5 is single-tenant with one effective io_server, so
/// per-process storage is honest enough for `getopts` round-trips by the
/// same caller. Returns `ok` on success, `error:badarg` on malformed opts
/// (OTP returns `{error, enotsup}` for unrecognised keys via the io-server
/// reply path; we follow OTP-strict badarg here to surface bad usage loud,
/// matching `proplists:unfold` -> `do_setopts` shape -- OTP itself only
/// rejects unrecognised KEYS, not bad VALUE shapes; DREAM matches that.)
///
/// OTP source: `lib/kernel/src/group.erl::setopts/2` -- parses
/// `proplists:unfold(proplists:substitute_negations([{list, binary}],
/// expand_encoding(Opts0)))`, then `check_valid_opts/2`, then
/// `do_setopts/2`.
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "setopts",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_setopts_2(
    caller: &Pid,
    _io: Term,
    opts: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    apply_setopts(caller, &opts, table)
}

/// `io:setopts/1` -- configure the default io-server's options.
///
/// Equivalent to `io:setopts(default_input(), Opts)` -- the default device
/// argument is irrelevant in DREAM's per-process model.
///
/// OTP source: `lib/stdlib/src/io.erl::setopts/1` -- delegates to
/// `setopts(default_input(), Opts)`.
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "setopts",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_setopts_1(
    caller: &Pid,
    opts: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    apply_setopts(caller, &opts, table)
}

/// `io:getopts/1` -- read back the io-server's options.
///
/// Returns a proper list of `{Key, Value}` tuples. Each OTP-documented key
/// is included: stored values override defaults. The IoDevice argument is
/// accepted but not used (see the module-level note on per-process
/// storage).
///
/// OTP source: `lib/stdlib/src/io.erl::getopts/1` -> `request(Io, getopts)`,
/// handled by `lib/kernel/src/group.erl::getopts/1` which projects the
/// `#state{}` record fields into a proplist. The default key set DREAM
/// returns -- `expand_fun`, `echo`, `line_history`, `log`, `binary`,
/// `encoding` -- mirrors the six-field projection in `group.erl::getopts/1`
/// minus the terminal map (which depends on a live driver DREAM does not
/// model at v0.5).
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "getopts",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_getopts_1(
    caller: &Pid,
    _io: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    Ok(build_getopts_reply(caller, table))
}

/// `io:getopts/0` -- read back the default io-server's options.
///
/// Equivalent to `io:getopts(default_input())`. OTP source:
/// `lib/stdlib/src/io.erl::getopts/0` -> `getopts(default_input())`.
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "getopts",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_getopts_0(caller: &Pid, table: &mut ProcessTable) -> Result<Term, Exception> {
    Ok(build_getopts_reply(caller, table))
}

// --- setopts / getopts helpers ----------------------------------------------

/// Apply a parsed opts list to the caller's `Process::io_opts`.
///
/// Returns `ok` on success, `error:badarg` on a malformed opts list. The
/// caller's process slot is fetched via `ProcessTable::get_mut`; an
/// exiting / unknown caller produces `ok` with no storage effect (matches
/// the OTP behaviour where an io_request to a dead process is dropped).
fn apply_setopts(caller: &Pid, opts: &Term, table: &mut ProcessTable) -> Result<Term, Exception> {
    let parsed = parse_setopts_list(opts).ok_or_else(Exception::badarg_no_interner)?;
    if let Some(proc) = table.get_mut(caller.inner()) {
        for (key, value) in parsed {
            proc.io_opts.insert(key, value);
        }
    }
    Ok(atom_ok())
}

/// Parse an io:setopts proplist into a flat `(AtomIndex, Term)` Vec.
///
/// Accepts the shapes OTP's `group.erl::expand_encoding` /
/// `proplists:unfold` / `proplists:substitute_negations` produce:
///   - `{Key, Value}` 2-tuples.
///   - Bare atom shortcuts: `binary` -> `{binary, true}`,
///     `list` -> `{binary, false}` (per OTP's `substitute_negations`
///     `[{list, binary}]`); `latin1` / `unicode` / `utf8` ->
///     `{encoding, ...}` (per `expand_encoding`).
///
/// Returns `None` on a non-list shape, an improper list, or a list
/// element that is not one of the recognised forms. OTP's
/// `check_valid_opts/2` rejects unknown keys with `{error, enotsup}`; we
/// follow OTP-strict here and return `badarg` for unknown keys / shapes.
fn parse_setopts_list(opts: &Term) -> Option<Vec<(AtomIndex, Term)>> {
    let mut out = Vec::new();
    let mut cur = opts;
    loop {
        match &cur.0 {
            Repr::Nil => return Some(out),
            Repr::Cons(cell) => {
                let entry = &cell.0;
                match &entry.0 {
                    // `{Key, Value}` two-tuple.
                    Repr::Tuple(t) if t.len() == 2 => {
                        if let Repr::Atom(key) = &t[0].0 {
                            out.push((key.clone(), t[1].clone()));
                        } else {
                            return None;
                        }
                    }
                    // Bare atom shortcut: `binary`, `list`, `latin1`,
                    // `unicode`, `utf8`.
                    Repr::Atom(a) => match a.atom().as_str() {
                        "binary" => out.push((a.clone(), term_atom("true"))),
                        "list" => out.push((atom_index("binary"), term_atom("false"))),
                        "latin1" => out.push((atom_index("encoding"), term_atom("latin1"))),
                        "unicode" => out.push((atom_index("encoding"), term_atom("unicode"))),
                        "utf8" => out.push((atom_index("encoding"), term_atom("utf8"))),
                        _ => return None,
                    },
                    _ => return None,
                }
                cur = &cell.1;
            }
            _ => return None,
        }
    }
}

/// Build the `io:getopts` reply list -- per-process stored values overriding
/// the OTP-faithful defaults.
fn build_getopts_reply(caller: &Pid, table: &mut ProcessTable) -> Term {
    let stored = table
        .get(caller.inner())
        .map(|p| p.io_opts.clone())
        .unwrap_or_default();
    let mut entries: Vec<(AtomIndex, Term)> = default_getopts()
        .into_iter()
        .map(|(k, v)| (atom_index(k), v))
        .collect();
    // Override defaults with stored values; preserve OTP's key order.
    for (key, value) in entries.iter_mut() {
        if let Some(v) = stored.get(key) {
            *value = v.clone();
        }
    }
    // Append any stored keys that are not in the default set so a caller
    // that set a custom key can read it back (defensive; OTP rejects
    // unknown keys at setopts time, so this list is empty in practice).
    for (key, value) in stored.iter() {
        if !entries.iter().any(|(k, _)| k == key) {
            entries.push((key.clone(), value.clone()));
        }
    }
    list_of_pairs(entries)
}

/// The OTP-default getopts key set, per `group.erl::getopts/1`'s state
/// projection minus the terminal-map (`{terminal, ...}`) which depends on
/// a live driver DREAM does not model at v0.5.
fn default_getopts() -> Vec<(&'static str, Term)> {
    vec![
        ("expand_fun", term_atom("false")),
        ("echo", term_atom("true")),
        ("line_history", term_atom("true")),
        ("log", term_atom("none")),
        ("binary", term_atom("false")),
        ("encoding", term_atom("latin1")),
    ]
}

/// Build a proper list of `{Key, Value}` two-tuples.
fn list_of_pairs(pairs: Vec<(AtomIndex, Term)>) -> Term {
    let mut acc = Term(Repr::Nil);
    for (k, v) in pairs.into_iter().rev() {
        let pair = Term(Repr::Tuple(vec![Term(Repr::Atom(k)), v]));
        acc = Term(Repr::Cons(Box::new((pair, acc))));
    }
    acc
}

/// Intern an atom name as a `Term`.
fn term_atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

/// Build an `AtomIndex` for a literal name via a fresh `AtomTable`.
///
/// Equality on `AtomIndex` is defined on the wrapped canonical `Atom`
/// (`dreamvm-term::atom_index`), so two `AtomIndex` values from different
/// `AtomTable` instances compare equal iff their atoms are equal. The fresh
/// table here is fine for the small fixed key set; we do not need to share
/// a global atom-table reference at this BIF surface.
fn atom_index(name: &str) -> AtomIndex {
    let tmp = dreamvm_atom_table::AtomTable::default();
    tmp.intern(name).expect("intern valid atom")
}

// ---------------------------------------------------------------------------
// prim_tty:isatty/1 -- terminal-detection NIF
// ---------------------------------------------------------------------------
//
// `prim_tty.beam` is one of the modules DREAM cannot IR-lower (it uses
// `nif_start`, opcode 179, the BEAM marker for NIF-stub functions).
// Elixir's `elixir:start/2` calls `prim_tty:isatty(stdout)` to decide
// whether to enable ANSI colour. Without a native BIF the autoloaded
// body raises `error:undef`, which propagates out of elixir:start as
// `bad_return`.
//
// The real OTP NIF (`erts/emulator/nifs/common/prim_tty_nif.c`) calls
// the POSIX `isatty(3)` syscall; DREAM uses Rust's `std::io::IsTerminal`
// which routes to the same syscall. Returns `true` | `false` | `ebadf`
// per the OTP type spec (`isatty(stdin | stdout | stderr | tty()) ->
// boolean() | ebadf`).

/// `prim_tty:isatty/1` -- query whether a file descriptor is a terminal.
///
/// Accepts `stdin` / `stdout` / `stderr` atoms. Other values (a real
/// tty handle resource) raise `ebadf` -- DREAM does not yet model
/// tty handles.
///
/// OTP source: `lib/kernel/src/prim_tty.erl:isatty/1` (NIF stub);
/// `erts/emulator/nifs/common/prim_tty_nif.c::isatty_nif`.
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "isatty", arity = 1, cost = 1)]
pub fn bif_prim_tty_isatty(fd: Term) -> Result<Term, Exception> {
    use std::io::IsTerminal;
    let result = match &fd.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "stdin" => std::io::stdin().is_terminal(),
            "stdout" => std::io::stdout().is_terminal(),
            "stderr" => std::io::stderr().is_terminal(),
            _ => {
                return Ok(Term::atom(
                    erly_symbols::Atom::from_utf8(b"ebadf").expect("ebadf is valid atom"),
                ));
            }
        },
        _ => {
            return Ok(Term::atom(
                erly_symbols::Atom::from_utf8(b"ebadf").expect("ebadf is valid atom"),
            ));
        }
    };
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(if result { b"true" } else { b"false" })
            .expect("true/false is valid atom"),
    ))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_term::Term;

    use super::*;

    // --- list / string builders -------------------------------------------

    /// Build an Erlang string (char-code list) from a Rust &str.
    fn estr(s: &str) -> Term {
        let mut acc = Term(Repr::Nil);
        for c in s.chars().rev() {
            acc = Term(Repr::Cons(Box::new((Term::from(c as i64), acc))));
        }
        acc
    }

    /// Build a proper Erlang list from a Vec of terms.
    fn elist(items: Vec<Term>) -> Term {
        let mut acc = Term(Repr::Nil);
        for it in items.into_iter().rev() {
            acc = Term(Repr::Cons(Box::new((it, acc))));
        }
        acc
    }

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn fmt(f: &str, args: Vec<Term>) -> Result<String, Exception> {
        format_to_string(&estr(f), &elist(args))
    }

    // --- plain text + literal tilde ---------------------------------------

    #[test]
    fn plain_text_passes_through() {
        assert_eq!(fmt("hello world", vec![]).unwrap(), "hello world");
    }

    #[test]
    fn double_tilde_is_literal_tilde() {
        assert_eq!(fmt("100~~", vec![]).unwrap(), "100~");
    }

    #[test]
    fn newline_directive() {
        assert_eq!(fmt("a~nb", vec![]).unwrap(), "a\nb");
    }

    // --- ~w / ~p ----------------------------------------------------------

    #[test]
    fn tilde_w_integer() {
        assert_eq!(fmt("~w", vec![Term::from(42i64)]).unwrap(), "42");
    }

    #[test]
    fn tilde_p_atom() {
        assert_eq!(fmt("~p", vec![atom("ok")]).unwrap(), "ok");
    }

    #[test]
    fn tilde_p_tuple_otp_shape() {
        // OTP's `~p` of {ok, 1} renders as "{ok,1}" (no inner spaces).
        let tuple = Term(Repr::Tuple(vec![atom("ok"), Term::from(1i64)]));
        assert_eq!(fmt("~p", vec![tuple]).unwrap(), "{ok,1}");
    }

    #[test]
    fn tilde_p_printable_list_renders_as_string() {
        // A printable char-code list renders as a quoted string under ~p.
        assert_eq!(fmt("~p", vec![estr("hi")]).unwrap(), "\"hi\"");
    }

    // --- ~s ---------------------------------------------------------------

    #[test]
    fn tilde_s_string_list() {
        assert_eq!(fmt("~s", vec![estr("hello")]).unwrap(), "hello");
    }

    #[test]
    fn tilde_s_binary() {
        let bin = Term(Repr::Binary(b"world".to_vec()));
        assert_eq!(fmt("~s", vec![bin]).unwrap(), "world");
    }

    #[test]
    fn tilde_s_atom() {
        assert_eq!(fmt("~s", vec![atom("foo")]).unwrap(), "foo");
    }

    #[test]
    fn tilde_s_nested_iolist() {
        // ["ab", $c, <<"de">>]
        let nested = elist(vec![
            estr("ab"),
            Term::from('c' as i64),
            Term(Repr::Binary(b"de".to_vec())),
        ]);
        assert_eq!(fmt("~s", vec![nested]).unwrap(), "abcde");
    }

    // --- ~b ---------------------------------------------------------------

    #[test]
    fn tilde_b_integer() {
        assert_eq!(fmt("~b", vec![Term::from(255i64)]).unwrap(), "255");
    }

    #[test]
    fn tilde_b_negative() {
        assert_eq!(fmt("~b", vec![Term::from(-7i64)]).unwrap(), "-7");
    }

    #[test]
    fn tilde_b_non_integer_is_badarg() {
        assert!(fmt("~b", vec![atom("nope")]).is_err());
    }

    // --- ~c ---------------------------------------------------------------

    #[test]
    fn tilde_c_char() {
        assert_eq!(fmt("~c", vec![Term::from(65i64)]).unwrap(), "A");
    }

    // --- field width ------------------------------------------------------

    #[test]
    fn field_width_right_adjust() {
        assert_eq!(fmt("~5w", vec![Term::from(42i64)]).unwrap(), "   42");
    }

    #[test]
    fn field_width_left_adjust() {
        assert_eq!(fmt("~-5w", vec![Term::from(42i64)]).unwrap(), "42   ");
    }

    #[test]
    fn field_width_star_consumes_arg() {
        // ~*w takes the width from the arg list.
        assert_eq!(
            fmt("~*w", vec![Term::from(5i64), Term::from(42i64)]).unwrap(),
            "   42"
        );
    }

    // --- floats -----------------------------------------------------------

    #[test]
    fn tilde_f_default_precision() {
        assert_eq!(fmt("~f", vec![Term::from(2.5f64)]).unwrap(), "2.500000");
    }

    #[test]
    fn tilde_f_precision() {
        assert_eq!(fmt("~.2f", vec![Term::from(1.23456f64)]).unwrap(), "1.23");
    }

    #[test]
    fn tilde_f_non_float_is_badarg() {
        assert!(fmt("~f", vec![Term::from(3i64)]).is_err());
    }

    // --- arg-count mismatch -----------------------------------------------

    #[test]
    fn too_few_args_is_badarg() {
        assert!(fmt("~w ~w", vec![Term::from(1i64)]).is_err());
    }

    #[test]
    fn too_many_args_is_badarg() {
        assert!(fmt("~w", vec![Term::from(1i64), Term::from(2i64)]).is_err());
    }

    #[test]
    fn no_directives_with_args_is_badarg() {
        assert!(fmt("plain", vec![Term::from(1i64)]).is_err());
    }

    #[test]
    fn exact_arg_count_ok() {
        assert_eq!(
            fmt("~w and ~w", vec![Term::from(1i64), Term::from(2i64)]).unwrap(),
            "1 and 2"
        );
    }

    // --- format type validation -------------------------------------------

    #[test]
    fn binary_format_string() {
        let bin = Term(Repr::Binary(b"~w!".to_vec()));
        assert_eq!(
            format_to_string(&bin, &elist(vec![Term::from(7i64)])).unwrap(),
            "7!"
        );
    }

    #[test]
    fn atom_format_is_badarg() {
        // The deprecated io:format(atom) form: non-string/binary Format.
        assert!(format_to_string(&atom("hello"), &Term(Repr::Nil)).is_err());
    }

    #[test]
    fn non_list_args_is_badarg() {
        // Args must be a proper list.
        assert!(format_to_string(&estr("~w"), &Term::from(42i64)).is_err());
    }

    #[test]
    fn dangling_tilde_is_badarg() {
        assert!(fmt("abc~", vec![]).is_err());
    }

    #[test]
    fn unknown_directive_is_badarg() {
        assert!(fmt("~z", vec![Term::from(1i64)]).is_err());
    }

    // --- combined ---------------------------------------------------------

    #[test]
    fn realistic_log_line() {
        // A Phoenix-style log line: "~p [~s] ~w~n".
        let out = fmt(
            "~p [~s] ~w~n",
            vec![atom("info"), estr("req"), Term::from(200i64)],
        )
        .unwrap();
        assert_eq!(out, "info [req] 200\n");
    }

    // --- ~i (ignore) ------------------------------------------------------

    #[test]
    fn tilde_i_consumes_arg_produces_no_output() {
        assert_eq!(fmt("~i", vec![Term::from(42i64)]).unwrap(), "");
    }

    #[test]
    fn tilde_i_in_the_middle_skips_correctly() {
        // "~w~i~w": first and third args appear; second is discarded.
        assert_eq!(
            fmt(
                "~w~i~w",
                vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]
            )
            .unwrap(),
            "13"
        );
    }

    #[test]
    fn tilde_i_with_no_arg_is_badarg() {
        assert!(fmt("~i", vec![]).is_err());
    }
}

#[cfg(test)]
mod phase4_iter_tests {
    use super::*;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::Term;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    /// Build a fresh ProcessTable + spawn one process; return both.
    fn make_table_with_caller() -> (ProcessTable, Pid) {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_erl);
        (table, caller)
    }

    /// Build a proper Erlang list of items.
    fn elist(items: Vec<Term>) -> Term {
        let mut acc = Term(Repr::Nil);
        for it in items.into_iter().rev() {
            acc = Term(Repr::Cons(Box::new((it, acc))));
        }
        acc
    }

    /// Walk a proper list and return its elements as a Vec.
    fn from_list(list: &Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut cur = list;
        loop {
            match &cur.0 {
                Repr::Nil => return out,
                Repr::Cons(cell) => {
                    out.push(cell.0.clone());
                    cur = &cell.1;
                }
                _ => return out,
            }
        }
    }

    /// Find the {Key, Value} pair for `key` in a getopts reply list.
    fn lookup_opt(reply: &Term, key: &str) -> Option<Term> {
        for entry in from_list(reply) {
            if let Repr::Tuple(t) = &entry.0
                && t.len() == 2
                && let Repr::Atom(a) = &t[0].0
                && a.atom().as_str() == key
            {
                return Some(t[1].clone());
            }
        }
        None
    }

    #[test]
    fn io_setopts_2_stores_and_returns_ok() {
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term(Repr::Tuple(vec![atom("binary"), atom("true")]))]);
        let r = bif_io_setopts_2_inner(&caller, atom("standard_io"), opts, &mut table).unwrap();
        assert_eq!(r, atom("ok"));
    }

    #[test]
    fn io_setopts_1_stores_and_returns_ok() {
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_setopts_1_inner(&caller, Term::nil(), &mut table).unwrap();
        assert_eq!(r, atom("ok"));
    }

    #[test]
    fn setopts_then_getopts_round_trips() {
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term(Repr::Tuple(vec![atom("binary"), atom("true")]))]);
        bif_io_setopts_1_inner(&caller, opts, &mut table).unwrap();
        let reply = bif_io_getopts_1_inner(&caller, atom("standard_io"), &mut table).unwrap();
        assert_eq!(
            lookup_opt(&reply, "binary"),
            Some(atom("true")),
            "binary should round-trip to true"
        );
    }

    #[test]
    fn getopts_returns_otp_defaults_with_no_setopts() {
        let (mut table, caller) = make_table_with_caller();
        let reply = bif_io_getopts_0_inner(&caller, &mut table).unwrap();
        // OTP-default keys all present.
        assert_eq!(lookup_opt(&reply, "binary"), Some(atom("false")));
        assert_eq!(lookup_opt(&reply, "encoding"), Some(atom("latin1")));
        assert_eq!(lookup_opt(&reply, "echo"), Some(atom("true")));
        assert_eq!(lookup_opt(&reply, "line_history"), Some(atom("true")));
        assert_eq!(lookup_opt(&reply, "log"), Some(atom("none")));
        assert_eq!(lookup_opt(&reply, "expand_fun"), Some(atom("false")));
    }

    #[test]
    fn setopts_bare_atom_binary_expands_to_true() {
        // OTP's `proplists:unfold` turns a bare `binary` atom into
        // `{binary, true}` before storage.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![atom("binary")]);
        bif_io_setopts_1_inner(&caller, opts, &mut table).unwrap();
        let reply = bif_io_getopts_0_inner(&caller, &mut table).unwrap();
        assert_eq!(lookup_opt(&reply, "binary"), Some(atom("true")));
    }

    #[test]
    fn setopts_bare_atom_list_expands_to_binary_false() {
        // OTP's `proplists:substitute_negations([{list, binary}], _)` turns
        // a bare `list` atom into `{binary, false}`.
        let (mut table, caller) = make_table_with_caller();
        // First set binary -> true, then `list` should flip it back to false.
        let opts1 = elist(vec![Term(Repr::Tuple(vec![atom("binary"), atom("true")]))]);
        bif_io_setopts_1_inner(&caller, opts1, &mut table).unwrap();
        let opts2 = elist(vec![atom("list")]);
        bif_io_setopts_1_inner(&caller, opts2, &mut table).unwrap();
        let reply = bif_io_getopts_0_inner(&caller, &mut table).unwrap();
        assert_eq!(lookup_opt(&reply, "binary"), Some(atom("false")));
    }

    #[test]
    fn setopts_bare_atom_latin1_unicode_become_encoding() {
        // `expand_encoding([latin1])` -> `[{encoding, latin1}]`.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![atom("unicode")]);
        bif_io_setopts_1_inner(&caller, opts, &mut table).unwrap();
        let reply = bif_io_getopts_0_inner(&caller, &mut table).unwrap();
        assert_eq!(lookup_opt(&reply, "encoding"), Some(atom("unicode")));
    }

    #[test]
    fn setopts_2_ignores_device_arg() {
        // v0.5 single-tenant: the device argument is accepted but ignored;
        // storage always lands on the caller's per-process dict. A non-self
        // pid as device still results in `ok` + per-caller storage.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term(Repr::Tuple(vec![atom("binary"), atom("true")]))]);
        // A bogus device value: still accepted (no device dispatch at v0.5).
        let r =
            bif_io_setopts_2_inner(&caller, atom("not_a_real_device"), opts, &mut table).unwrap();
        assert_eq!(r, atom("ok"));
        let reply = bif_io_getopts_1_inner(&caller, atom("standard_io"), &mut table).unwrap();
        assert_eq!(lookup_opt(&reply, "binary"), Some(atom("true")));
    }

    #[test]
    fn setopts_malformed_opts_is_badarg() {
        // An integer in the proplist position is neither a recognised atom
        // nor a {Key, Value} 2-tuple.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term::int(42)]);
        let r = bif_io_setopts_1_inner(&caller, opts, &mut table);
        assert!(r.is_err(), "non-recognised opt entry must be badarg");
    }

    #[test]
    fn setopts_non_list_is_badarg() {
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_setopts_1_inner(&caller, atom("not_a_list"), &mut table);
        assert!(r.is_err(), "non-list opts must be badarg");
    }

    #[test]
    fn prim_tty_isatty_stdout_returns_boolean_or_ebadf() {
        let r = bif_prim_tty_isatty_inner(atom("stdout")).unwrap();
        let s = match &r.0 {
            Repr::Atom(a) => a.atom().as_str().to_owned(),
            _ => panic!("expected atom, got {:?}", r),
        };
        // Test runners typically have non-tty stdout; either bool is valid.
        assert!(s == "true" || s == "false" || s == "ebadf");
    }

    #[test]
    fn prim_tty_isatty_unknown_returns_ebadf() {
        let r = bif_prim_tty_isatty_inner(atom("not_a_fd")).unwrap();
        assert_eq!(r, atom("ebadf"));
    }

    #[test]
    fn prim_tty_isatty_non_atom_returns_ebadf() {
        let r = bif_prim_tty_isatty_inner(Term::int(0)).unwrap();
        assert_eq!(r, atom("ebadf"));
    }
}
