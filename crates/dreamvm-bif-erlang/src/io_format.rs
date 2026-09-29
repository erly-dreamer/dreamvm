//! Native support for OTP's `io` formatting and io_server protocol.
//!
//! Formatting is delegated to `erly-io-lib`. This module validates BEAM terms,
//! maps formatting errors to OTP exceptions, applies the device encoding, and
//! routes the result:
//!
//! - default output follows the caller's group leader;
//! - pid and registered io_servers receive the normal function-form
//!   `io_request`, with the caller parked until `io_reply` arrives;
//! - DREAM's host stdout/stderr sinks write directly, avoiding a request loop
//!   inside the no-TTY server;
//! - raw `prim_file` handles write through the file substrate.
//!
//! The same request/reply machinery backs input, options, and remote group
//! leaders. Format strings must be lists or binaries, and missing arguments or
//! malformed terms raise `badarg` as they do on OTP.
//!
//! Behavior is checked against `lib/stdlib/src/io.erl`,
//! `io_lib_format.erl`, and `io_lib_pretty.erl` from the pinned OTP release.

use std::io::Write as _;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, NativeCall};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_etf::dream_to_etf_for_format;
use dreamvm_term::{AtomIndex, Pid, Ref as DreamRef, ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_io_lib::{PrintableRange, format_with_printable_range};
use erly_symbols::NodeName;

#[cfg(not(feature = "term-heap-kernel-migration"))]
type IoReplyFuture =
    Pin<Box<dyn std::future::Future<Output = Result<Term, Exception>> + Send + 'static>>;
#[cfg(feature = "term-heap-kernel-migration")]
type IoReplyFuture = dreamvm_error::TrapFuture;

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
/// `standard_error` routes to stderr. `IoServer` carries the GL pid and
/// triggers a best-effort `{io_request, ...}` send. `PrimFileFd` carries the
/// `{file_descriptor, prim_file, <Resource>}` tuple and writes directly to the
/// underlying file via `prim_file:write/2`. Everything else (`standard_io`,
/// `user`, pids, atoms) routes to stdout via the fast path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Device {
    Stdout,
    Stderr,
    /// A custom group-leader process. Formatted output is delivered as an
    /// `{io_request, From, ReplyAs, {put_chars, unicode, Chars}}` message.
    /// For local GLs: ReplyAs is a fresh ref; the BIF traps on
    /// `{io_reply, ReplyAs, _}`. For remote GLs: fire-and-forget (no trap).
    IoServer(Pid),
    /// A `{file_descriptor, prim_file, <Resource>}` fd tuple opened via
    /// `prim_file:open/2`. Formatted output is written directly to the
    /// underlying `std::fs::File` via `dreamvm_bif_file::write_prim_file_fd`,
    /// bypassing the I/O server protocol.
    ///
    /// OTP context: `file:open/2` without the `raw` flag is supposed to start
    /// a `file_io_server` process and return its pid as the IoDevice; DREAM
    /// bypasses this and returns a prim_file tuple instead. Until the full
    /// `file_io_server` is wired (Chain A), `io:format` to a prim_file fd
    /// must write through the handle directly.
    PrimFileFd(Term),
}

/// Classify an `io:format/3` device argument (no process context).
///
/// Distinguishes:
/// - `standard_error` -> `Device::Stderr`
/// - `{file_descriptor, prim_file, _}` -> `Device::PrimFileFd`
/// - Everything else -> `Device::Stdout`
///
/// Use [`classify_device_3`] for the arity-3 form (which also handles the
/// `standard_io`/`user` -> GL alias) and `resolve_gl_device` for arity-1/2.
fn classify_device(device: &Term) -> Device {
    if let ReprView::Atom(a) = device.view() {
        match a.atom().as_str() {
            "standard_error" => return Device::Stderr,
            // DREAM-private sentinels: the no-TTY `dreamvm_user_io` server
            // uses these as its host sink so its own `io:put_chars` writes the
            // already-down-coded bytes straight to fd 1 / fd 2 without
            // re-entering the `standard_io` -> group_leader resolution (which
            // would route the server's write back through the io_protocol and
            // dead-lock). They never appear in user code.
            "dreamvm_host_stdout" => return Device::Stdout,
            "dreamvm_host_stderr" => return Device::Stderr,
            _ => {}
        }
    }
    // Detect {file_descriptor, prim_file, _}: the tuple shape returned by
    // DREAM's prim_file:open/2 BIF. Route writes directly to the underlying
    // file handle rather than stdout (which was the silent mis-routing bug).
    //
    // OTP: file:open/2 without `raw` returns a file_io_server pid; DREAM
    // returns a prim_file fd tuple instead. io:format routing must recognise
    // the tuple and delegate to prim_file:write/2 semantics.
    //
    // OTP source: erts/preloaded/src/prim_file.erl -- the fd record shape is
    // {file_descriptor, Module, Data} where Module == prim_file.
    if let ReprView::Tuple(elems) = device.view()
        && elems.len() == 3
        && let ReprView::Atom(tag) = elems[0].view()
        && tag.atom().as_str() == "file_descriptor"
        && let ReprView::Atom(module) = elems[1].view()
        && module.atom().as_str() == "prim_file"
    {
        return Device::PrimFileFd(device.clone());
    }
    Device::Stdout
}

fn local_pid_key(pid: &Pid, table: &dreamvm_process::ResidentOps<'_>) -> Option<Pid> {
    pid.local_parts(table.identity_domain())?;
    Some(pid.clone())
}

/// Resolve the output device for `io:format/1,2` (and the `standard_io`
/// alias in `io:format/3`).
///
/// OTP: `default_output() -> group_leader()` (`lib/stdlib/src/io.erl`).
/// If the caller has a non-self group leader, route to it; otherwise
/// fast-path to stdout.
fn resolve_gl_device(caller: &Pid, table: &dreamvm_process::ResidentOps<'_>) -> Device {
    let Some(caller_key) = local_pid_key(caller, table) else {
        return Device::Stdout;
    };
    let gl = table.group_leader(&caller_key);
    match gl {
        // No explicit GL => self is the GL => fast-path stdout.
        None => Device::Stdout,
        // GL == self => fast-path stdout.
        Some(ref gl_pid) if gl_pid == caller => Device::Stdout,
        // Explicit GL is a different process => route to it.
        Some(gl_pid) => Device::IoServer(gl_pid),
    }
}

/// Resolve the caller's group leader as an io_request *forwarding target* for
/// the `standard_io` / default-device `setopts`/`getopts` paths.
///
/// OTP's `io:setopts/1` and `io:setopts(standard_io, Opts)` both resolve the
/// device to `group_leader()` and send the `{io_request, _, _, {setopts, Opts}}`
/// to that io_server (`lib/stdlib/src/io.erl::request/3` ->
/// `standard_io -> group_leader()`). DREAM's per-process opt store is a shim
/// for the no-io_server case where the group leader is the process itself.
/// io_server). When the caller has a *distinct, live, local* group leader -- the
/// interactive `group.erl` io_server, or any user-installed io_server -- the
/// request must reach it: that is where `expand_fun`, `echo`, `encoding`, ...
/// actually live for an interactive shell.
///
/// Returns `Some(gl_pid_term)` only when the group leader is a separate live
/// local process; `None` when the GL is self, absent, dead, or remote (the
/// per-process store fast-path then applies, preserving the no-TTY
/// `getopts`-after-`setopts` round-trip).
fn gl_io_server_target(caller: &Pid, table: &dreamvm_process::ResidentOps<'_>) -> Option<Term> {
    let caller_key = local_pid_key(caller, table)?;
    let gl = table.group_leader(&caller_key)?;
    // GL == self => no real io_server; use the per-process store.
    if &gl == caller {
        return None;
    }
    // Only forward to a live local process. A remote / dead GL falls back to
    // the per-process store (matching the dead-io_server handling elsewhere).
    let gl_key = local_pid_key(&gl, table)?;
    if !table.is_local_node(&gl_key.node_atom()) {
        return None;
    }
    // Node-global liveness: a group leader owned by a sibling scheduler is
    // live and reachable, and treating it as dead silently demoted a real
    // io_server to the per-process option shim.
    if !table.is_alive_observed(&gl) {
        return None;
    }
    Some(Term::pid(gl))
}

/// Resolve the device for `io:format/3`.
///
/// `standard_io` is OTP's alias for `group_leader()` (per
/// `lib/stdlib/src/io.erl::request/3`). `user` is a registered process
/// name resolved via `whereis(user)` -- it is *not* an alias for the
/// group leader. Letting `user` fall through to the registered-name
/// lookup path gives correct OTP-compatible behaviour once the
/// `user_drv` skeleton registers `user`.
fn classify_device_3(
    device: &Term,
    caller: &Pid,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Device {
    if let ReprView::Atom(a) = device.view()
        && a.atom().as_str() == "standard_io"
    {
        return resolve_gl_device(caller, table);
    }
    classify_device(device)
}

/// Resolve an atom device that names a live *local* io_server to its pid,
/// mirroring OTP `io.erl::request/2` (`request(Name) -> request(whereis(Name))`).
///
/// This is the atom-device leg of `io:format/3` / `io:fwrite/3` for a REGISTERED
/// io_server name (e.g. common_test's `ct_default_gl`, which relays the
/// io_request to its parent group leader). Only the atoms that are not really
/// registered-name references are excluded:
///   - `standard_io` -> the group-leader alias (`resolve_gl_device`),
///   - `dreamvm_host_stdout` / `dreamvm_host_stderr` -> the io_server's own
///     already-encoded host sink (must NOT re-enter the io_protocol).
///
/// `standard_error` is NOT excluded. It is an ordinary registered name in OTP,
/// and `io:put_chars/2` already resolves it that way here; keeping `io:format/3`
/// on a direct fd-2 write meant the two disagreed, and any process that had
/// registered a different device under the name -- ExUnit's `capture_io(:stderr,
/// ...)` installing a `StringIO`, most visibly -- never saw the bytes. When the
/// name is unregistered, or the caller IS the `standard_error` server, the
/// fall-through below restores exactly the old host-stderr write.
///
/// Returns `None` (so the caller keeps the raw classification) when the name is
/// unregistered, dead, remote, or the caller itself -- OTP's
/// `execute_request(Pid, ...) when Pid =:= self()` refuses an io_request-to-self.
///
/// OTP source: `lib/stdlib/src/io.erl` `request(Name, Request) when is_atom(Name)`.
fn registered_format_io_server(
    device: &Term,
    caller: &Pid,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Option<Pid> {
    local_pid_key(caller, table)?;
    let ReprView::Atom(a) = device.view() else {
        return None;
    };
    match a.atom().as_str() {
        "standard_io" | "dreamvm_host_stdout" | "dreamvm_host_stderr" => None,
        // Node-global liveness, and no residency requirement: see
        // `resolve_put_chars_device` for why binding this to the caller's own
        // scheduler silently re-routed writes away from a registered device.
        _ => match table.whereis_name(a) {
            Some(dreamvm_process::RegName::Pid(p))
                if table.is_alive_observed(&p) && p != *caller =>
            {
                Some(table.resident_pid(&p).unwrap_or(p))
            }
            _ => None,
        },
    }
}

/// Resolve a `io:put_chars/2` device argument, mirroring OTP's `io:request/3`
/// (`lib/stdlib/src/io.erl`): `standard_io` aliases `group_leader()` and any
/// other atom name is resolved via `whereis/1`, forwarding the write to that
/// registered io_server. Routing through the io_server matters because the
/// server applies the device's encoding -- on a `latin1` device (the
/// `-noshell` default for both `standard_io` and `standard_error`) it
/// down-codes a unicode payload to single bytes / `\x{HEX}` escapes. The raw
/// host-stdout/stderr fast path in [`put_chars_to`] bypasses that down-coding,
/// so `standard_io` / `standard_error` MUST resolve to their io_server pids.
///
/// Returns the `Device::IoServer` variant when the device names a live local
/// io_server; otherwise falls back to [`classify_device`] (a `{file_descriptor,
/// prim_file, _}` fd tuple, or a non-registered device that has no server to
/// down-code through).
fn resolve_put_chars_device(
    device: &Term,
    caller: &Pid,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Device {
    let caller_key = local_pid_key(caller, table);
    if let ReprView::Atom(a) = device.view() {
        // `standard_io` is OTP's alias for `group_leader()`.
        if a.atom().as_str() == "standard_io" {
            return resolve_gl_device(caller, table);
        }
        // Any other atom is a registered-name reference (`standard_error`,
        // `user`, a custom io_server). Resolve via whereis and forward to a
        // live local process so it applies its device encoding. A remote /
        // dead / unregistered name falls through to the raw classification.
        //
        // Liveness is the node-global answer and the target need not be
        // RESIDENT in the caller's own table. Requiring residency made the
        // routing depend on which scheduler happened to own the io_server:
        // when it lost that race the call fell through to `classify_device`,
        // which maps `standard_error` to a direct host-fd-2 write -- so a
        // capture that had registered a `StringIO` under that name saw
        // nothing and the bytes appeared on the real terminal instead. That
        // is ExUnit's `capture_io(:stderr, ...)` returning `""` under
        // concurrent tests, and it is why Phoenix's deprecation-warning
        // assertions failed while the warnings themselves scrolled past.
        // Forwarding needs only a pid to send to, which the registry already
        // gives us -- the `ReprView::Pid(_)` device arm below takes any pid
        // without a residency check for the same reason.
        if let Some(dreamvm_process::RegName::Pid(p)) = table.whereis_name(a)
            && table.is_alive_observed(&p)
            // OTP's `execute_request(Pid, ...) when Pid =:= self()` refuses to
            // send an io_request to self (`{ErrorTag, calling_self}`). An
            // io_server resolving its OWN registered name must not message
            // itself; fall through to the raw host write of its already-encoded
            // bytes instead.
            && caller_key
                .as_ref()
                .is_some_and(|caller| p != *caller)
        {
            // Prefer the resident wrapper when this table owns the target, so
            // a same-scheduler call keeps the exact identity it had before.
            return Device::IoServer(table.resident_pid(&p).unwrap_or(p));
        }
    }
    classify_device(device)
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
    match format.view() {
        ReprView::Binary(bytes) => match std::str::from_utf8(bytes) {
            Ok(s) => Some(s.to_owned()),
            // Non-UTF-8 binary: latin-1 byte-per-char fallback. Matches the
            // pre-erly-io-lib behaviour of the in-tree subset.
            Err(_) => Some(bytes.iter().map(|b| *b as char).collect()),
        },
        ReprView::Nil => Some(String::new()),
        ReprView::Cons(_, _) => {
            let mut out = String::new();
            let mut cur = format;
            loop {
                match cur.view() {
                    ReprView::Nil => return Some(out),
                    ReprView::Cons(cell_h, cell_t) => {
                        match cell_h.view() {
                            ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                                let c = char::from_u32(n as u32)?;
                                out.push(c);
                            }
                            _ => return None,
                        }
                        cur = cell_t;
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
/// Returns `None` for an improper list. `Nil` yields the empty vec.
///
/// Uses [`dream_to_etf_for_format`] instead of [`dream_to_etf`] so
/// that `Repr::Resource` terms (DREAM's model for sockets, listeners, and other
/// opaque handles) are converted to a synthetic `EtfTerm::Port` rather than
/// causing the conversion to fail.  The `~p` / `~w` directives must NOT raise
/// `badarg` for resource terms; OTP's io_lib `write1/4` handles ports (the OTP
/// analog of DREAM resources) and prints them as `#Port<0.N>`.
///
/// OTP source: `lib/stdlib/src/io_lib.erl::write1/4` `is_port` guard.
fn collect_etf_args(args: &Term) -> Option<Vec<EtfTerm>> {
    let mut out = Vec::new();
    let mut cur = args;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(cell_h, cell_t) => {
                out.push(dream_to_etf_for_format(cell_h));
                cur = cell_t;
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
    render_with_range(format, args, host_printable_range())
}

/// Render `format` + `args` under an explicit host [`PrintableRange`].
///
/// The node-wide range (`+pc`, [`host_printable_range`]) only changes the
/// `~tp`/`~tP` string-vs-list heuristic for codepoints above Latin-1; plain
/// `~p`/`~P` always format as Latin-1 regardless. erly-io-lib does that routing
/// internally, so DREAM just hands it the resolved range. Splitting this out
/// keeps the range an explicit input the differential tests can pin without
/// touching VM state.
fn render_with_range(
    format: &Term,
    args: &Term,
    range: PrintableRange,
) -> Result<String, Exception> {
    let fmt = format_string(format).ok_or_else(Exception::badarg_no_interner)?;
    let etf_args = collect_etf_args(args).ok_or_else(Exception::badarg_no_interner)?;
    format_with_printable_range(&fmt, &etf_args, range).map_err(|_| Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// I/O shell + BIF bodies
// ---------------------------------------------------------------------------

/// Format and write to the given device.
///
/// - Fast paths (`Stdout`, `Stderr`, `PrimFileFd`): DREAM short-circuits the
///   io_protocol and renders the format string LOCALLY via erly-io-lib, then
///   writes the rendered bytes directly. These devices are not io_server pids;
///   there is no process to forward an unevaluated request to.
///
/// - GL path (`IoServer`): an io_server process. The format string + args are
///   forwarded **UNEVALUATED** as the OTP function-form io_request
///   `{put_chars, unicode, io_lib, Func, [Format, Args]}` (see
///   [`format_to_io_pid`]); the io_server renders. For a **local** GL the BIF
///   traps for `{io_reply, Ref, ok}`; for a **remote** GL it is best-effort
///   fire-and-forget. `Func` is `format` for `io:format`, `fwrite` for
///   `io:fwrite`.
///
/// OTP source: `lib/stdlib/src/io.erl::request/3` (`is_pid` clause) ->
/// `io_request(Pid, {format,F,A}) -> bc_req(Pid, {put_chars,unicode,io_lib,
/// format,[F,A]}, false)` (io.erl:1752) -> `execute_request/3` sends
/// `{io_request, self(), MRef, Req}` and blocks on `{io_reply, MRef, Reply}`.
/// DREAM replaces the blocking `receive` with a `NativeOutcome::Trap` future polled
/// by `Scheduler::resume_completed_traps` using a noop waker.
/// The output encoding of a `standard_io` / `standard_error` device, read
/// from the caller's per-process `io_opts`. Mirrors OTP's io_server
/// `#state.encoding`: `latin1` is the `-noshell` default that
/// `io:getopts(standard_io)` reports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OutputEncoding {
    Latin1,
    Unicode,
}

// ---------------------------------------------------------------------------
// Boot-installed standard_io / standard_error default encoding
// ---------------------------------------------------------------------------
//
// OTP 29 decides the `-noshell` standard_io / standard_error default encoding
// from the host's `LC_CTYPE` codeset: `prim_tty:unicode/1` calls libc
// `setlocale(LC_CTYPE, "") + nl_langinfo(CODESET)` and defaults the device to
// `unicode` when the *installed* locale's codeset is UTF-8, else `latin1`.
// Crucially the gate is whether `setlocale` succeeds (the locale is actually
// installed), NOT merely whether the `LANG`/`LC_*` string contains "UTF-8": a
// named-but-uninstalled `en_US.UTF-8` falls back to the C codeset and stays
// `latin1`. Verified on OTP 29.0.5:
//   LC_ALL=C.UTF-8 (installed)         -> io:getopts(standard_io) -> unicode
//   LC_ALL=en_US.UTF-8 (uninstalled)   -> latin1
//   LC_ALL=C / POSIX / unset           -> latin1
// The decision is independent of `+fnl`/`+fnu` (the filename-encoding flag):
// `+fnl` under C.UTF-8 still yields `unicode` stdio; `+fnu` under C still
// yields `latin1` stdio.
//
// `dreamvm-bif-erlang` is `unsafe_code = "deny"` and opens `unsafe` only for
// its two audited FFI modules, so it cannot perform the libc query itself. The daemon resolves the host codeset once at boot (via a
// safe host probe -- `locale charmap`, which drives the same glibc
// setlocale/nl_langinfo path) and installs the resolved default here, mirroring
// how `dreamvm-bif-file::set_native_name_encoding` installs the `+fn*`-resolved
// filename encoding. When the daemon installs nothing (unit tests, an
// unresolved probe) the default stays `latin1` -- the conservative OTP value
// for the POSIX / no-locale case. The policy lives on the current VM's
// `VmSettings`; the underlying host file descriptors remain process-wide.

/// Install the boot-resolved standard_io / standard_error default encoding.
///
/// This compatibility setter serves standalone callers and direct BIF tests;
/// the live daemon seeds its target scheduler's VM settings explicitly.
/// `unicode` is installed only when the active, *installed* locale's codeset is
/// UTF-8, matching OTP's `prim_tty:unicode/1` gate.
pub fn set_stdio_default_encoding_unicode(unicode: bool) {
    use dreamvm_resources::vm_settings::StdioEncoding;
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_stdio_encoding(if unicode {
            StdioEncoding::Unicode
        } else {
            StdioEncoding::Latin1
        });
    });
}

// Node-wide printable-character range (`+pc latin1|unicode`), surfaced by
// `io:printable_range/0` and consulted by the `~tp`/`~tP` string-vs-list
// heuristic. OTP fixes this once at boot from the `+pc` emulator flag and
// defaults to `latin1` (`erts/emulator/beam/erl_init.c`). DREAM's BIFs are pure
// functions that resolve the current VM's `VmSettings`, shared by all
// schedulers in that VM.

/// Install the boot-resolved printable range (`+pc latin1|unicode`).
///
/// This compatibility setter serves standalone callers and direct BIF tests;
/// the live daemon seeds its target scheduler's VM settings explicitly.
/// `unicode` widens the `~tp`/`~tP` printable-list heuristic to the full Unicode
/// set; `latin1` keeps it Latin-1.
pub fn set_printable_range_unicode(unicode: bool) {
    use dreamvm_resources::vm_settings::PrintableRange as VmPrintableRange;
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_printable_range(if unicode {
            VmPrintableRange::Unicode
        } else {
            VmPrintableRange::Latin1
        });
    });
}

/// The current VM's printable range. `Latin1` until its boot path installs a
/// `+pc unicode` resolution.
fn host_printable_range() -> PrintableRange {
    match dreamvm_resources::vm_settings::with_current_or_fallback(|s| s.printable_range()) {
        dreamvm_resources::vm_settings::PrintableRange::Unicode => PrintableRange::Unicode,
        dreamvm_resources::vm_settings::PrintableRange::Latin1 => PrintableRange::Latin1,
    }
}

/// The current VM's standard_io / standard_error default encoding. `latin1`
/// until its boot path installs the locale-resolved value.
fn stdio_default_encoding() -> OutputEncoding {
    match dreamvm_resources::vm_settings::with_current_or_fallback(|s| s.stdio_encoding()) {
        dreamvm_resources::vm_settings::StdioEncoding::Unicode => OutputEncoding::Unicode,
        dreamvm_resources::vm_settings::StdioEncoding::Latin1 => OutputEncoding::Latin1,
    }
}

/// The default encoding atom (`latin1` | `unicode`) reported by
/// `io:getopts(standard_io)` when nothing has been set via `io:setopts`.
/// Tracks the boot-installed locale-resolved default.
fn stdio_default_encoding_atom() -> Term {
    match stdio_default_encoding() {
        OutputEncoding::Unicode => term_atom("unicode"),
        OutputEncoding::Latin1 => term_atom("latin1"),
    }
}

/// Read the caller's standard_io output encoding from its `io_opts`
/// (set via `io:setopts`). When the caller has set no explicit `encoding` opt,
/// falls back to the boot-installed locale-resolved default
/// ([`stdio_default_encoding`]) -- `unicode` under a valid installed UTF-8
/// locale, `latin1` otherwise -- matching OTP's standard_io default.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn caller_output_encoding(
    caller: &Pid,
    table: &dreamvm_process::ResidentOps<'_>,
) -> OutputEncoding {
    let Some(caller_key) = local_pid_key(caller, table) else {
        return stdio_default_encoding();
    };
    let enc = table.io_option(&caller_key, &atom_index("encoding"));
    match enc.as_ref().map(|t| t.view()) {
        Some(ReprView::Atom(a)) if matches!(a.atom().as_str(), "unicode" | "utf8") => {
            OutputEncoding::Unicode
        }
        Some(ReprView::Atom(a)) if a.atom().as_str() == "latin1" => OutputEncoding::Latin1,
        // No explicit per-process encoding opt: use the boot-resolved default.
        _ => stdio_default_encoding(),
    }
}

/// Encode a rendered codepoint string to device bytes per the device
/// encoding, mirroring OTP's io_server. On a `latin1` device, codepoints
/// 0-255 are written as single bytes and codepoints >255 are escaped as
/// `\x{HEX}` (uppercase hex, no padding) -- exactly what OTP's standard_io
/// emits for `~ts`/`~tp` output to a latin1 device. `unicode` writes UTF-8.
fn encode_for_device(s: &str, enc: OutputEncoding) -> Vec<u8> {
    match enc {
        OutputEncoding::Unicode => s.as_bytes().to_vec(),
        OutputEncoding::Latin1 => {
            let mut out = Vec::with_capacity(s.len());
            for c in s.chars() {
                let cp = c as u32;
                if cp <= 0xFF {
                    out.push(cp as u8);
                } else {
                    out.extend_from_slice(format!("\\x{{{cp:X}}}").as_bytes());
                }
            }
            out
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn format_and_write(
    device: Device,
    func: &str,
    format: &Term,
    args: &Term,
    original_args: &[&Term],
    enc: OutputEncoding,
    caller_pid_for_gl: Option<(&Pid, &mut dreamvm_process::ResidentOps<'_>)>,
) -> Result<NativeOutcome, Exception> {
    // The IoServer path forwards Format/Args UNEVALUATED -- it must NOT render
    // locally (rendering badargs on a deep-iolist Format and hides the function
    // form a custom io_server pattern-matches). Handle it before the local
    // render so a deep-iolist Format reaches the server intact. The io_server
    // applies its own device encoding, so `enc` is irrelevant here.
    if let Device::IoServer(gl_pid) = device {
        let Some((caller, table)) = caller_pid_for_gl else {
            // No table context -- should not occur in production (IoServer is
            // only produced by resolve_gl_device which requires a table).
            return Ok(NativeOutcome::Return(atom_ok()));
        };
        let gl_term = Term::pid(gl_pid);
        return format_to_io_pid(caller, &gl_term, func, format, args, original_args, table);
    }

    // Non-io_server devices: DREAM short-circuits the protocol and renders
    // locally, then encodes to the device's byte encoding (latin1 by default,
    // matching OTP's standard_io / standard_error).
    let s = format_to_string(format, args)?;
    match device {
        Device::Stdout => {
            let encoded = encode_for_device(&s, enc);
            let cooked = crate::prim_tty::cook_stdout_nl(&encoded);
            count_console_output(cooked.len());
            let _ = std::io::stdout().write_all(&cooked);
            Ok(NativeOutcome::Return(atom_ok()))
        }
        Device::Stderr => {
            let encoded = encode_for_device(&s, enc);
            let cooked = crate::prim_tty::cook_stdout_nl(&encoded);
            count_console_output(cooked.len());
            let _ = std::io::stderr().write_all(&cooked);
            Ok(NativeOutcome::Return(atom_ok()))
        }
        Device::PrimFileFd(fd_term) => {
            // Write directly to the underlying prim_file handle.
            // write_prim_file_fd returns Err(badarg) only if the fd_term is
            // not a valid prim_file fd (should not occur here since classify_device
            // only produces PrimFileFd for structurally-valid tuples, but
            // propagate badarg defensively). I/O errors are returned as
            // {error, Posix} terms -- we discard them and return ok, matching
            // OTP's io:format semantics: the function always returns ok and does
            // not propagate I/O errors via its return value.
            dreamvm_bif_file::write_prim_file_fd(&fd_term, &encode_for_device(&s, enc))?;
            Ok(NativeOutcome::Return(atom_ok()))
        }
        // Unreachable: IoServer handled above.
        Device::IoServer(_) => unreachable!("IoServer handled before local render"),
    }
}

/// A `Future` that resolves once the io_server has sent `{io_reply, Ref, Data}`
/// and returns the `Data` term directly as the BIF result.
///
/// Used by `io:get_line`, `io:get_chars`, and `io:getopts`, all of which
/// return the io_server's reply value verbatim (a charlist, binary, opts list,
/// `eof`, or `{error, Reason}`).
///
/// OTP source: `lib/stdlib/src/io.erl::execute_request/3` -- returns
/// `convert_binaries(Reply)` for input requests (MaybeConvert = true).
/// DREAM skips the `convert_binaries` step: the reply is returned as the
/// io_server produced it, which is correct for a unicode-capable server.
struct IoReplyPassthrough {
    slot: dreamvm_process::IoReplyCell,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl std::future::Future for IoReplyPassthrough {
    type Output = Result<Term, Exception>;

    fn poll(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut guard = match self.slot.lock() {
            Ok(g) => g,
            Err(_) => return std::task::Poll::Pending,
        };
        match guard.take() {
            Some(reply) => std::task::Poll::Ready(Ok(reply.into_term())),
            None => std::task::Poll::Pending,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::future::Future for IoReplyPassthrough {
    type Output = dreamvm_error::TrapCompletion;

    fn poll(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut guard = match self.slot.lock() {
            Ok(guard) => guard,
            Err(_) => return std::task::Poll::Pending,
        };
        match guard.take() {
            Some(reply) => {
                let (_positive_integer, reply) = reply.into_parts();
                std::task::Poll::Ready(crate::owned_trap_reply(reply))
            }
            None => std::task::Poll::Pending,
        }
    }
}

/// How the io_request trap future interprets the io_server's `{io_reply, Ref,
/// Reply}` body. OTP applies different result rules to each request family:
///
/// - `ORequest` (`io:format` / `io:fwrite`): OTP's `o_request/2` raises
///   `error:conv_reason(Reason)` on an `{error, Reason}` device reply and
///   returns `ok` otherwise.
/// - `Passthrough` (`io:getopts`): the reply body is returned verbatim.
/// - `Geometry` (`io:rows` / `io:columns`): a positive integer becomes
///   `{ok, N}` and any other reply becomes `{error, enotsup}`.
struct ORequestContext {
    function: String,
    original_args: dreamvm_term::OffHeapTerm,
}

enum IoReplyMode {
    ORequest(ORequestContext),
    Passthrough,
    Geometry,
}

fn undelivered_io_request(mode: IoReplyMode) -> Result<NativeOutcome, Exception> {
    match mode {
        IoReplyMode::ORequest(context) => {
            Err(io_module_exception(&context, &term_atom("terminated")))
        }
        IoReplyMode::Passthrough => Ok(NativeOutcome::Return(Term::tuple(vec![
            term_atom("error"),
            term_atom("terminated"),
        ]))),
        IoReplyMode::Geometry => Ok(NativeOutcome::Return(enotsup_tuple())),
    }
}

/// Convert a `{get_geometry, rows | columns}` io_server reply to the public
/// `io:rows` / `io:columns` result. OTP accepts only a positive integer and
/// maps every other reply to `{error, enotsup}`.
struct IoReplyGeometry {
    slot: dreamvm_process::IoReplyCell,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl std::future::Future for IoReplyGeometry {
    type Output = Result<Term, Exception>;

    fn poll(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut guard = match self.slot.lock() {
            Ok(guard) => guard,
            Err(_) => return std::task::Poll::Pending,
        };
        match guard.take() {
            Some(reply) if reply.as_int().is_some_and(|value| value > 0) => {
                std::task::Poll::Ready(Ok(Term::tuple(vec![term_atom("ok"), reply.into_term()])))
            }
            Some(_) => std::task::Poll::Ready(Ok(enotsup_tuple())),
            None => std::task::Poll::Pending,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct OwnedGeometryReply {
    positive_integer: bool,
    reply: dreamvm_term::OwnedTerm,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for OwnedGeometryReply {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        if self.positive_integer {
            return context.return_owned_term_build(self.reply, |builder, roots| {
                let value = builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                let result = builder.tuple(&[ok, value])?;
                builder.select_result(result)
            });
        }
        drop(self.reply);
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let error = builder.atom(erly_symbols::Atom::known("error"))?;
            let enotsup = builder.atom(erly_symbols::Atom::known("enotsup"))?;
            let result = builder.tuple(&[error, enotsup])?;
            builder.select_result(result)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::future::Future for IoReplyGeometry {
    type Output = dreamvm_error::TrapCompletion;

    fn poll(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut guard = match self.slot.lock() {
            Ok(guard) => guard,
            Err(_) => return std::task::Poll::Pending,
        };
        let Some(reply) = guard.take() else {
            return std::task::Poll::Pending;
        };
        let (positive_integer, reply) = reply.into_parts();
        let recipe: Box<dyn dreamvm_error::ResumeRecipe + Send> = match reply.into_owned() {
            Ok(reply) => Box::new(OwnedGeometryReply {
                positive_integer,
                reply,
            }),
            Err(_) => Box::new(crate::OwnedTrapReplyFailure),
        };
        std::task::Poll::Ready(dreamvm_error::TrapCompletion::Resume(recipe))
    }
}

/// A `Future` for the `io:format` / `io:fwrite` round-trip -- OTP's `o_request`
/// output functions. It resolves `ok` for a normal reply, but mirrors
/// `io.erl::o_request/2`: when the io_server replies `{io_reply, Ref, {error,
/// Reason}}` (e.g. an `io_lib:format/2` apply that raised because a `~s`
/// argument carried a codepoint > 255), it raises `error:conv_reason(Reason)`
/// instead of silently succeeding.
///
struct IoReplyORequest {
    slot: dreamvm_process::IoReplyCell,
    context: ORequestContext,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl std::future::Future for IoReplyORequest {
    type Output = Result<Term, Exception>;

    fn poll(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        let mut guard = match this.slot.lock() {
            Ok(g) => g,
            Err(_) => return std::task::Poll::Pending,
        };
        match guard.take() {
            Some(reply) => {
                // OTP `io.erl::o_request/2`: a device `{error, Reason}` reply
                // raises `error:conv_reason(Reason)`; any other reply (`ok`) is
                // returned -- `io:format/1,2,3` yields `ok` on success. Match
                // the EXACT `{error, Reason}` 2-tuple, never "anything that is
                // not bare ok".
                if let ReprView::Tuple(elems) = reply.view()
                    && elems.len() == 2
                    && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error")
                {
                    std::task::Poll::Ready(Err(o_request_exception(&this.context, &elems[1])))
                } else {
                    std::task::Poll::Ready(Ok(atom_ok()))
                }
            }
            None => std::task::Poll::Pending,
        }
    }
}

/// Map an io_server `{error, Reason}` reply onto the exception OTP's
/// `io.erl::o_request/2` raises via `conv_reason/1` (OTP 29.0.5,
/// `lib/stdlib/src/io.erl:781`):
///
/// ```text
/// conv_reason(arguments)            -> badarg
/// conv_reason(terminated)           -> terminated
/// conv_reason(calling_self)         -> calling_self
/// conv_reason({no_translation,_,_}) -> no_translation
/// conv_reason(_Reason)              -> badarg
/// ```
///
/// `Reason` is the second element of the `{error, Reason}` reply. The common
/// case this surfaces is `request` (an io_server whose `io_lib:format/2` apply
/// raised -- e.g. `~s` with a codepoint > 255), which maps to `error:badarg`.
fn conv_reason_exception(reason: &Term) -> Exception {
    match reason.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "terminated" => Exception::error(term_atom("terminated")),
            "calling_self" => Exception::error(term_atom("calling_self")),
            // arguments / request / format / any other atom -> badarg.
            _ => Exception::badarg_no_interner(),
        },
        ReprView::Tuple(elems)
            if elems.len() == 3
                && matches!(
                    elems[0].view(),
                    ReprView::Atom(a) if a.atom().as_str() == "no_translation"
                ) =>
        {
            Exception::error(term_atom("no_translation"))
        }
        _ => Exception::badarg_no_interner(),
    }
}

/// Rebuild the public `io` call frame OTP's inlined `o_request/2` retains when
/// a device reply resumes this native trap. The io_server's raw reason remains
/// in EEP-54 `cause`; only the raised reason passes through `conv_reason/1`.
fn o_request_exception(context: &ORequestContext, device_reason: &Term) -> Exception {
    io_exception(context, "device", device_reason)
}

/// The same frame for a failure the `io` module itself decided, before or
/// instead of a device reply: `arguments` (an atom device that names no
/// registered process), `calling_self` (the device is the caller), and
/// `terminated` (the device died without replying).
///
/// The wrapper tag is not decoration. `erl_stdlib_errors:format_io_error/4`
/// branches on it first (OTP 29.0.5, `lib/stdlib/src/erl_stdlib_errors.erl`):
/// `{io, terminated}` renders `the device has terminated` against the device
/// ARGUMENT, while `{device, terminated}` falls through to
/// `format_io_error_cause/4`, finds no POSIX message, and renders the generic
/// `unknown error: terminated` with no argument attribution at all. Tagging
/// every reason `device` therefore lost the explanation on exactly the errors
/// the `io` module is authoritative about.
///
/// OTP source: `lib/stdlib/src/io.erl::o_request/2` -- the `{ErrorRef, Reason}`
/// arm builds `cause => {?MODULE, Reason}` and the `{error, Reason}` arm builds
/// `cause => {device, Reason}`.
fn io_module_exception(context: &ORequestContext, reason: &Term) -> Exception {
    io_exception(context, "io", reason)
}

fn io_exception(context: &ORequestContext, origin: &str, reason: &Term) -> Exception {
    let error_info = Term::map_from_pairs(vec![
        (
            term_atom("cause"),
            Term::tuple(vec![term_atom(origin), reason.clone()]),
        ),
        (term_atom("module"), term_atom("erl_stdlib_errors")),
    ]);
    conv_reason_exception(reason)
        .with_synthetic_top_frame(
            term_atom("io"),
            term_atom(&context.function),
            context.original_args.as_term().clone(),
        )
        .with_top_frame_error_info(error_info)
}

/// OTP `io.erl::request/3`'s device pre-checks, which run BEFORE any
/// io_request is built.
///
/// Two device arguments never reach an io-server at all:
///
/// - An atom that names no registered process. `request(Name, Request,
///   ErrorTag) when is_atom(Name)` answers `{ErrorTag, arguments}` on
///   `whereis(Name) =:= undefined`, which `o_request/2` raises as `badarg`
///   with `cause => {io, arguments}` -- rendered `the device does not exist`.
///   Without this check DREAM's [`classify_device`] treated an unrecognised
///   atom as "not one of the special names" and fell through to host stdout,
///   so `io:put_chars(some_module, "text")` printed the text on the terminal
///   and answered `ok`. That is the worst failure shape available here: the
///   caller is told the write reached the device it named, and the bytes went
///   somewhere else entirely.
/// - The caller itself. `execute_request(Pid, _, ErrorTag) when Pid =:=
///   self()` answers `{ErrorTag, calling_self}` rather than sending, because
///   a process cannot serve its own synchronous request. DREAM sent it and
///   then waited for a reply only the sender could produce, so the caller
///   parked forever.
///
/// # What the name check deliberately does not cover
///
/// `standard_io` and the two DREAM-private host sentinels are device
/// SELECTORS, not registered-name references, so they never had a `whereis`
/// answer to check.
///
/// `user` and `standard_error` are excluded for a different reason. On a real
/// OTP node both are always registered, so OTP's `arguments` answer for them
/// is unreachable in practice -- but DREAM has runtime modes (the embedded
/// Elixir runtime among them) that bring up a VM without registering
/// `standard_error`, and there the existing fall-through to the host fd is the
/// behaviour a caller wants: a compiler warning belongs on stderr, not
/// converted into a `badarg` that aborts the compile. Reporting "the device
/// does not exist" for a device DREAM can in fact still write to would trade a
/// real regression for a divergence nobody can observe on a properly booted
/// node. Registering those names in every runtime mode is the actual fix and
/// is tracked separately.
///
/// A name registered to a PORT is left alone -- OTP's `request/3` has no port
/// clause, so it is not this check's business to decide.
fn io_device_precheck(
    function: &str,
    device: &Term,
    original_args: &[&Term],
    caller: &Pid,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Result<(), Exception> {
    let context = || ORequestContext {
        function: function.to_owned(),
        original_args: dreamvm_term::OffHeapTerm::detach(&argument_list(original_args)),
    };
    match device.view() {
        ReprView::Pid(pid) if pid == caller => {
            Err(io_module_exception(&context(), &term_atom("calling_self")))
        }
        ReprView::Atom(a)
            if !matches!(
                a.atom().as_str(),
                "standard_io"
                    | "standard_error"
                    | "user"
                    | "dreamvm_host_stdout"
                    | "dreamvm_host_stderr"
            ) && table.whereis_name(a).is_none() =>
        {
            Err(io_module_exception(&context(), &term_atom("arguments")))
        }
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// fresh_reply_ref -- generate a unique ref for io_request ReplyAs tagging
// ---------------------------------------------------------------------------

/// Generate a fresh DREAM reference + the corresponding `Term` for use
/// as the `ReplyAs` field in an `io_request` envelope.
///
/// Uses the same global ref-counter as `erlang:make_ref/0` so io_request
/// tags are unique across all ref-minting sites.
///
/// OTP source: `lib/stdlib/src/io.erl::execute_request/3` -- `MRef =
/// make_ref()` then `{io_request, self(), MRef, Request}`.
fn fresh_reply_ref(table: &dreamvm_process::ResidentOps<'_>) -> (DreamRef, Term) {
    let counter = dreamvm_term::next_ref_counter();
    let ids = dreamvm_term::ref_counter_words(counter);
    let reference = table
        .identity_domain()
        .mint_ref(ids)
        .expect("3-word ref is always valid");
    let term = Term::reference(reference.clone());
    (reference, term)
}

// ---------------------------------------------------------------------------
// io_request_to_pid -- send an io_request to a local Pid and trap for reply
// ---------------------------------------------------------------------------

/// Deliver an `{io_request, ...}` envelope to a *local-node* io-server Pid,
/// honouring the multi-scheduler cross-scheduler routing seam (R2).
///
/// The io_request protocol traps for an `{io_reply, Ref, _}` from the io-server,
/// so the request MUST actually reach the io-server's mailbox. When the
/// io-server is owned by a *different local scheduler* than the caller (N>1, the
/// caller process stolen onto a sibling while the `user`/`standard_error`
/// io-server stays on the primary, or vice versa), a bare
/// [`ProcessTable::deliver_send`] fails: it resolves the pid against the
/// *caller's* per-scheduler table, finds no local registration, and silently
/// drops the message -- the producer's trap then resolves via the monitor DOWN
/// (or never), and the requested output is LOST. This is the N>1 `-eval` /
/// escript stdout-drain race (K-A chunk 5).
///
/// Mirror [`crate::process::route_send`]'s seam: a local-node pid that is not
/// self-owned is routed onto its home scheduler's cross-scheduler inbox as a
/// `CrossSchedSignal::Send`; the home scheduler folds it into the io-server's
/// mailbox on its next slot and the io-server runs its write. The transient must
/// be heap-independent (off-heap RAII) because it crosses a scheduler thread
/// boundary -- the receiver re-copies it into the target's arena on delivery.
///
/// Returns `true` when the request was delivered or routed cross-scheduler,
/// `false` when the target pid is dead / unknown (the caller then degrades per
/// its own dead-io_server policy: `ok` for output, `eof` for input).
///
/// At N=1 (no cross-scheduler outbox installed) `home_is_local` is always true
/// for a local-node pid, so this is byte-identical to the direct `deliver_send`
/// fast path.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn deliver_io_request_to_local_pid(
    caller: &Pid,
    io_pid_term: &Term,
    msg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> bool {
    let Some(caller_key) = local_pid_key(caller, table) else {
        return false;
    };
    // Cross-scheduler routing (a local-node io-server owned by a sibling) is
    // handled INSIDE `deliver_send` -> `deliver_send_prio` -> the
    // `deliver_to_local_pid_routed` seam, which ships the request onto the home
    // scheduler's inbox with the sender's three-state seq_trace token (a tokenless
    // io_request -> RESET) and off-heap-detaches the transient for the thread hop.
    // A prior bespoke fast-path here re-implemented that routing but dropped the
    // token (the #96b residual on the io-request path); delegating to the single
    // `deliver_send` seam closes it. At N=1 this is the direct local delivery it
    // always was.
    table
        .deliver_send(&caller_key, io_pid_term, &msg, true)
        .ok()
        .flatten()
        .is_some()
}

/// Send `{io_request, Caller, Ref, Request}` to `io_pid` and return a trap
/// future that resolves when `{io_reply, Ref, Reply}` arrives.
///
/// `caller` is the `dreamvm_term::Pid` of the calling BIF process.
/// `io_pid_term` must be a `Repr::Pid` term; `Err(badarg)` otherwise.
/// If delivery fails, request-style calls return `{error, terminated}`, output
/// helpers raise `terminated`, and geometry returns `{error, enotsup}`.
///
/// `mode` selects how the trap future interprets the reply (see
/// [`IoReplyMode`]): `ORequest` raises `error:conv_reason(Reason)` on an
/// `{error, Reason}` reply (`io:format` / `io:fwrite` / `io:put_chars`),
/// `Passthrough` returns the reply body verbatim (`io:setopts` / `io:getopts`),
/// and `Geometry` validates and wraps a terminal dimension.
///
/// Implements OTP `io.erl::execute_request/3` (`lib/stdlib/src/io.erl:1654`):
///   `Mref = erlang:monitor(process, Pid); Pid ! {io_request, self(), Mref, Req};
///    receive {io_reply, Mref, Reply} -> Reply; {'DOWN',...} -> {error,terminated} end`.
///
/// DREAM replaces the blocking `receive` with `NativeOutcome::Trap(future)`
/// polled by `Scheduler::resume_completed_traps`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn send_io_request_to_pid(
    caller: &Pid,
    io_pid_term: &Term,
    request: Term,
    mode: IoReplyMode,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let ReprView::Pid(io_pid) = io_pid_term.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let io_erl_pid = io_pid.to_erly();
    let is_local = io_pid.local_parts(table.identity_domain()).is_some();
    let caller_key = local_pid_key(caller, table).ok_or_else(Exception::badarg_no_interner)?;

    let (erl_ref, reply_as_term) = fresh_reply_ref(table);
    let from_term = Term::pid(caller.clone());
    let msg = Term::tuple(vec![
        term_atom("io_request"),
        from_term,
        reply_as_term,
        request,
    ]);

    if !is_local {
        // Remote io-server (the caller's group_leader lives on a sibling node):
        // make the request SYNCHRONOUS, symmetric with the local branch below and
        // OTP io.erl::execute_request/3. The fire-and-forget send+`ok` this
        // replaces was the one genuine distributed-I/O divergence: a process whose
        // GL is remote could (a) proceed / exit before the remote output flushed
        // (lost ordering / backpressure) and (b) swallow a device `{error,Reason}`
        // reply OTP RAISES.
        //
        // Distribution must be live to round-trip the `{io_reply,...}` and the
        // death-monitor. A remote pid held on a non-distributed node (only
        // reachable via a crafted binary_to_term) can never reply, so degrade to
        // the prior fire-and-forget `ok` rather than trap the caller forever.
        if !crate::lifecycle::is_alive_override() {
            let _ = table.deliver_send(&caller_key, io_pid_term, &msg, true);
            return undelivered_io_request(mode);
        }

        // Route the io_request over distribution. `deliver_send` queues a
        // PendingDistSend and returns `Ok(None)` ("queued", NOT "dead"), so unlike
        // the local branch there is no delivery gate -- a dropped connection
        // surfaces as the monitor DOWN below, not as a failed send.
        let _ = table.deliver_send(&caller_key, io_pid_term, &msg, true);

        // Register the reply slot keyed by ref. The inbound dist `{io_reply,Ref,_}`
        // rides `deliver_external_with_token -> send_with_token`, which fills this
        // slot and short-circuits the mailbox (the same intercept as the local
        // path).
        let slot: dreamvm_process::IoReplyCell = Arc::new(Mutex::new(None));
        table.register_io_reply_waiter(&caller_key, erl_ref.clone(), Arc::clone(&slot));

        // Monitor the remote io-server so its death / a node disconnect resolves
        // the trap with `{error, terminated}` (the F11 DOWN path) instead of
        // hanging the caller in TrapWaiting. `table.monitor()` records LOCAL
        // targets only, so arm the dist monitor directly, mirroring bif_monitor's
        // remote-pid arm: queue a DOP_MONITOR_P (the daemon drains it; an
        // unreachable peer yields an immediate `noconnection` DOWN per
        // PendingDistMonitor's contract) and record `monitors_out[ref]` so the F11
        // `still_subscribed` gate passes and the io_reply demonitor resolves.
        NodeName::parse(io_erl_pid.node().as_str()).map_err(|_| Exception::badarg_no_interner())?;
        table.arm_remote_io_monitor(caller.clone(), io_pid.clone(), erl_ref.clone());

        let fut: IoReplyFuture = match mode {
            IoReplyMode::Passthrough => Box::pin(IoReplyPassthrough { slot }),
            IoReplyMode::ORequest(context) => Box::pin(IoReplyORequest { slot, context }),
            IoReplyMode::Geometry => Box::pin(IoReplyGeometry { slot }),
        };
        return Ok(NativeOutcome::Trap(fut));
    }

    let delivered = deliver_io_request_to_local_pid(caller, io_pid_term, msg, table);
    if !delivered {
        // OTP's execute_request/3 receives a monitor DOWN and returns
        // `{error, terminated}`. Output helpers convert that result to an
        // exception; request-style helpers return it as a value; geometry maps
        // it to `{error, enotsup}`.
        return undelivered_io_request(mode);
    }

    // Register reply slot keyed by ref; monitor the io_pid for early death.
    let slot: dreamvm_process::IoReplyCell = Arc::new(Mutex::new(None));
    table.register_io_reply_waiter(&caller_key, erl_ref.clone(), Arc::clone(&slot));
    table.monitor(caller, io_pid, erl_ref);

    let fut: IoReplyFuture = match mode {
        // Return the actual reply body (e.g. for io:getopts which returns an
        // opts list that the caller pattern-matches against).
        IoReplyMode::Passthrough => Box::pin(IoReplyPassthrough { slot }),
        // io:format / io:fwrite: `ok` on success, else raise
        // error:conv_reason(Reason) on an `{error, Reason}` device reply.
        IoReplyMode::ORequest(context) => Box::pin(IoReplyORequest { slot, context }),
        // io:rows / io:columns: wrap a positive integer, map anything else
        // to {error, enotsup}.
        IoReplyMode::Geometry => Box::pin(IoReplyGeometry { slot }),
    };
    Ok(NativeOutcome::Trap(fut))
}

/// Forward `Format`/`Args` to an io_server `Pid` device as the OTP
/// function-form io_request `{put_chars, unicode, io_lib, Func, [Format, Args]}`,
/// trapping for the reply.
///
/// `Func` is `format` for `io:format/{2,3}` and `fwrite` for `io:fwrite/{2,3}`,
/// mirroring OTP's two `io_request/2` clauses. `io_lib:format/2` and
/// `io_lib:fwrite/2` are identical, but DREAM forwards the exact function atom
/// OTP would so a C BEAM peer (or a process pattern-matching the request) sees
/// the byte-identical envelope.
///
/// This is the path for a non-raw `file:open(File, [write])` device pid (a
/// `file_io_server`), and for any other process that speaks the io_protocol.
/// Without this routing the device pid fell into `Device::Stdout`, so
/// `io:format/3` to an open file wrote to stdout and left the file empty.
///
/// Critical correctness point: `Format` and `Args` are forwarded unevaluated;
/// DREAM does not render them locally. OTP's io_server applies
/// `io_lib:Func(Format, Args)` itself. Rendering BIF-side (the prior behaviour)
/// diverged from C BEAM in two ways:
///   1. A custom io_server that pattern-matches the function form (e.g. CT's
///      `test_server_gl:io_req/3` stripping a `["$tc_html", Fmt]` sentinel from
///      the unevaluated `Format`) never saw the shape it relies on.
///   2. `format_to_string` raised `badarg` on any deep-iolist `Format`
///      (`["$tc_html", "x ~p~n"]`) BEFORE the send, so the request never went
///      out at all -- `ct_logs:tc_io_format/3` badarg'd and aborted CT.
///
/// Forwarding unevaluated defers the deep-iolist flattening + formatting to the
/// io_server, exactly as OTP does.
///
/// OTP source: `lib/stdlib/src/io.erl` --
///   `format(Io, Format, Args) -> o_request(format, [Io, Format, Args])`
///   `request(Pid, Request, ErrorTag) when is_pid(Pid) ->
///        execute_request(Pid, io_request(Pid, Request), ErrorTag)`
///   `io_request(Pid, {format,Format,Args}) ->                        (io.erl:1752)
///        bc_req(Pid, {put_chars,unicode,io_lib,format,[Format,Args]}, false)`
///   `io_request(Pid, {fwrite,Format,Args}) ->                        (io.erl:1754)
///        bc_req(Pid, {put_chars,unicode,io_lib,fwrite,[Format,Args]}, false)`
/// For a modern io_server (`net_kernel:dflag_unicode_io(Pid)` true -- the common
/// case), `bc_req/3` returns the request unchanged (`io.erl:1734-1738`), so the
/// envelope sent is the 5-tuple function form verbatim. The CT consumer
/// `test_server_gl:io_req({put_chars,Encoding,Mod,Func,[Format,Args]}, _, _)`
/// (`lib/common_test/src/test_server_gl.erl:307`) matches exactly this shape.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn format_to_io_pid(
    caller: &Pid,
    io_pid_term: &Term,
    func: &str,
    format: &Term,
    args: &Term,
    original_args: &[&Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    // Function-form io_request: {put_chars, unicode, io_lib, Func, [Format, Args]}.
    // Format and Args are forwarded unevaluated -- the io_server renders them.
    let format_args = Term::cons(format.clone(), Term::cons(args.clone(), Term::nil()));
    let request = Term::tuple(vec![
        term_atom("put_chars"),
        term_atom("unicode"),
        term_atom("io_lib"),
        term_atom(func),
        format_args,
    ]);
    // format/fwrite return `ok` on success, but OTP's `o_request/2` raises
    // `error:conv_reason(Reason)` when the io_server replies `{error, Reason}`
    // (e.g. a `~s` argument with a codepoint > 255 -- the io_server's
    // `io_lib:format/2` apply raises and it replies `{error, request}`). Use
    // the `o_request` future so that surfaces as a raise, not a silent `ok`.
    send_io_request_to_pid(
        caller,
        io_pid_term,
        request,
        IoReplyMode::ORequest(ORequestContext {
            function: func.to_owned(),
            original_args: dreamvm_term::OffHeapTerm::detach(&argument_list(original_args)),
        }),
        table,
    )
}

/// Build the third element of a `{put_chars, unicode, _}` io_request from the
/// caller's chardata, mirroring OTP `io.erl::io_request(Pid, {put_chars,
/// unicode, Chars})` (the local-node arm).
///
/// OTP encodes the chardata to a UTF-8 binary with
/// `unicode:characters_to_binary(Chars, unicode)` and ships
/// `{put_chars, unicode, Binary}` when that yields a clean binary; on any
/// error/incomplete (or a non-list `Chars`) it ships the original `Chars`
/// unchanged and lets the io_server convert. The UTF-8 step is what makes a
/// non-Latin-1 codepoint (e.g. `[16#E9]` -> `<<195,169>>`) reach an encoded
/// `file_io_server` correctly; the raw host-stdio path's Latin-1 byte collapse
/// (`iodata_to_bytes`) would send `<<233>>`, which the server then fails to
/// decode as UTF-8, dropping the write.
fn put_chars_payload(chars: &Term) -> Term {
    match crate::unicode::chardata_to_unicode_utf8(chars) {
        Some(bytes) => Term::binary(bytes),
        None => chars.clone(),
    }
}

/// Forward IoData `chars` to an io_server `Pid` device as a
/// `{put_chars, unicode, Binary | Chars}` io_request, trapping for the reply.
///
/// Shared by `io:format/3`, `io:fwrite/3`, `io:put_chars/2`, and
/// `io:write/2` when the device argument is a pid.
///
/// OTP source: `lib/stdlib/src/io.erl::io_request(Pid, {put_chars,Enc,Chars})`
/// -> `{put_chars, Enc, Binary}`; served by
/// `erts/preloaded/src/file_io_server.erl::io_request({put_chars,Enc,Chars}, _)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn put_chars_to_io_pid(
    caller: &Pid,
    io_pid_term: &Term,
    chars: &Term,
    original_args: &[&Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let request = Term::tuple(vec![
        term_atom("put_chars"),
        term_atom("unicode"),
        put_chars_payload(chars),
    ]);
    send_io_request_to_pid(
        caller,
        io_pid_term,
        request,
        IoReplyMode::ORequest(ORequestContext {
            function: "put_chars".to_owned(),
            original_args: dreamvm_term::OffHeapTerm::detach(&argument_list(original_args)),
        }),
        table,
    )
}

/// The empty argument list, used by the arity-1 forms.
#[inline]
fn nil() -> Term {
    Term::nil()
}

fn argument_list(args: &[&Term]) -> Term {
    args.iter()
        .rev()
        .fold(Term::nil(), |tail, arg| Term::cons((*arg).clone(), tail))
}

/// `io:format/1` -- write Format with no arguments to the calling process's
/// group leader.
///
/// OTP: `format/1 -> format(Format, [])` -> `default_output()` which is
/// `group_leader()` (`lib/stdlib/src/io.erl`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "format",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_format_1(
    caller: &Pid,
    format: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let device = resolve_gl_device(caller, table);
    let enc = caller_output_encoding(caller, table);
    let is_io_server = matches!(device, Device::IoServer(_));
    let empty = nil();
    let caller_ctx = if is_io_server {
        Some((caller, table as &mut dreamvm_process::ResidentOps<'_>))
    } else {
        None
    };
    format_and_write(
        device,
        "format",
        &format,
        &empty,
        &[&format],
        enc,
        caller_ctx,
    )
}

/// `io:format/2` -- write Format with Args to the calling process's group
/// leader.
///
/// OTP: `format/2 -> format(default_output(), Format, Args)` where
/// `default_output() = group_leader()` (`lib/stdlib/src/io.erl`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "format",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_format_2(
    caller: &Pid,
    format: Term,
    args: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let device = resolve_gl_device(caller, table);
    let enc = caller_output_encoding(caller, table);
    let is_io_server = matches!(device, Device::IoServer(_));
    let caller_ctx = if is_io_server {
        Some((caller, table as &mut dreamvm_process::ResidentOps<'_>))
    } else {
        None
    };
    format_and_write(
        device,
        "format",
        &format,
        &args,
        &[&format, &args],
        enc,
        caller_ctx,
    )
}

/// `io:format/3` -- write Format with Args to Device.
///
/// `standard_error` routes to stderr. `standard_io` / `user` resolve to the
/// caller's group leader (OTP: `request(standard_io, ...) -> group_leader()`).
/// All other devices fall through to stdout.
///
/// OTP source: `lib/stdlib/src/io.erl` `format/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "format",
    arity = 3,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_format_3(
    caller: &Pid,
    device: Term,
    format: Term,
    args: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    io_device_precheck("format", &device, &[&device, &format, &args], caller, table)?;
    // An explicit Pid device (e.g. a file_io_server returned by a non-raw
    // file:open/2) speaks the io_protocol: forward Format/Args UNEVALUATED as
    // the function-form io_request {io_request, From, ReplyAs, {put_chars,
    // unicode, io_lib, format, [Format, Args]}} and trap for the reply. The
    // io_server renders -- matching OTP io.erl:1752 -- so a custom server (CT's
    // test_server_gl) can pattern-match the unevaluated Format, and a
    // deep-iolist Format never badargs BIF-side.
    if matches!(device.view(), ReprView::Pid(_)) {
        return format_to_io_pid(
            caller,
            &device,
            "format",
            &format,
            &args,
            &[&device, &format, &args],
            table,
        );
    }
    // A REGISTERED io_server name (other than the standard_io/standard_error/host
    // fast-path atoms) resolves via whereis and takes the same function-form
    // io_protocol path as an explicit pid device -- OTP io.erl `request(Name) ->
    // request(whereis(Name))`. common_test's `ct_default_gl` relies on this: it
    // relays the io_request to its parent group leader, so under `rebar3 ct` the
    // `ct_error_notify` separator block reaches `ct.latest.log`, not stdout (#175a).
    if let Some(server) = registered_format_io_server(&device, caller, table) {
        let server_term = Term::pid(server);
        return format_to_io_pid(
            caller,
            &server_term,
            "format",
            &format,
            &args,
            &[&device, &format, &args],
            table,
        );
    }
    let dev = classify_device_3(&device, caller, table);
    let enc = caller_output_encoding(caller, table);
    let is_io_server = matches!(dev, Device::IoServer(_));
    let caller_ctx = if is_io_server {
        Some((caller, table as &mut dreamvm_process::ResidentOps<'_>))
    } else {
        None
    };
    format_and_write(
        dev,
        "format",
        &format,
        &args,
        &[&device, &format, &args],
        enc,
        caller_ctx,
    )
}

/// `io:fwrite/1` -- alias for `io:format/1`.
///
/// OTP source: `lib/stdlib/src/io.erl` `fwrite/1 -> format(...)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "fwrite",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_fwrite_1(
    caller: &Pid,
    format: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let device = resolve_gl_device(caller, table);
    let enc = caller_output_encoding(caller, table);
    let is_io_server = matches!(device, Device::IoServer(_));
    let empty = nil();
    let caller_ctx = if is_io_server {
        Some((caller, table as &mut dreamvm_process::ResidentOps<'_>))
    } else {
        None
    };
    format_and_write(
        device,
        "fwrite",
        &format,
        &empty,
        &[&format],
        enc,
        caller_ctx,
    )
}

/// `io:fwrite/2` -- alias for `io:format/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "fwrite",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_fwrite_2(
    caller: &Pid,
    format: Term,
    args: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let device = resolve_gl_device(caller, table);
    let enc = caller_output_encoding(caller, table);
    let is_io_server = matches!(device, Device::IoServer(_));
    let caller_ctx = if is_io_server {
        Some((caller, table as &mut dreamvm_process::ResidentOps<'_>))
    } else {
        None
    };
    format_and_write(
        device,
        "fwrite",
        &format,
        &args,
        &[&format, &args],
        enc,
        caller_ctx,
    )
}

/// `io:fwrite/3` -- alias for `io:format/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "fwrite",
    arity = 3,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_fwrite_3(
    caller: &Pid,
    device: Term,
    format: Term,
    args: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    io_device_precheck("fwrite", &device, &[&device, &format, &args], caller, table)?;
    // Pid device -> function-form io_protocol round-trip (see bif_io_format_3).
    // fwrite forwards the `fwrite` function atom per OTP io.erl:1754.
    if matches!(device.view(), ReprView::Pid(_)) {
        return format_to_io_pid(
            caller,
            &device,
            "fwrite",
            &format,
            &args,
            &[&device, &format, &args],
            table,
        );
    }
    // Registered io_server name -> whereis -> pid path (see bif_io_format_3).
    if let Some(server) = registered_format_io_server(&device, caller, table) {
        let server_term = Term::pid(server);
        return format_to_io_pid(
            caller,
            &server_term,
            "fwrite",
            &format,
            &args,
            &[&device, &format, &args],
            table,
        );
    }
    let dev = classify_device_3(&device, caller, table);
    let enc = caller_output_encoding(caller, table);
    let is_io_server = matches!(dev, Device::IoServer(_));
    let caller_ctx = if is_io_server {
        Some((caller, table as &mut dreamvm_process::ResidentOps<'_>))
    } else {
        None
    };
    format_and_write(
        dev,
        "fwrite",
        &format,
        &args,
        &[&device, &format, &args],
        enc,
        caller_ctx,
    )
}

// ---------------------------------------------------------------------------
// io:put_chars -- write IoData to a device (without format-string parsing).
// ---------------------------------------------------------------------------
//
// OTP's `io:put_chars/{1,2}` routes through
// `request(Io, {put_chars, Encoding, Chars})`. DREAM follows that protocol for
// pid and registered io_server destinations. The default host stdout/stderr
// sinks use direct native writes so the no-TTY server can emit bytes without
// routing its own request back to itself.

/// Render an IoData term (binary, charlist, or nested iolist) to bytes.
///
/// Mirrors `erlang:iolist_to_binary/1` -- accepts the same iolist shape and
/// `badarg`s on any other.
fn iodata_to_bytes(chars: &Term) -> Result<Vec<u8>, Exception> {
    let mut buf: Vec<u8> = Vec::new();
    match chars.view() {
        ReprView::Binary(bytes) => buf.extend_from_slice(bytes),
        ReprView::Nil | ReprView::Cons(_, _) => crate::stdlib::collect_iolist(chars, &mut buf)?,
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(buf)
}

/// Record `n` bytes against the cumulative console-output byte counter that
/// `erlang:statistics(io)` reports (the `{output, Out}` half).
///
/// Called with the exact byte length handed to the host stdout / stderr
/// `write_all` -- i.e. the post-cook (`cook_stdout_nl`), post-encode bytes that
/// actually leave the VM, which is what OTP's port output accounting measures.
/// File (`PrimFileFd`) and io_server-forwarded writes are NOT counted here: a
/// `PrimFileFd` is file I/O (out of the console scope), and an io_server
/// forward ultimately reaches a host fd through this same path when the server
/// issues its own `put_chars` to a `dreamvm_host_*` sentinel, so counting at
/// the forward too would double-count.
fn count_console_output(n: usize) {
    crate::vm_registries::current_or_fallback().add_io_output(n as u64);
}

/// Write IoData bytes to the chosen host stdio.
///
/// `Device::IoServer` is handled as a stdout fallback here: `io:put_chars`
/// carries no format-string so there is no rendered string to wrap in
/// `{io_request, ...}`. The GL-routing path for put_chars uses the same
/// `{put_chars, unicode, Chars}` payload but requires the caller context;
/// that is deferred to a future chunk when a consumer of
/// `io:put_chars` with a custom GL surfaces the requirement.
fn put_chars_to(device: Device, chars: &Term) -> Result<Term, Exception> {
    let bytes = iodata_to_bytes(chars)?;
    match device {
        Device::Stdout | Device::IoServer(_) => {
            let cooked = crate::prim_tty::cook_stdout_nl(&bytes);
            count_console_output(cooked.len());
            let _ = std::io::stdout().write_all(&cooked);
        }
        Device::Stderr => {
            let cooked = crate::prim_tty::cook_stdout_nl(&bytes);
            count_console_output(cooked.len());
            let _ = std::io::stderr().write_all(&cooked);
        }
        Device::PrimFileFd(fd_term) => {
            dreamvm_bif_file::write_prim_file_fd(&fd_term, &bytes)?;
        }
    }
    Ok(atom_ok())
}

/// `io:put_chars/1` -- write IoData to the calling process's group leader.
///
/// OTP: `put_chars/1 -> put_chars(default_output(), Chars)` where
/// `default_output() = group_leader()` (`lib/stdlib/src/io.erl`). When the
/// caller has a custom (non-self) group leader -- as every eunit test process
/// does, since `eunit_proc` installs a personal capturing GL -- the write must
/// be delivered as a `{io_request, From, ReplyAs, {put_chars, unicode, Binary}}`
/// message to that GL, NOT printed to host stdout. The payload is always a
/// binary (an empty iolist encodes to `<<>>`), matching OTP's
/// `io_request(Pid, {put_chars,Enc,Chars}) -> {put_chars, Enc, Binary}`; this
/// is what lets eunit's insulator capture `[<<>>]` (and suppress the empty
/// `Output:` line) rather than seeing nothing.
///
/// No custom GL => fast-path straight to host stdout.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "put_chars",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_put_chars_1(
    caller: &Pid,
    chars: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    match resolve_gl_device(caller, table) {
        Device::IoServer(gl_pid) => {
            let gl_term = Term::pid(gl_pid);
            put_chars_to_io_pid(caller, &gl_term, &chars, &[&chars], table)
        }
        device => put_chars_to(device, &chars).map(NativeOutcome::Return),
    }
}

/// `io:printable_range/0` -- return the host's printable-character range,
/// either `latin1` or `unicode`.
///
/// OTP exposes this as a NIF (`lib/stdlib/src/io.erl`, `printable_range() ->
/// erlang:nif_error(undefined).`) backed by the VM's `+pc` startup flag, which
/// **defaults to `latin1`** (`erts/emulator/beam/erl_init.c`; verified against
/// OTP 29.0.5: `io:printable_range()` returns `latin1` out of box). The range
/// governs the `~tp`/`~tP` string-vs-list detection (`io_lib:printable_list/1`)
/// and `Elixir.Inspect.Algebra`.
///
/// DREAM wires the `+pc` flag through the current VM's settings; the BIF reports
/// it through [`host_printable_range`]. With no `+pc` flag it stays `latin1`, keeping `~p` output
/// (logs, error reports, crash dumps) byte-for-byte OTP-faithful.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "io", name = "printable_range", arity = 0, cost = 1)]
pub fn bif_io_printable_range_0() -> Result<Term, Exception> {
    let name: &[u8] = match host_printable_range() {
        PrintableRange::Unicode => b"unicode",
        PrintableRange::Latin1 => b"latin1",
    };
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(name).expect("printable_range atom is valid"),
    ))
}

/// Report the current VM's selected printable range as a caller-owned atom.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "io", name = "printable_range", arity = 0, cost = 1)]
pub fn bif_io_printable_range_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name = match host_printable_range() {
        PrintableRange::Unicode => "unicode",
        PrintableRange::Latin1 => "latin1",
    };
    let atom = erly_symbols::Atom::known(name);
    match call.return_atom(args, atom) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected printable range leaves the exception terminal available"),
    }
}

/// `io:put_chars/2` -- write IoData to Device.
///
/// A Pid device (e.g. a `file_io_server` from a non-raw `file:open/2`) speaks
/// the io_protocol: forward the bytes as `{io_request, From, ReplyAs,
/// {put_chars, unicode, Binary}}` and trap for the reply. `standard_error`
/// routes to stderr; all other devices route to stdout.
///
/// OTP source: `lib/stdlib/src/io.erl` `put_chars/2 -> o_request(put_chars, [Io, Chars])`
/// -> `request(Pid, {put_chars, latin1, Chars})` -> `io_request(Pid,
/// {put_chars,Enc,Chars})` -> `{put_chars, Enc, Binary}` to the io_server.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "put_chars",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_put_chars_2(
    caller: &Pid,
    device: Term,
    chars: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    io_device_precheck("put_chars", &device, &[&device, &chars], caller, table)?;
    if matches!(device.view(), ReprView::Pid(_)) {
        return put_chars_to_io_pid(caller, &device, &chars, &[&device, &chars], table);
    }
    match resolve_put_chars_device(&device, caller, table) {
        // A standard / registered device that resolves to a live io_server:
        // forward through the io_protocol so the server applies its device
        // encoding (the latin1 down-coding the raw fast path skips).
        Device::IoServer(server_pid) => {
            let server_term = Term::pid(server_pid);
            put_chars_to_io_pid(caller, &server_term, &chars, &[&device, &chars], table)
        }
        device => put_chars_to(device, &chars).map(NativeOutcome::Return),
    }
}

// NOTE: there is deliberately no `io:put_chars/3`. OTP's `io` module
// (`lib/stdlib/src/io.erl`) exports only `put_chars/1` and `put_chars/2`;
// `io:put_chars/3` does not exist and a call to it raises `undef` on C BEAM.
// DREAM must not export the extra arity (BEAM-compat: an exported function OTP
// lacks is a silent divergence). The encoding-tagged form lives only at the
// wire level as the `{put_chars, Enc, Chars}` io_protocol message, not as a
// user-facing `io` function.

// ---------------------------------------------------------------------------
// io:setopts / io:getopts -- io-server options
// ---------------------------------------------------------------------------
//
// A live pid, registered server, or distinct group leader receives the normal
// request and the caller parks until its reply. With no io_server, DREAM keeps
// the option state on the caller process; the defaults match OTP's noshell
// group on a non-TTY driver. See `default_getopts` for the complete key set.

/// `io:setopts/2` -- configure io-server options.
///
/// When the IoDevice is a live local Pid (a `file_io_server` or similar),
/// forwards the request as `{io_request, Caller, Ref, {setopts, Opts}}` and
/// traps for the `{io_reply, Ref, ok}` reply.  This is required for
/// `epp:read_encoding_from_file/2` in `compile:file/2`: epp calls
/// `io:setopts(File, [binary, {encoding, latin1}])` to configure the file
/// io_server before reading.
///
/// For devices without a live io_server, stores the opts on the caller process
/// and returns `ok` immediately.
///
/// OTP source: `lib/stdlib/src/io.erl::setopts/2` -> `request(Io, {setopts, Opts})`
/// -> `execute_request/3` -> `{io_request, Self, Mref, {setopts, Opts}}` to
/// the io_server.  The file_io_server handles it in `io_request({setopts, Opts}, State)`
/// (`lib/kernel/src/file_io_server.erl:382`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "setopts",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_setopts_2(
    caller: &Pid,
    io: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    if matches!(io.view(), ReprView::Pid(_)) {
        // Forward to the io_server Pid via io_request round-trip.
        let request = Term::tuple(vec![term_atom("setopts"), opts]);
        return send_io_request_to_pid(caller, &io, request, IoReplyMode::Passthrough, table);
    }
    match resolve_io_device(&io, table) {
        // `standard_io` = group_leader(): a live interactive io_server
        // (group.erl) must receive the request so that `expand_fun` / `echo` /
        // `encoding` land on its `#state{}`. Per-process store only when there
        // is no real GL.
        IoDeviceTarget::GroupLeader => forward_setopts_to_gl_or_store(caller, opts, table),
        // `standard_error` / `user` / local fd: per-process store (shim).
        IoDeviceTarget::LocalStore => {
            apply_setopts(caller, &opts, table).map(NativeOutcome::Return)
        }
        // Registered name: forward the io_request to the resolved process.
        IoDeviceTarget::Pid(pid) => {
            let request = Term::tuple(vec![term_atom("setopts"), opts]);
            send_io_request_to_pid(caller, &pid, request, IoReplyMode::Passthrough, table)
        }
        // Unregistered/invalid device: OTP returns {error, arguments}.
        IoDeviceTarget::Unknown => Ok(NativeOutcome::Return(io_error_arguments())),
    }
}

/// `io:setopts/1` -- configure the default io-server's options.
///
/// Equivalent to `io:setopts(default_input(), Opts)` -- the default device
/// argument is irrelevant in DREAM's per-process model.
///
/// OTP source: `lib/stdlib/src/io.erl::setopts/1` -- delegates to
/// `setopts(default_input(), Opts)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    forward_setopts_to_gl_or_store(caller, opts, table)
}

/// `io:getopts/1` -- read back the io-server's options.
///
/// When the IoDevice is a live local Pid (a `file_io_server` or similar),
/// forwards `getopts` as `{io_request, Caller, Ref, getopts}` and traps
/// for the `{io_reply, Ref, Opts}` reply.  This is required for
/// `epp:read_encoding_from_file/2` in `compile:file/2`: epp reads the
/// current file mode so it can restore it after switching to binary.
///
/// For non-Pid devices, returns the caller's stored getopts (per-process
/// storage, v0.5 fast-path).
///
/// OTP source: `lib/stdlib/src/io.erl::getopts/1` -> `request(Io, getopts)`
/// -> `execute_request/3` -> `{io_request, Self, Mref, getopts}`.  The
/// file_io_server handles it in `io_request(getopts, State)`
/// (`lib/kernel/src/file_io_server.erl:386`) returning `[{binary,RM},{encoding,Unic}]`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "getopts",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_getopts_1(
    caller: &Pid,
    io: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    if matches!(io.view(), ReprView::Pid(_)) {
        // Forward to the io_server Pid via io_request round-trip.
        // getopts returns the opts list verbatim; use the Passthrough future.
        return send_io_request_to_pid(
            caller,
            &io,
            term_atom("getopts"),
            IoReplyMode::Passthrough,
            table,
        );
    }
    match resolve_io_device(&io, table) {
        // `standard_io` = group_leader(): read from the GL io_server when one
        // is live, else fall back to the caller's per-process store.
        IoDeviceTarget::GroupLeader => forward_getopts_to_gl_or_store(caller, table),
        // `standard_error` / `user` / local fd: per-process store (shim).
        IoDeviceTarget::LocalStore => Ok(NativeOutcome::Return(build_getopts_reply(caller, table))),
        // Registered name: forward the getopts request to the resolved process.
        IoDeviceTarget::Pid(pid) => send_io_request_to_pid(
            caller,
            &pid,
            term_atom("getopts"),
            IoReplyMode::Passthrough,
            table,
        ),
        // Unregistered/invalid device: OTP returns {error, arguments}.
        IoDeviceTarget::Unknown => Ok(NativeOutcome::Return(io_error_arguments())),
    }
}

/// `io:getopts/0` -- read back the default io-server's options.
///
/// Equivalent to `io:getopts(default_input())`. OTP source:
/// `lib/stdlib/src/io.erl::getopts/0` -> `getopts(default_input())`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "getopts",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_getopts_0(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    forward_getopts_to_gl_or_store(caller, table)
}

// --- setopts / getopts helpers ----------------------------------------------

/// `io:setopts` against the `standard_io` / default device: forward the
/// `{setopts, Opts}` io_request to the caller's group leader when it is a real
/// io_server, else store on the caller's per-process options.
///
/// This is the OTP `setopts(standard_io, Opts) -> request(group_leader(), ...)`
/// behaviour: an interactive `group.erl` leader holds `expand_fun` / `echo` /
/// `encoding` on its own state, so the request has to reach it. Without this,
/// iex's `io:setopts([{expand_fun, _}])` is silently swallowed and the group
/// keeps the default `edlin_expand:expand/2`, whose `shell:get_state()` blocks
/// forever against an iex shell -- the TAB-completion freeze.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn forward_setopts_to_gl_or_store(
    caller: &Pid,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    if let Some(gl) = gl_io_server_target(caller, table) {
        let request = Term::tuple(vec![term_atom("setopts"), opts]);
        return send_io_request_to_pid(caller, &gl, request, IoReplyMode::Passthrough, table);
    }
    apply_setopts(caller, &opts, table).map(NativeOutcome::Return)
}

/// `io:getopts` against the `standard_io` / default device: forward `getopts`
/// to the caller's group-leader io_server when present, else return the
/// caller's per-process stored options. Mirrors `forward_setopts_to_gl_or_store`
/// so a `getopts` after a forwarded `setopts` observes the io_server's state
/// (OTP: both resolve `standard_io -> group_leader()`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn forward_getopts_to_gl_or_store(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    if let Some(gl) = gl_io_server_target(caller, table) {
        return send_io_request_to_pid(
            caller,
            &gl,
            term_atom("getopts"),
            IoReplyMode::Passthrough,
            table,
        );
    }
    Ok(NativeOutcome::Return(build_getopts_reply(caller, table)))
}

/// Apply a parsed opts list to the caller's `Process::io_opts`.
///
/// Returns `ok` on success, `error:badarg` on a malformed opts list. The
/// caller's process slot is fetched via `ProcessTable::get_mut`; an
/// exiting / unknown caller produces `ok` with no storage effect (matches
/// the OTP behaviour where an io_request to a dead process is dropped).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_setopts(
    caller: &Pid,
    opts: &Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let parsed = parse_setopts_list(opts).ok_or_else(Exception::badarg_no_interner)?;
    let caller_key = local_pid_key(caller, table).ok_or_else(Exception::badarg_no_interner)?;
    table.set_io_options(&caller_key, parsed);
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
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(cell_h, cell_t) => {
                let entry = &cell_h;
                match entry.view() {
                    // `{Key, Value}` two-tuple.
                    ReprView::Tuple(t) if t.len() == 2 => {
                        if let ReprView::Atom(key) = t[0].view() {
                            out.push((key.clone(), t[1].clone()));
                        } else {
                            return None;
                        }
                    }
                    // Bare atom shortcut: `binary`, `list`, `latin1`,
                    // `unicode`, `utf8`.
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "binary" => out.push((a.clone(), term_atom("true"))),
                        "list" => out.push((atom_index("binary"), term_atom("false"))),
                        "latin1" => out.push((atom_index("encoding"), term_atom("latin1"))),
                        "unicode" => out.push((atom_index("encoding"), term_atom("unicode"))),
                        "utf8" => out.push((atom_index("encoding"), term_atom("utf8"))),
                        _ => return None,
                    },
                    _ => return None,
                }
                cur = cell_t;
            }
            _ => return None,
        }
    }
}

/// Build the `io:getopts` reply list -- per-process stored values overriding
/// the OTP-faithful defaults.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_getopts_reply(caller: &Pid, table: &mut dreamvm_process::ResidentOps<'_>) -> Term {
    let caller_key = local_pid_key(caller, table);
    let stored = caller_key
        .as_ref()
        .map(|caller| table.io_options(caller))
        .unwrap_or_default();
    let mut entries: Vec<(AtomIndex, Term)> = default_getopts()
        .into_iter()
        .map(|(k, v)| (atom_index(k), v))
        .collect();
    // Override defaults with stored values; preserve OTP's key order.
    for (key, value) in entries.iter_mut() {
        if let Some((_, stored_value)) = stored.iter().find(|(stored_key, _)| stored_key == key) {
            *value = stored_value.clone();
        }
    }
    // Append any stored keys that are not in the default set so a caller
    // that set a custom key can read it back (defensive; OTP rejects
    // unknown keys at setopts time, so this list is empty in practice).
    for (key, value) in &stored {
        if !entries.iter().any(|(k, _)| k == key) {
            entries.push((key.clone(), value.clone()));
        }
    }
    list_of_pairs(entries)
}

/// The OTP-default getopts key set, matching `group.erl::getopts/1` for a
/// `-noshell` io_server whose driver is not a terminal.
///
/// C BEAM's `getopts/1` builds, in order, `[{expand_fun,Exp}, {echo,Echo},
/// {line_history,LineHist}, {log,Log}, {binary,Bin}, {encoding,Uni},
/// {terminal,T} | maps:to_list(Terminal)]`. For the non-TTY noshell
/// case: `echo` = `not Dumb` (noshell is dumb, so `false`); `line_history`
/// (`save_history`) = `false`; and `get_terminal_state/1` returns
/// `#{stdin=>false, stdout=>false, stderr=>false}`, so `{terminal,
/// maps:get(stdout, _)}` = `{terminal,false}` and the flattened map adds
/// `{stderr,false}, {stdin,false}, {stdout,false}`.
///
/// Verified against `io:getopts()` on OTP 29 under `erl -noshell` (sorted, in
/// a non-UTF-8 / POSIX locale):
/// `[{binary,false}, {echo,false}, {encoding,latin1}, {expand_fun,false},
/// {line_history,false}, {log,none}, {stderr,false}, {stdin,false},
/// {stdout,false}, {terminal,false}]`.
///
/// The `{encoding, _}` value is NOT fixed at `latin1`: it tracks the
/// boot-resolved host locale codeset (`unicode` under a valid installed UTF-8
/// locale, else `latin1`), matching OTP's `prim_tty:unicode/1` gate. See the
/// "Boot-installed standard_io / standard_error default encoding" section above.
///
/// Earlier this reported `echo => true`, `line_history => true`, and omitted
/// the four terminal keys -- a real divergence from C BEAM's `io:getopts()`.
fn default_getopts() -> Vec<(&'static str, Term)> {
    vec![
        ("expand_fun", term_atom("false")),
        ("echo", term_atom("false")),
        ("line_history", term_atom("false")),
        ("log", term_atom("none")),
        ("binary", term_atom("false")),
        // `encoding` tracks the boot-resolved locale default: `unicode` under a
        // valid installed UTF-8 locale, else `latin1` -- matching OTP's
        // `io:getopts(standard_io)`.
        ("encoding", stdio_default_encoding_atom()),
        ("terminal", term_atom("false")),
        ("stderr", term_atom("false")),
        ("stdin", term_atom("false")),
        ("stdout", term_atom("false")),
    ]
}

/// Build a proper list of `{Key, Value}` two-tuples.
fn list_of_pairs(pairs: Vec<(AtomIndex, Term)>) -> Term {
    let mut acc = Term::nil();
    for (k, v) in pairs.into_iter().rev() {
        let pair = Term::tuple(vec![Term::atom_indexed(k), v]);
        acc = Term::cons(pair, acc);
    }
    acc
}

/// Intern an atom name as a `Term`.
fn term_atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

/// What a non-`Pid` `io` device argument resolves to for `setopts`/`getopts`.
///
/// OTP's `io:request/3` (`lib/stdlib/src/io.erl:653-654`) handles atom devices
/// by resolving them through `whereis/1`: a registered name forwards to that
/// process, an unregistered name returns `{error, arguments}`
/// (`io.erl:1656-1661`). DREAM keeps a per-process fast path for the standard
/// devices (`standard_io`, `standard_error`, `user`) and the
/// `{file_descriptor, prim_file, _}` fd tuple, but must not treat an arbitrary
/// atom as a silent local store.
enum IoDeviceTarget {
    /// `standard_io` -- OTP's alias for `group_leader()`. Resolve to the
    /// caller's group-leader io_server (forward when it is a live distinct
    /// process; per-process store fallback otherwise). Distinct from the other
    /// local devices because `standard_error` / `user` are NOT the group
    /// leader -- forwarding their `setopts` to the GL deadlocks the interactive
    /// driver during boot (user_drv calls `io:setopts(standard_error, ...)`).
    GroupLeader,
    /// A recognised local device: read/write the caller's per-process options.
    LocalStore,
    /// An atom name registered to a live process: forward the io_request to it.
    Pid(Term),
    /// An atom device that names no registered process: `{error, arguments}`.
    Unknown,
}

/// Classify a non-`Pid` `io` device for the `setopts`/`getopts` fast path.
fn resolve_io_device(io: &Term, table: &dreamvm_process::ResidentOps<'_>) -> IoDeviceTarget {
    match io.view() {
        // `standard_io` is OTP's alias for `group_leader()`.
        ReprView::Atom(a) if a.atom().as_str() == "standard_io" => IoDeviceTarget::GroupLeader,
        // The other standard devices keep the per-process option store shim.
        ReprView::Atom(a) => match a.atom().as_str() {
            "standard_error" | "user" => IoDeviceTarget::LocalStore,
            // Any other atom is a registered-name reference: resolve via
            // whereis. A live process forwards; an unregistered name is an
            // error, matching OTP's request/3 -> whereis/1 -> {error, arguments}.
            // Residency in the caller's own table is not a precondition --
            // see `resolve_put_chars_device`.
            _ => match table.whereis_name(a) {
                Some(dreamvm_process::RegName::Pid(p)) => {
                    IoDeviceTarget::Pid(Term::pid(table.resident_pid(&p).unwrap_or(p)))
                }
                _ => IoDeviceTarget::Unknown,
            },
        },
        // The {file_descriptor, prim_file, _} fd tuple is a local handle.
        ReprView::Tuple(elems)
            if elems.len() == 3
                && matches!(elems[0].view(), ReprView::Atom(t) if t.atom().as_str() == "file_descriptor")
                && matches!(elems[1].view(), ReprView::Atom(m) if m.atom().as_str() == "prim_file") =>
        {
            IoDeviceTarget::LocalStore
        }
        // Anything else (a list, number, malformed tuple, ...) is not a valid
        // device; treat it like an unregistered name -> {error, arguments}.
        _ => IoDeviceTarget::Unknown,
    }
}

/// The OTP `{error, arguments}` reply for an unknown io device.
fn io_error_arguments() -> Term {
    Term::tuple(vec![term_atom("error"), term_atom("arguments")])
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
// io:get_line / io:get_chars -- input BIFs
// ---------------------------------------------------------------------------
//
// `io:get_line/1,2` and `io:get_chars/2,3` send an `{io_request, ...}`
// message to the caller's group leader and block until the GL replies with
// `{io_reply, ReplyAs, Data}`. Data is a string charlist, binary, `eof`, or
// `{error, Reason}`. DREAM returns the reply as-is (no conversion).
//
// With no distinct group leader there is no input route, so return `eof`.
// This matches OTP's noshell group (`lib/kernel/src/group.erl` dumb/3 state)
// and the `dreamvm_user_io` no-TTY server.
//
// For a live local GL: send `{io_request, From, ReplyAs, Request}` and
// trap via `IoReplyPassthrough`. The GL (dreamvm_user_io or a custom
// io_server) replies `{io_reply, ReplyAs, Data}`, which fires the reply-slot
// in `ProcessTable::send_with_token`. The future resolves with Data.
//
// For a remote GL: ROUTE the io_request over distribution and trap for the
// remote GL's `{io_reply, Ref, Data}`, symmetric with the remote OUTPUT path
// (`send_io_request_to_pid`'s `!is_local` branch). Returns the remote reply
// Data verbatim (`Passthrough` mode); a GL death / disconnect resolves to
// `{error, terminated}` (the F11 DOWN path). A non-distributed node degrades
// to immediate `eof` (it can never reply).
//
// OTP source:
//   lib/stdlib/src/io.erl::get_line/{1,2} -- `request(Io, {get_line, unicode, Prompt})`
//   lib/stdlib/src/io.erl::get_chars/{2,3} -- `request(Io, {get_chars, unicode, Prompt, N})`
//   lib/stdlib/src/io.erl::execute_request/3 -- the send + receive shape.
//   lib/kernel/src/group.erl -- dumb/3 state: `{io_request, _, ReplyAs, {get_line,_,_}} ->
//     reply(ReplyAs, eof)` when shell == noshell.

/// Send a `{get_line, unicode, Prompt}` or `{get_chars, unicode, Prompt, N}`
/// io_request to the caller's group leader and trap-wait for the reply.
///
/// Returns:
///   - `NativeOutcome::Return(eof)` if there is no custom group leader,
///     or the GL is remote on a non-distributed node (can never reply).
///   - `NativeOutcome::Trap(future)` if the GL is a live local process OR a remote
///     io-server reachable over distribution. The future resolves with the
///     reply data (`Passthrough`) once the GL replies, or `{error, terminated}`
///     if the GL dies first.
///   - `NativeOutcome::Return(eof)` (dead local GL fallback) if a LOCAL GL exists in
///     the table but `deliver_send` finds it exited.
///
/// `request_inner` is the tuple to place in position 4 of the io_request
/// envelope, e.g. `{get_line, unicode, Prompt}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn send_input_request(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
    request_inner: Term,
) -> Result<NativeOutcome, Exception> {
    let device = resolve_gl_device(caller, table);
    match device {
        // No custom group leader: there is no input route, so return eof.
        // PrimFileFd is never produced by resolve_gl_device (only by
        // classify_device for explicit device args), so it is treated as
        // the no-input fast path here.
        Device::Stdout | Device::Stderr | Device::PrimFileFd(_) => {
            Ok(NativeOutcome::Return(term_atom("eof")))
        }
        Device::IoServer(gl_pid) => {
            let is_local_gl = gl_pid.local_parts(table.identity_domain()).is_some();

            if !is_local_gl {
                // Remote GL: ROUTE the input io_request to the remote group
                // leader and await its `{io_reply, Ref, Data}`, symmetric with
                // the remote OUTPUT arm (`send_io_request_to_pid`'s `!is_local`
                // branch) and OTP `io.erl::execute_request/3`. The prior
                // fire-and-forget `eof` was the input twin of the remote
                // `io:format` divergence: it short-circuited `eof` WITHOUT asking
                // the remote GL, so a remote GL that HAS input (a custom remote
                // io_server, or an `-remsh` terminal whose user_drv reads a tty)
                // got swallowed -- OTP returns the routed reply Data (charlist /
                // binary / `eof` / `{error, Reason}`) verbatim.
                //
                // `Passthrough` is the right reply mode (an input request, not an
                // `o_request`): an `{error, _}` reply is returned as a VALUE, not
                // raised, and a GL death / node disconnect resolves the trap with
                // `{error, terminated}` via the F11 DOWN path -- exactly OTP's
                // `execute_request/3` DOWN arm for input. `send_io_request_to_pid`
                // already carries the full remote machinery (dist send, dist
                // monitor, reply-slot localization); delegating keeps the one
                // copy of it. A non-distributed node can never round-trip the
                // reply, so degrade to the historical immediate `eof` (input's
                // safe answer) rather than trap the caller forever.
                if !crate::lifecycle::is_alive_override() {
                    return Ok(NativeOutcome::Return(term_atom("eof")));
                }
                let gl_term = Term::pid(gl_pid);
                return send_io_request_to_pid(
                    caller,
                    &gl_term,
                    request_inner,
                    IoReplyMode::Passthrough,
                    table,
                );
            }

            // Local GL: synchronous round-trip via trap future.
            let (erl_ref, reply_as_term) = fresh_reply_ref(table);

            let from_term = Term::pid(caller.clone());
            let msg = Term::tuple(vec![
                term_atom("io_request"),
                from_term,
                reply_as_term,
                request_inner,
            ]);

            let gl_term = Term::pid(gl_pid);
            let delivered = deliver_io_request_to_local_pid(caller, &gl_term, msg, table);

            if !delivered {
                // GL is dead: no reply can arrive. Treat as eof (matches
                // OTP's `{error, terminated}` -> caller's `receive` never
                // fires; DREAM degrades to eof rather than hanging).
                return Ok(NativeOutcome::Return(term_atom("eof")));
            }

            // Register the reply-slot.
            let slot: dreamvm_process::IoReplyCell = Arc::new(Mutex::new(None));
            let caller_key =
                local_pid_key(caller, table).ok_or_else(Exception::badarg_no_interner)?;
            table.register_io_reply_waiter(&caller_key, erl_ref.clone(), Arc::clone(&slot));

            let fut: IoReplyFuture = Box::pin(IoReplyPassthrough { slot });

            Ok(NativeOutcome::Trap(fut))
        }
    }
}

/// Send an input `{io_request, ...}` to an explicit `IoDevice`, used by the
/// arity-N input BIFs (`io:get_line/2`, `io:get_chars/3`, ...) that take a
/// device argument.
///
/// When the device is an explicit local Pid (e.g. a `file_io_server` returned
/// by `file:open/2`), the request is routed directly to that Pid and the BIF
/// traps on the `{io_reply, ReplyAs, Reply}` round-trip -- matching OTP's
/// `io:request(Pid, ...) -> execute_request -> send {io_request, ...}`. A remote
/// or dead device degrades to `eof` (the BEAM-compat safe answer). For
/// `standard_io` / `user` / atom devices (any non-Pid term), the request falls
/// through to the group-leader routing in [`send_input_request`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn send_input_request_to_device(
    caller: &Pid,
    device: &Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
    request_inner: Term,
) -> Result<NativeOutcome, Exception> {
    if let ReprView::Pid(device_pid) = device.view() {
        let is_local = device_pid.local_parts(table.identity_domain()).is_some();
        if !is_local {
            // Remote device: distributed I/O is deferred; degrade to eof.
            return Ok(NativeOutcome::Return(term_atom("eof")));
        }

        // Local device Pid: standard io_request round-trip (same protocol as
        // the local GL path in send_input_request's IoServer arm).
        let (erl_ref, reply_as_term) = fresh_reply_ref(table);
        let from_term = Term::pid(caller.clone());
        let msg = Term::tuple(vec![
            term_atom("io_request"),
            from_term,
            reply_as_term,
            request_inner,
        ]);
        let delivered = deliver_io_request_to_local_pid(caller, device, msg, table);

        if !delivered {
            // Device Pid is dead: return eof (OTP: {error, terminated}).
            return Ok(NativeOutcome::Return(term_atom("eof")));
        }

        let slot: dreamvm_process::IoReplyCell = Arc::new(Mutex::new(None));
        let caller_key = local_pid_key(caller, table).ok_or_else(Exception::badarg_no_interner)?;
        table.register_io_reply_waiter(&caller_key, erl_ref.clone(), Arc::clone(&slot));
        let fut: IoReplyFuture = Box::pin(IoReplyPassthrough { slot });
        return Ok(NativeOutcome::Trap(fut));
    }

    // standard_io / user / atoms -> the caller's group leader.
    send_input_request(caller, table, request_inner)
}

// --- io:get_line/{1,2} ------------------------------------------------------

/// `io:get_line/1` -- read a line from the calling process's group leader.
///
/// OTP: `get_line(Prompt) -> get_line(default_input(), Prompt)` where
/// `default_input() = group_leader()`. Sends `{io_request, self(), Ref,
/// {get_line, unicode, Prompt}}` and waits for `{io_reply, Ref, Data}`.
/// Returns `Data` (a string | binary) or `eof`.
///
/// OTP source: `lib/stdlib/src/io.erl` `get_line/1,2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "get_line",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_get_line_1(
    caller: &Pid,
    prompt: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let request_inner = Term::tuple(vec![term_atom("get_line"), term_atom("unicode"), prompt]);
    send_input_request(caller, table, request_inner)
}

/// `io:get_line/2` -- read a line from IoDevice, prompting with Prompt.
///
/// `standard_io` / `user` / atoms resolve to the caller's group leader.
/// A Pid device (e.g. a `file_io_server` process returned by `file:open/2`)
/// is used directly: sends `{io_request, From, ReplyAs, {get_line, unicode,
/// Prompt}}` to the Pid and traps on `{io_reply, ReplyAs, Reply}`.
///
/// OTP source: `lib/stdlib/src/io.erl` `get_line/2` ->
/// `request(Pid, {get_line, unicode, Prompt})` -> `execute_request/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "get_line",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_get_line_2(
    caller: &Pid,
    device: Term,
    prompt: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let request_inner = Term::tuple(vec![term_atom("get_line"), term_atom("unicode"), prompt]);
    send_input_request_to_device(caller, &device, table, request_inner)
}

// --- io:get_chars/{2,3} -----------------------------------------------------

/// `io:get_chars/2` -- read N characters from the calling process's GL.
///
/// OTP: `get_chars(Prompt, N) -> get_chars(default_input(), Prompt, N)`.
/// Sends `{io_request, self(), Ref, {get_chars, unicode, Prompt, N}}` and
/// waits for `{io_reply, Ref, Data}`. Returns `Data` or `eof`.
///
/// `N` must be a non-negative integer (OTP guard: `is_integer(N), N >= 0`).
/// Non-integer or negative N raises `error:badarg`.
///
/// OTP source: `lib/stdlib/src/io.erl` `get_chars/2,3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "get_chars",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_get_chars_2(
    caller: &Pid,
    prompt: Term,
    count: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    check_get_chars_count(&count)?;
    let request_inner = Term::tuple(vec![
        term_atom("get_chars"),
        term_atom("unicode"),
        prompt,
        count,
    ]);
    send_input_request(caller, table, request_inner)
}

/// Apply `io:get_chars/2,3`'s head guard `is_integer(N), N >= 0`.
///
/// A bignum satisfies `is_integer/1`, so the count travels to the io server
/// unchanged and `io_lib:collect_chars/4` stops at end of input; nothing
/// downstream needs it to fit a machine word. Anything else -- a negative
/// integer, a float, a non-number -- matches no `get_chars` clause, so the
/// failure is `function_clause` rather than `badarg`.
///
/// Probed on the pinned OTP 29.0.5 with an exhausted device:
/// `io:get_chars(standard_io, '', 1 bsl 62)` is `eof`, and
/// `io:get_chars(standard_io, '', -1)` raises `function_clause`.
///
/// OTP source: `lib/stdlib/src/io.erl`
/// `get_chars(Io, Prompt, N) when is_integer(N), N >= 0`.
fn check_get_chars_count(count: &Term) -> Result<(), Exception> {
    match count.view() {
        ReprView::Int(n) if n >= 0 => Ok(()),
        ReprView::BigInt(b) if b.sign() != num_bigint::Sign::Minus => Ok(()),
        _ => Err(Exception::function_clause_no_interner()),
    }
}

/// `io:get_chars/3` -- read N characters from IoDevice, prompting with Prompt.
///
/// OTP source: `lib/stdlib/src/io.erl` `get_chars/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "get_chars",
    arity = 3,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_get_chars_3(
    caller: &Pid,
    device: Term,
    prompt: Term,
    count: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    check_get_chars_count(&count)?;
    let request_inner = Term::tuple(vec![
        term_atom("get_chars"),
        term_atom("unicode"),
        prompt,
        count,
    ]);
    // Route to the explicit device: an explicit Pid device (a file_io_server
    // from file:open/2) gets the io_request directly; standard_io / atoms fall
    // through to the caller's group leader. Previously the device argument was
    // ignored and every request went to the GL, so io:get_chars on a file
    // device wrongly returned `eof` (the GL had no bytes to give).
    send_input_request_to_device(caller, &device, table, request_inner)
}

// ---------------------------------------------------------------------------
// io:rows/0,1 and io:columns/0,1 -- terminal geometry BIFs
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/io.erl::rows/0,1` and `columns/0,1`.
// In OTP, these send `{get_geometry, rows|columns}` to the group leader and
// return `{ok, N}` when the io_server is a real terminal, or `{error, enotsup}`
// otherwise. DREAM sends the same request through the existing io_request trap
// path, then wraps a positive integer as `{ok, N}`. A missing, self, or
// non-terminal device returns `{error, enotsup}`.
//
// OTP type specs:
//   rows()  -> {ok, pos_integer()} | {error, enotsup}.
//   rows(IoDevice) -> {ok, pos_integer()} | {error, enotsup}.
//   columns()  -> {ok, pos_integer()} | {error, enotsup}.
//   columns(IoDevice) -> {ok, pos_integer()} | {error, enotsup}.

fn enotsup_tuple() -> Term {
    // Build {error, enotsup}.
    let error = Term::atom(erly_symbols::Atom::from_utf8(b"error").expect("error is valid atom"));
    let enotsup =
        Term::atom(erly_symbols::Atom::from_utf8(b"enotsup").expect("enotsup is valid atom"));
    Term::tuple(vec![error, enotsup])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn request_geometry(
    caller: &Pid,
    device: &Term,
    what: &str,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let target = match device.view() {
        ReprView::Pid(pid) if pid != caller => Some(device.clone()),
        ReprView::Pid(_) => None,
        ReprView::Atom(atom) if atom.atom().as_str() == "standard_io" => {
            match resolve_gl_device(caller, table) {
                Device::IoServer(pid) if &pid != caller => Some(Term::pid(pid)),
                _ => None,
            }
        }
        ReprView::Atom(atom) => match table.whereis_name(atom) {
            Some(dreamvm_process::RegName::Pid(pid)) if pid != *caller => {
                table.resident_pid(&pid).map(Term::pid)
            }
            _ => None,
        },
        _ => None,
    };

    let Some(target) = target else {
        return Ok(NativeOutcome::Return(enotsup_tuple()));
    };
    let request = Term::tuple(vec![term_atom("get_geometry"), term_atom(what)]);
    send_io_request_to_pid(caller, &target, request, IoReplyMode::Geometry, table)
}

/// `io:rows/0` -- ask the caller's group leader for terminal height.
///
/// OTP source: `lib/stdlib/src/io.erl::rows/0` -- sends `{get_geometry, rows}`
/// to the group leader and returns `{ok, N}` for a real tty, `{error, enotsup}`
/// otherwise.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "rows",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_rows_0(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    request_geometry(caller, &term_atom("standard_io"), "rows", table)
}

/// `io:rows/1` -- ask `device` for terminal height.
///
/// OTP source: `lib/stdlib/src/io.erl::rows/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "rows",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_rows_1(
    caller: &Pid,
    device: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    request_geometry(caller, &device, "rows", table)
}

/// `io:columns/0` -- ask the caller's group leader for terminal width.
///
/// OTP source: `lib/stdlib/src/io.erl::columns/0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "columns",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_columns_0(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    request_geometry(caller, &term_atom("standard_io"), "columns", table)
}

/// `io:columns/1` -- ask `device` for terminal width.
///
/// OTP source: `lib/stdlib/src/io.erl::columns/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "io",
    name = "columns",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_io_columns_1(
    caller: &Pid,
    device: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    request_geometry(caller, &device, "columns", table)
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
// the POSIX `isatty(3)` syscall and reports its outcome three ways, per
// the OTP type spec (`isatty(stdin | stdout | stderr | tty()) ->
// boolean() | ebadf`).

/// `prim_tty:isatty/1` -- query whether a file descriptor is a terminal.
///
/// `stdin` / `stdout` / `stderr` answer `true` when the descriptor is a
/// terminal, `false` when the query fails with `ENOTTY` or `EINVAL`, and the
/// bare atom `ebadf` for any other errno -- a closed or otherwise invalid
/// descriptor. Any other argument raises `badarg`.
///
/// Two details that a plain `IsTerminal` reading gets wrong, both taken from
/// `isatty_nif` directly:
///
/// - The result is three-way, not two-way. `isatty(3)` is `tcgetattr` plus an
///   errno test, and `std::io::IsTerminal` collapses every failure to `false`,
///   so a closed descriptor reported `false` where OTP reports `ebadf`. This
///   queries `tcgetattr` and reads the errno itself.
/// - An unrecognised argument is `badarg`, not `ebadf`. OTP resolves it
///   through `tty_get_fd`, which matches only the three atoms, and the NIF
///   falls through to `enif_make_badarg`. `ebadf` is reserved for a
///   descriptor that was named correctly and turned out to be unusable.
///
/// Probed on the pinned OTP 29.0.5: `prim_tty:isatty(bogus)`,
/// `prim_tty:isatty(0)` and `prim_tty:isatty(<<>>)` all raise `badarg`.
///
/// OTP source: `lib/kernel/src/prim_tty.erl:isatty/1` (NIF stub);
/// `erts/emulator/nifs/common/prim_tty_nif.c::isatty_nif` and `tty_get_fd`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "isatty", arity = 1, cost = 1)]
pub fn bif_prim_tty_isatty(fd: Term) -> Result<Term, Exception> {
    let borrowed = match fd.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "stdin" => rustix::stdio::stdin(),
            "stdout" => rustix::stdio::stdout(),
            "stderr" => rustix::stdio::stderr(),
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    let result: &[u8] = match rustix::termios::tcgetattr(borrowed) {
        Ok(_) => b"true",
        Err(rustix::io::Errno::NOTTY | rustix::io::Errno::INVAL) => b"false",
        Err(_) => b"ebadf",
    };
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(result).expect("isatty result is a valid atom"),
    ))
}

/// Query OTP's three standard descriptor names without detaching the argument.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "isatty", arity = 1, cost = 1)]
pub fn bif_prim_tty_isatty_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let descriptor = match args.with_term_ref(0, |value| {
        match value.as_atom().as_ref().map(erly_symbols::Atom::as_str) {
            Some("stdin") => Some(0),
            Some("stdout") => Some(1),
            Some("stderr") => Some(2),
            _ => None,
        }
    }) {
        Ok(Some(descriptor)) => descriptor,
        Ok(None) => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::Badarg)
                .expect("invalid isatty descriptor leaves a terminal");
        }
        Err(_) => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
                .expect("invalid isatty projection leaves a terminal");
        }
    };
    let borrowed = match descriptor {
        0 => rustix::stdio::stdin(),
        1 => rustix::stdio::stdout(),
        _ => rustix::stdio::stderr(),
    };
    let name = match rustix::termios::tcgetattr(borrowed) {
        Ok(_) => "true",
        Err(rustix::io::Errno::NOTTY | rustix::io::Errno::INVAL) => "false",
        Err(_) => "ebadf",
    };
    match call.return_atom(args, erly_symbols::Atom::known(name)) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected isatty result leaves a terminal"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_term::Term;

    use super::*;

    // --- device-encoding helper -------------------------------------------

    #[test]
    fn encode_latin1_downcodes_and_escapes() {
        // ASCII unchanged.
        assert_eq!(encode_for_device("ok", OutputEncoding::Latin1), b"ok");
        // Codepoint 233 (e-acute) -> single latin1 byte 0xE9, NOT UTF-8.
        assert_eq!(
            encode_for_device("h\u{00e9}llo", OutputEncoding::Latin1),
            vec![b'h', 0xE9, b'l', b'l', b'o']
        );
        // Codepoint > 255 -> `\x{HEX}` escape (uppercase, no padding), as OTP
        // emits for `~ts` of the Euro sign to a latin1 device.
        assert_eq!(
            encode_for_device("h\u{20ac}l", OutputEncoding::Latin1),
            b"h\\x{20AC}l".to_vec()
        );
    }

    #[test]
    fn encode_unicode_is_utf8() {
        assert_eq!(
            encode_for_device("h\u{00e9}llo", OutputEncoding::Unicode),
            "h\u{00e9}llo".as_bytes().to_vec()
        );
        assert_eq!(
            encode_for_device("h\u{20ac}l", OutputEncoding::Unicode),
            "h\u{20ac}l".as_bytes().to_vec()
        );
    }

    // --- list / string builders -------------------------------------------

    /// Build an Erlang string (char-code list) from a Rust &str.
    fn estr(s: &str) -> Term {
        let mut acc = Term::nil();
        for c in s.chars().rev() {
            acc = Term::cons(Term::from(c as i64), acc);
        }
        acc
    }

    /// Build a proper Erlang list from a Vec of terms.
    fn elist(items: Vec<Term>) -> Term {
        let mut acc = Term::nil();
        for it in items.into_iter().rev() {
            acc = Term::cons(it, acc);
        }
        acc
    }

    #[test]
    fn o_request_device_error_preserves_public_frame_args_and_eep54_cause() {
        let original_args = elist(vec![estr("~tc"), elist(vec![Term::from(-1_i64)])]);
        let context = ORequestContext {
            function: "format".to_owned(),
            original_args: dreamvm_term::OffHeapTerm::detach(&original_args),
        };
        let exception = o_request_exception(&context, &atom("format"));

        assert_eq!(exception.value, atom("badarg"));
        assert_eq!(
            exception.synthetic_top_frame.as_deref(),
            Some(&(atom("io"), atom("format"), original_args))
        );
        let expected_info = Term::map_from_pairs(vec![
            (
                atom("cause"),
                Term::tuple(vec![atom("device"), atom("format")]),
            ),
            (atom("module"), atom("erl_stdlib_errors")),
        ]);
        assert_eq!(
            exception.top_frame_error_info.as_deref(),
            Some(&expected_info)
        );
    }

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn fmt(f: &str, args: Vec<Term>) -> Result<String, Exception> {
        format_to_string(&estr(f), &elist(args))
    }

    /// Render under an explicit host [`PrintableRange`], bypassing VM settings.
    /// Lets the `+pc` differential tests pin both ranges without
    /// mutating shared state (and thus without serialising against other tests).
    fn fmt_range(f: &str, args: Vec<Term>, range: PrintableRange) -> Result<String, Exception> {
        render_with_range(&estr(f), &elist(args), range)
    }

    // Serialises direct tests that read or write the standalone fallback
    // settings. Production schedulers each install their own VM handle.
    // Range-independent formatting tests do not touch the fallback and need no
    // lock. `into_inner` shrugs off a poisoned lock so one panicking test does
    // not cascade-fail the rest (the original panic is the real signal).
    static RANGE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn lock_range() -> std::sync::MutexGuard<'static, ()> {
        RANGE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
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
        let tuple = Term::tuple(vec![atom("ok"), Term::from(1i64)]);
        assert_eq!(fmt("~p", vec![tuple]).unwrap(), "{ok,1}");
    }

    #[test]
    fn tilde_p_printable_list_renders_as_string() {
        // A printable char-code list renders as a quoted string under ~p.
        assert_eq!(fmt("~p", vec![estr("hi")]).unwrap(), "\"hi\"");
    }

    #[test]
    fn tilde_p_printable_range_is_latin1() {
        // OTP's `~p` uses the host `printable_range` (default `latin1`,
        // verified against OTP 29.0.5) to decide string-vs-list: a list
        // renders as a string ONLY if every element is a printable latin1
        // char (0x20..=0x7E, 0xA0..=0xFF, plus \t\n\v\f\r\b\e). A codepoint
        // above 0xFF keeps the list as `[N]`. The pre-fix heuristic rendered
        // any valid-codepoint list as a string (`[256]` -> "Ā").
        let _guard = lock_range();
        let l = |xs: Vec<i64>| elist(xs.into_iter().map(Term::from).collect());

        // Non-latin1 codepoints stay integer lists.
        assert_eq!(fmt("~p", vec![l(vec![256])]).unwrap(), "[256]");
        assert_eq!(fmt("~p", vec![l(vec![97, 776])]).unwrap(), "[97,776]");
        assert_eq!(fmt("~p", vec![l(vec![1024])]).unwrap(), "[1024]");

        // Plain ASCII still a string.
        assert_eq!(fmt("~p", vec![estr("hello")]).unwrap(), "\"hello\"");

        // Control codes outside the named-escape set -> list.
        assert_eq!(fmt("~p", vec![l(vec![0])]).unwrap(), "[0]");
        assert_eq!(fmt("~p", vec![l(vec![31])]).unwrap(), "[31]");

        // Named-escape controls (tab/nl/cr) ARE printable -> escaped string.
        assert_eq!(
            fmt("~p", vec![l(vec![9, 10, 13])]).unwrap(),
            "\"\\t\\n\\r\""
        );

        // Latin1 high range 0xA0..=0xFF IS printable latin1 -> string.
        assert_eq!(
            fmt("~p", vec![l(vec![160, 255])]).unwrap(),
            "\"\u{a0}\u{ff}\""
        );

        // `~tp` (unicode modifier) is also latin1 under the default range.
        assert_eq!(fmt("~tp", vec![l(vec![256])]).unwrap(), "[256]");
    }

    #[test]
    fn io_printable_range_returns_latin1() {
        // OTP default (+pc latin1, verified against OTP 29.0.5); the BIF must
        // not return `unicode`, or the `~tp`/Inspect paths that consult it
        // diverge from C BEAM. `_inner` is the macro-generated plain-fn body.
        let _guard = lock_range();
        assert_eq!(bif_io_printable_range_0_inner().unwrap(), atom("latin1"));
    }

    // --- ~s ---------------------------------------------------------------

    #[test]
    fn tilde_s_string_list() {
        assert_eq!(fmt("~s", vec![estr("hello")]).unwrap(), "hello");
    }

    #[test]
    fn tilde_s_binary() {
        let bin = Term::binary(b"world".to_vec());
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
            Term::binary(b"de".to_vec()),
        ]);
        assert_eq!(fmt("~s", vec![nested]).unwrap(), "abcde");
    }

    // --- ~ts / ~tc / ~tp unicode-translation modifier ---------------------
    //
    // These pin the range-INDEPENDENT unicode behaviour of the `t` modifier
    // (string/char OUTPUT of codepoints > 0xFF), all verified end-to-end
    // against OTP 29.0.5 via `escript`. The `t` modifier on `~s`/`~c` emits
    // the codepoints as-is regardless of `printable_range`; only the `~tp`
    // string-vs-LIST *detection* heuristic consults `printable_range` (see
    // `tilde_tp_unicode_codepoints_are_latin1_under_default_range` below).

    #[test]
    fn tilde_ts_emits_unicode_codepoints() {
        // ~ts of [955, 956] (greek lambda+mu) renders the codepoints
        // literally -- NOT escaped, NOT latin1-downcoded (that is the
        // device-encoding layer's job, not the formatter's).
        let l = elist(vec![Term::from(955i64), Term::from(956i64)]);
        assert_eq!(fmt("~ts", vec![l]).unwrap(), "\u{3bb}\u{3bc}");
    }

    #[test]
    fn tilde_ts_emits_unicode_binary() {
        // ~ts of a UTF-8 binary decodes to the codepoints.
        let bin = Term::binary("\u{3bb}\u{3bc}".as_bytes().to_vec());
        assert_eq!(fmt("~ts", vec![bin]).unwrap(), "\u{3bb}\u{3bc}");
    }

    #[test]
    fn tilde_tc_emits_unicode_char() {
        // ~tc of a single codepoint > 0xFF emits it literally.
        assert_eq!(fmt("~tc", vec![Term::from(955i64)]).unwrap(), "\u{3bb}");
        // ~3tc replicates the char to the field width.
        assert_eq!(
            fmt("~3tc", vec![Term::from(955i64)]).unwrap(),
            "\u{3bb}\u{3bb}\u{3bb}"
        );
    }

    #[test]
    fn tilde_tc_rejects_non_scalar_output_at_the_string_boundary() {
        for invalid in [-1_i64, 0xD800, 0x110000] {
            assert!(
                fmt("~tc", vec![Term::from(invalid)]).is_err(),
                "invalid unicode scalar {invalid} must be badarg"
            );
        }
    }

    #[test]
    fn tilde_tp_unicode_codepoints_are_latin1_under_default_range() {
        // The `t` modifier does NOT widen the printable range on its own.
        // Under the OTP default `printable_range` (latin1), `~tp` of a list
        // of codepoints > 0xFF stays a LIST -- string detection only widens
        // to the full unicode range under a runtime `+pc unicode`. Verified vs
        // OTP 29.0.5: `+pc latin1` (default) -> `[955,956]`; `+pc unicode` ->
        // "\x{3BB}..". The `+pc unicode` widening is exercised by
        // `tilde_tp_widens_to_string_under_unicode_range` below.
        let _guard = lock_range();
        let l = elist(vec![Term::from(955i64), Term::from(956i64)]);
        assert_eq!(fmt("~tp", vec![l]).unwrap(), "[955,956]");

        // Latin1-range codepoints (0xA0..=0xFF) DO render as a string under
        // ~tp even at the default range -- they are printable latin1.
        let l2 = elist(vec![Term::from(200i64), Term::from(201i64)]);
        assert_eq!(fmt("~tp", vec![l2]).unwrap(), "\"\u{c8}\u{c9}\"");
    }

    // --- +pc unicode printable range (differential vs OTP 29.0.5) ----------
    //
    // Verified at the pure `io_lib:format/2` level (the layer erly mirrors;
    // device-encoding escaping is a separate stage):
    //   +pc unicode  io_lib:format("~tp",[[945,946]]) -> [34,945,946,34] = "αβ"
    //   +pc latin1   io_lib:format("~tp",[[945,946]]) -> "[945,946]"
    //   +pc unicode  io_lib:format("~p", [[945,946]]) -> "[945,946]"  (plain ~p
    //                                                     ignores the range)
    // The list path only; binary `~tp` under +pc unicode is a separate
    // pre-existing erly gap and is deliberately not exercised here.

    #[test]
    fn tilde_tp_widens_to_string_under_unicode_range() {
        // `~tp` of a Unicode-printable codepoint list renders as a quoted string
        // when the host range is `unicode` -- the `+pc unicode` widening. Greek
        // alpha (945) + beta (946) are printable Unicode but not Latin-1.
        let greek = || elist(vec![Term::from(945i64), Term::from(946i64)]);

        // Unicode range: detected as a string, codepoints emitted literally.
        assert_eq!(
            fmt_range("~tp", vec![greek()], PrintableRange::Unicode).unwrap(),
            "\"\u{3b1}\u{3b2}\""
        );
        // Latin1 range (the default): stays an integer list.
        assert_eq!(
            fmt_range("~tp", vec![greek()], PrintableRange::Latin1).unwrap(),
            "[945,946]"
        );
        // Plain `~p` ALWAYS ignores the range -- list even under unicode.
        assert_eq!(
            fmt_range("~p", vec![greek()], PrintableRange::Unicode).unwrap(),
            "[945,946]"
        );
    }

    #[test]
    fn printable_range_current_vm_round_trip() {
        // The current VM setting drives both `io:printable_range/0` and the
        // wired `format_to_string` path (what the BIF bodies call). Standalone
        // tests share the fallback setting, so restore latin1 before releasing
        // the lock and avoid disturbing default-asserting siblings.
        let _guard = lock_range();
        let greek = || elist(vec![Term::from(945i64), Term::from(946i64)]);

        set_printable_range_unicode(true);
        assert_eq!(bif_io_printable_range_0_inner().unwrap(), atom("unicode"));
        assert_eq!(fmt("~tp", vec![greek()]).unwrap(), "\"\u{3b1}\u{3b2}\"");
        // Plain ~p still ignores the range under the Unicode VM setting.
        assert_eq!(fmt("~p", vec![greek()]).unwrap(), "[945,946]");

        set_printable_range_unicode(false);
        assert_eq!(bif_io_printable_range_0_inner().unwrap(), atom("latin1"));
        assert_eq!(fmt("~tp", vec![greek()]).unwrap(), "[945,946]");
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
        let bin = Term::binary(b"~w!".to_vec());
        assert_eq!(
            format_to_string(&bin, &elist(vec![Term::from(7i64)])).unwrap(),
            "7!"
        );
    }

    #[test]
    fn atom_format_is_badarg() {
        // The deprecated io:format(atom) form: non-string/binary Format.
        assert!(format_to_string(&atom("hello"), &Term::nil()).is_err());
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

    // --- resource / socket terms ------------------------------------------
    //
    // OTP: sockets are ports; `io:format("~p", [Socket])` prints `#Port<0.N>`.
    // DREAM models sockets as `Repr::Resource`. The printer must NOT raise
    // badarg -- it must emit a `#Port<N>` shaped string (OTP-faithful) instead
    // of propagating the ETF-serialisation failure from `dream_to_etf`.
    //
    // Differential oracle verification:
    //   `mise exec erlang -- erl -noshell -eval \
    //    'P=open_port({fd,0,1},[eof]),io:format("~p~n",[P]),erlang:halt().'`
    //   -> prints `#Port<0.3>`
    // OTP source: io_lib.erl::write1/4 `is_port` guard ->
    //   `erlang:port_to_list(Term)` returns "#Port<0.N>".

    #[test]
    fn tilde_p_on_resource_term_does_not_raise_badarg() {
        // Failing test (pre-fix): collect_etf_args returns None for a Resource
        // term because dream_to_etf rejects resources as non-ETF.
        // Post-fix: must succeed and produce a #Port<N>-shaped string.
        use dreamvm_term::{ErasedResource, ResourceRef};
        use std::any::Any;
        use std::sync::Arc;

        struct DummySocket;
        impl ErasedResource for DummySocket {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let rref = ResourceRef::from_erased(
            Arc::new(DummySocket) as Arc<dyn ErasedResource>,
            "dreamvm_bif_inet::resource::DummySocket",
        );
        let socket_term = Term::resource(rref);

        // Must not return Err (was: badarg because Resource is not ETF).
        let result = fmt("~p", vec![socket_term]);
        assert!(
            result.is_ok(),
            "~p on a resource term must not raise badarg; got: {result:?}"
        );

        let s = result.unwrap();
        // Must be OTP-shaped: starts with `#Port<` and ends with `>`.
        assert!(
            s.starts_with("#Port<") && s.ends_with('>'),
            "resource printed as `{s}`, expected `#Port<N>` shape"
        );
    }

    #[test]
    fn tilde_w_on_resource_term_does_not_raise_badarg() {
        // Same contract for ~w (write, non-pretty).
        use dreamvm_term::{ErasedResource, ResourceRef};
        use std::any::Any;
        use std::sync::Arc;

        struct DummySocket;
        impl ErasedResource for DummySocket {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let rref = ResourceRef::from_erased(
            Arc::new(DummySocket) as Arc<dyn ErasedResource>,
            "dreamvm_bif_inet::resource::DummySocket",
        );
        let socket_term = Term::resource(rref);

        let result = fmt("~w", vec![socket_term]);
        assert!(
            result.is_ok(),
            "~w on a resource term must not raise badarg; got: {result:?}"
        );
        let s = result.unwrap();
        assert!(
            s.starts_with("#Port<") && s.ends_with('>'),
            "resource printed as `{s}`, expected `#Port<N>` shape"
        );
    }

    #[test]
    fn tilde_p_on_resource_in_tuple_does_not_raise_badarg() {
        // Resource nested inside a tuple (common real-world pattern:
        // {ok, Socket} where Socket is a resource).
        use dreamvm_term::{ErasedResource, ResourceRef};
        use std::any::Any;
        use std::sync::Arc;

        struct DummySocket;
        impl ErasedResource for DummySocket {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let rref = ResourceRef::from_erased(
            Arc::new(DummySocket) as Arc<dyn ErasedResource>,
            "dreamvm_bif_inet::resource::DummySocket",
        );
        let socket_term = Term::resource(rref);
        let tuple = Term::tuple(vec![atom("ok"), socket_term]);

        let result = fmt("~p", vec![tuple]);
        assert!(
            result.is_ok(),
            "~p on {{ok, Resource}} must not raise badarg; got: {result:?}"
        );
        let s = result.unwrap();
        assert!(
            s.contains("#Port<"),
            "tuple with resource printed as `{s}`, expected to contain `#Port<`"
        );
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
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        (table, caller)
    }

    /// Build a proper Erlang list of items.
    fn elist(items: Vec<Term>) -> Term {
        let mut acc = Term::nil();
        for it in items.into_iter().rev() {
            acc = Term::cons(it, acc);
        }
        acc
    }

    /// Walk a proper list and return its elements as a Vec.
    fn from_list(list: &Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut cur = list;
        loop {
            match cur.view() {
                ReprView::Nil => return out,
                ReprView::Cons(cell_h, cell_t) => {
                    out.push(cell_h.clone());
                    cur = cell_t;
                }
                _ => return out,
            }
        }
    }

    /// Find the {Key, Value} pair for `key` in a getopts reply list.
    fn lookup_opt(reply: &Term, key: &str) -> Option<Term> {
        for entry in from_list(reply) {
            if let ReprView::Tuple(t) = entry.view()
                && t.len() == 2
                && let ReprView::Atom(a) = t[0].view()
                && a.atom().as_str() == key
            {
                return Some(t[1].clone());
            }
        }
        None
    }

    /// Unwrap a `Result<NativeOutcome, Exception>` to the inner `Term` for tests.
    /// Panics if the result is a trap (which tests for non-Pid devices never produce).
    fn unwrap_term(r: Result<NativeOutcome, Exception>) -> Term {
        match r.expect("NativeOutcome must be Ok") {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return but got {other:?}"),
        }
    }

    #[test]
    fn io_setopts_2_stores_and_returns_ok() {
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term::tuple(vec![atom("binary"), atom("true")])]);
        let r = unwrap_term(bif_io_setopts_2_inner(
            &caller,
            atom("standard_io"),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(r, atom("ok"));
    }

    #[test]
    fn io_setopts_1_stores_and_returns_ok() {
        let (mut table, caller) = make_table_with_caller();
        let r = unwrap_term(bif_io_setopts_1_inner(
            &caller,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(r, atom("ok"));
    }

    #[test]
    fn setopts_then_getopts_round_trips() {
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term::tuple(vec![atom("binary"), atom("true")])]);
        unwrap_term(bif_io_setopts_1_inner(
            &caller,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        let reply = unwrap_term(bif_io_getopts_1_inner(
            &caller,
            atom("standard_io"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(
            lookup_opt(&reply, "binary"),
            Some(atom("true")),
            "binary should round-trip to true"
        );
    }

    #[test]
    fn getopts_returns_otp_defaults_with_no_setopts() {
        let (mut table, caller) = make_table_with_caller();
        let reply = unwrap_term(bif_io_getopts_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        // OTP-29 `-noshell` non-tty defaults (differential vs C BEAM's
        // `io:getopts()`): echo/line_history/terminal/stdin/stdout/stderr are
        // all `false`; encoding is latin1; log is none.
        assert_eq!(lookup_opt(&reply, "binary"), Some(atom("false")));
        assert_eq!(lookup_opt(&reply, "encoding"), Some(atom("latin1")));
        assert_eq!(lookup_opt(&reply, "echo"), Some(atom("false")));
        assert_eq!(lookup_opt(&reply, "line_history"), Some(atom("false")));
        assert_eq!(lookup_opt(&reply, "log"), Some(atom("none")));
        assert_eq!(lookup_opt(&reply, "expand_fun"), Some(atom("false")));
        // The four terminal-state keys must be present (were omitted before).
        assert_eq!(lookup_opt(&reply, "terminal"), Some(atom("false")));
        assert_eq!(lookup_opt(&reply, "stdin"), Some(atom("false")));
        assert_eq!(lookup_opt(&reply, "stdout"), Some(atom("false")));
        assert_eq!(lookup_opt(&reply, "stderr"), Some(atom("false")));
    }

    #[test]
    fn setopts_bare_atom_binary_expands_to_true() {
        // OTP's `proplists:unfold` turns a bare `binary` atom into
        // `{binary, true}` before storage.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![atom("binary")]);
        unwrap_term(bif_io_setopts_1_inner(
            &caller,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        let reply = unwrap_term(bif_io_getopts_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(lookup_opt(&reply, "binary"), Some(atom("true")));
    }

    #[test]
    fn setopts_bare_atom_list_expands_to_binary_false() {
        // OTP's `proplists:substitute_negations([{list, binary}], _)` turns
        // a bare `list` atom into `{binary, false}`.
        let (mut table, caller) = make_table_with_caller();
        // First set binary -> true, then `list` should flip it back to false.
        let opts1 = elist(vec![Term::tuple(vec![atom("binary"), atom("true")])]);
        unwrap_term(bif_io_setopts_1_inner(
            &caller,
            opts1,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        let opts2 = elist(vec![atom("list")]);
        unwrap_term(bif_io_setopts_1_inner(
            &caller,
            opts2,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        let reply = unwrap_term(bif_io_getopts_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(lookup_opt(&reply, "binary"), Some(atom("false")));
    }

    #[test]
    fn setopts_bare_atom_latin1_unicode_become_encoding() {
        // `expand_encoding([latin1])` -> `[{encoding, latin1}]`.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![atom("unicode")]);
        unwrap_term(bif_io_setopts_1_inner(
            &caller,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        let reply = unwrap_term(bif_io_getopts_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(lookup_opt(&reply, "encoding"), Some(atom("unicode")));
    }

    #[test]
    fn setopts_2_known_device_stores_on_caller() {
        // `standard_io` is one of DREAM's recognised per-process devices; it
        // stores opts on the caller and reads them back via getopts.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term::tuple(vec![atom("binary"), atom("true")])]);
        let r = unwrap_term(bif_io_setopts_2_inner(
            &caller,
            atom("standard_io"),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(r, atom("ok"));
        let reply = unwrap_term(bif_io_getopts_1_inner(
            &caller,
            atom("standard_io"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(lookup_opt(&reply, "binary"), Some(atom("true")));
    }

    #[test]
    fn setopts_2_unknown_atom_device_is_error_arguments() {
        // OTP routes io:setopts/2 through request/3, which resolves an atom
        // device via whereis/1 and returns {error, arguments} when no process
        // is registered under that name (io.erl:653-654,1656-1661). An unknown
        // atom device must NOT silently mutate the caller's option store.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term::tuple(vec![atom("binary"), atom("true")])]);
        let r = unwrap_term(bif_io_setopts_2_inner(
            &caller,
            atom("not_a_real_device"),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(
            r,
            Term::tuple(vec![atom("error"), atom("arguments")]),
            "unknown atom device must return {{error, arguments}}"
        );
    }

    #[test]
    fn setopts_pid_returns_the_io_server_reply() {
        use std::future::Future;
        use std::task::{Context, Poll};

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let server_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let server = table
            .resident_pid(&server_erl)
            .expect("spawned server belongs to this process table");

        let NativeOutcome::Trap(mut future) = bif_io_setopts_2_inner(
            &caller,
            Term::pid(server),
            elist(vec![atom("binary")]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("setopts request") else {
            panic!("setopts to a pid must wait for its io_reply");
        };
        let request = table
            .get(&server_erl)
            .and_then(|process| process.inbox.peek_all().into_iter().next())
            .expect("io_server receives setopts");
        let ReprView::Tuple(fields) = request.view() else {
            panic!("io_request must be a tuple");
        };
        let device_error = Term::tuple(vec![atom("error"), atom("enotsup")]);
        let reply = Term::tuple(vec![
            atom("io_reply"),
            fields[2].clone(),
            device_error.clone(),
        ]);
        table.send_with_token(&caller_erl, reply, None);

        let waker = futures_util::task::noop_waker_ref();
        let mut context = Context::from_waker(waker);
        let Poll::Ready(result) = Future::poll(future.as_mut(), &mut context) else {
            panic!("setopts reply must complete the trap");
        };
        assert_eq!(result.expect("setopts reply"), device_error);
    }

    #[test]
    fn getopts_1_unknown_atom_device_is_error_arguments() {
        let (mut table, caller) = make_table_with_caller();
        let r = unwrap_term(bif_io_getopts_1_inner(
            &caller,
            atom("not_a_real_device"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        assert_eq!(
            r,
            Term::tuple(vec![atom("error"), atom("arguments")]),
            "unknown atom device must return {{error, arguments}}"
        );
    }

    #[test]
    fn setopts_malformed_opts_is_badarg() {
        // An integer in the proplist position is neither a recognised atom
        // nor a {Key, Value} 2-tuple.
        let (mut table, caller) = make_table_with_caller();
        let opts = elist(vec![Term::int(42)]);
        let r = bif_io_setopts_1_inner(
            &caller,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert!(r.is_err(), "non-recognised opt entry must be badarg");
    }

    #[test]
    fn setopts_non_list_is_badarg() {
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_setopts_1_inner(
            &caller,
            atom("not_a_list"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert!(r.is_err(), "non-list opts must be badarg");
    }

    #[test]
    fn prim_tty_isatty_stdout_returns_boolean_or_ebadf() {
        let r = bif_prim_tty_isatty_inner(atom("stdout")).unwrap();
        let s = match r.view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            _ => panic!("expected atom, got {:?}", r),
        };
        // Test runners typically have non-tty stdout; either bool is valid.
        assert!(s == "true" || s == "false" || s == "ebadf");
    }

    /// An argument that is not one of the three stream atoms is `badarg`.
    ///
    /// `ebadf` was returned for these, which conflates "you named something
    /// that is not a descriptor" with "the descriptor you named is
    /// unusable". OTP resolves the argument through `tty_get_fd`, which
    /// matches only `stdin` / `stdout` / `stderr`, and the NIF then falls
    /// through to `enif_make_badarg`. Probed on the pinned OTP 29.0.5:
    /// `prim_tty:isatty(bogus)`, `prim_tty:isatty(0)` and
    /// `prim_tty:isatty(<<>>)` all raise `badarg`.
    #[test]
    fn prim_tty_isatty_unknown_atom_is_badarg() {
        let err = bif_prim_tty_isatty_inner(atom("not_a_fd")).expect_err("badarg");
        assert_eq!(err.value, atom("badarg"));
    }

    #[test]
    fn prim_tty_isatty_non_atom_is_badarg() {
        for arg in [Term::int(0), Term::binary(Vec::new()), Term::nil()] {
            let err = bif_prim_tty_isatty_inner(arg.clone()).expect_err("badarg");
            assert_eq!(err.value, atom("badarg"), "prim_tty:isatty({arg:?})");
        }
    }

    // -----------------------------------------------------------------------
    // io:rows and io:columns
    // -----------------------------------------------------------------------
    //
    // OTP source: `lib/stdlib/src/io.erl::rows/0`, `columns/0`.

    #[test]
    fn io_rows_0_without_group_leader_returns_error_enotsup() {
        let (mut table, caller) = make_table_with_caller();
        let r = unwrap_term(bif_io_rows_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(n))
                        if e.atom().as_str() == "error" && n.atom().as_str() == "enotsup" => {}
                    _ => panic!("expected {{error, enotsup}}, got {:?}", r),
                }
            }
            _ => panic!("expected 2-tuple, got {:?}", r),
        }
    }

    #[test]
    fn io_columns_0_without_group_leader_returns_error_enotsup() {
        let (mut table, caller) = make_table_with_caller();
        let r = unwrap_term(bif_io_columns_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(n))
                        if e.atom().as_str() == "error" && n.atom().as_str() == "enotsup" => {}
                    _ => panic!("expected {{error, enotsup}}, got {:?}", r),
                }
            }
            _ => panic!("expected 2-tuple, got {:?}", r),
        }
    }

    #[test]
    fn io_rows_1_returns_error_enotsup_for_non_terminal_device() {
        let (mut table, caller) = make_table_with_caller();
        let r = unwrap_term(bif_io_rows_1_inner(
            &caller,
            atom("standard_io"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        ));
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(n))
                        if e.atom().as_str() == "error" && n.atom().as_str() == "enotsup" => {}
                    _ => panic!("expected {{error, enotsup}}, got {:?}", r),
                }
            }
            _ => panic!("expected 2-tuple, got {:?}", r),
        }
    }

    #[test]
    fn io_columns_0_uses_group_leader_geometry() {
        use std::future::Future;
        use std::task::{Context, Poll};

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");
        table.get_mut(&caller_erl).unwrap().group_leader = Some(gl);
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");

        let NativeOutcome::Trap(mut future) = bif_io_columns_0_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("geometry request") else {
            panic!("geometry request must wait for its io_reply");
        };

        let request = table
            .get(&gl_erl)
            .and_then(|process| process.inbox.peek_all().into_iter().next())
            .expect("group leader receives get_geometry");
        let ReprView::Tuple(fields) = request.view() else {
            panic!("io_request must be a tuple");
        };
        assert_eq!(
            fields[3],
            Term::tuple(vec![atom("get_geometry"), atom("columns")])
        );
        let reply = Term::tuple(vec![atom("io_reply"), fields[2].clone(), Term::int(132)]);
        table.send_with_token(&caller_erl, reply, None);

        let waker = futures_util::task::noop_waker_ref();
        let mut context = Context::from_waker(waker);
        let Poll::Ready(result) = Future::poll(future.as_mut(), &mut context) else {
            panic!("geometry reply must complete the trap");
        };
        assert_eq!(
            result.expect("geometry reply"),
            Term::tuple(vec![atom("ok"), Term::int(132)])
        );
    }
}

// ---------------------------------------------------------------------------
// Group-leader routing tests + ~p/~g extended coverage
// ---------------------------------------------------------------------------
//
// These tests exercise the v0.6 behaviour: io:format/1,2 route through the
// caller's group_leader, and ~p/~g produce OTP-faithful output.
//
// OTP source citations:
//   io:format routing -- lib/stdlib/src/io.erl::default_output/0 +
//                        execute_request/3.
//   ~p rendering      -- lib/stdlib/src/io_lib_pretty.erl::print_length/7.
//   ~g rendering      -- lib/stdlib/src/io_lib_format.erl::fwrite_g/5.

#[cfg(test)]
mod gl_routing_tests {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_error::NativeOutcome;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::{ReprView, Term};

    use super::*;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn estr(s: &str) -> Term {
        let mut acc = Term::nil();
        for c in s.chars().rev() {
            acc = Term::cons(Term::from(c as i64), acc);
        }
        acc
    }

    fn elist(items: Vec<Term>) -> Term {
        let mut acc = Term::nil();
        for it in items.into_iter().rev() {
            acc = Term::cons(it, acc);
        }
        acc
    }

    fn fmt(f: &str, args: Vec<Term>) -> Result<String, Exception> {
        format_to_string(&estr(f), &elist(args))
    }

    /// Build a fresh ProcessTable + spawn one process; return both.
    fn make_table_with_caller() -> (ProcessTable, Pid) {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        (table, caller)
    }

    /// Snapshot all messages in a process's mailbox without consuming them.
    fn peek_mailbox(table: &ProcessTable, pid: &Pid) -> Vec<Term> {
        table
            .get(pid)
            .map(|p| p.inbox.peek_all())
            .unwrap_or_default()
    }

    // --- group-leader routing -----------------------------------------------

    #[test]
    fn format_1_default_gl_fast_path_returns_ok() {
        // No GL set -> GL == self -> fast path: write to stdout, return ok.
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_format_1_inner(
            &caller,
            estr("hello~n"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(r, NativeOutcome::Return(atom("ok")));
    }

    #[test]
    fn format_2_default_gl_fast_path_returns_ok() {
        // No GL set -> fast path.
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_format_2_inner(
            &caller,
            estr("~w~n"),
            elist(vec![Term::from(42i64)]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(r, NativeOutcome::Return(atom("ok")));
    }

    #[test]
    fn format_1_custom_gl_sends_io_request_to_gl() {
        // Set a different process as the group leader. io:format/1 should:
        // 1. Send the function-form io_request {io_request, From, ReplyAs,
        //    {put_chars, unicode, io_lib, format, [Format, Args]}} to GL --
        //    Format/Args forwarded UNEVALUATED (B-CT-IOFMT; io.erl:1752).
        // 2. Return NativeOutcome::Trap (parked waiting for {io_reply, ReplyAs, _}).
        //
        // OTP source: lib/stdlib/src/io.erl::execute_request/3 sends
        // `{io_request, self(), MRef, Converted}` and blocks for the reply.
        // The synchronous round-trip is represented by a trap future.
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        // Set the GL on the caller.
        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl.clone());
        }

        let r = bif_io_format_1_inner(
            &caller,
            estr("hi"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        // io:format with a live local GL returns Trap (not Term(ok)).
        assert!(
            matches!(r, NativeOutcome::Trap(_)),
            "io:format with live local GL must return NativeOutcome::Trap, got {r:?}"
        );

        // The GL process should have received the io_request message.
        let messages = peek_mailbox(&table, &gl);
        assert_eq!(messages.len(), 1, "GL should receive exactly one message");

        // Verify shape: {io_request, CallerPid, ReplyAsRef,
        //   {put_chars, unicode, io_lib, format, ["hi", []]}} -- function form,
        //   Format/Args UNEVALUATED.
        // ReplyAs is a unique Ref (not the caller pid) so it is
        // unambiguous across concurrent io_requests.
        let msg = &messages[0];
        let ReprView::Tuple(fields) = msg.view() else {
            panic!("expected tuple, got {msg:?}");
        };
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], atom("io_request"));
        // From is the caller pid.
        assert_eq!(fields[1], Term::pid(caller.clone()));
        // ReplyAs is a ref, not the caller pid.
        assert!(
            matches!(fields[2].view(), ReprView::Ref(_)),
            "ReplyAs must be a Ref, got {:?}",
            fields[2]
        );
        let ReprView::Tuple(inner) = fields[3].view() else {
            panic!("expected inner tuple");
        };
        assert_eq!(inner.len(), 5, "function-form 5-tuple: {inner:?}");
        assert_eq!(inner[0], atom("put_chars"));
        assert_eq!(inner[1], atom("unicode"));
        assert_eq!(inner[2], atom("io_lib"));
        assert_eq!(inner[3], atom("format"));
        // inner[4] is the unevaluated [Format, Args] = ["hi", []].
        assert_eq!(inner[4], elist(vec![estr("hi"), elist(vec![])]));
    }

    #[test]
    fn format_2_custom_gl_sends_io_request_to_gl() {
        // Same as format_1_custom_gl but for io:format/2 with an arg.
        // A synchronous io_request returns Trap, not Term(ok).
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl.clone());
        }

        let r = bif_io_format_2_inner(
            &caller,
            estr("~w"),
            elist(vec![Term::from(99i64)]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            matches!(r, NativeOutcome::Trap(_)),
            "io:format/2 with live local GL must return NativeOutcome::Trap"
        );

        let messages = peek_mailbox(&table, &gl);
        assert_eq!(messages.len(), 1);
        let ReprView::Tuple(fields) = messages[0].view() else {
            panic!("expected tuple");
        };
        assert_eq!(fields[0], atom("io_request"));
        // ReplyAs is a Ref.
        assert!(
            matches!(fields[2].view(), ReprView::Ref(_)),
            "ReplyAs must be a Ref"
        );
        // Payload is the function form with Format/Args unevaluated:
        // {put_chars, unicode, io_lib, format, ["~w", [99]]}.
        let ReprView::Tuple(inner) = fields[3].view() else {
            panic!("expected inner tuple");
        };
        assert_eq!(inner.len(), 5, "function-form 5-tuple: {inner:?}");
        assert_eq!(inner[0], atom("put_chars"));
        assert_eq!(inner[2], atom("io_lib"));
        assert_eq!(inner[3], atom("format"));
        assert_eq!(
            inner[4],
            elist(vec![estr("~w"), elist(vec![Term::from(99i64)])])
        );
    }

    #[test]
    fn format_3_standard_io_device_resolves_to_gl() {
        // io:format(standard_io, Format, Args) is an alias for
        // io:format(group_leader(), Format, Args) per OTP io.erl::request/3.
        // The request routes to the GL and returns Trap.
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl.clone());
        }

        let r = bif_io_format_3_inner(
            &caller,
            atom("standard_io"),
            estr("ok"),
            elist(vec![]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            matches!(r, NativeOutcome::Trap(_)),
            "standard_io with live local GL must return NativeOutcome::Trap"
        );

        let messages = peek_mailbox(&table, &gl);
        assert_eq!(messages.len(), 1, "standard_io should route to GL");
    }

    #[test]
    fn format_3_standard_error_always_goes_to_stderr() {
        // Device == standard_error: not GL-routed, goes to stderr directly.
        // Fast path: returns NativeOutcome::Return(ok) immediately.
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_format_3_inner(
            &caller,
            atom("standard_error"),
            estr("err~n"),
            elist(vec![]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(r, NativeOutcome::Return(atom("ok")));
    }

    #[test]
    fn format_1_dead_gl_raises_terminated() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");

        // Spawn a GL, record its ErlPid, then immediately exit it so it is
        // gone from the table (ProcessTable::send returns false silently).
        let gl_erl = table.spawn(SpawnOpts::default());
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");
        use dreamvm_process::ExitReason;
        table.exit_process(&gl_erl, ExitReason::Normal);

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl);
        }

        let error = bif_io_format_1_inner(
            &caller,
            estr("lost"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect_err("OTP o_request raises when its io_server is dead");
        assert_eq!(error.value, atom("terminated"));
    }

    #[test]
    fn format_1_remote_gl_queues_pending_dist_send() {
        // When the group_leader is a pid on a remote node, io:format must
        // queue the io_request as a pending dist send (pending_dist_sends)
        // rather than silently dropping it.  The daemon's dist-send drain
        // then routes it over the wire.
        //
        // OTP citation: lib/stdlib/src/io.erl::execute_request/3 sends
        // {io_request, self(), Mref, Converted} to the GL pid regardless of
        // whether it is local or remote; the distribution layer routes it.
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");

        // Craft a GL pid on a different node.  Its node atom differs from
        // the local "nonode@nohost" so deliver_send classifies it as remote.
        let remote_node: erly_symbols::Atom = "peer@remotehost".parse().unwrap();
        let gl_erl = erly_symbols::Pid::new(remote_node, 42, 0, 1);
        let gl = Pid::external(gl_erl);

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl.clone());
        }

        let error = bif_io_format_1_inner(
            &caller,
            estr("hello"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect_err("a remote pid cannot reply while distribution is stopped");
        assert_eq!(error.value, atom("terminated"));

        // The io_request must be queued as a pending dist send, not dropped.
        let pending = table.take_pending_dist_sends();
        assert_eq!(
            pending.len(),
            1,
            "remote GL must produce exactly one pending dist send"
        );

        // Target must be the remote GL pid.
        match &pending[0].target {
            dreamvm_process::DistSendTarget::Pid {
                pid: p,
                priority: false,
            } => {
                assert_eq!(p, &gl, "pending dist send must target the GL pid");
            }
            other => panic!("expected Pid dist target, got {other:?}"),
        }

        // Message shape: {io_request, CallerPid, FreshRef,
        //   {put_chars, unicode, io_lib, format, ["hello", []]}} -- function
        //   form, Format/Args unevaluated (B-CT-IOFMT; io.erl:1752).
        // F10 fix: ReplyAs is a fresh ref (not the caller pid), matching
        // OTP's execute_request/3 which uses `Mref = erlang:monitor(process, Pid)`.
        let ReprView::Tuple(fields) = pending[0].msg.view() else {
            panic!("expected tuple io_request, got {:?}", pending[0].msg);
        };
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], atom("io_request"));
        assert_eq!(fields[1], Term::pid(caller.clone()));
        // ReplyAs is a fresh ref, not the caller pid.
        assert!(
            matches!(fields[2].view(), ReprView::Ref(_)),
            "ReplyAs must be a fresh Ref for remote GL (F10 fix), got {:?}",
            fields[2]
        );
        let ReprView::Tuple(inner) = fields[3].view() else {
            panic!("expected inner put_chars tuple");
        };
        assert_eq!(inner.len(), 5, "function-form 5-tuple: {inner:?}");
        assert_eq!(inner[0], atom("put_chars"));
        assert_eq!(inner[1], atom("unicode"));
        assert_eq!(inner[2], atom("io_lib"));
        assert_eq!(inner[3], atom("format"));
        assert_eq!(inner[4], elist(vec![estr("hello"), elist(vec![])]));
    }

    // --- synchronous io_request round-trip -----------------------------------

    /// Verify the full io:format synchronous round-trip with a live local GL:
    ///
    /// 1. BIF sends `{io_request, From, ReplyAs, {put_chars, unicode, Chars}}`
    ///    to the GL's mailbox and returns `NativeOutcome::Trap(future)`.
    /// 2. The GL processes the request and sends `{io_reply, ReplyAs, ok}`
    ///    back to the caller via `table.send_with_token`.
    /// 3. `send_with_token` detects the `{io_reply, Ref, _}` shape and fills
    ///    the reply-slot registered in the caller's `io_reply_waiters`.
    /// 4. The trap future resolves with `ok` when polled with a noop waker.
    ///
    /// This test exercises steps 2-4 directly (without the scheduler's
    /// `resume_completed_traps` loop) to validate the slot-filling and
    /// future-polling mechanics in isolation.
    ///
    /// OTP source: lib/stdlib/src/io.erl::execute_request/3 -- the full
    /// `send -> receive` round-trip represented by a trap future.
    #[test]
    fn io_format_sync_round_trip_via_gl_reply() {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll};

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl);
        }

        // BIF call: returns Trap.
        let r = bif_io_format_1_inner(
            &caller,
            estr("sync~n"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let mut trap_future = match r {
            NativeOutcome::Trap(f) => f,
            other => panic!("expected Trap, got {other:?}"),
        };

        // Noop waker -- mirrors the scheduler's resume_completed_traps poll.
        let noop_waker = futures_util::task::noop_waker_ref();
        let mut cx = Context::from_waker(noop_waker);

        // Before the GL replies: future must be Pending.
        let pending = Pin::new(&mut trap_future).poll(&mut cx);
        assert!(
            matches!(pending, Poll::Pending),
            "trap future must be Pending before GL replies"
        );

        // Extract the ReplyAs ref from the io_request in the GL's mailbox.
        let gl_messages = table
            .get(&gl_erl)
            .map(|p| p.inbox.peek_all())
            .unwrap_or_default();
        assert_eq!(gl_messages.len(), 1, "GL must have received the io_request");
        let ReprView::Tuple(req_fields) = gl_messages[0].view() else {
            panic!("expected io_request tuple");
        };
        let reply_as_term = req_fields[2].clone();

        // GL sends {io_reply, ReplyAs, ok} back to the caller.
        // This is exactly what dreamvm_user_io::reply/2 does.
        let reply_msg = Term::tuple(vec![atom("io_reply"), reply_as_term, atom("ok")]);
        // deliver via send_with_token (which fires the waiter slot).
        table.send_with_token(&caller_erl, reply_msg.clone(), None);

        // The io_reply ref matched a pending waiter slot, so `send_with_token`
        // short-circuits BEFORE the mailbox push. The mailbox must stay empty.
        //
        // Rationale: the slot is the rendezvous for the NativeOutcome::Trap future
        // (IoReplyPassthrough). Delivering the same message to the mailbox as
        // well would cause catch-all `receive` clauses in io_server-adjacent
        // modules (notably epp.beam's loop/1) to see the stray `{io_reply,...}`
        // and log "Epp: unknown '{io_reply,...}'" noise. See
        // `ProcessTable::send_with_token` doc comment for the full design.
        let caller_msgs = table
            .get(&caller_erl)
            .map(|p| p.inbox.peek_all())
            .unwrap_or_default();
        assert!(
            caller_msgs.is_empty(),
            "io_reply must NOT be in caller mailbox -- consumed by the waiter slot"
        );

        // After the GL replies: future must be Ready(Ok(ok)).
        let ready = Pin::new(&mut trap_future).poll(&mut cx);
        match ready {
            Poll::Ready(Ok(result)) => {
                assert_eq!(result, atom("ok"), "trap future must resolve with ok");
            }
            Poll::Ready(Err(e)) => panic!("trap future resolved with error: {e:?}"),
            Poll::Pending => panic!("trap future must be Ready after GL reply"),
        }
    }

    // --- ~p extended coverage -----------------------------------------------

    #[test]
    fn tilde_p_integer() {
        // ~p of an integer renders the same as ~w.
        assert_eq!(fmt("~p", vec![Term::from(42i64)]).unwrap(), "42");
    }

    #[test]
    fn tilde_p_nested_list() {
        // ~p of a non-printable list (integers out of printable range):
        // renders as [..] not as a quoted string.
        let list = elist(vec![Term::from(1i64), Term::from(2i64)]);
        assert_eq!(fmt("~p", vec![list]).unwrap(), "[1,2]");
    }

    #[test]
    fn tilde_p_map_otp_shape() {
        // OTP's ~p of #{a => 1} renders as "#{a => 1}".
        use dreamvm_term::SortedMap;
        let map = Term::map_from_sorted_map(SortedMap::new(vec![(atom("a"), Term::from(1i64))]));
        assert_eq!(fmt("~p", vec![map]).unwrap(), "#{a => 1}");
    }

    #[test]
    fn tilde_p_empty_tuple() {
        // OTP: ~p of {} -> "{}".
        assert_eq!(fmt("~p", vec![Term::tuple(Vec::new())]).unwrap(), "{}");
    }

    #[test]
    fn tilde_p_nested_tuple() {
        // {ok, {error, 3}} renders as "{ok,{error,3}}".
        let inner = Term::tuple(vec![atom("error"), Term::from(3i64)]);
        let outer = Term::tuple(vec![atom("ok"), inner]);
        assert_eq!(fmt("~p", vec![outer]).unwrap(), "{ok,{error,3}}");
    }

    // --- ~g coverage --------------------------------------------------------

    #[test]
    fn tilde_g_default_precision_6_sigfigs() {
        // ~g with no precision defaults to 6 significant figures.
        // OTP: fwrite_g(Fl, F, Adj, none, Pad) -> fwrite_g(Fl, F, Adj, 6, Pad).
        // For 2.5 with 6 sig figs: E=0, P-1-E = 6-1-0 = 5 decimal places ->
        // fwrite_f(2.5, F, Adj, 5, Pad) = "2.50000".
        let out = fmt("~g", vec![Term::from(2.5f64)]).unwrap();
        assert_eq!(out, "2.50000");
    }

    #[test]
    fn tilde_g_explicit_precision_6_sigfigs() {
        // ~.6g: 6 significant digits, fixed form for values in [0.1, 10000).
        // OTP fwrite_g(3.14159265, _, _, 6, _) -> fixed form "3.14159".
        let out = fmt("~.6g", vec![Term::from(std::f64::consts::PI)]).unwrap();
        assert_eq!(out, "3.14159");
    }

    #[test]
    fn tilde_g_large_value_uses_scientific() {
        // Values >= 10000 use the `e` (scientific) form in ~g.
        // OTP fwrite_g(1.0e5, _, _, 6, _) -> fwrite_e shape.
        let out = fmt("~.6g", vec![Term::from(100_000.0f64)]).unwrap();
        assert!(
            out.contains('e'),
            "~g of 1e5 with precision 6 should use scientific form, got {out:?}"
        );
    }

    #[test]
    fn tilde_g_non_float_is_badarg() {
        // ~g requires a float; an integer is badarg (OTP: control_small($g, ...) guards is_float(A)).
        assert!(fmt("~g", vec![Term::from(3i64)]).is_err());
    }

    #[test]
    fn tilde_g_negative_float() {
        // Negative floats should include the minus sign.
        let out = fmt("~g", vec![Term::from(-1.5f64)]).unwrap();
        assert!(
            out.starts_with('-'),
            "negative float must start with '-', got {out:?}"
        );
        assert!(
            out.contains("1.5"),
            "value body must be present, got {out:?}"
        );
    }

    // --- F10: remote GL io_request ReplyAs must be a fresh ref ---------------

    /// F10 regression: io:format to a remote GL must send a fresh ref as
    /// ReplyAs, not the caller pid. A C BEAM peer io_server pattern-matches
    /// `{io_reply, MRef, Reply}` where MRef is the ref from the request; if
    /// DREAM sends the caller pid instead the reply never matches on the DREAM
    /// side and output is silently dropped.
    ///
    /// OTP source: lib/stdlib/src/io.erl::execute_request/3 --
    ///   `Mref = erlang:monitor(process, Pid); Pid ! {io_request, self(), Mref, Req}`.
    #[test]
    fn f10_remote_gl_reply_as_is_a_fresh_ref_not_caller_pid() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");

        // GL on a remote node so deliver_send routes it as dist.
        let remote_node: erly_symbols::Atom = "peer@remotehost".parse().unwrap();
        let gl_erl = erly_symbols::Pid::new(remote_node, 77, 0, 1);
        let gl = Pid::external(gl_erl.clone());

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl);
        }

        let _ = bif_io_format_1_inner(
            &caller,
            estr("msg"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        let pending = table.take_pending_dist_sends();
        assert_eq!(pending.len(), 1);

        let ReprView::Tuple(fields) = pending[0].msg.view() else {
            panic!("expected io_request tuple");
        };
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], atom("io_request"));
        // From field: must be the caller pid.
        assert_eq!(fields[1], Term::pid(caller.clone()));
        // ReplyAs field: must be a fresh ref, never the caller pid.
        assert!(
            matches!(fields[2].view(), ReprView::Ref(_)),
            "F10: ReplyAs must be a fresh Ref, not the caller pid; got {:?}",
            fields[2]
        );
        // The ref must differ from any pid representation.
        assert_ne!(
            fields[2],
            Term::pid(caller.clone()),
            "F10: ReplyAs must not be the caller pid"
        );
    }

    // --- F11: io_reply_waiters slot is cleaned up when the GL dies -----------

    /// F11 regression: when a local GL goes down before replying, the pending
    /// io_reply_waiters slot must be filled (resolving the trap future with an
    /// error) rather than accumulating silently until caller exit.
    ///
    /// Mechanism: the BIF registers a monitor on the GL using the same ref as
    /// ReplyAs, and `exit_process` settles that slot with `{error, terminated}`
    /// as it produces the DOWN (`Process::settle_io_reply_on_down`).
    ///
    /// The settle happens where the DOWN is PRODUCED rather than where it is
    /// consumed, and this test asserts that placement: the caller is parked
    /// `TrapWaiting`, and a trap-parked process is never woken by an arriving
    /// signal, so a slot filled only by the signal drain would never be filled
    /// at all. This test previously simulated the drain by removing the slot
    /// itself, which passed while the real caller hung.
    ///
    /// OTP source: lib/stdlib/src/io.erl::execute_request/3 --
    ///   `{'DOWN', Mref, _, _, _} -> {ErrorTag, terminated}`.
    #[test]
    fn f11_dead_gl_fills_io_reply_slot_and_resolves_future() {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll};

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl);
        }

        // BIF call: local live GL -> returns Trap.
        let r = bif_io_format_1_inner(
            &caller,
            estr("will_be_lost"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let mut trap_future = match r {
            NativeOutcome::Trap(f) => f,
            other => panic!("expected NativeOutcome::Trap, got {other:?}"),
        };

        // Noop waker -- mirrors the scheduler's resume_completed_traps poll.
        let noop_waker = futures_util::task::noop_waker_ref();
        let mut cx = Context::from_waker(noop_waker);

        // Before GL dies: future must be Pending.
        assert!(
            matches!(Pin::new(&mut trap_future).poll(&mut cx), Poll::Pending),
            "trap future must be Pending before GL dies"
        );

        // One slot must be in io_reply_waiters.
        let waiter_count_before = table
            .get(&caller_erl)
            .and_then(|p| p.rare_opt())
            .map(|r| r.io_reply_waiters.len())
            .unwrap_or(0);
        assert_eq!(
            waiter_count_before, 1,
            "one io_reply_waiters slot must be registered"
        );

        // Kill the GL. `exit_process` both settles the io_reply slot and
        // pushes the ordinary Signal::Down (the monitor on the GL carries the
        // same ref as ReplyAs).
        use dreamvm_process::ExitReason;
        table.exit_process(&gl_erl, ExitReason::Normal);

        // The DOWN still reaches the signal queue: settling the trap slot is
        // an addition to the monitor bookkeeping, not a replacement for it.
        let signal = table.get_mut(&caller_erl).and_then(|p| p.next_signal());
        let dreamvm_process::Signal::Down { ref_id, .. } = signal.expect("must have Signal::Down")
        else {
            panic!("expected Signal::Down after GL exit");
        };
        assert!(
            table
                .get(&caller_erl)
                .and_then(|p| p.rare_opt())
                .is_none_or(|r| !r.io_reply_waiters.contains_key(&ref_id)),
            "exit_process must have consumed the waiter for the DOWN's own ref"
        );

        // Nothing in this test drained a signal on the caller's behalf, so the
        // slot must already be gone.
        let waiter_count_after = table
            .get(&caller_erl)
            .and_then(|p| p.rare_opt())
            .map(|r| r.io_reply_waiters.len())
            .unwrap_or(0);
        assert_eq!(
            waiter_count_after, 0,
            "io_reply_waiters slot must be removed after GL DOWN"
        );

        // Trap future must now be Ready (the slot is filled).
        assert!(
            matches!(Pin::new(&mut trap_future).poll(&mut cx), Poll::Ready(_)),
            "trap future must be Ready after slot is filled by GL DOWN"
        );
    }

    /// Regression: a NORMAL `{io_reply, Ref, ok}` must remove the monitor the
    /// io_request round-trip placed on the io-server, mirroring OTP's
    /// `erlang:demonitor(Mref, [flush])` in `io.erl::execute_request/3`.
    ///
    /// Before the fix, `send_io_request_to_pid` monitored the GL (so a dead GL
    /// resolves the trap -- the F11 path above) but never demonitored on the
    /// happy path. Every `io:format` therefore leaked one monitor on the GL,
    /// and when the GL (or a transient io-server it relayed through) later
    /// exited, a spurious `{'DOWN', Ref, process, Pid, normal}` landed in the
    /// caller's mailbox. A do-nothing escript ended up with several stray DOWN
    /// messages that C BEAM never produces.
    ///
    /// OTP source: lib/stdlib/src/io.erl::execute_request/3 --
    ///   `receive {io_reply, Mref, Reply} -> erlang:demonitor(Mref, [flush]), ...`
    #[test]
    fn io_reply_demonitors_the_io_server_no_leaked_monitor() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl);
        }

        // BIF call: local live GL -> Trap. This registers a reply slot AND a
        // monitor on the GL (keyed by the reply ref).
        let r = bif_io_format_1_inner(
            &caller,
            estr("hello~n"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            matches!(r, NativeOutcome::Trap(_)),
            "live local GL must return a Trap"
        );

        // The monitor is present while the request is outstanding.
        let mons_pending = table
            .get(&caller_erl)
            .map(|p| p.rare_opt().map_or(0, |r| r.monitors_out.len()))
            .unwrap_or(0);
        assert_eq!(
            mons_pending, 1,
            "the io_request round-trip must monitor the io-server while pending"
        );

        // Pull the io_request out of the GL's mailbox to learn ReplyAs (the ref
        // that is ALSO the monitor ref), then deliver the normal io_reply.
        let req = table
            .get(&gl_erl)
            .and_then(|p| p.inbox.peek_all().first().cloned())
            .expect("GL must have received the io_request");
        let ReprView::Tuple(fields) = req.view() else {
            panic!("io_request must be a tuple");
        };
        let reply_as = fields[2].clone();
        let reply = Term::tuple(vec![atom("io_reply"), reply_as, atom("ok")]);
        table.send_with_token(&caller_erl, reply, None);

        // The slot must be consumed...
        assert_eq!(
            table
                .get(&caller_erl)
                .and_then(|p| p.rare_opt())
                .map(|r| r.io_reply_waiters.len())
                .unwrap_or(99),
            0,
            "io_reply must consume the reply slot"
        );

        // ...AND the monitor on the GL must be gone (OTP demonitor+flush).
        let mons_after = table
            .get(&caller_erl)
            .map(|p| p.rare_opt().map_or(99, |r| r.monitors_out.len()))
            .unwrap_or(99);
        assert_eq!(
            mons_after, 0,
            "a normal io_reply must demonitor the io-server (OTP demonitor(Mref, [flush])); \
             a lingering monitor leaks spurious {{'DOWN',...}} messages into the mailbox"
        );

        // And the caller's mailbox must NOT carry a leaked DOWN.
        let mailbox_len = table
            .get(&caller_erl)
            .map(|p| p.inbox.message_len())
            .unwrap_or(0);
        assert_eq!(
            mailbox_len, 0,
            "no DOWN (or any) message may leak into the caller's mailbox on a clean io_reply"
        );
    }
}

// ---------------------------------------------------------------------------
// io:get_line / io:get_chars tests
// ---------------------------------------------------------------------------
//
// Verify that get_line/1,2 and get_chars/2,3 behave correctly when the caller's
// group leader is dreamvm_user_io, which replies `eof` because it has no input
// device.
//
// OTP source:
//   lib/stdlib/src/io.erl::get_line/{1,2}, get_chars/{2,3}
//   lib/kernel/src/group.erl dumb/3 state: eof on get_line when noshell
//   crates/dreamvm-sched/sources/dreamvm_user_io.erl: reply eof for input

#[cfg(test)]
mod get_line_get_chars_tests {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_error::NativeOutcome;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::{ReprView, Term};

    use super::*;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn make_table_with_caller() -> (ProcessTable, Pid) {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        (table, caller)
    }

    /// Simulate the dreamvm_user_io `reply(ReplyAs, eof)` response.
    ///
    /// Extracts the ReplyAs ref from the io_request in `target`'s mailbox,
    /// then delivers `{io_reply, ReplyAs, eof}` to `caller` via
    /// `send_with_token`. Returns `true` if the io_request was found.
    fn simulate_eof_reply(table: &mut ProcessTable, target: &Pid, caller: &Pid) -> bool {
        let msgs = table
            .get(target)
            .map(|p| p.inbox.peek_all())
            .unwrap_or_default();
        let Some(req) = msgs.first() else {
            return false;
        };
        let ReprView::Tuple(fields) = req.view() else {
            return false;
        };
        if fields.len() != 4 {
            return false;
        }
        let reply_as = fields[2].clone();
        let reply_msg = Term::tuple(vec![atom("io_reply"), reply_as, atom("eof")]);
        table.send_with_token(caller, reply_msg, None);
        true
    }

    // --- get_line with no group leader ---------------------------------------

    #[test]
    fn get_line_1_no_gl_returns_eof() {
        // No distinct GL means no input route, so return eof.
        // OTP: noshell group returns eof after buffer exhausted.
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_get_line_1_inner(
            &caller,
            atom("prompt"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(
            r,
            NativeOutcome::Return(atom("eof")),
            "get_line/1 with no GL must return NativeOutcome::Return(eof)"
        );
    }

    #[test]
    fn get_line_2_no_gl_returns_eof() {
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_get_line_2_inner(
            &caller,
            atom("standard_io"),
            atom("prompt"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(r, NativeOutcome::Return(atom("eof")));
    }

    // --- get_chars fast path -------------------------------------------------

    #[test]
    fn get_chars_2_no_gl_returns_eof() {
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_get_chars_2_inner(
            &caller,
            atom("prompt"),
            Term::int(10),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(r, NativeOutcome::Return(atom("eof")));
    }

    #[test]
    fn get_chars_3_no_gl_returns_eof() {
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_get_chars_3_inner(
            &caller,
            atom("standard_io"),
            atom("prompt"),
            Term::int(5),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(r, NativeOutcome::Return(atom("eof")));
    }

    // --- get_chars head guard `is_integer(N), N >= 0` ------------------------
    //
    // `io.erl` has a single `get_chars/3` clause carrying that guard and no
    // fall-through, so a guard failure is `function_clause`. A bignum passes
    // the guard, so it is not a failure at all: the count travels to the io
    // server and `io_lib:collect_chars/4` stops at end of input. Probed on the
    // pinned OTP 29.0.5 against an exhausted device --
    //   io:get_chars(standard_io, '', 1 bsl 62) -> eof
    //   io:get_chars(standard_io, '', -1)       -> function_clause

    #[test]
    fn get_chars_guard_failures_are_function_clause() {
        for count in [atom("notanint"), Term::int(-1), Term::float(1.0)] {
            let (mut table, caller) = make_table_with_caller();
            let err = bif_io_get_chars_2_inner(
                &caller,
                atom("prompt"),
                count.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .expect_err("guard failure");
            assert_eq!(
                err.value,
                atom("function_clause"),
                "io:get_chars('prompt', {count:?})"
            );

            let (mut table, caller) = make_table_with_caller();
            let err = bif_io_get_chars_3_inner(
                &caller,
                atom("standard_io"),
                atom("prompt"),
                count.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .expect_err("guard failure");
            assert_eq!(err.value, atom("function_clause"));
        }
    }

    #[test]
    fn get_chars_negative_bignum_count_is_function_clause() {
        let (mut table, caller) = make_table_with_caller();
        let count = Term::bigint(
            "-4611686018427387904"
                .parse::<num_bigint::BigInt>()
                .unwrap(),
        );
        let err = bif_io_get_chars_2_inner(
            &caller,
            atom("prompt"),
            count,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect_err("guard failure");
        assert_eq!(err.value, atom("function_clause"));
    }

    #[test]
    fn get_chars_non_negative_bignum_count_passes_the_guard() {
        let count = Term::bigint("4611686018427387904".parse::<num_bigint::BigInt>().unwrap());

        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_get_chars_2_inner(
            &caller,
            atom("prompt"),
            count.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("a bignum satisfies is_integer(N), N >= 0");
        assert_eq!(r, NativeOutcome::Return(atom("eof")));

        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_get_chars_3_inner(
            &caller,
            atom("standard_io"),
            atom("prompt"),
            count,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("a bignum satisfies is_integer(N), N >= 0");
        assert_eq!(r, NativeOutcome::Return(atom("eof")));
    }

    // --- get_line with live local GL -> Trap + eof round-trip ----------------

    #[test]
    fn get_line_1_live_gl_sends_io_request_and_traps() {
        // When the caller has a live local GL, io:get_line/1 must:
        // 1. Send {io_request, From, ReplyAs, {get_line, unicode, Prompt}} to GL.
        // 2. Return NativeOutcome::Trap (waiting for {io_reply, ReplyAs, Data}).
        //
        // OTP source: lib/stdlib/src/io.erl::execute_request/3 sends the
        // io_request and blocks until {io_reply, MRef, Reply}.
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl);
        }

        let r = bif_io_get_line_1_inner(
            &caller,
            atom("prompt>"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            matches!(r, NativeOutcome::Trap(_)),
            "get_line/1 with live local GL must return NativeOutcome::Trap, got {r:?}"
        );

        // GL must have received the io_request.
        let msgs = table
            .get(&gl_erl)
            .map(|p| p.inbox.peek_all())
            .unwrap_or_default();
        assert_eq!(msgs.len(), 1, "GL must receive exactly one io_request");

        let ReprView::Tuple(fields) = msgs[0].view() else {
            panic!("expected io_request tuple, got {:?}", msgs[0]);
        };
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], atom("io_request"));
        assert_eq!(fields[1], Term::pid(caller.clone()));
        assert!(
            matches!(fields[2].view(), ReprView::Ref(_)),
            "ReplyAs must be a Ref"
        );
        // Inner: {get_line, unicode, Prompt}
        let ReprView::Tuple(inner) = fields[3].view() else {
            panic!("expected inner tuple");
        };
        assert_eq!(inner.len(), 3);
        assert_eq!(inner[0], atom("get_line"));
        assert_eq!(inner[1], atom("unicode"));
        assert_eq!(inner[2], atom("prompt>"));
    }

    #[test]
    fn get_line_1_live_gl_eof_round_trip() {
        // Full round-trip: GL replies eof; the trap future resolves with eof.
        //
        // This mirrors what dreamvm_user_io does for all input requests:
        //   reply(ReplyAs, eof) -> caller ! {io_reply, ReplyAs, eof}.
        //
        // OTP source: lib/stdlib/src/io.erl::execute_request/3 -- returns
        // the Reply directly for input requests (Convert=true, but eof passes
        // through convert_binaries unchanged).
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll};

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl);
        }

        let r = bif_io_get_line_1_inner(
            &caller,
            atom(">"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let mut fut = match r {
            NativeOutcome::Trap(f) => f,
            other => panic!("expected Trap, got {other:?}"),
        };

        let noop_waker = futures_util::task::noop_waker_ref();
        let mut cx = Context::from_waker(noop_waker);

        // Before the GL replies: Pending.
        assert!(matches!(Pin::new(&mut fut).poll(&mut cx), Poll::Pending));

        // Simulate dreamvm_user_io replying eof.
        let replied = simulate_eof_reply(&mut table, &gl_erl, &caller_erl);
        assert!(replied, "GL must have had an io_request to reply to");

        // After the GL replies: Ready(Ok(eof)).
        match Pin::new(&mut fut).poll(&mut cx) {
            Poll::Ready(Ok(result)) => {
                assert_eq!(result, atom("eof"), "trap future must resolve with eof");
            }
            Poll::Ready(Err(e)) => panic!("trap future resolved with error: {e:?}"),
            Poll::Pending => panic!("trap future must be Ready after GL reply"),
        }
    }

    #[test]
    fn get_chars_2_live_gl_sends_correct_request_shape() {
        // io:get_chars/2 must send {get_chars, unicode, Prompt, N} to the GL.
        //
        // OTP source: lib/stdlib/src/io.erl::get_chars/3 ->
        //   request(Io, {get_chars, unicode, Prompt, N}).
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let gl_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        let gl = table
            .resident_pid(&gl_erl)
            .expect("spawned group leader belongs to this process table");

        {
            let proc = table.get_mut(&caller_erl).unwrap();
            proc.group_leader = Some(gl);
        }

        let r = bif_io_get_chars_2_inner(
            &caller,
            atom("read:"),
            Term::int(8),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            matches!(r, NativeOutcome::Trap(_)),
            "get_chars/2 with live GL must return NativeOutcome::Trap"
        );

        let msgs = table
            .get(&gl_erl)
            .map(|p| p.inbox.peek_all())
            .unwrap_or_default();
        assert_eq!(msgs.len(), 1);
        let ReprView::Tuple(fields) = msgs[0].view() else {
            panic!("expected io_request tuple");
        };
        let ReprView::Tuple(inner) = fields[3].view() else {
            panic!("expected inner tuple");
        };
        assert_eq!(inner.len(), 4, "get_chars inner tuple must have 4 elements");
        assert_eq!(inner[0], atom("get_chars"));
        assert_eq!(inner[1], atom("unicode"));
        assert_eq!(inner[2], atom("read:"), "prompt must be forwarded as-is");
        assert_eq!(inner[3], Term::int(8), "count must be forwarded as-is");
    }
}

// ---------------------------------------------------------------------------
// prim_file fd routing tests (B4)
// ---------------------------------------------------------------------------
//
// B4 (ct-run io:format/3 finding): io:format/3 with a
// `{file_descriptor, prim_file, _}` device argument was silently routing to
// stdout. classify_device now detects the prim_file fd shape and produces
// Device::PrimFileFd; format_and_write routes the formatted output through
// prim_file:write/2 directly.
//
// OTP context: prim_file:open/2 returns {file_descriptor, prim_file, Data}
// (erts/preloaded/src/prim_file.erl). io:format writes through the fd by
// sending an io_request to the file_io_server (a per-fd gen_server process).
// DREAM bypasses the io_server entirely and writes to the underlying File.

#[cfg(test)]
mod prim_file_fd_routing_tests {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_error::NativeOutcome;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::Term;

    use super::*;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn estr(s: &str) -> Term {
        let mut acc = Term::nil();
        for c in s.chars().rev() {
            acc = Term::cons(Term::from(c as i64), acc);
        }
        acc
    }

    fn elist(items: Vec<Term>) -> Term {
        let mut acc = Term::nil();
        for it in items.into_iter().rev() {
            acc = Term::cons(it, acc);
        }
        acc
    }

    fn make_table_with_caller() -> (ProcessTable, Pid) {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_erl = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_erl)
            .expect("spawned caller belongs to this process table");
        (table, caller)
    }

    // --- classify_device detects the prim_file fd shape ----------------------

    #[test]
    fn classify_device_detects_prim_file_fd_tuple() {
        // A well-formed {file_descriptor, prim_file, _} tuple must classify as
        // PrimFileFd, not Stdout. The resource element is opaque; use an integer
        // placeholder since classify_device only inspects the first two elements.
        //
        // OTP source: erts/preloaded/src/prim_file.erl -- fd record shape.
        let fd_term = Term::tuple(vec![
            atom("file_descriptor"),
            atom("prim_file"),
            Term::int(0), // placeholder; real usage has Repr::Resource here
        ]);
        let dev = classify_device(&fd_term);
        assert!(
            matches!(dev, Device::PrimFileFd(_)),
            "classify_device must return PrimFileFd for {{file_descriptor, prim_file, _}}, got {dev:?}"
        );
    }

    #[test]
    fn classify_device_does_not_match_wrong_module() {
        // {file_descriptor, raw_file_io, _} -- a different module -- must not
        // classify as PrimFileFd; fall through to Stdout.
        let fd_term = Term::tuple(vec![
            atom("file_descriptor"),
            atom("raw_file_io"),
            Term::int(0),
        ]);
        let dev = classify_device(&fd_term);
        assert!(
            matches!(dev, Device::Stdout),
            "non-prim_file fd must fall through to Stdout, got {dev:?}"
        );
    }

    #[test]
    fn classify_device_does_not_match_wrong_tag() {
        // {file_handle, prim_file, _} -- wrong tag atom.
        let fd_term = Term::tuple(vec![atom("file_handle"), atom("prim_file"), Term::int(0)]);
        let dev = classify_device(&fd_term);
        assert!(
            matches!(dev, Device::Stdout),
            "wrong-tag tuple must fall through to Stdout, got {dev:?}"
        );
    }

    #[test]
    fn classify_device_does_not_match_two_element_tuple() {
        // A 2-element tuple is not a valid fd shape.
        let fd_term = Term::tuple(vec![atom("file_descriptor"), atom("prim_file")]);
        let dev = classify_device(&fd_term);
        assert!(matches!(dev, Device::Stdout));
    }

    #[test]
    fn classify_device_3_prim_file_fd_classifies_correctly() {
        // classify_device_3 delegates to classify_device for non-standard_io atoms.
        // A prim_file fd in position 1 of io:format/3 must produce PrimFileFd.
        let (mut table, caller) = make_table_with_caller();
        let fd_term = Term::tuple(vec![
            atom("file_descriptor"),
            atom("prim_file"),
            Term::int(0),
        ]);
        let dev = classify_device_3(
            &fd_term,
            &caller,
            &dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert!(
            matches!(dev, Device::PrimFileFd(_)),
            "classify_device_3 must route prim_file fd as PrimFileFd, got {dev:?}"
        );
    }

    // --- io:format/3 writes through a real prim_file fd ----------------------

    #[test]
    fn io_format_3_prim_file_fd_writes_to_file_not_stdout() {
        // Open a real temp file via prim_file:open/2, call io:format/3 with
        // the resulting fd term, and verify the formatted output reached the
        // file (not stdout).
        //
        // This is the CT log file scenario: ct_logs calls
        //   io:format(CtLogFd, int_header()++int_footer(), [...])
        // where CtLogFd is a {file_descriptor, prim_file, Resource} tuple.
        // Before the fix, all output silently went to stdout and the log files
        // remained empty.
        //
        // OTP source: lib/common_test/src/ct_logs.erl:780 -- logger/4 writes
        // to CtLogFd using io:format/3.
        let tmp = tempfile::NamedTempFile::new().expect("create temp file");
        let path = tmp.path().to_owned();

        // Open the temp file for writing via the prim_file handle abstraction.
        let fd_term = dreamvm_bif_file::open_prim_file_fd_for_write(&path)
            .expect("prim_file open must succeed for a valid temp path");

        // io:format(CtLogFd, "hello ~w~n", [42]) via the BIF inner function.
        let (mut table, caller) = make_table_with_caller();
        let r = bif_io_format_3_inner(
            &caller,
            fd_term,
            estr("hello ~w~n"),
            elist(vec![Term::from(42i64)]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("io:format/3 must not raise on a valid prim_file fd");

        assert_eq!(
            r,
            NativeOutcome::Return(atom("ok")),
            "io:format/3 to prim_file fd must return ok immediately (not Trap)"
        );

        // Read back the file and verify the formatted content.
        let written = std::fs::read_to_string(&path).expect("read temp file");
        assert_eq!(
            written, "hello 42\n",
            "io:format/3 to prim_file fd must write formatted output to the file"
        );
    }

    #[test]
    fn io_format_3_prim_file_fd_multiple_writes_accumulate() {
        // Verify that successive io:format/3 calls to the same fd accumulate
        // content (the file position is not reset between calls).
        let tmp = tempfile::NamedTempFile::new().expect("create temp file");
        let path = tmp.path().to_owned();
        let fd_term = dreamvm_bif_file::open_prim_file_fd_for_write(&path)
            .expect("prim_file open must succeed");

        let (mut table, caller) = make_table_with_caller();

        // First write.
        bif_io_format_3_inner(
            &caller,
            fd_term.clone(),
            estr("line1~n"),
            elist(vec![]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("first write must succeed");

        // Second write to the same fd.
        bif_io_format_3_inner(
            &caller,
            fd_term,
            estr("line2~n"),
            elist(vec![]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("second write must succeed");

        let written = std::fs::read_to_string(&path).expect("read temp file");
        assert_eq!(
            written, "line1\nline2\n",
            "successive writes must accumulate"
        );
    }
}

// ---------------------------------------------------------------------------
// Pid-device io_protocol routing tests
// ---------------------------------------------------------------------------
//
// A non-raw `file:open(File, [write])` returns a `file_io_server` Pid, not a
// raw fd tuple. `io:format/3` / `io:put_chars/2` previously classified a
// Pid device as `Device::Stdout`, so output went to stdout and the file was
// left empty (the R4 release_handler:do_write_release/3 bug). The fix routes a
// Pid device through the OTP io_protocol: it sends `{io_request, From, ReplyAs,
// {put_chars, unicode, Binary}}` to the device pid and traps for the reply.
//
// These unit tests assert the BIF returns a Trap and the correctly-shaped
// io_request lands in the device pid's mailbox. The full host-driven round-trip
// (device serves the request, writes to the open file, replies `ok`, the file
// content matches OTP) is proven end-to-end by the real-`.beam` probe
// `crates/dreamvm/tests/io_format_to_file_device_probe.rs`.
//
// OTP source: `lib/stdlib/src/io.erl` `request(Pid, _, _) when is_pid(Pid)` ->
// `execute_request/3` -> `{io_request, self(), Mref, {put_chars, Enc, Binary}}`;
// served by `erts/preloaded/src/file_io_server.erl::io_request({put_chars,...})`.
#[cfg(test)]
mod pid_device_routing_tests {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_error::NativeOutcome;
    use dreamvm_mailbox::RecvResult;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::Term;

    use super::*;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn estr(s: &str) -> Term {
        let mut acc = Term::nil();
        for c in s.chars().rev() {
            acc = Term::cons(Term::from(c as i64), acc);
        }
        acc
    }

    fn elist(items: Vec<Term>) -> Term {
        let mut acc = Term::nil();
        for it in items.into_iter().rev() {
            acc = Term::cons(it, acc);
        }
        acc
    }

    /// Spawn a caller and a separate "device" process. The device stands in for
    /// a `file_io_server`: it has a real ProcessTable mailbox slot, so an
    /// io_request to it lands there.
    fn make_table_caller_and_device() -> (Arc<AtomTable>, ProcessTable, Pid, Pid) {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let caller_key = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_key)
            .expect("spawned caller belongs to this process table");
        let device_key = table.spawn(SpawnOpts::default());
        let device = table
            .resident_pid(&device_key)
            .expect("spawned device belongs to this process table");
        (atoms, table, caller, device)
    }

    /// A live registered device owned by ANOTHER scheduler, standing in for the
    /// common case above one scheduler: the pid is in the node-global live set
    /// and in the name registry, but has no `Process` record in this table.
    fn register_sibling_device(
        table: &mut ProcessTable,
        atoms: Arc<AtomTable>,
        name: &str,
    ) -> (ProcessTable, Pid) {
        let mut sibling_owner = ProcessTable::with_pid_directory_in_domain(
            table.pid_directory_handle(),
            atoms,
            table.identity_domain().clone(),
        );
        let sibling = sibling_owner.spawn(SpawnOpts::default());
        assert!(
            table.resident_pid(&sibling).is_none(),
            "the device must be non-resident for this test to mean anything"
        );
        let name = table
            .atom_table()
            .intern(name)
            .expect("device name interns");
        table
            .register_name(name, sibling.clone())
            .expect("a live sibling-owned pid is registrable");
        (sibling_owner, sibling)
    }

    /// `io:put_chars(standard_error, _)` must reach whatever process holds the
    /// name, even when that process is homed on a sibling scheduler.
    ///
    /// Resolving only RESIDENT targets meant the write fell through to
    /// `Device::Stderr` -- a direct host fd-2 write -- whenever the device
    /// happened to be owned elsewhere. That silently defeats every device
    /// swap built on `register/2`, most visibly ExUnit's
    /// `capture_io(:stderr, ...)`, which then returns `""` while the bytes
    /// scroll past on the real terminal.
    #[test]
    fn put_chars_routes_to_a_sibling_owned_standard_error() {
        let (atoms, mut table, caller, _resident) = make_table_caller_and_device();
        let (_sibling_owner, sibling) =
            register_sibling_device(&mut table, atoms, "standard_error");

        match resolve_put_chars_device(
            &atom("standard_error"),
            &caller,
            &dreamvm_process::ResidentOps::bind(&mut table, None),
        ) {
            Device::IoServer(pid) => assert_eq!(pid, sibling),
            other => panic!("expected the registered io_server, got {other:?}"),
        }
    }

    /// ...and `io:format/3` must agree with it on the same device.
    ///
    /// `standard_error` used to be excluded from the registered-name lookup
    /// entirely, so the two entry points disagreed: `put_chars` honoured a
    /// re-registered device and `format` did not.
    #[test]
    fn format_3_routes_to_a_sibling_owned_standard_error() {
        let (atoms, mut table, caller, _resident) = make_table_caller_and_device();
        let (_sibling_owner, sibling) =
            register_sibling_device(&mut table, atoms, "standard_error");

        assert_eq!(
            registered_format_io_server(
                &atom("standard_error"),
                &caller,
                &dreamvm_process::ResidentOps::bind(&mut table, None)
            ),
            Some(sibling)
        );
    }

    /// With nothing registered under the name, both keep the direct
    /// host-stderr write they have always had.
    #[test]
    fn unregistered_standard_error_still_writes_to_the_host() {
        let (_atoms, mut table, caller, _device) = make_table_caller_and_device();

        assert!(matches!(
            resolve_put_chars_device(
                &atom("standard_error"),
                &caller,
                &dreamvm_process::ResidentOps::bind(&mut table, None)
            ),
            Device::Stderr
        ));
        assert_eq!(
            registered_format_io_server(
                &atom("standard_error"),
                &caller,
                &dreamvm_process::ResidentOps::bind(&mut table, None)
            ),
            None
        );
    }

    /// Drain the device's single mailbox message.
    fn take_device_msg(table: &mut ProcessTable, device: &Pid) -> Term {
        let proc = table.get_mut(device).expect("device alive");
        match proc.inbox.try_receive(|_| true) {
            RecvResult::Consumed(msg) => msg,
            other => panic!("device mailbox must hold one io_request, got {other:?}"),
        }
    }

    /// Assert `msg` is `{io_request, FromPid, _ReplyAsRef, {put_chars, unicode,
    /// <<expected>>}}` and return nothing.
    fn assert_put_chars_io_request(msg: &Term, from: &Pid, expected: &[u8]) {
        let ReprView::Tuple(t) = msg.view() else {
            panic!("io_request must be a 4-tuple, got {msg:?}");
        };
        assert_eq!(t.len(), 4, "io_request arity: {t:?}");
        assert!(
            matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "io_request"),
            "tag must be io_request: {:?}",
            t[0]
        );
        match t[1].view() {
            ReprView::Pid(p) => {
                assert_eq!(p.to_erly(), from.to_erly(), "From must be the caller pid")
            }
            other => panic!("From must be a pid, got {other:?}"),
        }
        assert!(
            matches!(t[2].view(), ReprView::Ref(_)),
            "ReplyAs must be a fresh ref, got {:?}",
            t[2]
        );
        let ReprView::Tuple(inner) = t[3].view() else {
            panic!("request must be a tuple, got {:?}", t[3]);
        };
        assert_eq!(inner.len(), 3, "put_chars request arity: {inner:?}");
        assert!(
            matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "put_chars"),
            "request tag must be put_chars: {:?}",
            inner[0]
        );
        assert!(
            matches!(inner[1].view(), ReprView::Atom(a) if a.atom().as_str() == "unicode"),
            "encoding must be unicode: {:?}",
            inner[1]
        );
        match inner[2].view() {
            ReprView::Binary(b) => assert_eq!(b, expected, "rendered bytes mismatch"),
            other => panic!("put_chars payload must be a binary, got {other:?}"),
        }
    }

    /// Assert `msg` is the OTP function-form io_request
    /// `{io_request, FromPid, _ReplyAsRef, {put_chars, unicode, io_lib, Func,
    /// [Format, Args]}}` and return `(format_term, args_term)` so the caller can
    /// assert Format/Args were forwarded UNEVALUATED (structurally identical to
    /// the originals, not a rendered binary).
    ///
    /// OTP source: `lib/stdlib/src/io.erl::io_request(Pid, {format,F,A}) ->
    /// bc_req(Pid, {put_chars,unicode,io_lib,format,[F,A]}, false)` (io.erl:1752);
    /// the modern-io_server `bc_req` returns it unchanged (io.erl:1738). The CT
    /// consumer `test_server_gl:io_req({put_chars,Enc,Mod,Func,[Format,Args]},...)`
    /// (test_server_gl.erl:307) matches exactly this shape.
    fn assert_format_function_form(msg: &Term, from: &Pid, func: &str) -> (Term, Term) {
        let ReprView::Tuple(t) = msg.view() else {
            panic!("io_request must be a 4-tuple, got {msg:?}");
        };
        assert_eq!(t.len(), 4, "io_request arity: {t:?}");
        assert!(
            matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "io_request"),
            "tag must be io_request: {:?}",
            t[0]
        );
        match t[1].view() {
            ReprView::Pid(p) => {
                assert_eq!(p.to_erly(), from.to_erly(), "From must be the caller pid")
            }
            other => panic!("From must be a pid, got {other:?}"),
        }
        assert!(
            matches!(t[2].view(), ReprView::Ref(_)),
            "ReplyAs must be a fresh ref, got {:?}",
            t[2]
        );
        let ReprView::Tuple(inner) = t[3].view() else {
            panic!("request must be a tuple, got {:?}", t[3]);
        };
        assert_eq!(
            inner.len(),
            5,
            "function-form put_chars request must be a 5-tuple: {inner:?}"
        );
        assert!(
            matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "put_chars"),
            "request tag must be put_chars: {:?}",
            inner[0]
        );
        assert!(
            matches!(inner[1].view(), ReprView::Atom(a) if a.atom().as_str() == "unicode"),
            "encoding must be unicode: {:?}",
            inner[1]
        );
        assert!(
            matches!(inner[2].view(), ReprView::Atom(a) if a.atom().as_str() == "io_lib"),
            "module must be io_lib: {:?}",
            inner[2]
        );
        assert!(
            matches!(inner[3].view(), ReprView::Atom(a) if a.atom().as_str() == func),
            "function must be {func:?}: {:?}",
            inner[3]
        );
        // inner[4] is the [Format, Args] cons list.
        let ReprView::Cons(fmt, rest) = inner[4].view() else {
            panic!(
                "function args must be a [Format, Args] list, got {:?}",
                inner[4]
            );
        };
        let ReprView::Cons(args, tail) = rest.view() else {
            panic!("function args must have an Args element, got {rest:?}");
        };
        assert!(
            matches!(tail.view(), ReprView::Nil),
            "function args list must be exactly [Format, Args], got extra tail {tail:?}"
        );
        ((*fmt).clone(), (*args).clone())
    }

    /// Structural equality of two terms by deep view comparison -- enough to
    /// assert a forwarded Format/Args is the SAME term that went in (unevaluated,
    /// not rendered).
    fn terms_equal(a: &Term, b: &Term) -> bool {
        match (a.view(), b.view()) {
            (ReprView::Nil, ReprView::Nil) => true,
            (ReprView::Int(x), ReprView::Int(y)) => x == y,
            (ReprView::Atom(x), ReprView::Atom(y)) => x.atom().as_str() == y.atom().as_str(),
            (ReprView::Binary(x), ReprView::Binary(y)) => x == y,
            (ReprView::Cons(xh, xt), ReprView::Cons(yh, yt)) => {
                terms_equal(xh, yh) && terms_equal(xt, yt)
            }
            (ReprView::Tuple(xs), ReprView::Tuple(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(p, q)| terms_equal(p, q))
            }
            _ => false,
        }
    }

    #[test]
    fn io_format_3_to_pid_device_sends_function_form_unevaluated() {
        // OTP forwards Format/Args UNEVALUATED to the io_server as
        // {put_chars, unicode, io_lib, format, [Format, Args]} (io.erl:1752).
        // DREAM previously rendered locally and sent {put_chars, unicode, Binary}
        // -- this asserts the function form with the originals intact.
        let (_atoms, mut table, caller, device) = make_table_caller_and_device();
        let device_term = Term::pid(device.clone());

        let fmt = estr("~p~n");
        let args = elist(vec![Term::tuple(vec![atom("tag"), Term::int(1)])]);

        let ret = bif_io_format_3_inner(
            &caller,
            device_term,
            fmt.clone(),
            args.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("format to a live device pid must not error");

        assert!(
            matches!(ret, NativeOutcome::Trap(_)),
            "a live local device pid must produce a Trap (awaiting io_reply)"
        );
        let msg = take_device_msg(&mut table, &device);
        let (sent_fmt, sent_args) = assert_format_function_form(&msg, &caller, "format");
        assert!(
            terms_equal(&sent_fmt, &fmt),
            "Format must be forwarded unevaluated (not rendered): sent {sent_fmt:?}"
        );
        assert!(
            terms_equal(&sent_args, &args),
            "Args must be forwarded unevaluated: sent {sent_args:?}"
        );
    }

    #[test]
    fn io_format_3_to_pid_device_deep_iolist_format_does_not_badarg() {
        // B-CT-IOFMT regression: a deep-iolist Format -- ["$tc_html", "x ~p~n"] --
        // is exactly what ct_logs:tc_io_format/3 passes. The OLD local-render path
        // raised badarg in format_to_string BEFORE any send (format_string only
        // walks a FLAT charlist). The function-form path forwards it unevaluated,
        // so the BIF must NOT raise and the io_server receives the deep iolist
        // verbatim -- where test_server_gl:io_req strips the "$tc_html" sentinel
        // (test_server_gl.erl:309) and runs io_lib:format itself.
        let (_atoms, mut table, caller, device) = make_table_caller_and_device();
        let device_term = Term::pid(device.clone());

        // Deep iolist: ["$tc_html", "x ~p~n"] as a list of two charlists.
        let deep_fmt = elist(vec![estr("$tc_html"), estr("x ~p~n")]);
        let args = elist(vec![atom("world")]);

        let ret = bif_io_format_3_inner(
            &caller,
            device_term,
            deep_fmt.clone(),
            args.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("deep-iolist Format to a pid device must NOT badarg (the bug)");

        assert!(
            matches!(ret, NativeOutcome::Trap(_)),
            "live device pid -> Trap even with a deep-iolist Format"
        );
        let msg = take_device_msg(&mut table, &device);
        let (sent_fmt, sent_args) = assert_format_function_form(&msg, &caller, "format");
        assert!(
            terms_equal(&sent_fmt, &deep_fmt),
            "deep-iolist Format must be forwarded unevaluated and intact: sent {sent_fmt:?}"
        );
        assert!(
            terms_equal(&sent_args, &args),
            "Args must be forwarded unevaluated: sent {sent_args:?}"
        );
    }

    #[test]
    fn io_fwrite_3_to_pid_device_sends_fwrite_function_form() {
        // io:fwrite forwards the `fwrite` function atom per OTP io.erl:1754.
        let (_atoms, mut table, caller, device) = make_table_caller_and_device();
        let device_term = Term::pid(device.clone());

        let fmt = estr("~w");
        let args = elist(vec![Term::int(7)]);

        let ret = bif_io_fwrite_3_inner(
            &caller,
            device_term,
            fmt.clone(),
            args.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("fwrite to a live device pid must not error");

        assert!(
            matches!(ret, NativeOutcome::Trap(_)),
            "live device pid -> Trap"
        );
        let msg = take_device_msg(&mut table, &device);
        let (sent_fmt, sent_args) = assert_format_function_form(&msg, &caller, "fwrite");
        assert!(terms_equal(&sent_fmt, &fmt), "Format unevaluated");
        assert!(terms_equal(&sent_args, &args), "Args unevaluated");
    }

    #[test]
    fn io_put_chars_2_to_pid_device_sends_put_chars_io_request() {
        let (_atoms, mut table, caller, device) = make_table_caller_and_device();
        let device_term = Term::pid(device.clone());

        let ret = bif_io_put_chars_2_inner(
            &caller,
            device_term,
            estr("plain\n"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("put_chars to a live device pid must not error");

        assert!(
            matches!(ret, NativeOutcome::Trap(_)),
            "a live local device pid must produce a Trap"
        );
        let msg = take_device_msg(&mut table, &device);
        assert_put_chars_io_request(&msg, &caller, b"plain\n");
    }

    #[test]
    fn io_put_chars_2_to_pid_device_utf8_encodes_non_ascii_codepoints() {
        // OTP's io.erl io_request/2 encodes the put_chars chardata to a UTF-8
        // binary (`unicode:characters_to_binary(Chars, unicode)`) before sending
        // `{put_chars, unicode, Binary}` to the io_server. A non-Latin-1
        // codepoint must therefore arrive UTF-8-encoded: `[16#E9]` (`é`) ->
        // <<195,169>>, NOT the Latin-1 byte collapse <<233>> that the raw
        // host-stdio path would produce. Without the fix the encoded
        // file_io_server fails to decode <<233>> as UTF-8 and drops the write.
        let (_atoms, mut table, caller, device) = make_table_caller_and_device();
        let device_term = Term::pid(device.clone());

        // [16#41, 16#E9, 16#20AC] = "A", "é", "€".
        let chars = elist(vec![Term::int(0x41), Term::int(0xE9), Term::int(0x20AC)]);
        let ret = bif_io_put_chars_2_inner(
            &caller,
            device_term,
            chars,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("put_chars to a live device pid must not error");
        assert!(
            matches!(ret, NativeOutcome::Trap(_)),
            "live device pid -> Trap"
        );

        let msg = take_device_msg(&mut table, &device);
        assert_put_chars_io_request(&msg, &caller, &[0x41, 0xC3, 0xA9, 0xE2, 0x82, 0xAC]);
    }

    #[test]
    fn io_format_3_to_dead_pid_device_raises_terminated() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller_key = table.spawn(SpawnOpts::default());
        let caller = table
            .resident_pid(&caller_key)
            .expect("spawned caller belongs to this process table");
        let dead_key = table.spawn(SpawnOpts::default());
        let dead = table
            .resident_pid(&dead_key)
            .expect("spawned device belongs to this process table");
        table.exit_process(&dead, dreamvm_process::ExitReason::Normal);

        let error = bif_io_format_3_inner(
            &caller,
            Term::pid(dead),
            estr("~p~n"),
            elist(vec![atom("x")]),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect_err("OTP o_request raises when its io device is dead");
        assert_eq!(error.value, atom("terminated"));
    }

    /// Read `erlang:statistics(io)`'s `{{input,In},{output,Out}}` shape via the
    /// `gather_io_bytes/2` BIF and return `(In, Out)`, asserting the shape.
    fn read_io_byte_totals() -> (i64, i64) {
        let r = crate::erts_internal::bif_erts_internal_gather_io_bytes_inner(
            Term::nil(),
            Term::int(1),
        )
        .expect("gather_io_bytes must not error");
        let ReprView::Tuple(outer) = r.view() else {
            panic!("statistics(io) must be a 2-tuple, got {r:?}");
        };
        assert_eq!(outer.len(), 2, "statistics(io) outer arity");
        let extract = |t: &Term, tag: &str| -> i64 {
            let ReprView::Tuple(pair) = t.view() else {
                panic!("{tag} element must be a 2-tuple, got {t:?}");
            };
            assert_eq!(pair.len(), 2, "{tag} pair arity");
            assert!(
                matches!(pair[0].view(), ReprView::Atom(a) if a.atom().as_str() == tag),
                "{tag} tag mismatch: {:?}",
                pair[0]
            );
            match pair[1].view() {
                ReprView::Int(n) => n,
                other => panic!("{tag} count must be an integer, got {other:?}"),
            }
        };
        (extract(&outer[0], "input"), extract(&outer[1], "output"))
    }

    /// `erlang:statistics(io)`'s output counter must advance by at least the
    /// number of bytes a console write emits -- a live cumulative counter, not
    /// the historical frozen `{{input,0},{output,0}}` stub.
    ///
    /// DELTA-based (the absolute value is VM-internal and not byte-matchable to
    /// C BEAM): take a Before snapshot, write a known-N-byte payload to the
    /// console output device, take an After snapshot, and assert the output
    /// total advanced by at least N while the shape stays `{{input,Int},
    /// {output,Int}}`. Fails on the pre-fix stub (After == Before == 0).
    #[test]
    fn statistics_io_output_counter_advances_on_console_write() {
        // `dreamvm_host_stdout` is the private host-sink sentinel the user_io
        // server writes to; it classifies to `Device::Stdout` and reaches the
        // raw host-fd write path that feeds the output counter.
        // Install a private per-thread VM so the counter read/write is
        // isolated from the process-wide fallback other parallel tests share.
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(Arc::clone(&vm));

        let (_atoms, mut table, caller, _device) = make_table_caller_and_device();
        let host_stdout = atom("dreamvm_host_stdout");

        // A known ASCII payload: in the default (non-raw) console mode
        // `cook_stdout_nl` is a no-op, so the bytes written equal the payload
        // length. 26 bytes.
        let payload = "abcdefghijklmnopqrstuvwxyz";
        let n = payload.len() as i64;

        let (_in_before, out_before) = read_io_byte_totals();

        let ret = bif_io_put_chars_2_inner(
            &caller,
            host_stdout,
            estr(payload),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("put_chars to the host sink must not error");
        assert!(
            matches!(ret, NativeOutcome::Return(ref t) if matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "ok")),
            "put_chars to a host sink returns ok, got {ret:?}"
        );

        let (_in_after, out_after) = read_io_byte_totals();

        assert!(
            out_after - out_before >= n,
            "statistics(io) output counter must advance by >= {n} bytes \
             (before={out_before}, after={out_after}); the pre-fix stub froze it at 0"
        );

        crate::vm_registries::clear_current_vm();
    }
}
