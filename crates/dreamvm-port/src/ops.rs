//! BIF body implementations for `erlang:open_port/2`, `port_command/2`,
//! `port_close/1`, and `port_info/1-2`.
//!
//! The default functions take DREAM `Term` arguments and return legacy term or
//! native outcomes. The selected functions instead accept decoded host values,
//! identity wrappers, and `OwnedTerm` sources, then return typed host plans for
//! the lexical interpreter settlement frame. They are standalone because port
//! operations need the port table and, for host I/O, a Tokio runtime handle.
//!
//! ## OTP citations (per BIF)
//!
//! - `open_port/2`: `open_driver`.
//! - `port_command/2`: `erts_port_command`.
//! - `port_close/1`: `close_port`.
//! - `port_info/1-2`: `erts_internal_port_info_1/2`; `erts_bld_port_info`.

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
use std::sync::OnceLock;

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::NativeOutcome;
use dreamvm_term::{Pid as DreamPid, Port as DreamPort};
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
use dreamvm_term::{ReprOwned, ReprView, Term};
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
use erly_symbols::Atom;
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
use num_bigint::Sign;

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
use crate::port::{BusyLimits, Direction, PacketMode, PortConfig, SpawnIo};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::port::{PortWrite, PortWriteCompletion};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::table::PreparedPortClose;
use crate::table::{PortIdentityError, PortTable};

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn atom(name: &str) -> Atom {
    // OnceLock cache per atom-literal call site -- avoids repeated allocations.
    Atom::from_utf8(name.as_bytes()).unwrap_or_else(|_| panic!("atom({name:?}) is not valid UTF-8"))
}

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn atom_term(name: &str) -> Term {
    Term::atom(atom(name))
}

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn system_limit() -> Exception {
    Exception::system_limit_no_interner()
}

// ---------------------------------------------------------------------------
// Message-shape builders
// ---------------------------------------------------------------------------

/// Build the standard `{Port, {data, Data}}` port data message.
///
/// OTP: `deliver_read_message`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_data_message(port_id: &DreamPort, data: Vec<u8>, binary_mode: bool) -> Term {
    let port_term = local_port_term(port_id);
    let data_atom = atom_term("data");
    let data_term = port_data_payload(data, binary_mode);
    let inner = Term::tuple(vec![data_atom, data_term]);
    Term::tuple(vec![port_term, inner])
}

/// Build the `Data` payload for a port data message.
///
/// OTP default port mode is list mode, so bytes are delivered as a proper
/// list of integers unless the caller passed `binary` (or `{mode,binary}`).
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_data_payload(data: Vec<u8>, binary_mode: bool) -> Term {
    if binary_mode {
        Term::binary(data)
    } else {
        data.into_iter().rev().fold(Term::nil(), |acc, byte| {
            Term::cons(Term::from(byte as i64), acc)
        })
    }
}

/// Build the line-mode `Data` payload: `{eol | noeol, Line}`.
///
/// In `{line, L}` mode OTP wraps the line bytes in an `eol`/`noeol` 2-tuple
/// before the `data` tag, so the owner receives
/// `{Port, {data, {eol, Line}}}` for a complete line and
/// `{Port, {data, {noeol, Line}}}` for a length-capped chunk or a trailing
/// partial line at EOF.
///
/// OTP: `deliver_read_message`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_line_data_payload(data: Vec<u8>, eol: bool, binary_mode: bool) -> Term {
    let line = port_data_payload(data, binary_mode);
    let tag = if eol {
        atom_term("eol")
    } else {
        atom_term("noeol")
    };
    Term::tuple(vec![tag, line])
}

/// Build `{Port, eof}`.
///
/// OTP: `deliver_read_message` EOF path.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_eof_message(port_id: &DreamPort) -> Term {
    let port_term = local_port_term(port_id);
    let eof = atom_term("eof");
    Term::tuple(vec![port_term, eof])
}

/// Build `{Port, closed}`.
///
/// OTP: the close-port delivery path.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_closed_message(port_id: &DreamPort) -> Term {
    let port_term = local_port_term(port_id);
    let closed = atom_term("closed");
    Term::tuple(vec![port_term, closed])
}

/// Build `{'EXIT', Port, Reason}`: the link-propagated port-exit signal a
/// trapping owner receives when the port terminates.
///
/// `erlang:port_close/1` terminates the port with reason `normal`; the owner
/// is atomically linked to the port at open time, so OTP propagates the exit
/// over that link. A trapping owner sees `{'EXIT', Port, normal}`; a
/// non-trapping owner ignores a `normal` exit (the caller gates on
/// `trap_exit`). `Reason` is an atom (`normal`).
///
/// OTP: `terminate_port` link-exit propagation.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_exit_message(port_id: &DreamPort, reason: &str) -> Term {
    let port_term = local_port_term(port_id);
    let exit_atom = atom_term("EXIT");
    let reason_atom = atom_term(reason);
    Term::tuple(vec![exit_atom, port_term, reason_atom])
}

/// Build `{Port, {exit_status, N}}`.
///
/// OTP: `deliver_exit_status`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_exit_status_message(port_id: &DreamPort, status: i32) -> Term {
    let port_term = local_port_term(port_id);
    let exit_status_atom = atom_term("exit_status");
    let status_term = Term::from(status as i64);
    let inner = Term::tuple(vec![exit_status_atom, status_term]);
    Term::tuple(vec![port_term, inner])
}

// ---------------------------------------------------------------------------
// open_port/2
// ---------------------------------------------------------------------------

/// Parse `open_port` arguments and open a port in the table.
///
/// `port_name` must be `{spawn, Cmd}` or `{spawn_executable, Path}`.
/// `opts` is a proper Erlang list of `{args, [...]}`, `{cd, Dir}`, `binary`,
/// `eof`, `exit_status`. Unknown options raise `badarg`.
///
/// Returns `Term::port(...)` on success.
///
/// Raises `error:badarg` on invalid arguments or if the OS process cannot be
/// spawned, and `error:system_limit` when the `+Q` port-table limit is reached.
/// The `system_limit` path mirrors `erts_open_driver`, which returns
/// `SYSTEM_LIMIT` when `create_port` cannot allocate a port-table slot.
///
/// # Errors
///
/// Returns `Exception::badarg` on invalid arguments, or `Exception::system_limit`
/// when the port table is full.
///
/// OTP: `erlang:open_port(PortName, PortSettings)`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn open_port(
    port_name: Term,
    opts: Term,
    owner_pid: DreamPid,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<Term, Exception> {
    // Enforce the `+Q` cap before opening anything (OS spawn or IP tracer):
    // a full port table raises `error:system_limit`, matching OTP and bounding
    // unbounded port creation (the production OOM lever on the port axis).
    if table.at_port_limit() {
        return Err(system_limit());
    }
    // `dbg:trace_port(ip, {PortNo, QueueSize})` opens its tracer via
    // `open_port({spawn, "trace_ip_drv PortNo QueueSize Flags"}, [eof])`
    // (`lib/runtime_tools/src/dbg.erl:1322-1342`). Recognise that driver form
    // and create a listener-backed `IpTracerPort` instead of forking a shell --
    // there is no `trace_ip_drv` executable, the driver is in-VM.
    if let Some(spec) = ip_tracer_spec(&port_name) {
        return open_ip_tracer_port(spec, owner_pid, table);
    }
    // `file:open(Bin, [ram, ...])` and `erl_tar:extract({binary, _}, ...)` open
    // the in-VM `ram_file_drv` via `open_port({spawn, "ram_file_drv"}, Opts)`
    // (`lib/kernel/src/ram_file.erl` `ll_open`). There is no such executable;
    // create an in-memory `RamFilePort` instead of forking a shell. `Opts` is
    // `[binary]` (read mode) or `[]` (list mode); the `binary` flag governs how
    // the data-reply tail is delivered.
    if is_ram_file_drv(&port_name) {
        let binary_mode = opts_contains_binary(&opts);
        let port_id = table
            .register_ram_file(binary_mode, owner_pid)
            .map_err(|_| badarg())?;
        return Ok(local_port_term(&port_id));
    }
    // `open_port({fd, In, Out}, Opts)`: a non-spawning port backed by ALREADY-
    // open inherited descriptors -- `In` (read) and `Out` (write) -- NOT a
    // spawned subprocess. The motivating consumer is `peer:io_server/0`, whose
    // control channel is `open_port({fd, 0, 1}, [eof, binary])` over the VM's
    // own stdin/stdout. Wire it into the same reader-task / channel machinery.
    if let Some((in_fd, out_fd)) = fd_port_fds(&port_name) {
        // Reuse the standard option parser for `eof` / `binary` / `{packet,
        // N}` / `line`. An fd port has no executable, so program/args/tag are
        // synthetic placeholders; the `Spawn` tag rejects `{args, _}`, which
        // has no meaning for an fd port (matching OTP).
        let config = parse_port_opts(
            "fd".to_string(),
            Vec::new(),
            "fd".to_string(),
            PortNameTag::Spawn,
            opts,
        )?;
        let port_id = table
            .open_fd_port(in_fd, out_fd, &config, owner_pid, handle)
            .map_err(|_| badarg())?;
        return Ok(local_port_term(&port_id));
    }
    let (program, spawn_args, otp_name, name_tag) = parse_port_name(port_name)?;
    let config = parse_port_opts(program, spawn_args, otp_name, name_tag, opts)?;
    let port_id = table
        .open_port(&config, owner_pid, handle)
        .map_err(|_| badarg())?;
    Ok(local_port_term(&port_id))
}

/// Open one completely decoded selected host target.
///
/// This lower boundary returns only the VM-owned port identity or a scalar
/// error class. The lexical caller builds its destination terminal under the
/// sole process-term lender. Every table kind reserves its exact slot before
/// spawning, wrapping descriptors, binding a tracer listener, or registering
/// a RAM-file driver.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn open_port_selected(
    target: crate::ResidentPortOpen,
    owner: DreamPid,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<DreamPort, crate::ResidentPortOpenError> {
    table
        .prepare_selected_port_open(target, owner)?
        .prepare_host(handle)
        .map(|prepared| prepared.commit())
}

/// The parsed `trace_ip_drv` spawn-command arguments: the TCP port to listen on
/// (0 = ephemeral) and the bounded queue size.
///
/// OTP command form: `"trace_ip_drv <PortNo> <QueueSize> <Flags>"`
/// (the driver parses it with `sscanf`). `Flags` is always `2`
/// (`FLAG_FILL_ALWAYS`) from dbg; DREAM's `IpTracerPort` already fills the
/// queue regardless of a connected client, so the flag value is accepted but
/// not separately stored.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
struct IpTracerSpec {
    port_no: u16,
    queue_size: usize,
    name: String,
}

/// Recognise a `{spawn, "trace_ip_drv P Q F"}` port name and parse its args.
///
/// Returns `None` for any non-IP-tracer port name (the normal `open_port`
/// path). A `{spawn, _}` whose command starts with `trace_ip_drv` but is
/// otherwise malformed also returns `None`, so it falls through to the shell
/// path and raises the usual `badarg` (there is no such executable).
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn ip_tracer_spec(port_name: &Term) -> Option<IpTracerSpec> {
    let ReprView::Tuple(elems) = port_name.view() else {
        return None;
    };
    if elems.len() != 2 {
        return None;
    }
    let ReprView::Atom(tag) = elems[0].view() else {
        return None;
    };
    if tag.atom().as_str() != "spawn" {
        return None;
    }
    let cmd = term_to_string(&elems[1]).ok()?;
    parse_trace_ip_drv_cmd(&cmd)
}

/// Parse the `"trace_ip_drv <PortNo> <QueueSize> <Flags>"` command string.
///
/// OTP: `sscanf(buff, "trace_ip_drv %d %d %d", ...)`, rejecting `portno < 0`
/// or `quesiz < 0`. DREAM only needs the port and queue size; the flags field
/// is parsed for shape-validation but ignored (dbg always passes
/// `FLAG_FILL_ALWAYS`, which is DREAM's queue policy).
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn parse_trace_ip_drv_cmd(cmd: &str) -> Option<IpTracerSpec> {
    let mut it = cmd.split_whitespace();
    if it.next()? != "trace_ip_drv" {
        return None;
    }
    let port_no: u16 = it.next()?.parse().ok()?;
    let queue_size: usize = it.next()?.parse().ok()?;
    // A flags field is present in the OTP form; parse it for shape validation.
    let _flags: u32 = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None; // trailing garbage
    }
    Some(IpTracerSpec {
        port_no,
        queue_size,
        name: cmd.to_string(),
    })
}

/// Recognise the `{spawn, "ram_file_drv"}` port name.
///
/// The driver name is matched exactly (no trailing args, unlike `trace_ip_drv`):
/// `ram_file.erl` always spawns the bare driver name and passes the file data
/// via the first `port_command` (`RAM_FILE_OPEN`), not the spawn string.
///
/// OTP: `erlang:open_port({spawn, ?RAM_FILE_DRV}, Opts)` with
/// `?RAM_FILE_DRV = "ram_file_drv"`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn is_ram_file_drv(port_name: &Term) -> bool {
    let ReprView::Tuple(elems) = port_name.view() else {
        return false;
    };
    if elems.len() != 2 {
        return false;
    }
    let ReprView::Atom(tag) = elems[0].view() else {
        return false;
    };
    if tag.atom().as_str() != "spawn" {
        return false;
    }
    matches!(term_to_string(&elems[1]), Ok(cmd) if cmd == "ram_file_drv")
}

/// Recognise an `open_port({fd, In, Out}, _)` port name and extract the two
/// inherited descriptors.
///
/// `{fd, In, Out}` is a 3-tuple (unlike the 2-tuple `{spawn, _}` /
/// `{spawn_executable, _}` forms), so `parse_port_name` rejects it outright;
/// this recognises it ahead of that path. `In` / `Out` are small integers.
/// Returns `None` for any non-`fd` name or non-integer descriptor, letting the
/// caller fall through to `parse_port_name` and raise the usual `badarg`.
///
/// OTP: `open_port({fd, In, Out}, Opts)` opens the `fd` driver over the two
/// already-open descriptors.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn fd_port_fds(port_name: &Term) -> Option<(i64, i64)> {
    let ReprView::Tuple(elems) = port_name.view() else {
        return None;
    };
    if elems.len() != 3 {
        return None;
    }
    let ReprView::Atom(tag) = elems[0].view() else {
        return None;
    };
    if tag.atom().as_str() != "fd" {
        return None;
    }
    let ReprView::Int(in_fd) = elems[1].view() else {
        return None;
    };
    let ReprView::Int(out_fd) = elems[2].view() else {
        return None;
    };
    Some((in_fd, out_fd))
}

/// Whether the `open_port` options list contains the bare `binary` atom.
///
/// `ram_file:open_mode/1` translates a `binary` open mode into a `[binary]`
/// `open_port` option (`lib/kernel/src/ram_file.erl`), which sets the port to
/// binary delivery mode. Non-list opts (already validated elsewhere) read as
/// list mode.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn opts_contains_binary(opts: &Term) -> bool {
    let mut cur = opts.clone();
    loop {
        let next = match cur.view() {
            ReprView::Cons(head, tail) => {
                if let ReprView::Atom(a) = head.view()
                    && a.atom().as_str() == "binary"
                {
                    return true;
                }
                tail.clone()
            }
            _ => return false,
        };
        cur = next;
    }
}

/// Bind the IP-tracer's TCP listener and register it in the port table.
///
/// Binds `0.0.0.0:<PortNo>` (0 = ephemeral) and listens for the remote
/// `dbg:trace_client(ip, Host, PortNo)` to connect. The accept happens lazily
/// on the scheduler's post-slot `flush_ip_tracers` drain. Returns the new
/// port's `Term`.
///
/// OTP: `trace_ip_drv` `start` binds and listens.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn open_ip_tracer_port(
    spec: IpTracerSpec,
    owner: DreamPid,
    table: &mut PortTable,
) -> Result<Term, Exception> {
    use std::net::TcpListener;

    // OTP binds `INADDR_ANY:PortNo` (`trace_ip_drv.c:303-307`).
    let listener = TcpListener::bind(("0.0.0.0", spec.port_no)).map_err(|_| badarg())?;
    let tracer =
        crate::ip_tracer::IpTracerPort::listen(listener, spec.queue_size).map_err(|_| badarg())?;
    let port_id = table
        .register_ip_tracer(tracer, owner, spec.name)
        .map_err(|_| badarg())?;
    Ok(local_port_term(&port_id))
}

/// Whether the port name specifies shell-invocation (`spawn`) or direct exec
/// (`spawn_executable`).
///
/// This is returned by `parse_port_name` so that `parse_port_opts` can
/// enforce OTP's rule that `{args, [...]}` is only valid for
/// `spawn_executable` (passing explicit args to a `spawn` port has no OTP
/// equivalent; OTP ignores them or raises `badarg` depending on the version).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub(crate) enum PortNameTag {
    /// `{spawn, Cmd}`: run `Cmd` via `/bin/sh -c Cmd`.
    Spawn,
    /// `{spawn_executable, Path}`: exec `Path` directly with explicit args.
    SpawnExecutable,
}

/// Parse the `PortName` argument.
///
/// Accepts `{spawn, Cmd}` and `{spawn_executable, Path}`.
///
/// For `{spawn, Cmd}`: the command string is passed to `/bin/sh -c Cmd` so that
/// shell metacharacters (`|`, `;`, `&&`, `$VAR`, etc.) work identically to how
/// they do in C BEAM. The returned `(program, args)` is `("/bin/sh", ["-c",
/// cmd])`.
///
/// For `{spawn_executable, Path}`: the path is used as-is and the argument
/// list comes from the `{args, [...]}` option.
///
/// Returns `(program_string, args_from_spawn_name, port_name, tag)`.
///
/// `port_name` is the OTP `erlang:port_info(P, name)` value: the literal
/// command/path the user passed (the `Cmd` for `{spawn, Cmd}`, not the
/// `/bin/sh` DREAM execs it through, and the `Path` for
/// `{spawn_executable, Path}`).
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn parse_port_name(t: Term) -> Result<(String, Vec<String>, String, PortNameTag), Exception> {
    let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
        return Err(badarg());
    };
    if elems.len() != 2 {
        return Err(badarg());
    }

    let tag = match elems[0].view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => return Err(badarg()),
    };
    let tag_str = tag.atom().as_str();

    match tag_str {
        "spawn" => {
            // OTP: `{spawn, Command}` runs Command through the shell.
            // Equivalent to C BEAM's `erts/emulator/beam/io.c` `open_driver`
            // `spawn` path which invokes `sh -c Command` on POSIX systems.
            // The port *name* is the full Command string (the value observer's
            // port panel renders), not the `/bin/sh` executable.
            let cmd = term_to_string(&elems[1])?;
            Ok((
                "/bin/sh".to_string(),
                vec!["-c".to_string(), cmd.clone()],
                cmd,
                PortNameTag::Spawn,
            ))
        }
        "spawn_executable" => {
            let program = term_to_string(&elems[1])?;
            Ok((
                program.clone(),
                vec![],
                program,
                PortNameTag::SpawnExecutable,
            ))
        }
        _ => Err(badarg()),
    }
}

/// Parse the `PortSettings` option list.
///
/// Recognises `{args, [String]}`, `{arg0, String}`, `{cd, Dir}`, `{env, [...]}`,
/// `binary`, `eof`, `exit_status`, `hide`, `use_stdio`/`nouse_stdio`,
/// `stderr_to_stdout`, `stream`, `{packet, 1|2|4}`, the bare `line` atom, and
/// `{line, L}`. Raises `badarg` on any unrecognised option (and on `{packet,
/// 0}` / `{packet, line}`, which OTP rejects).
///
/// `{args, [...]}` is only valid for `spawn_executable`; for `spawn` it raises
/// `badarg` (OTP raises `badarg` in this case too: the shell gets the full
/// command string and explicit `{args, [...]}` has no defined semantics
/// there).
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn parse_port_opts(
    program: String,
    mut args: Vec<String>,
    otp_name: String,
    name_tag: PortNameTag,
    opts: Term,
) -> Result<PortConfig, Exception> {
    let mut acc = OptAcc::default();

    // Walk the proper list.
    let mut cur = opts;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                parse_one_opt(&head, name_tag, &mut args, &mut acc)?;
                cur = tail;
            }
            _ => return Err(badarg()), // improper list
        }
    }

    // Mutually exclusive arguments (OTP: `erl_bif_port.c` lines 1018-1022):
    //   - `{line, _}`/`line` and `{packet, _}` may not both be set (a packet
    //     mode of `Line` plus an N-byte packet mode is a contradiction).
    //   - `stderr_to_stdout` requires stdio (`redir_stderr && !use_stdio` ->
    //     `bad_settings`), so it cannot be combined with `nouse_stdio`.
    if acc.line_set && acc.byte_packet_set {
        return Err(badarg());
    }
    if acc.stderr_to_stdout && !acc.use_stdio {
        return Err(badarg());
    }

    // Direction: `in` sets DO_READ, `out` sets DO_WRITE; neither -> default
    // bidirectional (OTP `erl_bif_port.c` lines 991-1016).
    let direction = match (acc.read, acc.write) {
        (false, false) => Direction::ReadWrite, // OTP default when neither given
        (true, false) => Direction::ReadOnly,
        (false, true) => Direction::WriteOnly,
        (true, true) => Direction::ReadWrite,
    };

    Ok(PortConfig {
        name: otp_name,
        program,
        args,
        arg0: acc.arg0,
        cd: acc.cd,
        binary_mode: acc.binary_mode,
        eof: acc.eof,
        exit_status: acc.exit_status,
        packet: acc.packet.unwrap_or_default(),
        env: acc.env,
        stderr_to_stdout: acc.stderr_to_stdout,
        spawn_io: if acc.use_stdio {
            SpawnIo::Stdio
        } else {
            SpawnIo::FileDescriptors3And4
        },
        direction,
        busy_limits_port: acc.busy_limits_port,
    })
}

/// Accumulator threaded through [`parse_one_opt`] while walking the option list.
///
/// Holds the parsed flags plus the bookkeeping the post-walk mutual-exclusion
/// check needs (`line_set` / `byte_packet_set` to detect `line` + `packet`,
/// `use_stdio` for the `stderr_to_stdout` + `nouse_stdio` conflict, and the
/// `in` / `out` direction bits).
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
struct OptAcc {
    arg0: Option<String>,
    cd: Option<String>,
    binary_mode: bool,
    eof: bool,
    exit_status: bool,
    packet: Option<PacketMode>,
    env: Vec<(String, Option<String>)>,
    stderr_to_stdout: bool,
    /// `true` once a `{line, _}` or bare `line` option has been seen.
    line_set: bool,
    /// `true` once a `{packet, N}` option has been seen (line mode excluded).
    byte_packet_set: bool,
    /// `true` unless `nouse_stdio` was given (OTP default: stdio in use).
    use_stdio: bool,
    /// `in` direction option seen (`DO_READ`).
    read: bool,
    /// `out` direction option seen (`DO_WRITE`).
    write: bool,
    /// The port output-queue busy watermarks (`{busy_limits_port, _}`), default
    /// [`BusyLimits::default_band`] (OTP `high = 8192`, `low = 4096`).
    busy_limits_port: BusyLimits,
}

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
impl Default for OptAcc {
    fn default() -> Self {
        Self {
            arg0: None,
            cd: None,
            binary_mode: false,
            eof: false,
            exit_status: false,
            packet: None,
            env: Vec::new(),
            stderr_to_stdout: false,
            line_set: false,
            byte_packet_set: false,
            use_stdio: true,
            read: false,
            write: false,
            busy_limits_port: BusyLimits::default_band(),
        }
    }
}

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn parse_one_opt(
    opt: &Term,
    name_tag: PortNameTag,
    args: &mut Vec<String>,
    acc: &mut OptAcc,
) -> Result<(), Exception> {
    match opt.view() {
        // Recognised atom options.
        ReprView::Atom(idx) => match idx.atom().as_str() {
            "binary" => acc.binary_mode = true,
            "eof" => acc.eof = true,
            "exit_status" => acc.exit_status = true,
            // The bare `line` atom selects line mode with the default maximum
            // line length of 512 bytes.
            //
            // OTP: `erts/emulator/beam/erl_bif_port.c` line 985:
            //   `} else if (*nargs == am_line) { linebuf = 512; }`.
            "line" => {
                acc.packet = Some(PacketMode::Line(512));
                acc.line_set = true;
            }
            // `stream` is the default packet mode (no framing). It is an
            // explicit no-op: OTP accepts it and leaves `packet_bytes = 0`.
            //
            // OTP: `erts/emulator/beam/erl_bif_port.c` line 979:
            //   `} else if (*nargs == am_stream) { opts.packet_bytes = 0; }`.
            "stream" => {}
            // `in` / `out`: data direction (`DO_READ` / `DO_WRITE`). With
            // neither, the port is bidirectional (the default). An `out`-only
            // port delivers no `{Port, {data, _}}` messages to its owner.
            //
            // OTP: `erts/emulator/beam/erl_bif_port.c` lines 991-994.
            "in" => acc.read = true,
            "out" => acc.write = true,
            // `hide` is a Windows-only option that suppresses the console window.
            // On Linux it is a documented no-op.
            //
            // OTP: `erts/preloaded/src/erlang.erl` line 7960 `hide` option:
            // "On MS Windows, this option will hide the window of the next
            //  created process. On other platforms, the option is ignored."
            "hide" => {}
            // `overlapped_io` is a Windows-only I/O-completion option. OTP
            // accepts it on every platform and ignores it off Windows (sets
            // `opts.overlapped_io = 1`, used only by the Windows driver).
            //
            // OTP: `erts/emulator/beam/erl_bif_port.c` line 1001.
            "overlapped_io" => {}
            // `stderr_to_stdout`: merge child stderr into the same pipe as
            // stdout. peer.erl passes this when spawning child nodes.
            //
            // OTP: `erts/preloaded/src/erlang.erl` line 7960
            // `stderr_to_stdout` option.
            "stderr_to_stdout" => acc.stderr_to_stdout = true,
            // `use_stdio` / `nouse_stdio`: whether the child uses fd 0/1
            // (use_stdio, the default for spawned ports) or fd 3/4
            // (nouse_stdio).
            //
            // OTP: `erts/emulator/beam/erl_bif_port.c` lines 981-988;
            // `erts/preloaded/src/erlang.erl` lines 7974-7975.
            "use_stdio" => acc.use_stdio = true,
            "nouse_stdio" => acc.use_stdio = false,
            // OTP raises badarg on unknown options
            // (`erts/preloaded/src/erlang.erl` line 7960).
            _ => return Err(badarg()),
        },
        // Recognised tuple options.
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let key_str = match elems[0].view() {
                ReprView::Atom(k) => k.atom().as_str().to_string(),
                _ => return Err(badarg()),
            };
            match key_str.as_str() {
                "args" => {
                    // `{args, [...]}` is only valid for `spawn_executable`.
                    // OTP raises badarg when used with `spawn`.
                    if name_tag == PortNameTag::Spawn {
                        return Err(badarg());
                    }
                    *args = list_to_strings(&elems[1])?;
                }
                "arg0" => {
                    // Like `{args, ...}`, an explicit argv[0] is meaningful
                    // only for direct executable spawning. OTP parses both
                    // into `opts.argv` and rejects that vector for `spawn`.
                    if name_tag == PortNameTag::Spawn {
                        return Err(badarg());
                    }
                    acc.arg0 = Some(term_to_string(&elems[1])?);
                }
                "cd" => {
                    acc.cd = Some(term_to_string(&elems[1])?);
                }
                "packet" => {
                    acc.packet = Some(parse_packet_mode(&elems[1])?);
                    acc.byte_packet_set = true;
                }
                // `{parallelism, true | false}`: a scheduling hint for whether
                // the port driver may run in parallel. DREAM's single-scheduler
                // port model has no parallel-driver path, so the flag is a
                // validated no-op (only `true`/`false` accepted, else badarg).
                //
                // OTP: `erts/emulator/beam/erl_bif_port.c` lines 913-919.
                "parallelism" if elems[1].as_boolean().is_some() => {}
                "parallelism" => return Err(badarg()),
                // `{busy_limits_port, disabled | {Low, High}}`: the port output-
                // queue busy watermarks driving `port_command/2` back-pressure
                // (chunk 1). The parsed band is stored on the port and honoured
                // by the write path (`Port::write` sets/clears the busy flag).
                //
                // OTP: `erts/emulator/beam/erl_bif_port.c` lines 920-947. The
                // bounds are `[ERL_DRV_BUSY_MSGQ_LIM_MIN=1,
                // ERL_DRV_BUSY_MSGQ_LIM_MAX]`; `disabled` is the sentinel; a
                // `Low > High` pair is silently clamped (`low = high`), not an
                // error.
                "busy_limits_port" => {
                    acc.busy_limits_port = parse_busy_limits(&elems[1])?;
                }
                // `{busy_limits_msgq, disabled | {Low, High}}`: the port TASK
                // message-queue watermarks (`ERTS_PTS_FLG_BUSY_PORT_Q`,
                // `erl_port_task.c`), a distinct mechanism from the output queue.
                // DREAM has no per-port task message queue (commands run inline
                // through the write path), so this stays a validated no-op:
                // shape/range are checked exactly as OTP, but nothing is stored.
                //
                // OTP: `erts/emulator/beam/erl_bif_port.c` lines 948-975.
                "busy_limits_msgq" => {
                    parse_busy_limits(&elems[1])?;
                }
                "env" => {
                    // `{env, [{Key, Val | false}]}` -- set or remove environment
                    // variables in the child process.
                    //
                    // OTP: `erts/preloaded/src/erlang.erl` line 7960 `env` option:
                    // "A list of two-tuples, where the first element is the variable
                    //  name and the second is the value to set it to, or false if the
                    //  variable is to be unset."
                    // `erts/emulator/sys/unix/sys_drivers.c` `open_driver` env path.
                    acc.env = parse_env_list(&elems[1])?;
                }
                "line" => {
                    // `{line, MaxLineLen}` -- enable line-mode delivery. Each
                    // delivered unit is `{Port, {data, {eol | noeol, Line}}}`:
                    // a complete line (<= MaxLineLen, newline stripped) is `eol`;
                    // an over-long line is split into `noeol` chunks of
                    // MaxLineLen bytes. This is the form rebar_utils:sh/2 uses:
                    // `open_port({spawn, Cmd}, [{line, 16384}, ...])`.
                    //
                    // OTP: `erts/emulator/beam/erl_bif_port.c` lines 862-868:
                    //   `} else if (option == am_line) {
                    //        linebuf = signed_val(*tp);
                    //        if (linebuf <= 0) goto bad_settings; }`.
                    // MaxLineLen must be a positive small integer.
                    let max = match elems[1].view() {
                        ReprView::Int(n) if n > 0 => n as usize,
                        _ => return Err(badarg()),
                    };
                    acc.packet = Some(PacketMode::Line(max));
                    acc.line_set = true;
                }
                // Unknown tuple option -- badarg per OTP.
                _ => return Err(badarg()),
            }
        }
        // Any other shape is not a valid port option.
        _ => return Err(badarg()),
    }
    Ok(())
}

/// Parse the `{env, KVList}` option value.
///
/// `KVList` is a proper list of `{Key, Val}` or `{Key, false}` pairs where
/// `Key` is a string (binary or charlist) and `Val` is a string or the atom
/// `false` (which removes the variable from the inherited environment).
///
/// Returns a `Vec<(String, Option<String>)>` where `None` means "remove".
///
/// OTP: `open_port` `env` option; the port driver spawns the child with the
/// VM-owned environment table as the base, then merges the per-port overrides.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn parse_env_list(t: &Term) -> Result<Vec<(String, Option<String>)>, Exception> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                // Each element must be a 2-tuple `{Key, Val | false}`.
                let ReprOwned::Tuple(pair) = head.into_repr_owned() else {
                    return Err(badarg());
                };
                if pair.len() != 2 {
                    return Err(badarg());
                }
                let key = term_to_string(&pair[0])?;
                // Val is either a string (charlist/binary) or the atom `false`.
                let val = match pair[1].view() {
                    ReprView::Atom(a) if a.atom().as_str() == "false" => None,
                    _ => Some(term_to_string(&pair[1])?),
                };
                out.push((key, val));
                cur = tail;
            }
            _ => return Err(badarg()), // improper list
        }
    }
    Ok(out)
}

/// Parse the `{packet, N}` open_port option value.
///
/// OTP's `open_port` accepts only `1`, `2`, and `4` (length-prefix sizes in
/// bytes) for the `{packet, N}` tuple. Every other value, including `0`, the
/// atom `line`, and the atom `raw`, is `bad_settings` (raises `badarg`). Line
/// mode is selected by the separate `{line, L}` / bare `line` options, and the
/// stream (no-framing) default by the `stream` atom.
///
/// OTP: the `am_packet` branch switches on the prefix byte count and goes to
/// `bad_settings` for anything other than 1/2/4.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn parse_packet_mode(t: &Term) -> Result<PacketMode, Exception> {
    match t.view() {
        ReprView::Int(n) => match n {
            1 => Ok(PacketMode::N1),
            2 => Ok(PacketMode::N2),
            4 => Ok(PacketMode::N4),
            _ => Err(badarg()),
        },
        _ => Err(badarg()),
    }
}

/// Parse a `{busy_limits_port | busy_limits_msgq, Value}` option value into a
/// [`BusyLimits`] band.
///
/// `Value` is either the atom `disabled` or a `{Low, High}` 2-tuple of
/// non-negative integers in `[ERL_DRV_BUSY_MSGQ_LIM_MIN, LIM_MAX]`. The bounds
/// mirror OTP exactly: `MIN = 1`, `MAX = ~0 - 1` (one below the `disabled`
/// sentinel), so `0` is out of range and so is the sentinel itself. A
/// `Low > High` pair is not an error: OTP silently clamps `low = high`, and
/// DREAM applies the same clamp.
///
/// The band spans the whole machine word, so most legal watermarks do not fit
/// a DREAM small integer and arrive as bignums. Both spellings are read, the
/// way OTP's `term_to_Uint` reads either.
///
/// Returns [`BusyLimits::DISABLED`] for `disabled` (the `~0` sentinel band, so
/// the port never goes busy) and `BusyLimits { low, high }` otherwise.
///
/// OTP: `am_busy_limits_port` / `am_busy_limits_msgq` option parsing
/// (`erts/emulator/beam/erl_bif_port.c:920-975`); `ERL_DRV_BUSY_MSGQ_*`
/// constants in `erl_driver.h:320-323`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn parse_busy_limits(value: &Term) -> Result<BusyLimits, Exception> {
    // `LIM_MAX = ERL_DRV_BUSY_MSGQ_DISABLED - 1`, where the sentinel is the
    // all-ones machine word (`~0`). On any host that is `usize::MAX`.
    const LIM_MIN: u64 = 1;
    const LIM_MAX: u64 = u64::MAX - 1;

    // `disabled` sentinel: both watermarks at `~0`, so the port never busies.
    if let ReprView::Atom(a) = value.view() {
        if a.atom().as_str() == "disabled" {
            return Ok(BusyLimits::DISABLED);
        }
        return Err(badarg());
    }

    // Otherwise it must be a `{Low, High}` 2-tuple of in-range non-negative ints.
    let ReprView::Tuple(pair) = value.view() else {
        return Err(badarg());
    };
    if pair.len() != 2 {
        return Err(badarg());
    }
    let mut vals = [0u64; 2];
    for (slot, elem) in vals.iter_mut().zip(pair.iter()) {
        let n = term_to_uint(elem).ok_or_else(badarg)?;
        if !(LIM_MIN..=LIM_MAX).contains(&n) {
            return Err(badarg());
        }
        *slot = n;
    }
    // `{Low, High}` order; OTP clamps `low = high` when `low > high`.
    let (low, high) = (vals[0], vals[1]);
    let low = low.min(high);
    Ok(BusyLimits { low, high })
}

/// Read a non-negative Erlang integer that fits a machine word, small or
/// bignum alike. `None` for a negative value, a wider magnitude, or a
/// non-integer.
///
/// The bignum arm is what makes a whole-machine-word option band reachable:
/// DREAM's small integers stop at `2^60 - 1`, so a watermark anywhere above
/// that -- most of the legal `[1, LIM_MAX]` range -- is a bignum term, and
/// reading only the small arm rejected every one of them.
///
/// OTP: `term_to_Uint` (`erts/emulator/beam/big.c:2312`), which takes a
/// non-negative small or a non-negative bignum of at most `sizeof(Uint)*8`
/// bits and answers `BADARG` / `SYSTEM_LIMIT` for everything else.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn term_to_uint(t: &Term) -> Option<u64> {
    match t.view() {
        ReprView::Int(n) => u64::try_from(n).ok(),
        ReprView::BigInt(b) => {
            let (sign, digits) = b.to_u64_digits();
            match (sign, digits.as_slice()) {
                // OTP's `big_sign(term)` arm.
                (Sign::Minus, _) => None,
                // Zero never reaches here (DREAM stores it as a small), but the
                // reading is total for the same reason OTP's is.
                (_, []) => Some(0),
                // One machine-word digit is exactly what OTP's
                // `xl*D_EXP > sizeof(Uint)*8` guard admits.
                (_, [word]) => Some(*word),
                // Wider than a machine word: OTP's `SYSTEM_LIMIT`.
                _ => None,
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// port_command/2
// ---------------------------------------------------------------------------

/// Write `data` to a port's stdin.
///
/// `port_term` must be a `Repr::Port(Box::new(...))` term.
/// `data` must be a binary or an iolist of binaries and bytes. A binary is
/// permitted as an improper list tail, matching OTP's iodata grammar.
///
/// Returns `Ok(NativeOutcome::Trap(future))` on the scheduler hot path (parks the
/// caller until the write completes). Returns `Ok(NativeOutcome::Return(true_atom))`
/// off-slot (unit tests, synchronous `block_on`). Raises `error:badarg` if the
/// port is unknown, closed, or if the write fails.
///
/// # Errors
///
/// Returns `Exception::badarg` if the port term is not a port, the data is not
/// valid iodata, the port is unknown or closed, or the write fails.
///
/// OTP: `erlang:port_command(Port, Data)` and `erts_port_command`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn port_command(
    port_term: Term,
    data: Term,
    table: &mut PortTable,
) -> Result<NativeOutcome, Exception> {
    let port = extract_port(table, &port_term)?;
    let bytes = flatten_iodata(data)?;
    // `PortTable::write` uses `trap_io` (chunk 5): on the scheduler hot path
    // this returns `NativeOutcome::Trap(future)` which parks the caller until the
    // write completes. Off-slot (tests) it falls back to `block_on` and
    // returns `NativeOutcome::Return(result)`. The inner term is the `true` atom on
    // success, or `error` atom on write failure.
    // `port_command/2` parks its caller until the write resolves whether or not
    // the port was busy, so the busy answer is not consulted here: OTP's
    // `erts_internal:port_command/3` without `nosuspend` blocks on both
    // `ERTS_PORT_OP_BUSY` (suspend) and `ERTS_PORT_OP_SCHEDULED` (await the
    // result), and DREAM's single parking trap covers both.
    let bif_return = table.write_owned(&port, bytes)?.outcome;
    // For the off-slot (NativeOutcome::Return) path: map `error` atom to badarg.
    // For the on-slot (NativeOutcome::Trap) path: the future resolves to the `true`
    // atom directly; the scheduler writes it into X[0] on resume.
    match &bif_return {
        NativeOutcome::Return(t) => match t.view() {
            ReprView::Atom(a) if a.atom().as_str() == "error" => Err(badarg()),
            _ => Ok(bif_return),
        },
        NativeOutcome::Trap(_) => Ok(bif_return),
        NativeOutcome::Yielding(_) => {
            unreachable!("port write BIF returned Yielding -- port BIFs do not run bulk CPU work")
        }
        // `PortTable::write` never raises through the outcome, but the protocol
        // now carries `Except`; pass it straight through (the shim folds it).
        NativeOutcome::Except(_) => Ok(bif_return),
        NativeOutcome::ApplyFunCall { .. } => {
            // port write BIFs are not HO BIFs; ApplyFunCall is architecturally
            // impossible here. Treat as a passthrough the same as Trap.
            unreachable!("port write BIF returned ApplyFunCall -- port BIFs are not HO BIFs")
        }
        // The native selective-receive seam (v0.8 A5); port write BIFs never
        // park on a mailbox, so this is architecturally impossible here.
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("port write BIF returned AwaitMailbox -- port BIFs do not await")
        }
    }
}

/// Apply one decoded selected command policy without a process-local term.
///
/// The lexical caller owns iodata decoding. This lower operation validates
/// the live port, samples busy state once, and either returns the `nosuspend`
/// answer or transfers the exact bytes into one selected write admission.
///
/// # Errors
///
/// Returns a typed `badarg`, `notsup`, or `system_limit` disposition for the
/// upper resident terminal to materialize under the caller's sole term scope.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn port_command_owned_policy(
    port: &DreamPort,
    data: Vec<u8>,
    policy: crate::ResidentPortCommandPolicy,
    table: &mut PortTable,
) -> Result<crate::ResidentPortCommandAdmission, crate::ResidentPortCommandError> {
    let admission = table.write_owned_command_policy(port, data, policy)?;
    if matches!(
        &admission,
        crate::ResidentPortCommandAdmission::Write(PortWrite {
            outcome: crate::SelectedPortWriteOutcome::Command(
                dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                    PortWriteCompletion::Error
                )
            ),
            ..
        })
    ) {
        return Err(crate::ResidentPortCommandError::Badarg);
    }
    Ok(admission)
}

/// Run a synchronous control operation provided by an in-VM port driver.
///
/// DREAM's IP trace driver implements OTP's `$p` operation and returns
/// `<<0, ListenPort:16>>`. OS-process, descriptor, and ram-file ports do not
/// provide a control callback and therefore return `badarg`, as their OTP
/// counterparts do. `operation` must fit in an unsigned 32-bit integer and
/// `data` must be valid iodata even when the selected driver ignores it.
///
/// # Errors
///
/// Returns `Exception::badarg` if `port_term` does not name a live port,
/// `operation` does not fit in an unsigned 32-bit integer, `data` is not
/// valid iodata, or the selected driver does not implement the requested
/// control operation (every operation except the IP-trace driver's `$p`,
/// and `$p` on a non-IP-trace port).
///
/// OTP: `erts_port_control` and `trace_ip_control`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_control(
    port_term: Term,
    operation: Term,
    data: Term,
    table: &PortTable,
) -> Result<Term, Exception> {
    let port = extract_port(table, &port_term)?;
    let operation = match operation.view() {
        ReprView::Int(value) if (0..=u32::MAX as i64).contains(&value) => value as u32,
        _ => return Err(badarg()),
    };
    let _data = flatten_iodata(data)?;

    if operation == u32::from(b'p')
        && let Some(listen_port) = table.ip_tracer_local_port(&port).map_err(|_| badarg())?
    {
        let [high, low] = listen_port.to_be_bytes();
        return Ok(Term::binary(vec![0, high, low]));
    }

    Err(badarg())
}

/// Run one selected identity-and-byte port control operation.
///
/// The lexical caller validates and flattens the operation arguments before
/// entering this lower table view. The returned bytes are a destination build
/// input, not a process-local binary term.
///
/// # Errors
///
/// Returns `badarg` when the port is foreign, dead, or does not implement the
/// requested operation. Returns `system_limit` when the exact host reply
/// cannot be reserved before publication.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn port_control_identity(
    port: &DreamPort,
    operation: u32,
    _data: Vec<u8>,
    table: &PortTable,
) -> Result<Vec<u8>, crate::ResidentPortControlError> {
    if operation == u32::from(b'p')
        && let Some(listen_port) = table
            .ip_tracer_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?
    {
        let [high, low] = listen_port.to_be_bytes();
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(3)
            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
        reply.extend_from_slice(&[0, high, low]);
        return Ok(reply);
    }
    Err(crate::ResidentPortControlError::Badarg)
}

// ---------------------------------------------------------------------------
// port_close/1
// ---------------------------------------------------------------------------

/// Close a port.
///
/// Returns `true`. Raises `error:badarg` if the port is unknown.
///
/// The returned VM-owned port and pid wrappers from `PortTable::close_port`
/// identify the
/// closed port and its owner; the BIF caller uses it only to distinguish an
/// open port from an already-closed one (the `None` to badarg gate above).
/// The `erlang:port_close/1` BIF does not deliver a `{Port, closed}` message:
/// OTP reaches `terminate_port` with the bang-op flag clear, so the
/// `ERTS_PORT_SFLG_SEND_CLOSED`-guarded `deliver_result(..., am_closed)` is
/// skipped. The `{Port, closed}` ack is sent only on the bang-op
/// `Port ! {Owner, close}` path.
///
/// # Errors
///
/// Returns `Exception::badarg` if the port term is not a port or does not name
/// a live port.
///
/// # Panics
///
/// Never in practice: the `expect("true atom")` on the cached `TRUE_ATOM`
/// only fires if `Atom::from_utf8(b"true")` fails, and `b"true"` is valid
/// UTF-8, so the interner call always succeeds.
///
/// OTP: `erlang:port_close(Port)`; `erts_internal_port_close_1` calls
/// `erts_port_exit` with the bang-op flag clear.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn port_close(
    port_term: Term,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<(Term, Option<(DreamPort, DreamPid)>), Exception> {
    let port = extract_port(table, &port_term)?;
    let closed = table.close_port(&port, handle).map_err(|_| badarg())?;
    static TRUE_ATOM: OnceLock<Atom> = OnceLock::new();
    let true_atom = TRUE_ATOM
        .get_or_init(|| Atom::from_utf8(b"true").expect("true atom"))
        .clone();
    // OTP raises badarg if the port is already closed.
    if closed.is_none() {
        return Err(badarg());
    }
    Ok((Term::atom(true_atom), closed))
}

// ---------------------------------------------------------------------------
// unlink/1 and exit/2, port arms
// ---------------------------------------------------------------------------

/// `erlang:unlink(Port) -> true` -- drop the caller's link to a port.
///
/// Always `true`, as OTP is: `bif.c::unlink_1`'s `is_internal_port` arm looks
/// the link up in the caller's own link tree, removes it if it is there, and
/// `BIF_RET(am_true)` either way. Unlinking from something never linked is a
/// no-op, not an error, and neither is unlinking a port that has already died.
///
/// DREAM models the one link `open_port` establishes -- owner to port
/// (`erts/emulator/beam/erl_bif_port.c` lines 92-100) -- so the removal takes
/// effect when the caller is the port's owner, and a caller that is not the
/// owner changes nothing. That matches OTP for every link DREAM has: OTP reads
/// the *caller's* link tree, so a stranger's `unlink/1` leaves the owner link
/// alone too.
///
/// # Errors
///
/// Returns `Exception::badarg` if `port_term` is not a port term local to this
/// table's identity domain. A merely dead port is not an error.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_unlink(
    port_term: Term,
    caller: &DreamPid,
    table: &mut PortTable,
) -> Result<Term, Exception> {
    let port = extract_port(table, &port_term)?;
    let owner = table
        .info_snapshot(&port)
        .map_err(|_| badarg())?
        .map(|info| info.owner);
    if owner.as_ref() == Some(caller) {
        table.drop_owner_link(&port).map_err(|_| badarg())?;
    }
    Ok(atom_term("true"))
}

/// `erlang:exit(Port, Reason) -> true` -- send an exit signal to a port.
///
/// Terminates the port and reports the owner the exit still has to reach, so
/// the caller can raise the signal on the process side. `None` when the port
/// was already dead or its owner has unlinked -- OTP propagates a port exit
/// over the port's link tree and nowhere else
/// (`erts/emulator/beam/io.c::erts_deliver_port_exit` walks
/// `ERTS_P_LINKS(prt)`), and `unlink/1` emptied it.
///
/// The reason is rewritten exactly once, here, and the same rewritten value
/// goes to the port's links and to its monitors -- `io.c:3850`,
/// `modified_reason = (reason == am_kill) ? am_killed : reason;`, assigned to
/// `pectxt.reason` before either walk. So `exit(Port, kill)` leaves a trapping
/// owner holding `{'EXIT', Port, killed}`, an ordinary trappable reason, where
/// `exit(Pid, kill)` on a process is untrappable.
///
/// `normal` is not special on this path: `exit_2` reaches
/// `erts_deliver_port_exit` with `drop_normal` clear
/// (`send_exit_signal_bif` -> `erts_port_exit(c_p, 0, ...)` -> flags `0`), so
/// `exit(Port, normal)` kills the port and delivers `normal` over the link,
/// unlike `exit(Pid, normal)` on a live process.
///
/// Returns `true` whether or not the port was alive: `exit/2` is a signal
/// send, and OTP reports no delivery.
///
/// # Errors
///
/// Returns `Exception::badarg` if `port_term` is not a port term local to this
/// table's identity domain.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn port_exit(
    port_term: Term,
    reason: &Term,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<(Term, Option<DreamPid>), Exception> {
    let port = extract_port(table, &port_term)?;
    let linked = table.owner_linked(&port).map_err(|_| badarg())?;
    let propagated = port_exit_reason(reason);
    let closed = table
        .close_port_with_reason(&port, handle, &propagated)
        .map_err(|_| badarg())?;
    let target = closed.filter(|_| linked).map(|(_, owner)| owner);
    Ok((atom_term("true"), target))
}

/// The reason a port's exit carries onward to its links and monitors.
///
/// `kill` becomes `killed`; everything else travels verbatim.
/// OTP `erts/emulator/beam/io.c:3850`:
/// `modified_reason = (reason == am_kill) ? am_killed : reason;`
#[must_use]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn port_exit_reason(reason: &Term) -> Term {
    match reason.view() {
        ReprView::Atom(atom) if atom.atom().as_str() == "kill" => atom_term("killed"),
        _ => reason.clone(),
    }
}

/// One selected linked-owner signal prepared from a still-live port.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum PreparedPortLinkExit<'exit> {
    /// The scalar `normal` reason needs no retained destination root.
    Normal {
        owner: &'exit DreamPid,
        from: &'exit DreamPort,
    },
    /// Every other reason is one immutable destination root.
    Abnormal {
        owner: &'exit DreamPid,
        from: &'exit DreamPort,
        reason: &'exit dreamvm_term::OwnedTerm,
    },
}

/// Allocation-complete selected port exit held before destructive close.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a prepared selected port exit must commit or retire"]
pub struct PreparedOwnedPortExit<'table> {
    close: PreparedPortClose<'table>,
    reason: dreamvm_term::OwnedTerm,
    replaced_reason: Option<dreamvm_term::OwnedTerm>,
    normal: bool,
}

/// Selected result of validating one owned port-exit request.
///
/// A missing port is still a successful signal-send result, but the lexical
/// reason remains an exact source which the upper frame must retire under its
/// chronological containment authority.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected port-exit preparation must commit or retire"]
pub enum SelectedPortExitPreparation<'table> {
    /// The local port is already absent; no table mutation occurred.
    Missing(dreamvm_term::OwnedTerm),
    /// The exact live port remains borrowed through destructive commit.
    Live(PreparedOwnedPortExit<'table>),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedPortExitPreparation<'_> {
    /// Retire an uncommitted preparation after all upper borrows are restored.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Source-returning selected port-exit preparation rejection.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "the rejected exit reason must retire under containment"]
pub struct SelectedPortExitRejection {
    error: PortIdentityError,
    source: dreamvm_term::OwnedTerm,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedPortExitRejection {
    /// Recover the scalar rejection and exact unconsumed source.
    pub fn into_parts(self) -> (PortIdentityError, dreamvm_term::OwnedTerm) {
        (self.error, self.source)
    }
}

/// Committed selected port exit and its remaining retirement sources.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "close and reason sources must retire under containment"]
pub struct SelectedCommittedPortExit {
    closed: crate::SelectedClosedPort,
    reason: dreamvm_term::OwnedTerm,
    replaced_reason: Option<dreamvm_term::OwnedTerm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedCommittedPortExit {
    /// Split close state from canonical and rewritten-away reason sources.
    pub fn into_parts(
        self,
    ) -> (
        crate::SelectedClosedPort,
        dreamvm_term::OwnedTerm,
        Option<dreamvm_term::OwnedTerm>,
    ) {
        (self.closed, self.reason, self.replaced_reason)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedOwnedPortExit<'_> {
    /// Borrow the rewritten reason and exact linked identities.
    ///
    /// The process-side preparation reserves the stable owner route, wake,
    /// staged entry, and cohort storage before cloning the abnormal reason.
    /// Monitor delivery continues to retain this original immutable owner.
    #[must_use]
    pub fn prepare_link_exit(&self) -> Option<PreparedPortLinkExit<'_>> {
        let owner = self.close.linked_owner()?;
        let from = self.close.port();
        if self.normal {
            Some(PreparedPortLinkExit::Normal { owner, from })
        } else {
            Some(PreparedPortLinkExit::Abnormal {
                owner,
                from,
                reason: &self.reason,
            })
        }
    }

    /// Close the exact prevalidated port without any monitor-DOWN growth.
    #[doc(hidden)]
    pub fn commit(self, handle: &tokio::runtime::Handle) -> SelectedCommittedPortExit {
        let Self {
            close,
            reason,
            replaced_reason,
            normal: _,
        } = self;
        let closed = close.commit(handle, &reason);
        SelectedCommittedPortExit {
            closed,
            reason,
            replaced_reason,
        }
    }
}

/// Validate and allocation-complete one selected `exit(Port, Reason)`.
///
/// `kill` becomes the ordinary trappable reason `killed` exactly once before
/// either the linked owner or monitor cohort retains it. A dead local port
/// returns `Ok(None)`, matching the signal-send result of `true`.
///
/// # Errors
///
/// Returns the exact foreign-identity or monitor-DOWN storage rejection. No
/// port, link, monitor, or pending notification changes on failure.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn prepare_port_exit_owned(
    port: DreamPort,
    reason: dreamvm_term::OwnedTerm,
    table: &mut PortTable,
) -> Result<SelectedPortExitPreparation<'_>, SelectedPortExitRejection> {
    let kill = reason
        .as_portable_atom()
        .is_some_and(|atom| atom.as_str() == "kill");
    let normal = reason
        .as_portable_atom()
        .is_some_and(|atom| atom.as_str() == "normal");
    let close = match table.prepare_port_close(&port) {
        Ok(Some(close)) => close,
        Ok(None) => return Ok(SelectedPortExitPreparation::Missing(reason)),
        Err(error) => {
            return Err(SelectedPortExitRejection {
                error,
                source: reason,
            });
        }
    };
    let (reason, replaced_reason) = if kill {
        (
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("killed")),
            Some(reason),
        )
    } else {
        (reason, None)
    };
    Ok(SelectedPortExitPreparation::Live(PreparedOwnedPortExit {
        close,
        reason,
        replaced_reason,
        normal,
    }))
}

/// Selected identity-only `unlink(Port)` body.
///
/// A dead local port is a no-op. A live link is dropped only when the caller
/// is the current owner, matching the default Term-facing implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn port_unlink_identity(
    port: &DreamPort,
    caller: &DreamPid,
    table: &mut PortTable,
) -> Result<(), PortIdentityError> {
    let owner = table.owner_snapshot(port)?;
    if owner.as_ref() == Some(caller) {
        table.drop_owner_link(port)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// port_set_data/2 + port_get_data/1
// ---------------------------------------------------------------------------

/// `erlang:port_set_data(Port, Data) -> true`.
///
/// Stores `data` in the port's opaque data slot. Raises `badarg` when `Port`
/// is not a port term or does not name a live port, mirroring OTP's
/// `data_lookup_port` failure. On success returns the atom `true`.
///
/// # Errors
///
/// Returns `Exception::badarg` if the port term is not a port or does not name
/// a live port.
///
/// OTP: `port_set_data_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn port_set_data(
    port_term: Term,
    data: Term,
    table: &mut PortTable,
) -> Result<Term, Exception> {
    let port = extract_port(table, &port_term)?;
    if table.set_port_data(&port, &data).map_err(|_| badarg())? {
        Ok(atom_term("true"))
    } else {
        Err(badarg())
    }
}

/// `erlang:port_get_data(Port) -> Data`.
///
/// Returns the term stored by `port_set_data/2`, or `undefined` if nothing was
/// ever set (OTP initialises every port's slot to `undefined`). Raises
/// `badarg` when `Port` is not a port term or does not name a live port.
///
/// # Errors
///
/// Returns `Exception::badarg` if the port term is not a port or does not name
/// a live port.
///
/// OTP: `port_get_data_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn port_get_data(port_term: Term, table: &PortTable) -> Result<Term, Exception> {
    let port = extract_port(table, &port_term)?;
    table
        .get_port_data(&port)
        .map_err(|_| badarg())?
        .ok_or_else(badarg)
}

// ---------------------------------------------------------------------------
// port_info/1-2
// ---------------------------------------------------------------------------

/// Return a list of `{Item, Value}` pairs for all info items.
///
/// The returned proplist follows OTP's `ERTS_PORT_INFO_1_ITEMS` order:
/// `registered_name`, `name`, `links`, `id`, `connected`, `input`, `output`,
/// `os_pid`. If the port has no registered name (the common case), OTP omits
/// the `registered_name` pair, matching `make_port_info_term`.
///
/// Returns the atom `undefined` if the port is not found (dead port).
///
/// # Errors
///
/// Returns `Exception::badarg` if `port_term` is not a port term, or is a
/// port not local to `table`'s identity domain.
///
/// OTP: `erts_internal_port_info_1`; `make_port_info_term`;
/// `ERTS_PORT_INFO_1_ITEMS`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_info_1(port_term: Term, table: &PortTable) -> Result<Term, Exception> {
    let port_handle = extract_port(table, &port_term)?;
    let Some(port) = table.info_snapshot(&port_handle).map_err(|_| badarg())? else {
        return Ok(atom_term("undefined"));
    };

    // OTP ERTS_PORT_INFO_1_ITEMS order: registered_name (first, omitted if
    // unregistered), name, links, id, connected, input, output, os_pid.
    // PortTable does not own the node-global name registry, so this context-free
    // layer builds the unnamed shape. The interpreter prepends the registered
    // pair when its ProcessTable reverse lookup finds one.
    let mut pairs = vec![
        // `name` is a charlist in OTP (`buf_to_intlist`), not a binary.
        info_pair("name", string_to_charlist(&port.name)),
        // Owner is atomically linked at open time (erl_bif_port.c:92-100).
        info_pair(
            "links",
            Term::cons(local_pid_term(&port.owner), Term::nil()),
        ),
        info_pair("id", Term::from(port.id.id() as i64)),
        info_pair("connected", local_pid_term(&port.owner)),
        // input/output: bytes transferred.  `input` is bytes the port has
        // delivered up to Erlang (read from the child's stdout/stderr);
        // `output` is bytes Erlang has written to the port (the child's
        // stdin via `port_command`).  OTP: `prt->bytes_in` / `prt->bytes_out`
        // (`erl_bif_info.c` lines 3787-3795).
        info_pair("input", Term::from(port.input_bytes as i64)),
        info_pair("output", Term::from(port.output_bytes as i64)),
        match port.os_pid {
            Some(pid) => info_pair("os_pid", Term::from(pid as i64)),
            None => info_pair("os_pid", atom_term("undefined")),
        },
    ];
    // Build a proper Erlang list [{K,V}] from the tail.
    let mut list = Term::nil();
    for pair in pairs.drain(..).rev() {
        list = Term::cons(pair, list);
    }
    Ok(list)
}

/// Return `{Item, Value}` for a specific info item, or `undefined`.
///
/// Covers every key defined in OTP 29 `erts_bld_port_info`
/// (`erts/emulator/beam/erl_bif_info.c` lines 3668-3898):
///
/// | Key              | Source         | Status  |
/// |------------------|----------------|---------|
/// | `connected`      | `port.owner_pid` | real  |
/// | `id`             | `port.id`        | real  |
/// | `input`          | `port.bytes_in`  | real  |
/// | `links`          | owner link       | real common case |
/// | `locking`        | driver flags     | stub `port_level` |
/// | `memory`         | port alloc size  | explicit estimate |
/// | `monitored_by`   | monitor list     | stub [] |
/// | `monitors`       | monitor tree     | stub [] |
/// | `name`           | `port.name`      | real  |
/// | `os_pid`         | `port.os_pid`    | real  |
/// | `output`         | `port.bytes_out` | real  |
/// | `parallelism`    | sched flags      | stub `false` |
/// | `queue_size`     | output queue     | real  |
/// | `registered_name`| process registry | supplied by interpreter |
///
/// Approximations and unrepresented values are documented with the OTP
/// reference they derive from.
/// Raises `badarg` for an unknown key. OTP's `THE_NON_VALUE` result from
/// `erts_bld_port_info` becomes `ERTS_PORT_OP_BADARG` in `erts_port_info`.
/// Returns `undefined` if the port is not open (dead port).
///
/// # Errors
///
/// Returns `Exception::badarg` if `port_term` is not a port term (or is a
/// port not local to `table`'s identity domain), if `item` is not an atom,
/// or if `item` names a key not in the table above (an unrecognised
/// `port_info/2` item).
///
/// OTP: `erts_internal_port_info_2`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_info_2(port_term: Term, item: Term, table: &PortTable) -> Result<Term, Exception> {
    let port_handle = extract_port(table, &port_term)?;
    let item_str = match item.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(badarg()),
    };

    let Some(port) = table.info_snapshot(&port_handle).map_err(|_| badarg())? else {
        // Dead port: OTP returns `undefined` (not `badarg`).
        // OTP: `erts_internal_port_info_2` -- `erl_bif_port.c` line 543;
        // `port_sig_info` returning `am_undefined` when port state is invalid.
        return Ok(atom_term("undefined"));
    };

    let value = match item_str.as_str() {
        // --- real-impl keys ---

        // `connected` -- owner pid.
        // OTP: `erl_bif_info.c` line 3779: `ERTS_PORT_GET_CONNECTED(prt)`.
        "connected" => local_pid_term(&port.owner),

        // `id` -- port index (the low-bits numeric ID).
        // OTP: `erl_bif_info.c` line 3668: `internal_port_index(prt->common.id)`.
        "id" => Term::from(port.id.id() as i64),

        // `name` -- program name as a character list (string).
        // OTP: `erl_bif_info.c` `make_port_info_term` `am_name` branch:
        // `buf_to_intlist(hpp, prt->name, count, NIL)` -- a charlist, not a
        // binary.
        "name" => string_to_charlist(&port.name),

        // `os_pid` -- OS process ID, or `undefined` for non-spawn ports.
        // OTP: `erl_bif_info.c` line 3801: `prt->os_pid < 0 ? am_undefined : ...`.
        "os_pid" => match port.os_pid {
            Some(pid) => Term::from(pid as i64),
            None => atom_term("undefined"),
        },

        // `registered_name` -- atom if registered, `[]` (empty list) if not.
        // OTP: `erl_bif_info.c` line 3810: returns `NIL` when `reg == NULL`.
        // The node-global registry belongs to ProcessTable. This context-free
        // function returns the unnamed sentinel; the live interpreter
        // intercept replaces it with `{registered_name, Name}` when needed.
        "registered_name" => Term::nil(),

        // --- stub keys (not yet tracked by DREAM) ---

        // `links` -- list of linked pids.
        // OTP: `erl_bif_info.c` line 3676: traverses `ERTS_P_LINKS(prt)`.
        // The owner process is atomically linked to the port at open time
        // (`erts/emulator/beam/erl_bif_port.c` lines 92-100: `erts_add_link`
        // on both the process and port link sets), and `erlang:unlink(Port)`
        // takes that link back out. Additional calls to `erlang:link(Port)` add
        // further pids, which DREAM does not track (see the parity register).
        //
        // OTP 29.0.5 probe:
        //   P = open_port({spawn, "cat"}, []),
        //   erlang:port_info(P, links)                  -> {links, [<0.10.0>]}
        //   erlang:unlink(P), erlang:port_info(P, links) -> {links, []}
        "links" => {
            if port.owner_linked {
                Term::cons(local_pid_term(&port.owner), Term::nil())
            } else {
                // The owner unlinked. OTP reads the port's own link tree, and
                // `bif.c::unlink_1` emptied it.
                Term::nil()
            }
        }

        // `monitors` -- the ports/processes THIS port monitors (the origin
        // monitors on the port's own monitor tree). A DREAM port never places a
        // monitor, so this is always `[]` -- matching OTP for a port opened by a
        // BEAM process (only driver-initiated `erl_drv_monitor_process` would
        // populate it, and DREAM has no C-driver monitor surface).
        // OTP: `erl_bif_info.c` line 3704: traverses `ERTS_P_MONITORS(prt)`.
        "monitors" => Term::nil(),

        // `monitored_by` -- the pids monitoring this port
        // (`erlang:monitor(port, P)`), read from the port's `monitored_by` set.
        // OTP: `erl_bif_info.c` line 3736: traverses `ERTS_P_LT_MONITORS(prt)`.
        "monitored_by" => {
            let mut list = Term::nil();
            for pid in table
                .port_monitored_by(&port_handle)
                .map_err(|_| badarg())?
                .into_iter()
                .rev()
            {
                list = Term::cons(local_pid_term(&pid), list);
            }
            list
        }

        // `input` -- bytes the port has delivered up to Erlang (read from the
        // child's stdout/stderr and forwarded to the owner).
        // OTP: `erl_bif_info.c` line 3787: `prt->bytes_in`.
        "input" => Term::from(port.input_bytes as i64),

        // `output` -- bytes Erlang has written to the port (the child's stdin
        // via the `port_command` write path).
        // OTP: `erl_bif_info.c` line 3794: `prt->bytes_out`.
        "output" => Term::from(port.output_bytes as i64),

        // `memory` -- bytes consumed by the port (links + monitors + queue + linebuf).
        // OTP: `erl_bif_info.c` line 3825: `erts_port_data_size(prt) + ...`.
        //
        // OTP 29.0.5 probe:
        //   P = open_port({spawn, "cat"}, []),
        //   erlang:port_info(P, memory) -> {memory, 48}
        //
        // The baseline is the initial link-struct overhead for the one owner
        // link (32 bytes per `ErtsLink` on 64-bit) plus the port control block
        // overhead (16 bytes).  DREAM does not have per-port heap accounting,
        // so we compute a plausible fixed-overhead estimate: 48 bytes of port
        // overhead (matching OTP's minimum) plus the port name's byte count
        // (the name is stored in the port's control block in OTP).
        //
        // This is not byte-exact with OTP, but it is non-zero and grows with
        // the name length, which is the shape contract recon / observer check.
        "memory" => {
            let base: i64 = 48; // OTP minimum: link struct + PCB overhead
            let name_bytes = port.name.len() as i64;
            Term::from(base + name_bytes)
        }

        // `queue_size` -- output queue size in bytes: command payload enqueued
        // by `port_command/2` but not yet flushed to the child. Real as of the
        // busy-port substrate (chunk 1); reflects in-flight writes and the
        // back-pressure watermark.
        // OTP: `erl_bif_info.c` line 3855: `erts_port_ioq_size(prt)`.
        "queue_size" => Term::from(port.queue_bytes as i64),

        // `parallelism` -- whether parallelism scheduling hint is set.
        // OTP: `erl_bif_info.c` line 3884: `ERTS_PTS_FLG_PARALLELISM` flag.
        // DREAM has no per-port parallelism flag; stub as `false`.
        "parallelism" => atom_term("false"),

        // `locking` -- `port_level` or `driver_level` based on driver flags.
        // OTP: `erl_bif_info.c` line 3863: `ERTS_PORT_SFLG_PORT_SPECIFIC_LOCK`.
        // DREAM uses a single-scheduler model with no driver lock distinction;
        // always returns `port_level` (the default for non-driver-level ports).
        "locking" => atom_term("port_level"),

        // Unknown key: `erts_bld_port_info` returns `THE_NON_VALUE`, which
        // `erts_port_info` maps to `ERTS_PORT_OP_BADARG`.
        // OTP: `erl_bif_info.c` `erts_bld_port_info`; `io.c` `erts_port_info`.
        _ => return Err(badarg()),
    };

    // `registered_name` is the one item that is NOT wrapped in an
    // `{Item, Value}` tuple when the port has no registered name: OTP returns
    // the bare `NIL` (`[]`).  Only when a name IS registered does it return
    // `{registered_name, Name}`.  This mirrors the `process_info` quirk.
    // OTP: `erl_bif_info.c` `erts_bld_port_info` `am_registered_name` branch --
    // `if (reg) res = {registered_name, reg->name}; else return NIL;`.
    // The live interpreter intercept owns the ProcessTable reverse lookup and
    // replaces this sentinel for a registered port.
    if item_str == "registered_name" {
        return Ok(value);
    }

    Ok(info_pair(&item_str, value))
}

// ---------------------------------------------------------------------------
// port_connect/2
// ---------------------------------------------------------------------------

/// Metadata returned by [`port_connect`] describing the ownership transfer.
///
/// `(port_id, old_owner, new_owner)`: returned for callers that need to
/// know the old and new owners after a BIF `port_connect/2` call.
///
/// Note: the BIF path (`erlang:port_connect/2`) does not send `{Port,
/// connected}` to the old owner. Only the bang-op path
/// (`Port ! {self(), {connect, Pid}}`) sends that acknowledgement. See OTP's
/// `set_port_connected` for the distinction.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub type PortConnectInfo = (DreamPort, DreamPid, DreamPid);

/// Transfer port ownership to a new process (the `erlang:port_connect/2` BIF).
///
/// Returns `(true_atom, Some(PortConnectInfo))` on success.
/// Raises `error:badarg` if the port is unknown or if
/// `new_owner_term` is not a valid Pid term.
///
/// Note: the BIF path does not send `{Port, connected}` to the old owner.
/// Only the bang-op form (`Port ! {self(), {connect, NewOwner}}`) sends
/// that acknowledgement. This function only updates the owner in the table;
/// no message delivery is needed here.
///
/// # Errors
///
/// Returns `Exception::badarg` if the port term is not a port, the new owner
/// is not a valid Pid, or the port is unknown.
///
/// # Panics
///
/// Never in practice: the `expect("true atom")` on the cached `TRUE_ATOM`
/// only fires if `Atom::from_utf8(b"true")` fails, and `b"true"` is valid
/// UTF-8, so the interner call always succeeds.
///
/// OTP: `erlang:port_connect(Port, Pid)`; `erts_internal_port_connect_2`;
/// `set_port_connected`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_connect(
    port_term: Term,
    new_owner_term: Term,
    table: &mut PortTable,
) -> Result<(Term, Option<PortConnectInfo>), Exception> {
    let port_handle = extract_port(table, &port_term)?;
    let new_owner = extract_pid(table, &new_owner_term)?;

    let Some(port) = table.info_snapshot(&port_handle).map_err(|_| badarg())? else {
        return Err(badarg());
    };
    let old_owner = port.owner.clone();

    if !table
        .connect_port(&port_handle, new_owner.clone())
        .map_err(|_| badarg())?
    {
        return Err(badarg());
    }

    static TRUE_ATOM: OnceLock<Atom> = OnceLock::new();
    let true_atom = TRUE_ATOM
        .get_or_init(|| Atom::from_utf8(b"true").expect("true atom"))
        .clone();
    Ok((
        Term::atom(true_atom),
        Some((port_handle, old_owner, new_owner)),
    ))
}

/// Build `{Port, connected}`.
///
/// OTP: `set_port_connected` bang-op path: `deliver_result` builds
/// `{PortId, connected}` and queues it into the old owner's mailbox.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn port_connected_message(port_id: &DreamPort) -> Term {
    let port_term = local_port_term(port_id);
    let connected = atom_term("connected");
    Term::tuple(vec![port_term, connected])
}

// ---------------------------------------------------------------------------
// Bang-op dispatch (Port ! Msg)
// ---------------------------------------------------------------------------

/// Result of dispatching a port-directed bang-op message.
///
/// OTP: `erts_port_command` dispatches `Port ! Msg` into one of three
/// branches based on message shape:
/// - `{Pid, {connect, NewOwner}}` -> `erts_port_connect(bang_op=true)`.
/// - `{Pid, {command, Data}}` -> `erts_port_output`.
/// - `{Pid, close}` -> `erts_port_exit`.
/// - anything else -> `bad_port_signal` (badsig exit to owner).
#[derive(Debug)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub enum BangOpResult {
    /// `{Pid, {connect, NewOwner}}` succeeded.
    ///
    /// The old owner (`old_owner`) must receive `{Port, connected}`.
    /// The port has already been reparented to `new_owner` in the table.
    ///
    /// OTP: `set_port_connected` bang-op path delivers `{PortId, connected}`
    /// to the old owner.
    Connected {
        /// The port that was reparented (for building `{Port, connected}`).
        port: DreamPort,
        /// The old owner, which receives `{Port, connected}`.
        old_owner: DreamPid,
    },

    /// `{Pid, {command, Data}}`: the command was accepted by the port.
    ///
    /// `suspend` carries OTP's `ERTS_PORT_OP_BUSY` answer for this command
    /// (`bif.c:2566-2570`):
    ///
    /// - `None` -- the port was not busy. OTP's driver took the command and
    ///   `do_send` returns 0, so `Port ! Msg` completes immediately. DREAM's
    ///   write runs on its own spawned Tokio task, so the caller does not wait
    ///   for it either.
    /// - `Some(outcome)` -- the port was already busy, so OTP suspends the
    ///   sender on the port and yields the send. `outcome` is the write's
    ///   parking trap; the caller must park the BEAM process on it.
    CommandWritten {
        /// The parking trap to suspend the sender on, when the port was busy.
        suspend: Option<NativeOutcome>,
    },

    /// `{Pid, close}`: port close initiated.
    ///
    /// `(port, owner)` carry the closed port identity and owner for
    /// `{Port, closed}`.
    PortClosed {
        /// Port that was closed.
        port: DreamPort,
        /// Owner that should receive `{Port, closed}`.
        owner: DreamPid,
    },

    /// Badsig: malformed message or sender is not the port owner.
    ///
    /// OTP: `badsig_received` / `bad_port_signal` sends a `badsig` exit signal
    /// to the port's connected (owner) process when the port is alive and the
    /// signal arrived via a bang-op (`Port ! Msg` and `erlang:send/2,3` share
    /// `do_send`, so both surface here). The exit's `From` is the port id and
    /// the reason is the atom `badsig`. The caller delivers the exit:
    /// `{Port, owner}` carry the identities needed to build `{'EXIT', Port,
    /// badsig}` for a trapping owner or a `badsig` kill for a non-trapping
    /// one.
    ///
    /// OTP: `send_badsig`.
    Badsig {
        /// The port that received the malformed signal (the EXIT `From`).
        port: DreamPort,
        /// The connected (owner) process that receives the `badsig` exit.
        owner: DreamPid,
    },

    /// Port not found in the table (dead port). Silent per OTP semantics.
    Dropped,
}

/// Dispatch a bang-op message sent to a port.
///
/// Called from the interpreter's `op_send` when the target is a `Repr::Port`.
/// Mirrors OTP's `erts_port_command`:
///
/// ```text
/// if is_tuple_arity(command, 2):
///   cntd = tp[1]  // must be internal_pid
///   if tp[2] == am_close:
///     erts_port_exit(bang_op=true)
///   else if is_tuple_arity(tp[2], 2):
///     if tp[2][1] == am_command:
///       erts_port_output(bang_op=true)
///     else if tp[2][1] == am_connect:
///       erts_port_connect(bang_op=true)
/// else: bad_port_signal (badsig)
/// ```
///
/// `port` is the VM-owned port extracted from the target term.
/// `from_pid` is the sending process (must equal the port's owner for bang-op).
/// `msg` is the full message term (the right-hand side of `Port ! Msg`).
///
/// Returns a [`BangOpResult`] describing what happened. The caller
/// (interpreter) is responsible for:
/// - On `Connected`: delivering `{Port, connected}` to `old_owner`.
/// - On `PortClosed`: delivering `{Port, closed}` to `owner`.
/// - On `Badsig`: delivering a `badsig` exit signal to `owner` (`{'EXIT',
///   Port, badsig}` for a trapping owner; a `badsig` kill otherwise).
/// - On `Dropped`: no-op.
///
/// # Errors
///
/// Returns [`PortIdentityError::NonLocalPort`] when `port` is external or was
/// minted by a different VM identity domain. No command parsing or table
/// mutation occurs on that path.
///
/// OTP: `erts_port_command`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn dispatch_bang_op(
    port: &DreamPort,
    from_pid: &DreamPid,
    msg: Term,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<BangOpResult, PortIdentityError> {
    // Validate before the command parser can observe or mutate table state.
    // A same-number port from another VM must not be treated as either this
    // local port or an ordinary dead local port.
    let _ = table.is_port_open(port)?;
    Ok(dispatch_bang_op_validated(
        port, from_pid, msg, table, handle,
    ))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn dispatch_bang_op_validated(
    port: &DreamPort,
    from_pid: &DreamPid,
    msg: Term,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> BangOpResult {
    // Port must exist. Snapshot its identity + current owner up front: a
    // `badsig` exit targets the port's *connected* (owner) process and names
    // the port as `From`. The owner only changes on a successful `connect`
    // (which returns `Connected`, never `Badsig`), so this snapshot is the
    // correct badsig target for every malformed-shape / non-owner case below.
    let (badsig_port, badsig_owner) = match table.info_snapshot(port) {
        Ok(Some(snapshot)) => (snapshot.id, snapshot.owner),
        Ok(None) | Err(_) => return BangOpResult::Dropped,
    };
    let badsig = || BangOpResult::Badsig {
        port: badsig_port.clone(),
        owner: badsig_owner.clone(),
    };

    // OTP `erts_port_command` line 3987: message must be a 2-tuple.
    let ReprOwned::Tuple(mut outer) = msg.into_repr_owned() else {
        return badsig();
    };
    if outer.len() != 2 {
        return badsig();
    }

    // Destructure the two elements from the outer tuple.
    // Use pop + reverse so we can move out without index issues.
    let inner_term = outer.pop().expect("len==2 checked above"); // tp[2]
    let cntd_term = outer.pop().expect("len==2 checked above"); // tp[1]

    // tp[1]: the first element must be an internal pid.
    //
    // OTP `erts_port_command` (io.c line 3988): `cntd = tp[1]` -- this is
    // the pid that is compared against the port's current owner (`from` in
    // `set_port_connected`).  In well-formed BEAM code a process always writes
    // `Port ! {self(), ...}` so `cntd_pid == from_pid`, but the ownership check
    // is against the message field, not the scheduler-level sender.
    let cntd_pid = match cntd_term.into_repr_owned() {
        ReprOwned::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p,
        _ => return badsig(),
    };
    let _ = from_pid; // ownership checked via cntd_pid below, per OTP.

    // Dispatch on the inner (second) element of the outer tuple.
    // OTP `erts_port_command` (io.c line 3992-4004):
    //   if tp[2] == am_close -> erts_port_exit
    //   else if is_tuple_arity(tp[2], 2):
    //     if tp[2][1] == am_command -> erts_port_output
    //     if tp[2][1] == am_connect -> erts_port_connect
    //   else -> bad_port_signal (badsig)
    match inner_term.into_repr_owned() {
        // `{Pid, close}` -- close the port.
        // OTP: `io.c` line 3992: `if (tp[2] == am_close)`.
        ReprOwned::Atom(a) if a.atom().as_str() == "close" => {
            // OTP: bang-op close validates cntd == owner (io.c line 2180):
            // `if (bang_op && from != ERTS_PORT_GET_CONNECTED(prt))`.
            let owner = {
                let Ok(Some(port)) = table.info_snapshot(port) else {
                    return BangOpResult::Dropped;
                };
                port.owner
            };
            if owner != cntd_pid {
                return badsig();
            }
            match table.close_port(port, handle) {
                Ok(Some((port, owner))) => BangOpResult::PortClosed { port, owner },
                Ok(None) | Err(_) => BangOpResult::Dropped,
            }
        }

        // `{Pid, {Tag, Payload}}` -- connect or command.
        // OTP: `io.c` line 3995: `else if (is_tuple_arity(tp[2], 2))`.
        ReprOwned::Tuple(mut inner) if inner.len() == 2 => {
            // Destructure inner 2-tuple.
            let payload_term = inner.pop().expect("len==2 checked above");
            let tag_term = inner.pop().expect("len==2 checked above");

            let tag_str = match tag_term.into_repr_owned() {
                ReprOwned::Atom(a) => a.atom().as_str().to_string(),
                _ => return badsig(),
            };

            match tag_str.as_str() {
                // `{Pid, {connect, NewOwner}}` -- reparent the port.
                // OTP: `io.c` line 4000-4002: `if (tp[1] == am_connect)`.
                "connect" => {
                    let new_owner = match payload_term.into_repr_owned() {
                        ReprOwned::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p,
                        _ => return badsig(),
                    };

                    // OTP `set_port_connected` bang-op path (io.c line 2340):
                    // `ERTS_PORT_GET_CONNECTED(prt) != from` -- `from` is cntd_pid.
                    let old_owner = {
                        let Ok(Some(port)) = table.info_snapshot(port) else {
                            return BangOpResult::Dropped;
                        };
                        if port.owner != cntd_pid {
                            // cntd_pid is not the current owner: badsig.
                            return badsig();
                        }
                        port.owner
                    };

                    let port_handle = port.clone();

                    // OTP line 2348: reparent.
                    if !table.connect_port(&port_handle, new_owner).unwrap_or(false) {
                        return BangOpResult::Dropped;
                    }

                    // OTP line 2349: deliver_result -> {Port, connected} to old owner.
                    BangOpResult::Connected {
                        port: port_handle,
                        old_owner,
                    }
                }

                // `{Pid, {command, Data}}` -- write data to port stdin.
                // OTP: `io.c` line 3997-3999: `if (tp[1] == am_command)`.
                "command" => {
                    // OTP validates cntd == ERTS_PORT_GET_CONNECTED(prt) for
                    // bang-op command.
                    // call_driver_output line 1368:
                    // `if (bang_op && from != ERTS_PORT_GET_CONNECTED(prt))`.
                    {
                        let Ok(Some(port)) = table.info_snapshot(port) else {
                            return BangOpResult::Dropped;
                        };
                        if port.owner != cntd_pid {
                            return badsig();
                        }
                    }
                    match flatten_iodata(payload_term) {
                        Ok(bytes) => match table.write(port, &bytes) {
                            Ok(write) => BangOpResult::CommandWritten {
                                suspend: write.suspended.then_some(write.outcome),
                            },
                            Err(_) => badsig(),
                        },
                        Err(_) => badsig(),
                    }
                }

                _ => badsig(),
            }
        }

        // Anything else -> badsig.
        _ => badsig(),
    }
}

/// Extract a VM-owned pid from a local `Repr::Pid` term.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn extract_pid(table: &PortTable, t: &Term) -> Result<DreamPid, Exception> {
    match t.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => Ok(p.clone()),
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn extract_port(table: &PortTable, t: &Term) -> Result<DreamPort, Exception> {
    match t.view() {
        ReprView::Port(port) if port.local_parts(table.identity_domain()).is_some() => {
            Ok(port.clone())
        }
        _ => Err(badarg()),
    }
}

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn local_port_term(port: &DreamPort) -> Term {
    Term::port(port.clone())
}

#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn local_pid_term(pid: &DreamPid) -> Term {
    Term::pid(pid.clone())
}

/// Convert a `Term` to a `String` (accepts `Repr::Binary` or `Repr::Atom`).
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn term_to_string(t: &Term) -> Result<String, Exception> {
    match t.view() {
        ReprView::Binary(b) => String::from_utf8(b.to_vec()).map_err(|_| badarg()),
        ReprView::Atom(a) => Ok(a.atom().as_str().to_string()),
        // Charlist: a proper list of unicode codepoints (integers).
        // OTP's open_port accepts charlists for the path in
        // {spawn_executable, Path} and {spawn, Cmd} -- same as file:open.
        // Collect the codepoints and build a UTF-8 string.
        ReprView::Nil => Ok(String::new()),
        ReprView::Cons(_, _) => {
            let mut chars = Vec::new();
            let mut cur = t.clone();
            loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => break,
                    ReprOwned::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        match head.into_repr_owned() {
                            ReprOwned::Int(n) if (0..=0x10FFFF).contains(&n) => {
                                let cp = n as u32;
                                let c = char::from_u32(cp).ok_or_else(badarg)?;
                                chars.push(c);
                            }
                            _ => return Err(badarg()),
                        }
                        cur = tail;
                    }
                    _ => return Err(badarg()),
                }
            }
            Ok(chars.into_iter().collect())
        }
        _ => Err(badarg()),
    }
}

/// Position of one term in the iodata grammar.
///
/// A byte integer is valid only as a list head. A binary is also valid as the
/// root or as an improper list tail.
#[derive(Clone, Copy)]
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
enum IodataPosition {
    ListHead,
    RootOrTail,
}

/// Flatten an iodata term (binary | list of binaries/bytes) to `Vec<u8>`.
///
/// OTP's `generic_iolist_size` and `generic_iolist_copy` use an explicit
/// `ErtsEStack`. Keeping the same traversal state on the heap prevents a long
/// charlist or deeply nested iolist from consuming one native stack frame per
/// cons cell.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn flatten_iodata(t: Term) -> Result<Vec<u8>, Exception> {
    let mut out = Vec::new();
    let mut work = vec![(t, IodataPosition::RootOrTail)];

    while let Some((term, position)) = work.pop() {
        match term.into_repr_owned() {
            ReprOwned::Binary(bytes) => out.extend_from_slice(&bytes),
            ReprOwned::Nil => {}
            ReprOwned::Int(byte)
                if matches!(position, IodataPosition::ListHead) && (0..=255).contains(&byte) =>
            {
                out.push(byte as u8);
            }
            ReprOwned::Cons(head, tail) => {
                // Push the tail first so the LIFO traversal preserves byte
                // order while retaining ownership of every unvisited term.
                work.push((tail, IodataPosition::RootOrTail));
                work.push((head, IodataPosition::ListHead));
            }
            _ => return Err(badarg()),
        }
    }

    Ok(out)
}

/// Walk a proper list of `Term`, converting each element to a `String`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn list_to_strings(t: &Term) -> Result<Vec<String>, Exception> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                out.push(term_to_string(&head)?);
                cur = tail;
            }
            _ => return Err(badarg()),
        }
    }
    Ok(out)
}

/// Build a `{Key, Value}` 2-tuple.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn info_pair(key: &str, value: Term) -> Term {
    Term::tuple(vec![atom_term(key), value])
}

/// Build an Erlang charlist (proper list of unicode codepoint integers) from a
/// string.
///
/// OTP's `port_info` `name` field is a charlist, not a binary:
/// `erts/emulator/beam/erl_bif_info.c` `make_port_info_term` (the `am_name`
/// branch) uses `buf_to_intlist(hpp, prt->name, count, NIL)`. OTP code that
/// does `is_list(Name)` or pattern-matches `{name, [_|_]}` on the return value
/// relies on this; returning a binary is a silent BEAM divergence.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
fn string_to_charlist(s: &str) -> Term {
    s.chars()
        .rev()
        .fold(Term::nil(), |acc, c| Term::cons(Term::from(c as i64), acc))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::PortMessage;
    use crate::table::PortTable;
    use dreamvm_term::VmIdentityDomain;

    fn local_handle() -> tokio::runtime::Handle {
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("rt"));
        rt.handle().clone()
    }

    fn test_owner(table: &PortTable) -> DreamPid {
        table
            .identity_domain()
            .mint_pid(1, 0)
            .expect("valid test pid")
    }

    fn test_port_id(n: u64) -> DreamPort {
        dreamvm_term::VmIdentityDomain::new()
            .mint_port(n)
            .expect("valid test port")
    }

    fn run_test_port_command(
        port_term: Term,
        data: Term,
        table: &mut PortTable,
    ) -> Result<(), Exception> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            port_command(port_term, data, table).map(drop)
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let port = extract_port(table, &port_term)?;
            let bytes = flatten_iodata(data)?;
            port_command_owned_policy(
                &port,
                bytes,
                crate::ResidentPortCommandPolicy::default(),
                table,
            )
            .map(drop)
            .map_err(|_| badarg())
        }
    }

    fn take_test_port_messages(table: &mut PortTable) -> Vec<(DreamPort, DreamPid, PortMessage)> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            table.drain_port_messages()
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let mut guard = table
                .guard_port_deliveries()
                .expect("test port-delivery staging");
            let mut messages = Vec::new();
            while let Some(delivery) = guard.commit_front() {
                let (port, owner, _binary_mode, _owner_linked, message) = delivery.into_parts();
                messages.push((port, owner, message));
            }
            messages
        }
    }

    fn make_cat_port(table: &mut PortTable, handle: &tokio::runtime::Handle) -> Term {
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/bin/cat".to_vec()),
        ]);
        open_port(port_name, Term::nil(), test_owner(table), table, handle).expect("open_port")
    }

    /// Build a proper Erlang list from a `Vec<Term>`.
    fn build_list(items: Vec<Term>) -> Term {
        items
            .into_iter()
            .rev()
            .fold(Term::nil(), |acc, item| Term::cons(item, acc))
    }

    /// Decode an Erlang charlist (proper list of codepoint integers) back to a
    /// `String`. Panics if the term is not a charlist -- used to assert that
    /// `port_info` returns `name` as a charlist, matching OTP.
    fn charlist_to_string(t: &Term) -> String {
        let mut out = String::new();
        let mut cur = t.clone();
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    let (head, tail) = (cell_h, cell_t);
                    match head.view() {
                        ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                            out.push(char::from_u32(n as u32).expect("valid codepoint"));
                        }
                        other => panic!("charlist element not a codepoint: {other:?}"),
                    }
                    cur = tail;
                }
                other => panic!("not a proper charlist: {other:?}"),
            }
        }
        out
    }

    fn make_echo_port(table: &mut PortTable, handle: &tokio::runtime::Handle) -> Term {
        // {spawn_executable, "/bin/echo"} with {args, ["hello"]}
        let args_list = Term::cons(Term::binary(b"hello".to_vec()), Term::nil());
        let args_opt = Term::tuple(vec![atom_term("args"), args_list]);
        let opts = Term::cons(args_opt, Term::nil());
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/bin/echo".to_vec()),
        ]);
        open_port(port_name, opts, test_owner(table), table, handle).expect("open_port echo")
    }

    // ------------------------------------------------------------------
    // open_port
    // ------------------------------------------------------------------

    #[test]
    fn open_port_spawn_executable_returns_port_term() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let result = make_cat_port(&mut table, &handle);
        assert!(
            matches!(result.view(), ReprView::Port(_)),
            "open_port must return a Port term"
        );
        assert_eq!(table.len(), 1);
    }

    // ------------------------------------------------------------------
    // IP-tracer (dbg:trace_port(ip, {PortNo, QueueSize})) recognition
    // ------------------------------------------------------------------

    #[test]
    fn parse_trace_ip_drv_cmd_extracts_port_and_queue() {
        // The exact dbg command form: `io_lib:format("~s ~p ~p 2", ...)`.
        let spec = parse_trace_ip_drv_cmd("trace_ip_drv 4711 200 2").unwrap();
        assert_eq!(spec.port_no, 4711);
        assert_eq!(spec.queue_size, 200);
    }

    // ------------------------------------------------------------------
    // fd port (open_port({fd, In, Out}, Opts)) recognition
    // ------------------------------------------------------------------

    #[test]
    fn fd_port_zero_one_opens_not_badarg() {
        // `peer:io_server/0` opens `open_port({fd, 0, 1}, [eof, binary])` over
        // the VM's OWN inherited stdin (fd 0) / stdout (fd 1). Before fd ports
        // were modeled this returned `{error, badarg}` (parse_port_name only
        // knew the 2-tuple `{spawn, _}` / `{spawn_executable, _}` forms), which
        // is exactly what blocked the peer `standard_io` round-trip.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![atom_term("fd"), Term::int(0), Term::int(1)]);
        let opts = build_list(vec![atom_term("eof"), atom_term("binary")]);
        let result = open_port(port_name, opts, test_owner(&table), &mut table, &handle);
        assert!(
            result.is_ok(),
            "open_port({{fd, 0, 1}}, [eof, binary]) must open a port, got {result:?}"
        );
        assert!(
            matches!(result.unwrap().view(), ReprView::Port(_)),
            "open_port({{fd, 0, 1}}, ...) must return a Port term"
        );
        assert_eq!(table.len(), 1, "the fd port must occupy a table slot");
    }

    #[test]
    fn fd_port_unsupported_descriptor_is_badarg() {
        // Only the inherited standard descriptors have a safe (no-`unsafe`)
        // wrapper: In = 0 (stdin), Out = 1 (stdout) / 2 (stderr). An arbitrary
        // descriptor by number cannot be wrapped without `unsafe` (FromRawFd),
        // which this crate forbids, so it surfaces loudly as `badarg` rather
        // than silently misbehaving.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![atom_term("fd"), Term::int(7), Term::int(9)]);
        let result = open_port(
            port_name,
            Term::nil(),
            test_owner(&table),
            &mut table,
            &handle,
        );
        assert!(
            result.is_err(),
            "open_port({{fd, 7, 9}}, ...) must raise badarg (no safe wrapper)"
        );
        assert_eq!(table.len(), 0, "no slot must be consumed on the error path");
    }

    #[test]
    fn parse_trace_ip_drv_cmd_rejects_non_ip_driver() {
        assert!(parse_trace_ip_drv_cmd("trace_file_drv n /tmp/x").is_none());
        assert!(
            parse_trace_ip_drv_cmd("trace_ip_drv 4711").is_none(),
            "missing fields"
        );
        assert!(parse_trace_ip_drv_cmd("trace_ip_drv 4711 200 2 junk").is_none());
        assert!(parse_trace_ip_drv_cmd("trace_ip_drv x 200 2").is_none());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn open_port_ip_tracer_form_registers_listener_backed_port() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        // {spawn, "trace_ip_drv 0 200 2"} -- ephemeral port (0).
        let port_name = Term::tuple(vec![
            atom_term("spawn"),
            Term::binary(b"trace_ip_drv 0 200 2".to_vec()),
        ]);
        let opts = Term::cons(atom_term("eof"), Term::nil());
        let port_term = open_port(port_name, opts, test_owner(&table), &mut table, &handle)
            .expect("IP-tracer open_port must succeed");
        let ReprView::Port(p) = port_term.view() else {
            panic!("open_port must return a Port term");
        };
        assert!(
            table.is_ip_tracer(p).expect("local port"),
            "the returned port must be a registered IP tracer, not an OS port"
        );
        assert_eq!(table.len(), 1, "the IP tracer occupies a live port slot");
        assert!(table.port_ids().any(|id| id.id() == p.id()));

        let control_reply = port_control(
            port_term.clone(),
            Term::int(i64::from(b'p')),
            Term::nil(),
            &table,
        )
        .expect("the IP tracer implements the get-listen-port control");
        assert!(
            matches!(control_reply.view(), ReprView::Binary(bytes)
                if bytes.len() == 3 && bytes[0] == 0 && u16::from_be_bytes([bytes[1], bytes[2]]) > 0),
            "the control reply must be <<0, ListenPort:16>>, got {control_reply:?}"
        );

        let name = port_info_2(port_term.clone(), atom_term("name"), &table)
            .expect("live tracer has port info");
        assert_eq!(
            name,
            info_pair("name", string_to_charlist("trace_ip_drv 0 200 2"))
        );
        let (closed, info) = port_close(port_term, &mut table, &handle).expect("close tracer");
        assert!(matches!(closed.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));
        assert!(info.is_some());
        assert!(table.is_empty());
    }

    #[test]
    fn open_port_non_ip_spawn_falls_through_to_shell() {
        // A normal `{spawn, Cmd}` is unaffected by the IP-tracer recognition.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![atom_term("spawn"), Term::binary(b"echo hi".to_vec())]);
        let port_term = open_port(
            port_name,
            Term::nil(),
            test_owner(&table),
            &mut table,
            &handle,
        )
        .expect("normal spawn must still work");
        assert!(matches!(port_term.view(), ReprView::Port(_)));
        assert_eq!(table.len(), 1, "shell port is an OS-backed port");
    }

    /// `port_info(P, name)` on a `{spawn, Cmd}` port returns the *command
    /// string the user passed*, not the `/bin/sh` shell that DREAM execs it
    /// through. This is the value observer's port panel renders in the "Name"
    /// column.
    ///
    /// Live OTP 29.0.5 probe (`observer_backend:get_port_list/0` -> the `name`
    /// proplist key is `erlang:port_info(P, name)`):
    ///   `open_port({spawn, "cat"}, [binary])` -> `{name, "cat"}`
    ///   `open_port({spawn, "grep foo"}, [binary])` -> `{name, "grep foo"}`
    /// The full command string (with arguments) is the port name -- NOT the
    /// resolved `/bin/sh` executable DREAM forks to honour shell semantics.
    ///
    /// OTP: the spawn driver's port name is the command string
    /// (`erts/emulator/beam/sys.c` spawn driver `name` = the `Cmd` token);
    /// `erl_bif_info.c` `make_port_info_term` `am_name` returns it verbatim.
    #[test]
    fn port_info_name_for_spawn_is_command_not_shell() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![atom_term("spawn"), Term::binary(b"grep foo".to_vec())]);
        let opts = Term::cons(atom_term("binary"), Term::nil());
        let port_term = open_port(port_name, opts, test_owner(&table), &mut table, &handle)
            .expect("spawn grep must succeed");

        let name_item = atom_term("name");
        let result =
            port_info_2(port_term, name_item, &table).expect("port_info/2 name must succeed");
        // result is {name, Charlist}
        let ReprOwned::Tuple(elems) = result.into_repr_owned() else {
            panic!("port_info(P, name) must return a 2-tuple");
        };
        assert_eq!(elems.len(), 2);
        assert_eq!(charlist_to_string(&elems[1]), "grep foo");
        take_test_port_messages(&mut table);
    }

    /// `port_info(P, name)` on a `{spawn_executable, Path}` port returns the
    /// exact `Path` -- this path was already correct (DREAM stored the program
    /// directly), and this test pins it against the OTP 29.0.5 contract so the
    /// spawn-name fix above does not regress it.
    ///
    /// Live OTP 29.0.5 probe:
    ///   `open_port({spawn_executable, "/bin/cat"}, [binary])` -> `{name, "/bin/cat"}`
    #[test]
    fn port_info_name_for_spawn_executable_is_path() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/bin/cat".to_vec()),
        ]);
        let opts = Term::cons(atom_term("binary"), Term::nil());
        let port_term = open_port(port_name, opts, test_owner(&table), &mut table, &handle)
            .expect("spawn_executable cat must succeed");

        let name_item = atom_term("name");
        let result =
            port_info_2(port_term, name_item, &table).expect("port_info/2 name must succeed");
        let ReprOwned::Tuple(elems) = result.into_repr_owned() else {
            panic!("port_info(P, name) must return a 2-tuple");
        };
        assert_eq!(charlist_to_string(&elems[1]), "/bin/cat");
        take_test_port_messages(&mut table);
    }

    /// At the `+Q` cap, `open_port` raises `error:system_limit` instead of
    /// opening another port -- the hard cap as a correctness bound that also
    /// bounds unbounded port creation. Mirrors OTP: a full port table makes
    /// `create_port` return NULL and `erts_open_driver` returns `SYSTEM_LIMIT`
    /// (`io.c:670`), which `erlang:open_port/2` raises as `error:system_limit`.
    /// Live OTP 29.0.5 probe (`+Q 1024`, then open past the cap):
    /// `{caught, error, system_limit}`.
    #[test]
    fn open_port_at_port_limit_raises_system_limit() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        // Lower the cap to 1 (the analogue of `+Q 1`), then fill it.
        table.set_max_ports(1);
        let _first = make_cat_port(&mut table, &handle);
        assert_eq!(table.len(), 1, "first port fills the single slot");

        // The second open must raise error:system_limit, not badarg.
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/bin/cat".to_vec()),
        ]);
        let err = open_port(
            port_name,
            Term::nil(),
            test_owner(&table),
            &mut table,
            &handle,
        )
        .expect_err("open past the +Q cap must fail");
        let want = Term::atom(atom("system_limit"));
        assert_eq!(
            err.value, want,
            "open_port at the port limit must raise error:system_limit, got {err:?}"
        );
        assert_eq!(table.len(), 1, "the rejected open must not add a port");
    }

    /// IP-tracer opens are counted against the same `+Q` cap as OS ports: OTP
    /// holds spawn drivers and the IP tracer in one `erts_port` table, so a
    /// tracer open at the cap also raises `system_limit`.
    #[test]
    fn open_port_ip_tracer_at_port_limit_raises_system_limit() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        table.set_max_ports(1);
        let _first = make_cat_port(&mut table, &handle);

        let port_name = Term::tuple(vec![
            atom_term("spawn"),
            Term::binary(b"trace_ip_drv 0 200 2".to_vec()),
        ]);
        let opts = Term::cons(atom_term("eof"), Term::nil());
        let err = open_port(port_name, opts, test_owner(&table), &mut table, &handle)
            .expect_err("IP-tracer open past the +Q cap must fail");
        assert_eq!(
            err.value,
            Term::atom(atom("system_limit")),
            "IP-tracer open at the port limit must raise error:system_limit, got {err:?}"
        );
    }

    #[test]
    fn open_port_bad_port_name_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        // {bad_type, "/bin/cat"} is not a valid port name.
        let port_name = Term::tuple(vec![
            atom_term("bad_type"),
            Term::binary(b"/bin/cat".to_vec()),
        ]);
        let result = open_port(
            port_name,
            Term::nil(),
            test_owner(&table),
            &mut table,
            &handle,
        );
        assert!(result.is_err(), "invalid port name must raise badarg");
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn port_data_slot_default_get_set_roundtrip_and_badarg() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        // A ram_file port needs no OS child -- ideal for exercising the slot.
        let port = table
            .register_ram_file(true, test_owner(&table))
            .expect("local owner");
        let port_term = Term::port(port);

        // Default before any set: OTP initialises the slot to `undefined`.
        let got = port_get_data(port_term.clone(), &table).expect("live port");
        assert!(
            matches!(got.view(), ReprView::Atom(a) if a.atom().as_str() == "undefined"),
            "fresh port data must default to undefined"
        );

        // Set then get returns the stored atom (the inet_db register_socket use).
        let stored = atom_term("inet_tcp");
        assert!(matches!(
            port_set_data(port_term.clone(), stored, &mut table).expect("set ok").view(),
            ReprView::Atom(a) if a.atom().as_str() == "true"
        ));
        let got = port_get_data(port_term.clone(), &table).expect("live port");
        assert!(
            matches!(got.view(), ReprView::Atom(a) if a.atom().as_str() == "inet_tcp"),
            "port_get_data must return the stored term"
        );

        // A non-port term raises badarg on both get and set.
        assert!(port_get_data(atom_term("not_a_port"), &table).is_err());
        assert!(port_set_data(atom_term("not_a_port"), atom_term("x"), &mut table).is_err());

        // A port term whose id names no live port raises badarg.
        let dead = Term::port(
            table
                .identity_domain()
                .mint_port(999_999)
                .expect("test port number is within the OTP bound"),
        );
        assert!(port_get_data(dead.clone(), &table).is_err());
        assert!(port_set_data(dead, atom_term("x"), &mut table).is_err());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_owned_port_exit_rewrites_kill_and_closes_once() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = test_owner(&table);
        let port = table
            .open_port(
                &PortConfig {
                    program: "/bin/cat".to_string(),
                    binary_mode: true,
                    ..Default::default()
                },
                owner.clone(),
                &handle,
            )
            .expect("open selected port");
        let prepared = prepare_port_exit_owned(
            port.clone(),
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("kill")),
            &mut table,
        )
        .unwrap_or_else(|rejection| {
            let (error, _source) = rejection.into_parts();
            panic!("local selected port rejected: {error:?}")
        });
        let SelectedPortExitPreparation::Live(prepared) = prepared else {
            panic!("selected port remains live")
        };
        let PreparedPortLinkExit::Abnormal {
            owner: linked_owner,
            from,
            reason,
        } = prepared.prepare_link_exit().expect("open-time owner link")
        else {
            panic!("kill must rewrite to ordinary abnormal killed");
        };
        assert_eq!(linked_owner, &owner);
        assert_eq!(from, &port);
        assert_eq!(
            reason.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("killed")
        );
        let committed = prepared.commit(&handle);
        let (closed, reason, replaced_reason) = committed.into_parts();
        let (closed_port, closed_owner, port_data) = closed.into_parts();
        assert_eq!(closed_port, port);
        assert_eq!(closed_owner, owner);
        assert!(port_data.is_none());
        assert_eq!(
            reason.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("killed")
        );
        assert_eq!(
            replaced_reason
                .as_ref()
                .and_then(dreamvm_term::OwnedTerm::as_portable_atom)
                .map(erly_symbols::Atom::as_str),
            Some("kill")
        );
        assert!(table.is_empty());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_dead_port_exit_returns_the_exact_reason_source() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let dead = table
            .identity_domain()
            .mint_port(97)
            .expect("local dead selected port");
        let source = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));
        let prepared = prepare_port_exit_owned(dead, source, &mut table)
            .unwrap_or_else(|_| panic!("a dead local port is not a rejection"));
        let SelectedPortExitPreparation::Missing(source) = prepared else {
            panic!("a dead selected port cannot acquire close authority")
        };
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("boom")
        );
        assert!(table.is_empty());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_port_exit_reservation_rejection_returns_the_exact_reason_source() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = test_owner(&table);
        let port = table
            .register_ram_file(true, owner)
            .expect("register selected port");
        table.fail_next_monitor_down_reservation_for_test();
        let source = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));

        let rejection = prepare_port_exit_owned(port.clone(), source, &mut table)
            .err()
            .expect("selected close reserve must reject before mutation");
        let (error, source) = rejection.into_parts();
        assert_eq!(error, PortIdentityError::Storage);
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("boom")
        );
        assert!(table.is_port_open(&port).expect("local selected port"));
        table
            .close_port(&port, &handle)
            .expect("selected port close")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("portable data retirement");
    }

    #[test]
    fn open_port_nonexistent_executable_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/nonexistent/program".to_vec()),
        ]);
        let result = open_port(
            port_name,
            Term::nil(),
            test_owner(&table),
            &mut table,
            &handle,
        );
        assert!(result.is_err(), "nonexistent program must raise badarg");
    }

    #[test]
    fn open_port_spawn_shell_cmd_runs_via_sh() {
        // {spawn, "echo hello"} must invoke /bin/sh and produce "hello\n".
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![
            atom_term("spawn"),
            Term::binary(b"echo hello".to_vec()),
        ]);
        let port_term = open_port(
            port_name,
            Term::nil(),
            test_owner(&table),
            &mut table,
            &handle,
        )
        .expect("open_port spawn must succeed");
        assert!(matches!(port_term.view(), ReprView::Port(_)));

        // Give the shell time to run and echo output.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };
        let msgs = take_test_port_messages(&mut table);
        let data: Vec<Vec<u8>> = msgs
            .into_iter()
            .filter(|(id, _, _)| id == &port_id)
            .filter_map(|(_, _, m)| {
                if let crate::port::PortMessage::Data(b) = m {
                    Some(b)
                } else {
                    None
                }
            })
            .collect();
        let combined: Vec<u8> = data.into_iter().flatten().collect();
        assert_eq!(
            combined, b"hello\n",
            "spawn mode must deliver 'hello\\n' via sh"
        );
        let _ = table.close_port(&port_id, &handle);
    }

    #[test]
    fn open_port_spawn_args_raises_badarg() {
        // {args, [...]} with {spawn, Cmd} must raise badarg.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![
            atom_term("spawn"),
            Term::binary(b"echo hello".to_vec()),
        ]);
        let args_opt = Term::tuple(vec![
            atom_term("args"),
            Term::cons(Term::binary(b"ignored".to_vec()), Term::nil()),
        ]);
        let opts = Term::cons(args_opt, Term::nil());
        let result = open_port(port_name, opts, test_owner(&table), &mut table, &handle);
        assert!(
            result.is_err(),
            "{{args, [...]}} with spawn must raise badarg"
        );
    }

    // ------------------------------------------------------------------
    // hide option
    // ------------------------------------------------------------------

    #[test]
    fn open_port_hide_option_is_accepted() {
        // `hide` is a Windows-only option; on Linux it must be silently accepted
        // (no badarg).
        //
        // OTP: "On other platforms, the option is ignored."
        // `erts/preloaded/src/erlang.erl` line 7960 `hide` option docs.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/bin/sh".to_vec()),
        ]);
        let hide_opt = atom_term("hide");
        let opts = Term::cons(hide_opt, Term::nil());
        let result = open_port(port_name, opts, test_owner(&table), &mut table, &handle);
        assert!(
            result.is_ok(),
            "open_port with hide option must not raise badarg on Linux"
        );
    }

    // ------------------------------------------------------------------
    // use_stdio / nouse_stdio options
    // ------------------------------------------------------------------

    #[test]
    fn open_port_use_stdio_option_is_accepted() {
        // `use_stdio` is the OTP default for spawned ports (fd 0/1).
        // DREAM always uses stdio pipes on Unix, so it must be accepted without
        // raising badarg.  This is the option rebar_utils:sh/2 passes on every
        // compiler invocation.
        //
        // OTP: `erts/emulator/beam/erl_bif_port.c` line 981;
        // `erts/preloaded/src/erlang.erl` line 7974.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![atom_term("spawn"), Term::binary(b"true".to_vec())]);
        let use_stdio_opt = atom_term("use_stdio");
        let opts = Term::cons(use_stdio_opt, Term::nil());
        let result = open_port(port_name, opts, test_owner(&table), &mut table, &handle);
        assert!(
            result.is_ok(),
            "open_port with use_stdio must not raise badarg"
        );
    }

    #[test]
    fn open_port_nouse_stdio_option_is_accepted() {
        // `nouse_stdio` is the complement of `use_stdio` (selects fd 3/4).
        //
        // OTP: `erts/emulator/beam/erl_bif_port.c` line 987;
        // `erts/preloaded/src/erlang.erl` line 7975.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![atom_term("spawn"), Term::binary(b"true".to_vec())]);
        let nouse_stdio_opt = atom_term("nouse_stdio");
        let opts = Term::cons(nouse_stdio_opt, Term::nil());
        let result = open_port(port_name, opts, test_owner(&table), &mut table, &handle);
        assert!(
            result.is_ok(),
            "open_port with nouse_stdio must not raise badarg"
        );
    }

    #[test]
    fn arg0_and_nouse_stdio_are_retained_in_port_config() {
        let cfg = parse_port_opts(
            "/bin/sh".to_string(),
            vec!["-c".to_string(), "exit 0".to_string()],
            "/bin/sh".to_string(),
            PortNameTag::SpawnExecutable,
            build_list(vec![
                Term::tuple(vec![
                    atom_term("arg0"),
                    Term::binary(b"dream-argv-zero".to_vec()),
                ]),
                atom_term("nouse_stdio"),
            ]),
        )
        .expect("valid spawn_executable options");

        assert_eq!(cfg.arg0.as_deref(), Some("dream-argv-zero"));
        assert_eq!(cfg.spawn_io, SpawnIo::FileDescriptors3And4);
    }

    #[test]
    fn arg0_is_rejected_for_shell_spawn() {
        let result = parse_port_opts(
            "/bin/sh".to_string(),
            vec!["-c".to_string(), "true".to_string()],
            "true".to_string(),
            PortNameTag::Spawn,
            build_list(vec![Term::tuple(vec![
                atom_term("arg0"),
                Term::binary(b"other".to_vec()),
            ])]),
        );
        assert!(
            result.is_err(),
            "OTP permits arg0 only for spawn_executable"
        );
    }

    #[test]
    fn open_port_rebar_sh_option_set_accepted() {
        // Verify the exact option list that rebar_utils:sh/2 passes:
        // [exit_status, {line, 16384}, use_stdio, stderr_to_stdout, hide, eof, binary]
        // All must be accepted without badarg.
        //
        // OTP: `rebar_utils:sh/2` in the rebar3 source.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![atom_term("spawn"), Term::binary(b"true".to_vec())]);
        // Build the option list from the tail inward.
        let line_opt = Term::tuple(vec![atom_term("line"), Term::from(16384i64)]);
        let opts = build_list(vec![
            atom_term("exit_status"),
            line_opt,
            atom_term("use_stdio"),
            atom_term("stderr_to_stdout"),
            atom_term("hide"),
            atom_term("eof"),
            atom_term("binary"),
        ]);
        let result = open_port(port_name, opts, test_owner(&table), &mut table, &handle);
        assert!(
            result.is_ok(),
            "open_port with rebar_utils:sh option set must not raise badarg; got: {result:?}"
        );
    }

    // ------------------------------------------------------------------
    // {packet, N} / line / stream option validation
    // ------------------------------------------------------------------

    fn open_with_opt(opt: Term) -> Result<Term, Exception> {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![atom_term("spawn"), Term::binary(b"true".to_vec())]);
        let opts = build_list(vec![opt]);
        open_port(port_name, opts, test_owner(&table), &mut table, &handle)
    }

    #[test]
    fn open_port_packet_zero_raises_badarg() {
        // OTP 29.0.5: open_port({spawn,"true"}, [{packet,0}]) raises badarg.
        // {packet,N} accepts only 1/2/4; 0 is bad_settings.
        // OTP: `erts/emulator/beam/erl_bif_port.c` lines 853-866.
        let opt = Term::tuple(vec![atom_term("packet"), Term::from(0i64)]);
        assert!(
            open_with_opt(opt).is_err(),
            "{{packet,0}} must raise badarg (OTP rejects it)"
        );
    }

    #[test]
    fn open_port_packet_three_raises_badarg() {
        // OTP: {packet,3} is bad_settings (only 1/2/4 valid).
        let opt = Term::tuple(vec![atom_term("packet"), Term::from(3i64)]);
        assert!(
            open_with_opt(opt).is_err(),
            "{{packet,3}} must raise badarg"
        );
    }

    #[test]
    fn open_port_packet_line_atom_raises_badarg() {
        // OTP: {packet,line} is bad_settings -- the `am_packet` branch requires a
        // small integer (`is_not_small` -> bad_settings). Line mode is selected
        // by {line,L} / the bare `line` atom, not via {packet, line}.
        // OTP: `erts/emulator/beam/erl_bif_port.c` lines 850-852.
        let opt = Term::tuple(vec![atom_term("packet"), atom_term("line")]);
        assert!(
            open_with_opt(opt).is_err(),
            "{{packet,line}} must raise badarg (OTP rejects it)"
        );
    }

    #[test]
    fn open_port_packet_two_is_accepted() {
        // OTP: {packet,2} is valid.
        let opt = Term::tuple(vec![atom_term("packet"), Term::from(2i64)]);
        assert!(open_with_opt(opt).is_ok(), "{{packet,2}} must be accepted");
    }

    #[test]
    fn open_port_bare_line_atom_is_accepted() {
        // OTP 29.0.5: open_port({spawn,"true"}, [line]) is accepted (line mode,
        // linebuf 512). OTP: `erts/emulator/beam/erl_bif_port.c` line 985.
        assert!(
            open_with_opt(atom_term("line")).is_ok(),
            "bare `line` atom must be accepted (OTP line mode, 512)"
        );
    }

    #[test]
    fn open_port_stream_atom_is_accepted() {
        // OTP 29.0.5: open_port({spawn,"true"}, [stream]) is accepted (no
        // framing -- the default). OTP: `erts/emulator/beam/erl_bif_port.c`
        // line 979 (`am_stream` -> packet_bytes = 0).
        assert!(
            open_with_opt(atom_term("stream")).is_ok(),
            "`stream` atom must be accepted (default no-framing mode)"
        );
    }

    #[test]
    fn parse_line_tuple_captures_max_length() {
        // {line, L} must select Line(L), not a fixed length. Verified via the
        // PacketMode the parser produces.
        let opt = Term::tuple(vec![atom_term("line"), Term::from(7i64)]);
        let mut args = Vec::new();
        let mut acc = OptAcc::default();
        parse_one_opt(&opt, PortNameTag::Spawn, &mut args, &mut acc).expect("{line,7} must parse");
        assert_eq!(acc.packet, Some(PacketMode::Line(7)));
        assert!(acc.line_set, "{{line,7}} must set the line_set flag");
    }

    #[test]
    fn parse_line_zero_raises_badarg() {
        // OTP: {line, L} with L <= 0 is bad_settings.
        // OTP: `erts/emulator/beam/erl_bif_port.c` lines 866-868.
        let opt = Term::tuple(vec![atom_term("line"), Term::from(0i64)]);
        let mut args = Vec::new();
        let mut acc = OptAcc::default();
        let r = parse_one_opt(&opt, PortNameTag::Spawn, &mut args, &mut acc);
        assert!(r.is_err(), "{{line,0}} must raise badarg");
    }

    #[test]
    fn port_line_data_payload_wraps_eol_and_noeol() {
        // Line-mode payload must be `{eol, Line}` / `{noeol, Line}`.
        // OTP: `erts/emulator/beam/io.c` `deliver_read_message` line path.
        for (eol, tag) in [(true, "eol"), (false, "noeol")] {
            let payload = port_line_data_payload(b"hi".to_vec(), eol, true);
            let ReprOwned::Tuple(elems) = payload.into_repr_owned() else {
                panic!("line payload must be a 2-tuple");
            };
            assert_eq!(elems.len(), 2);
            assert!(
                matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == tag),
                "line payload tag must be `{tag}`"
            );
            assert!(
                matches!(elems[1].view(), ReprView::Binary(_)),
                "line payload (binary mode) must carry a binary"
            );
        }
    }

    // ------------------------------------------------------------------
    // {env, [...]} option
    // ------------------------------------------------------------------

    #[test]
    fn open_port_env_set_var_visible_to_child() {
        // `open_port({spawn_executable, "/usr/bin/env"}, [{env, [{"DREAM_TEST_VAR", "bar"}]}, {args, []}])`
        // The child (/usr/bin/env) prints all env vars; we look for DREAM_TEST_VAR=bar.
        //
        // OTP: `{env, [{Key, Val}]}` sets environment variables in the child.
        // `erts/preloaded/src/erlang.erl` line 7960 `env` option.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/usr/bin/env".to_vec()),
        ]);
        // Build [{env, [{"DREAM_TEST_VAR", "bar"}]}]
        let kv_pair = Term::tuple(vec![
            Term::binary(b"DREAM_TEST_VAR".to_vec()),
            Term::binary(b"bar".to_vec()),
        ]);
        let kv_list = Term::cons(kv_pair, Term::nil());
        let env_opt = Term::tuple(vec![atom_term("env"), kv_list]);
        let opts = Term::cons(env_opt, Term::nil());

        let port_term = open_port(port_name, opts, test_owner(&table), &mut table, &handle)
            .expect("open_port with env option must succeed");

        // Give the child time to run and produce output.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };
        let msgs = take_test_port_messages(&mut table);
        let output: Vec<u8> = msgs
            .into_iter()
            .filter(|(id, _, _)| id == &port_id)
            .filter_map(|(_, _, m)| {
                if let crate::port::PortMessage::Data(b) = m {
                    Some(b)
                } else {
                    None
                }
            })
            .flatten()
            .collect();
        let output_str = String::from_utf8_lossy(&output);
        assert!(
            output_str.contains("DREAM_TEST_VAR=bar"),
            "child env must contain DREAM_TEST_VAR=bar; got: {output_str:?}"
        );
        let _ = table.close_port(&port_id, &handle);
    }

    #[test]
    fn open_port_env_false_removes_var() {
        // PATH is always set in the test-process environment.  Pass
        // `{env, [{"PATH", false}]}` to remove it from the child's env.
        // /usr/bin/env prints all vars; PATH must not appear in the output.
        //
        // OTP: `{env, [{Key, false}]}` removes the variable from the inherited
        // environment.  `erts/preloaded/src/erlang.erl` line 7960 `env` option.
        assert!(
            std::env::var("PATH").is_ok(),
            "test precondition: PATH must be set in the test process env"
        );

        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/usr/bin/env".to_vec()),
        ]);
        // Build [{env, [{"PATH", false}]}]
        let kv_pair = Term::tuple(vec![Term::binary(b"PATH".to_vec()), atom_term("false")]);
        let kv_list = Term::cons(kv_pair, Term::nil());
        let env_opt = Term::tuple(vec![atom_term("env"), kv_list]);
        let opts = Term::cons(env_opt, Term::nil());

        let port_term = open_port(port_name, opts, test_owner(&table), &mut table, &handle)
            .expect("open_port with env false must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };
        let msgs = take_test_port_messages(&mut table);
        let output: Vec<u8> = msgs
            .into_iter()
            .filter(|(id, _, _)| id == &port_id)
            .filter_map(|(_, _, m)| {
                if let crate::port::PortMessage::Data(b) = m {
                    Some(b)
                } else {
                    None
                }
            })
            .flatten()
            .collect();
        let output_str = String::from_utf8_lossy(&output);
        // Each line from /usr/bin/env is "KEY=VALUE"; PATH must not appear.
        assert!(
            !output_str.lines().any(|l| l.starts_with("PATH=")),
            "PATH must not appear in child env after removal; got: {output_str:?}"
        );
        let _ = table.close_port(&port_id, &handle);
    }

    #[test]
    fn open_port_child_sees_vm_env_table_putenv() {
        // The real use case: `os:putenv("K","V")` writes one VM's env table,
        // and a child spawned via open_port
        // (with NO per-port {env,...} override) must see K=V because the spawn
        // path uses the table as the child's base environment.
        //
        // OTP: the port driver spawns the child with the global erts_osenv_t as
        // its base, so a prior os:putenv is visible to the child.
        let key = "DREAMVM_TEST_PORT_TABLE_BASE_5d2c";
        let environment = std::sync::Arc::new(dreamvm_resources::env_store::EnvStore::from_host());
        environment.put(key.to_string(), "from-table".to_string());

        let handle = local_handle();
        let mut table = PortTable::with_vm_resources(
            std::sync::Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            std::sync::Arc::clone(&environment),
            VmIdentityDomain::new(),
        );
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/usr/bin/env".to_vec()),
        ]);
        // No {env, ...} option -- the child's base env is the VM table alone.
        let opts = Term::nil();

        let port_term = open_port(port_name, opts, test_owner(&table), &mut table, &handle)
            .expect("open_port without env option must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };
        let msgs = take_test_port_messages(&mut table);
        let output: Vec<u8> = msgs
            .into_iter()
            .filter(|(id, _, _)| id == &port_id)
            .filter_map(|(_, _, m)| {
                if let crate::port::PortMessage::Data(b) = m {
                    Some(b)
                } else {
                    None
                }
            })
            .flatten()
            .collect();
        let output_str = String::from_utf8_lossy(&output);
        assert!(
            output_str.contains(&format!("{key}=from-table")),
            "child env must contain the VM-table var {key}=from-table; got: {output_str:?}"
        );
        let _ = table.close_port(&port_id, &handle);

        assert_eq!(
            environment.get(key).as_deref(),
            Some(std::ffi::OsStr::new("from-table"))
        );
    }

    // ------------------------------------------------------------------
    // port_command
    // ------------------------------------------------------------------

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_open_returns_identity_and_scalar_limit_failure() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = test_owner(&table);
        let port = open_port_selected(
            crate::ResidentPortOpen::RamFile { binary_mode: true },
            owner.clone(),
            &mut table,
            &handle,
        )
        .expect("selected RAM-file open");
        assert_eq!(table.is_port_open(&port), Ok(true));

        table.set_max_ports(1);
        assert_eq!(
            open_port_selected(
                crate::ResidentPortOpen::RamFile { binary_mode: false },
                owner,
                &mut table,
                &handle,
            ),
            Err(crate::ResidentPortOpenError::SystemLimit)
        );
        assert_eq!(table.len(), 1);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn port_command_writes_to_cat_stdin() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        // Enter the runtime context so `trap_io` inside `Port::write` can
        // find the current handle and drive the write synchronously via
        // `block_on` (the off-slot fallback path).
        let data = Term::binary(b"ping\n".to_vec());
        let result = {
            let _guard = handle.enter();
            port_command(port_term, data, &mut table)
        };
        assert!(result.is_ok(), "port_command must succeed");
        // Off-slot path: NativeOutcome::Return(true_atom).
        match result.unwrap() {
            dreamvm_error::NativeOutcome::Return(t) => assert_eq!(t, atom_term("true")),
            dreamvm_error::NativeOutcome::Except(e) => panic!("unexpected raise: {e:?}"),
            dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
                unreachable!("AwaitMailbox unexpected in this test helper")
            }
            dreamvm_error::NativeOutcome::Trap(_) => {
                panic!("expected NativeOutcome::Return off-slot, got Trap")
            }
            dreamvm_error::NativeOutcome::Yielding(_) => {
                panic!("port BIFs do not yield CPU continuations")
            }
            dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
                unreachable!("port BIFs are not HO BIFs")
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_port_command_keeps_identity_bytes_and_result_host_owned() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port = table
            .register_ram_file(true, test_owner(&table))
            .expect("local owner");
        let admission = {
            let _guard = handle.enter();
            port_command_owned_policy(
                &port,
                vec![2],
                crate::ResidentPortCommandPolicy::default(),
                &mut table,
            )
        }
        .expect("linked-in command succeeds without a term result");
        let crate::ResidentPortCommandAdmission::Write(write) = admission else {
            panic!("default command policy cannot return nosuspend")
        };
        assert!(matches!(
            write.outcome,
            crate::SelectedPortWriteOutcome::Command(
                dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                    PortWriteCompletion::Success
                )
            )
        ));
        assert!(!write.suspended);
        assert!(table.has_pending_messages());
    }

    #[test]
    fn port_command_on_closed_port_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        // Close the port first.
        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port term"),
        };
        let _ = table.close_port(&port_id, &handle);

        let data = Term::binary(b"hello".to_vec());
        let result = run_test_port_command(port_term, data, &mut table);
        assert!(
            result.is_err(),
            "port_command on closed port must raise badarg"
        );
    }

    #[test]
    fn port_command_non_port_term_raises_badarg() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let result = run_test_port_command(
            atom_term("not_a_port"),
            Term::binary(b"data".to_vec()),
            &mut table,
        );
        assert!(result.is_err());
    }

    // ------------------------------------------------------------------
    // port_close
    // ------------------------------------------------------------------

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn port_close_returns_true() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let (result, closed) = port_close(port_term, &mut table, &handle).expect("port_close");
        assert_eq!(result, atom_term("true"));
        assert!(closed.is_some());
        assert!(table.is_empty());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn port_close_unknown_port_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        // Build a port term with a nonexistent numeric ID.
        let port_term = Term::port(
            table
                .identity_domain()
                .mint_port(999_999)
                .expect("test port number is within the OTP bound"),
        );
        let result = port_close(port_term, &mut table, &handle);
        assert!(result.is_err(), "closing unknown port must raise badarg");
    }

    // ------------------------------------------------------------------
    // port_info
    // ------------------------------------------------------------------

    #[test]
    fn port_info_2_returns_id() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("id"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        // Must be {id, N}.
        assert!(
            matches!(t.view(), ReprView::Tuple(_)),
            "port_info id must return a tuple"
        );
    }

    #[test]
    fn port_info_2_returns_name() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("name"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
            panic!("port_info name must return tuple");
        };
        assert_eq!(elems.len(), 2);
        // OTP returns `name` as a charlist (list of codepoint integers), not a
        // binary -- `buf_to_intlist` in `make_port_info_term`.
        assert_eq!(
            charlist_to_string(&elems[1]),
            "/bin/cat",
            "port name must be the program path as a charlist"
        );
    }

    #[test]
    fn port_info_2_returns_os_pid() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("os_pid"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        // Must be {os_pid, N} where N is an integer.
        let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
            panic!("port_info os_pid must return tuple");
        };
        assert!(
            matches!(elems[1].view(), ReprView::Int(_)),
            "os_pid must be an integer"
        );
    }

    #[test]
    fn port_info_2_returns_connected() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("connected"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        // Must be {connected, Pid}.
        let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
            panic!("port_info connected must return tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "connected"),
            "key must be atom 'connected'"
        );
        assert!(
            matches!(elems[1].view(), ReprView::Pid(_)),
            "connected value must be a Pid"
        );
    }

    #[test]
    fn port_info_1_includes_connected() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_1(port_term, &table);
        assert!(result.is_ok());
        let list = result.unwrap();
        // Walk the proplist looking for a {connected, Pid} tuple.
        let mut cur = list;
        let mut found_connected = false;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    let (head, tail) = (cell_h, cell_t);
                    if let ReprView::Tuple(elems) = head.view()
                        && elems.len() == 2
                        && let ReprView::Atom(a) = elems[0].view()
                        && a.atom().as_str() == "connected"
                    {
                        found_connected = true;
                    }
                    cur = tail;
                }
                _ => break,
            }
        }
        assert!(
            found_connected,
            "port_info/1 must include {{connected, Pid}}"
        );
    }

    #[test]
    fn port_info_1_name_is_charlist() {
        // OTP returns `name` as a charlist in both port_info/1 and /2
        // (`buf_to_intlist` in `make_port_info_term`). Code using
        // `is_list(Name)` on the result must see a list, not a binary.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let list = port_info_1(port_term, &table).expect("port_info/1");
        let mut cur = list;
        let mut name_val: Option<Term> = None;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    let (head, tail) = (cell_h, cell_t);
                    if let ReprView::Tuple(elems) = head.view()
                        && elems.len() == 2
                        && let ReprView::Atom(a) = elems[0].view()
                        && a.atom().as_str() == "name"
                    {
                        name_val = Some(elems[1].clone());
                    }
                    cur = tail;
                }
                _ => break,
            }
        }
        let name = name_val.expect("port_info/1 must include a {name, _} entry");
        assert!(
            matches!(name.view(), ReprView::Cons(_, _)),
            "name must be a charlist (cons), not a binary; got {:?}",
            name
        );
        assert_eq!(charlist_to_string(&name), "/bin/cat");
    }

    #[test]
    fn port_connect_changes_owner() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let new_owner = make_pid_for_test(&table, 42);
        let new_owner_term = Term::pid(new_owner.clone());

        let (result, info) = port_connect(port_term.clone(), new_owner_term, &mut table)
            .expect("port_connect must succeed");
        assert_eq!(result, atom_term("true"));
        let (_, _old, new) = info.expect("port_connect must return info");
        assert_eq!(new, new_owner);

        // Verify port_info/2 now shows the new owner.
        let connected = port_info_2(port_term, atom_term("connected"), &table).unwrap();
        let ReprOwned::Tuple(elems) = connected.into_repr_owned() else {
            panic!("must be tuple");
        };
        assert!(
            matches!(elems[1].view(), ReprView::Pid(p) if p == &new_owner),
            "connected must show new owner"
        );
    }

    #[test]
    fn port_info_2_unknown_item_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("unknown_item"), &table);
        assert!(result.is_err());
    }

    #[test]
    fn port_info_2_closed_port_returns_undefined() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);
        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };
        let _ = table.close_port(&port_id, &handle);

        let result = port_info_2(port_term, atom_term("id"), &table);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), atom_term("undefined"));
    }

    // Stub keys: each must return {Key, StubValue} rather than `undefined`.

    /// Extract the integer value `N` from a `port_info_2` result tuple
    /// `{Key, N}`, asserting the key atom matches `expected_key`.
    fn port_info_int(port_term: Term, item: &str, table: &PortTable, expected_key: &str) -> i64 {
        let t = port_info_2(port_term, atom_term(item), table).expect("port_info_2 must succeed");
        let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
            panic!("port_info {item} must return a tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == expected_key),
            "key must be atom '{expected_key}'"
        );
        match elems[1].view() {
            ReprView::Int(n) => n,
            other => panic!("port_info {item} value must be an integer, got {other:?}"),
        }
    }

    #[test]
    fn port_info_2_fresh_port_input_output_are_zero() {
        // A port that has neither read nor written any bytes reports 0/0.
        // OTP initialises `prt->bytes_in = prt->bytes_out = 0` in `setup_port`
        // (`erts/emulator/beam/io.c` line 377-378).
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        assert_eq!(
            port_info_int(port_term.clone(), "input", &table, "input"),
            0,
            "fresh port `input` must be 0"
        );
        assert_eq!(
            port_info_int(port_term, "output", &table, "output"),
            0,
            "fresh port `output` must be 0"
        );
    }

    #[test]
    fn port_info_2_output_counts_bytes_written() {
        // `output` (`prt->bytes_out`) counts bytes Erlang writes to the port's
        // stdin via `port_command`. OTP: `erl_bif_info.c` line 3794;
        // increment at `io.c` lines 1402 / 1514.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        // Write 5 bytes, then 4 more -- the counter must accumulate to 9.
        for payload in [b"ping\n".as_slice(), b"abc\n".as_slice()] {
            let _guard = handle.enter();
            run_test_port_command(
                port_term.clone(),
                Term::binary(payload.to_vec()),
                &mut table,
            )
            .expect("port_command must succeed");
        }

        assert_eq!(
            port_info_int(port_term, "output", &table, "output"),
            9,
            "`output` must accumulate bytes written across multiple writes"
        );
    }

    #[test]
    fn port_info_2_input_counts_bytes_delivered() {
        // `input` (`prt->bytes_in`) counts bytes the port delivers up to Erlang
        // -- data read from the child's stdout. OTP: `erl_bif_info.c` line 3787;
        // increment in `deliver_read_message` at `io.c` line 6344.
        //
        // /bin/cat echoes its stdin to stdout, so writing N bytes and waiting
        // for the echo gives `input == N` once the reader task has forwarded it.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        {
            let _guard = handle.enter();
            run_test_port_command(
                port_term.clone(),
                Term::binary(b"ping\n".to_vec()),
                &mut table,
            )
            .expect("port_command must succeed");
        }

        // Wait for cat to echo and the reader task to forward the bytes into
        // the channel (which is where `bytes_in` is accumulated).
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        assert_eq!(
            port_info_int(port_term, "input", &table, "input"),
            5,
            "`input` must count the 5 bytes /bin/cat echoed back"
        );
    }

    #[test]
    fn port_info_1_input_output_reflect_counters() {
        // The full proplist form (`port_info/1`) must surface the same live
        // counters as `port_info/2`. Round-trip 5 bytes through /bin/cat and
        // confirm both `{input,5}` and `{output,5}` appear in the list.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        {
            let _guard = handle.enter();
            run_test_port_command(
                port_term.clone(),
                Term::binary(b"hello".to_vec()),
                &mut table,
            )
            .expect("port_command must succeed");
        }
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let list = port_info_1(port_term, &table).expect("port_info/1");
        let mut input_val: Option<i64> = None;
        let mut output_val: Option<i64> = None;
        let mut cur = list;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(head, tail) => {
                    if let ReprView::Tuple(elems) = head.view()
                        && elems.len() == 2
                        && let ReprView::Atom(a) = elems[0].view()
                        && let ReprView::Int(n) = elems[1].view()
                    {
                        match a.atom().as_str() {
                            "input" => input_val = Some(n),
                            "output" => output_val = Some(n),
                            _ => {}
                        }
                    }
                    cur = tail;
                }
                _ => break,
            }
        }
        assert_eq!(
            output_val,
            Some(5),
            "port_info/1 must include {{output, 5}}"
        );
        assert_eq!(input_val, Some(5), "port_info/1 must include {{input, 5}}");
    }

    #[test]
    fn port_info_2_locking_returns_port_level() {
        // `locking` -- DREAM stubs as `port_level` (OTP: `erl_bif_info.c` line 3863).
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("locking"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
            panic!("port_info locking must return a tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "port_level"),
            "locking stub must be port_level"
        );
    }

    #[test]
    fn port_info_2_monitors_returns_empty_list() {
        // `monitors` -- DREAM stubs as `[]` until port monitor sets are tracked
        // (OTP: `erl_bif_info.c` line 3704: `ERTS_P_MONITORS(prt)`).
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("monitors"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
            panic!("port_info monitors must return a tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(elems[1].view(), ReprView::Nil),
            "monitors stub must be empty list"
        );
    }

    #[test]
    fn port_info_2_registered_name_returns_bare_nil_when_unregistered() {
        // `registered_name` is the one `port_info/2` item that is NOT wrapped in
        // an `{Item, Value}` tuple when the port has no registered name: OTP
        // returns the bare `NIL` (`[]`), matching the `process_info` quirk. Only
        // a *named* port returns `{registered_name, Name}`.
        // OTP: `erl_bif_info.c::erts_bld_port_info` `am_registered_name` branch
        // -- `if (!reg) return NIL`.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("registered_name"), &table);
        assert!(result.is_ok());
        assert!(
            matches!(result.unwrap().view(), ReprView::Nil),
            "registered_name on an unnamed port must be a bare [] (NIL), \
             not a {{registered_name, []}} tuple"
        );
    }

    #[test]
    fn port_info_1_dead_port_returns_undefined() {
        // Dead port: port_info/1 must return the atom `undefined`, not raise badarg.
        // OTP: `io.c` `port_sig_info` returning `am_undefined` for invalid port state.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);
        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port term"),
        };
        let _ = table.close_port(&port_id, &handle);

        let result = port_info_1(port_term, &table);
        assert!(result.is_ok());
        assert_eq!(
            result.unwrap(),
            atom_term("undefined"),
            "port_info/1 on dead port must return undefined"
        );
    }

    #[test]
    fn port_info_1_contains_all_otp_keys() {
        // OTP ERTS_PORT_INFO_1_ITEMS (erl_port.h line 100) for an unregistered
        // port: name, links, id, connected, input, output, os_pid.
        // `registered_name` is omitted when unregistered (OTP: io.c line 4803).
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let list = port_info_1(port_term, &table).expect("port_info/1 must succeed");

        // Collect key atoms from the proplist.
        let mut keys: Vec<String> = Vec::new();
        let mut cur = list;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    let (head, tail) = (cell_h, cell_t);
                    if let ReprOwned::Tuple(elems) = head.into_repr_owned()
                        && elems.len() == 2
                        && let ReprView::Atom(a) = elems[0].view()
                    {
                        keys.push(a.atom().as_str().to_string());
                    }
                    cur = tail;
                }
                _ => break,
            }
        }

        for expected in &[
            "name",
            "links",
            "id",
            "connected",
            "input",
            "output",
            "os_pid",
        ] {
            assert!(
                keys.contains(&expected.to_string()),
                "port_info/1 must include key '{expected}' -- got: {keys:?}"
            );
        }
        // registered_name must NOT appear for an unregistered port.
        assert!(
            !keys.contains(&"registered_name".to_string()),
            "port_info/1 must omit registered_name when port is not registered"
        );
    }

    // ------------------------------------------------------------------
    // owner receives {Port, {data, ...}} message shape
    // ------------------------------------------------------------------

    #[test]
    fn echo_port_delivers_data_message_shape() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_echo_port(&mut table, &handle);
        let port_id_val = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };

        // Wait for the reader task.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let msgs = take_test_port_messages(&mut table);
        let data_entry = msgs.iter().find(|(id, _, msg)| {
            id == &port_id_val && matches!(msg, crate::port::PortMessage::Data(_))
        });
        assert!(data_entry.is_some(), "/bin/echo must deliver Data message");

        let (erl_port, _owner, PortMessage::Data(bytes)) = data_entry.unwrap() else {
            panic!("expected Data");
        };
        // The PortMessage::Data delivers raw bytes; caller builds the term.
        let term = port_data_message(erl_port, bytes.clone(), false);
        // Shape: {Port, {data, ByteList}}.
        let ReprOwned::Tuple(outer) = term.into_repr_owned() else {
            panic!("outer must be tuple");
        };
        assert_eq!(outer.len(), 2);
        assert!(matches!(outer[0].view(), ReprView::Port(_)));
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("inner must be tuple");
        };
        assert_eq!(inner.len(), 2);
        assert!(matches!(inner[0].view(), ReprView::Atom(_)));
        assert_eq!(bytes.as_slice(), b"hello\n");

        let _ = table.close_port(&port_id_val, &handle);
    }

    #[test]
    fn port_data_message_honours_default_list_mode() {
        let erl_port = test_port_id(42);
        let term = port_data_message(&erl_port, b"hi\n".to_vec(), false);

        let ReprOwned::Tuple(outer) = term.into_repr_owned() else {
            panic!("outer must be tuple");
        };
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("inner must be tuple");
        };
        let payload = inner[1].clone();
        let mut got = Vec::new();
        let mut cur = payload;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(head, tail) => {
                    let ReprOwned::Int(byte) = head.into_repr_owned() else {
                        panic!("payload element must be an integer byte");
                    };
                    got.push(byte as u8);
                    cur = tail;
                }
                other => panic!("payload must be a proper byte list, got {other:?}"),
            }
        }
        assert_eq!(got, b"hi\n");
    }

    // ------------------------------------------------------------------
    // {Port, closed} message shape
    // ------------------------------------------------------------------

    #[test]
    fn port_closed_message_has_correct_shape() {
        let table = PortTable::new(VmIdentityDomain::new());
        let port = table
            .identity_domain()
            .mint_port(1)
            .expect("valid local port");
        let msg = port_closed_message(&port);
        let ReprOwned::Tuple(elems) = msg.into_repr_owned() else {
            panic!("must be tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(matches!(elems[0].view(), ReprView::Port(_)));
        assert!(
            matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "closed"),
            "second element must be atom 'closed'"
        );
    }

    // ------------------------------------------------------------------
    // iodata flattening
    // ------------------------------------------------------------------

    #[test]
    fn flatten_iodata_binary() {
        let t = Term::binary(b"hello".to_vec());
        let result = flatten_iodata(t).expect("flatten binary");
        assert_eq!(result, b"hello");
    }

    #[test]
    fn flatten_iodata_list_of_binaries() {
        let list = Term::cons(
            Term::binary(b"hel".to_vec()),
            Term::cons(Term::binary(b"lo".to_vec()), Term::nil()),
        );
        let result = flatten_iodata(list).expect("flatten list");
        assert_eq!(result, b"hello");
    }

    #[test]
    fn flatten_iodata_handles_a_charlist_longer_than_the_native_stack() {
        const LEN: usize = 100_000;
        let mut list = Term::nil();
        for _ in 0..LEN {
            list = Term::cons(Term::from(i64::from(b'x')), list);
        }

        let result = flatten_iodata(list).expect("a long charlist is valid iodata");
        assert_eq!(result, vec![b'x'; LEN]);
    }

    #[test]
    fn flatten_iodata_handles_deep_nesting_without_native_recursion() {
        let mut value = Term::binary(b"z".to_vec());
        for _ in 0..100_000 {
            value = Term::cons(value, Term::nil());
        }

        assert_eq!(flatten_iodata(value).expect("nested iodata"), b"z");
    }

    #[test]
    fn flatten_iodata_accepts_bytes_only_as_list_heads() {
        assert!(flatten_iodata(Term::from(65_i64)).is_err());
        assert!(flatten_iodata(Term::cons(Term::from(65_i64), Term::from(66_i64))).is_err());
        assert_eq!(
            flatten_iodata(Term::cons(Term::from(65_i64), Term::binary(b"x".to_vec()),))
                .expect("a binary improper tail is valid iodata"),
            b"Ax"
        );
    }

    // ------------------------------------------------------------------
    // NativeOutcome::Trap path (chunk 5)
    // ------------------------------------------------------------------

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn port_command_returns_bif_return_trap_in_slot() {
        // Verify that `port_command` returns `NativeOutcome::Trap` when a
        // scheduler slot is active (simulated via `set_current_pid`).
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let fake_pid = table
            .identity_domain()
            .mint_pid(88201, 0)
            .expect("active port-table identity domain");
        // Simulate a scheduler slot.
        dreamvm_resources::async_bif::set_current_pid(fake_pid);

        let data = Term::binary(b"ping\n".to_vec());
        let result = {
            let _guard = handle.enter();
            port_command(port_term, data, &mut table)
        };
        dreamvm_resources::async_bif::clear_current_pid();

        match result.expect("port_command must not raise in-slot") {
            dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
                unreachable!("AwaitMailbox unexpected in this test helper")
            }
            dreamvm_error::NativeOutcome::Trap(_) => {} // correct
            dreamvm_error::NativeOutcome::Yielding(_) => {
                panic!("expected NativeOutcome::Trap in-slot, got Yielding")
            }
            dreamvm_error::NativeOutcome::Except(e) => panic!("unexpected raise: {e:?}"),
            dreamvm_error::NativeOutcome::Return(t) => {
                panic!("expected NativeOutcome::Trap in-slot, got NativeOutcome::Return({t:?})")
            }
            dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
                panic!("expected NativeOutcome::Trap in-slot, got ApplyFunCall")
            }
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn port_command_returns_bif_return_term_off_slot() {
        // Off-slot: `owning_pid_attribution()` returns None, so `trap_io`
        // drives synchronously and returns `NativeOutcome::Return`.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let data = Term::binary(b"ping\n".to_vec());
        let result = {
            let _guard = handle.enter();
            port_command(port_term, data, &mut table)
        };

        match result.expect("port_command must succeed off-slot") {
            dreamvm_error::NativeOutcome::Return(_) => {} // correct
            dreamvm_error::NativeOutcome::Except(e) => panic!("unexpected raise: {e:?}"),
            dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
                unreachable!("AwaitMailbox unexpected in this test helper")
            }
            dreamvm_error::NativeOutcome::Trap(_) => {
                panic!("expected NativeOutcome::Return off-slot, got NativeOutcome::Trap")
            }
            dreamvm_error::NativeOutcome::Yielding(_) => {
                panic!("expected NativeOutcome::Return off-slot, got Yielding")
            }
            dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
                unreachable!("port BIFs are not HO BIFs")
            }
        }
    }

    // ------------------------------------------------------------------
    // port_connected_message shape
    // ------------------------------------------------------------------

    #[test]
    fn port_connected_message_has_correct_shape() {
        // OTP: `erts/emulator/beam/io.c` `set_port_connected` bang-op path
        // line 2349: `deliver_result(prt, prt->common.id, from, am_connected)`.
        // `deliver_result` line 3333: `tuple = TUPLE2(hp, sender, res)`
        // -> {PortId, connected} delivered to the old owner.
        let table = PortTable::new(VmIdentityDomain::new());
        let port = table
            .identity_domain()
            .mint_port(1)
            .expect("valid local port");
        let msg = port_connected_message(&port);
        let ReprOwned::Tuple(elems) = msg.into_repr_owned() else {
            panic!("must be a 2-tuple");
        };
        assert_eq!(elems.len(), 2, "{{Port, connected}} must be a 2-tuple");
        assert!(
            matches!(elems[0].view(), ReprView::Port(_)),
            "first element must be a Port"
        );
        assert!(
            matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "connected"),
            "second element must be the atom 'connected'"
        );
    }

    // ------------------------------------------------------------------
    // dispatch_bang_op: connect path
    // ------------------------------------------------------------------

    fn make_pid_for_test(table: &PortTable, n: u32) -> DreamPid {
        table
            .identity_domain()
            .mint_pid(n, 0)
            .expect("valid test pid")
    }

    fn make_pid_term(_table: &PortTable, pid: &DreamPid) -> Term {
        Term::pid(pid.clone())
    }

    /// Build the bang-op connect message: `{OldOwner, {connect, NewOwner}}`.
    fn connect_msg(table: &PortTable, old_owner: &DreamPid, new_owner: &DreamPid) -> Term {
        let inner = Term::tuple(vec![atom_term("connect"), make_pid_term(table, new_owner)]);
        Term::tuple(vec![make_pid_term(table, old_owner), inner])
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dispatch_bang_op_connect_reparents_and_returns_connected() {
        // The key OTP parity test: when the current port owner sends
        // `Port ! {self(), {connect, NewOwner}}`, the port is reparented to
        // NewOwner AND the function returns BangOpResult::Connected with
        // old_owner set to the ORIGINAL owner.
        //
        // OTP: `erts/emulator/beam/io.c` `set_port_connected` bang-op path
        // lines 2340-2349:
        //   ERTS_PORT_SET_CONNECTED(prt, connect);  // reparent
        //   deliver_result(prt, prt->common.id, from, am_connected);  // ack
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);
        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };

        let old_owner = test_owner(&table); // pid(1) -- the initial owner from make_cat_port
        let new_owner = make_pid_for_test(&table, 42);

        let msg = connect_msg(&table, &old_owner, &new_owner);
        let result =
            dispatch_bang_op(&port_id, &old_owner, msg, &mut table, &handle).expect("local port");

        // Must be Connected with the OLD owner pid.
        match result {
            BangOpResult::Connected {
                port,
                old_owner: returned_old,
            } => {
                assert_eq!(
                    returned_old, old_owner,
                    "old_owner must be the ORIGINAL owner, not the new one"
                );
                assert_eq!(port, port_id, "port identity must match");
            }
            other => panic!("expected BangOpResult::Connected, got {other:?}"),
        }

        // The port must now be owned by new_owner.
        let port_entry = table
            .get(&port_id)
            .expect("local port")
            .expect("port must still exist after connect");
        assert_eq!(
            port_entry.owner_pid, new_owner,
            "port must be reparented to new_owner after bang-op connect"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dispatch_bang_op_connect_non_owner_returns_badsig() {
        // If the pid in the message does not match the port's current owner,
        // OTP returns badsig (io.c line 2340-2342: `if ... send_badsig(prt)`).
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);
        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };

        let not_owner = make_pid_for_test(&table, 99); // pid(99) != test_owner(&table) pid(1)
        let new_owner = make_pid_for_test(&table, 42);

        let msg = connect_msg(&table, &not_owner, &new_owner);
        let result =
            dispatch_bang_op(&port_id, &not_owner, msg, &mut table, &handle).expect("local port");

        assert!(
            matches!(result, BangOpResult::Badsig { .. }),
            "connect from non-owner must return Badsig; got {result:?}"
        );

        // Port must still be owned by the original owner (no reparenting on badsig).
        let port_entry = table
            .get(&port_id)
            .expect("local port")
            .expect("port must still exist");
        assert_eq!(
            port_entry.owner_pid,
            test_owner(&table),
            "port owner must not change on badsig"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dispatch_bang_op_connect_dead_port_returns_dropped() {
        // Sending a connect message to a dead (closed) port returns Dropped.
        // OTP: `set_port_connected` line 2336: `state & ERTS_PORT_SFLGS_INVALID_LOOKUP`.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);
        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };

        // Close the port first.
        let _ = table.close_port(&port_id, &handle);
        assert!(
            table.get(&port_id).expect("local port").is_none(),
            "port must be closed"
        );

        let owner = test_owner(&table);
        let new_owner = make_pid_for_test(&table, 42);
        let msg = connect_msg(&table, &owner, &new_owner);
        let result =
            dispatch_bang_op(&port_id, &owner, msg, &mut table, &handle).expect("local port");

        assert!(
            matches!(result, BangOpResult::Dropped),
            "connect to dead port must return Dropped; got {result:?}"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dispatch_bang_op_malformed_message_returns_badsig() {
        // A message that is not a 2-tuple with a pid as first element returns Badsig.
        // OTP: `erts_port_command` line 3987: if not 2-tuple -> bad_port_signal.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);
        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };

        let owner = test_owner(&table);
        // Malformed: not a tuple at all.
        let bad_msg = atom_term("not_a_tuple");
        let result =
            dispatch_bang_op(&port_id, &owner, bad_msg, &mut table, &handle).expect("local port");
        assert!(
            matches!(result, BangOpResult::Badsig { .. }),
            "malformed message must return Badsig"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dispatch_bang_op_rejects_nonlocal_same_number_port() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);
        let port = match port_term.view() {
            ReprView::Port(port) => port.clone(),
            _ => panic!("expected port"),
        };
        let owner = test_owner(&table);
        let other_domain = dreamvm_term::VmIdentityDomain::new();
        let wrong_domain = other_domain
            .mint_port(port.id())
            .expect("valid same-number port");
        let external = DreamPort::external(port.to_erly());

        for nonlocal in [wrong_domain, external] {
            let result = dispatch_bang_op(
                &nonlocal,
                &owner,
                atom_term("not_a_tuple"),
                &mut table,
                &handle,
            );
            assert!(matches!(result, Err(PortIdentityError::NonLocalPort)));
        }
        assert!(
            table
                .is_port_open(&port)
                .expect("original local port remains"),
            "rejected identity must not mutate the local port"
        );
    }

    // ------------------------------------------------------------------
    // open_port option-parsing differential (vs OTP 29.0.5)
    //
    // These options were verified accepted/rejected by probing real OTP
    // (`open_port({spawn, "/bin/cat"}, [Opt])`). They drive `parse_port_opts`
    // through the public `open_port` entry point so the test exercises the
    // same path Erlang code reaches.
    // ------------------------------------------------------------------

    /// `parse_port_opts` (via a `spawn_executable` open_port) with the given
    /// option list, returning the result so a test can assert ok-vs-badarg.
    fn open_cat_with_opts(opts: Vec<Term>) -> Result<Term, Exception> {
        let handle = local_handle();
        // A fresh table per call: these tests assert on the parse result, not
        // on table accumulation.
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/bin/cat".to_vec()),
        ]);
        open_port(
            port_name,
            build_list(opts),
            test_owner(&table),
            &mut table,
            &handle,
        )
    }

    #[test]
    fn open_port_accepts_in_out_direction_options() {
        // OTP 29.0.5: `in`, `out` are accepted (DO_READ / DO_WRITE bits).
        // Before this fix DREAM raised badarg on both.
        for opt in ["in", "out"] {
            assert!(
                open_cat_with_opts(vec![atom_term(opt), atom_term("binary")]).is_ok(),
                "open_port must accept the `{opt}` direction option (OTP accepts it)"
            );
        }
        // `in` + `out` together is the explicit bidirectional form.
        assert!(
            open_cat_with_opts(vec![atom_term("in"), atom_term("out")]).is_ok(),
            "open_port must accept [in, out] (explicit bidirectional)"
        );
    }

    #[test]
    fn open_port_accepts_overlapped_io() {
        // OTP 29.0.5: `overlapped_io` is accepted on every platform (a
        // Windows-only no-op off Windows, like `hide`). DREAM badarg'd before.
        assert!(
            open_cat_with_opts(vec![atom_term("overlapped_io")]).is_ok(),
            "open_port must accept `overlapped_io` (OTP accepts it everywhere)"
        );
    }

    #[test]
    fn open_port_accepts_parallelism_bool_rejects_other() {
        // OTP 29.0.5: `{parallelism, true|false}` accepted; any other value
        // bad_settings -> badarg.
        for v in ["true", "false"] {
            let opt = Term::tuple(vec![atom_term("parallelism"), atom_term(v)]);
            assert!(
                open_cat_with_opts(vec![opt]).is_ok(),
                "open_port must accept {{parallelism, {v}}}"
            );
        }
        let bad = Term::tuple(vec![atom_term("parallelism"), atom_term("perhaps")]);
        assert!(
            open_cat_with_opts(vec![bad]).is_err(),
            "open_port must reject {{parallelism, perhaps}} (OTP bad_settings)"
        );
    }

    #[test]
    fn open_port_busy_limits_shape_and_range_match_otp() {
        // OTP 29.0.5 probe matrix:
        //   {busy_limits_port, disabled}     -> ok
        //   {busy_limits_port, {1, 2}}       -> ok
        //   {busy_limits_port, {4096, 1024}} -> ok (Low > High clamped, not error)
        //   {busy_limits_port, {0, 4096}}    -> badarg (0 < LIM_MIN)
        //   {busy_limits_port, {1024}}       -> badarg (arity != 2)
        //   {busy_limits_port, foo}          -> badarg (not disabled/tuple)
        let mk = |key: &str, v: Term| Term::tuple(vec![atom_term(key), v]);
        let pair = |a: i64, b: i64| Term::tuple(vec![Term::from(a), Term::from(b)]);

        for key in ["busy_limits_port", "busy_limits_msgq"] {
            assert!(open_cat_with_opts(vec![mk(key, atom_term("disabled"))]).is_ok());
            assert!(open_cat_with_opts(vec![mk(key, pair(1, 2))]).is_ok());
            assert!(
                open_cat_with_opts(vec![mk(key, pair(4096, 1024))]).is_ok(),
                "Low > High is clamped by OTP, not an error"
            );
            assert!(
                open_cat_with_opts(vec![mk(key, pair(0, 4096))]).is_err(),
                "0 is below LIM_MIN -> badarg"
            );
            assert!(
                open_cat_with_opts(vec![mk(key, Term::tuple(vec![Term::from(1024)]))]).is_err(),
                "wrong-arity tuple -> badarg"
            );
            assert!(
                open_cat_with_opts(vec![mk(key, atom_term("foo"))]).is_err(),
                "non-disabled atom -> badarg"
            );
        }
    }

    #[test]
    fn parse_busy_limits_returns_clamped_band() {
        let pair = |a: i64, b: i64| Term::tuple(vec![Term::from(a), Term::from(b)]);

        // `disabled` -> the never-busy sentinel band.
        assert_eq!(
            parse_busy_limits(&atom_term("disabled")).unwrap(),
            BusyLimits::DISABLED
        );
        // In-order `{Low, High}` is kept verbatim.
        assert_eq!(
            parse_busy_limits(&pair(1024, 4096)).unwrap(),
            BusyLimits {
                low: 1024,
                high: 4096
            }
        );
        // `Low > High` is clamped to `low = high` (OTP `erl_bif_port.c:942`).
        assert_eq!(
            parse_busy_limits(&pair(4096, 1024)).unwrap(),
            BusyLimits {
                low: 1024,
                high: 1024
            }
        );
        // 0 is below LIM_MIN; wrong arity; non-tuple non-`disabled` atom.
        assert!(parse_busy_limits(&pair(0, 4096)).is_err());
        assert!(parse_busy_limits(&Term::tuple(vec![Term::from(1024)])).is_err());
        assert!(parse_busy_limits(&atom_term("foo")).is_err());
    }

    /// Both edges of the legal band, in the spellings a real caller uses.
    ///
    /// The band is `[1, ~0 - 1]` over a machine word, so its top three
    /// quarters do not fit a DREAM small integer (`2^60 - 1`) and arrive as
    /// bignums. Reading only the small arm refused every one of them; OTP
    /// reads either with `term_to_Uint` (`erts/emulator/beam/big.c:2312`) and
    /// then bounds the value, which is what these six edges pin.
    #[test]
    fn parse_busy_limits_spans_the_whole_machine_word() {
        let big = |n: u128| Term::bigint_or_int(num_bigint::BigInt::from(n));
        let pair = |a: Term, b: Term| Term::tuple(vec![a, b]);
        let lim_max = u128::from(u64::MAX) - 1;

        // LIM_MIN and LIM_MAX are both IN the band, and LIM_MAX only exists as
        // a bignum term.
        assert_eq!(
            parse_busy_limits(&pair(Term::from(1), Term::from(1))).unwrap(),
            BusyLimits { low: 1, high: 1 }
        );
        assert_eq!(
            parse_busy_limits(&pair(big(lim_max), big(lim_max))).unwrap(),
            BusyLimits {
                low: u64::MAX - 1,
                high: u64::MAX - 1
            }
        );
        // A watermark just past DREAM's small-integer ceiling is ordinary, not
        // exotic: this is the value class the small-only read used to refuse.
        let past_small = 1u128 << 60;
        assert_eq!(
            parse_busy_limits(&pair(big(past_small), big(past_small))).unwrap(),
            BusyLimits {
                low: 1 << 60,
                high: 1 << 60
            }
        );

        // One below LIM_MIN, and the `disabled` sentinel spelled as an integer
        // (one above LIM_MAX), are both out.
        assert!(parse_busy_limits(&pair(Term::from(0), Term::from(0))).is_err());
        let sentinel = u128::from(u64::MAX);
        assert!(parse_busy_limits(&pair(big(sentinel), big(sentinel))).is_err());
        // Wider than a machine word is OTP's `SYSTEM_LIMIT`, refused the same way.
        assert!(parse_busy_limits(&pair(big(1u128 << 64), big(1u128 << 64))).is_err());
        // A negative is refused by `term_to_Uint` itself, in either spelling.
        assert!(parse_busy_limits(&pair(Term::from(-1), Term::from(4096))).is_err());
        assert!(
            parse_busy_limits(&pair(
                Term::bigint_or_int(-num_bigint::BigInt::from(1u128 << 61)),
                Term::from(4096)
            ))
            .is_err()
        );
        // The clamp still applies at the top of the band.
        assert_eq!(
            parse_busy_limits(&pair(big(lim_max), Term::from(4096))).unwrap(),
            BusyLimits {
                low: 4096,
                high: 4096
            }
        );
    }

    #[test]
    fn busy_limits_port_option_stored_on_config() {
        // The parsed `{busy_limits_port, {Low, High}}` band is threaded into the
        // PortConfig (honoured, not discarded) -- and `busy_limits_msgq` is not
        // (it is a validated no-op targeting the separate task message queue).
        let cfg = parse_port_opts(
            "/bin/cat".to_string(),
            Vec::new(),
            "/bin/cat".to_string(),
            PortNameTag::Spawn,
            Term::cons(
                Term::tuple(vec![
                    atom_term("busy_limits_port"),
                    Term::tuple(vec![Term::from(100), Term::from(200)]),
                ]),
                Term::nil(),
            ),
        )
        .expect("valid busy_limits_port option");
        assert_eq!(
            cfg.busy_limits_port,
            BusyLimits {
                low: 100,
                high: 200
            }
        );

        // A config without the option keeps the OTP default band.
        let default_cfg = parse_port_opts(
            "/bin/cat".to_string(),
            Vec::new(),
            "/bin/cat".to_string(),
            PortNameTag::Spawn,
            Term::nil(),
        )
        .expect("empty options");
        assert_eq!(default_cfg.busy_limits_port, BusyLimits::default_band());
    }

    #[test]
    fn open_port_line_and_packet_together_is_badarg() {
        // OTP 29.0.5: `{line, _}` and `{packet, _}` are mutually exclusive
        // (`erl_bif_port.c` line 1019: `linebuf && packet_bytes` -> bad_settings).
        // Both orderings badarg. Before this fix DREAM silently let the last
        // option win.
        let line = Term::tuple(vec![atom_term("line"), Term::from(80)]);
        let packet = Term::tuple(vec![atom_term("packet"), Term::from(2)]);
        assert!(
            open_cat_with_opts(vec![line.clone(), packet.clone()]).is_err(),
            "[{{line,80}},{{packet,2}}] must be badarg (mutually exclusive)"
        );
        assert!(
            open_cat_with_opts(vec![packet, line]).is_err(),
            "[{{packet,2}},{{line,80}}] must be badarg (order independent)"
        );
        // The bare `line` atom also conflicts with `{packet, N}`.
        let bare_line = atom_term("line");
        let packet2 = Term::tuple(vec![atom_term("packet"), Term::from(4)]);
        assert!(
            open_cat_with_opts(vec![bare_line, packet2]).is_err(),
            "[line, {{packet,4}}] must be badarg"
        );
    }

    #[test]
    fn open_port_stderr_to_stdout_with_nouse_stdio_is_badarg() {
        // OTP 29.0.5: `stderr_to_stdout` requires stdio
        // (`erl_bif_port.c` line 1020: `redir_stderr && !use_stdio` ->
        // bad_settings). Combined with `nouse_stdio` -> badarg, both orders.
        assert!(
            open_cat_with_opts(vec![
                atom_term("stderr_to_stdout"),
                atom_term("nouse_stdio")
            ])
            .is_err(),
            "[stderr_to_stdout, nouse_stdio] must be badarg"
        );
        assert!(
            open_cat_with_opts(vec![
                atom_term("nouse_stdio"),
                atom_term("stderr_to_stdout")
            ])
            .is_err(),
            "[nouse_stdio, stderr_to_stdout] must be badarg (order independent)"
        );
        // stderr_to_stdout alone (default use_stdio) is fine.
        assert!(
            open_cat_with_opts(vec![atom_term("stderr_to_stdout")]).is_ok(),
            "stderr_to_stdout alone must be accepted"
        );
        // A later explicit use_stdio re-enables stdio, clearing the conflict.
        assert!(
            open_cat_with_opts(vec![
                atom_term("nouse_stdio"),
                atom_term("use_stdio"),
                atom_term("stderr_to_stdout"),
            ])
            .is_ok(),
            "use_stdio after nouse_stdio re-enables stdio"
        );
    }

    #[test]
    fn open_port_out_only_suppresses_stdout_data_delivery() {
        // OTP 29.0.5: an `out`-only port (DO_WRITE without DO_READ) does not
        // read the child's stdout, so the owner receives no `{Port,{data,_}}`.
        // We spawn `/bin/echo hi` with [out, binary]: in a read-capable port
        // this would deliver `{data, <<"hi\n">>}`; out-only must deliver none.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let args_list = Term::cons(Term::binary(b"hi".to_vec()), Term::nil());
        let args_opt = Term::tuple(vec![atom_term("args"), args_list]);
        let opts = build_list(vec![atom_term("out"), atom_term("binary"), args_opt]);
        let port_name = Term::tuple(vec![
            atom_term("spawn_executable"),
            Term::binary(b"/bin/echo".to_vec()),
        ]);
        let port_term = open_port(port_name, opts, test_owner(&table), &mut table, &handle)
            .expect("out-only open_port must succeed");
        let port_id = match port_term.view() {
            ReprView::Port(p) => p.clone(),
            _ => panic!("expected port"),
        };

        // Let the child run and exit.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let msgs = table
            .get_mut(&port_id)
            .expect("local port")
            .expect("out-only port still in table")
            .drain_messages();
        let has_data = msgs.iter().any(|m| {
            matches!(
                m,
                PortMessage::Data(_) | PortMessage::LineData { .. } | PortMessage::RamReply(_)
            )
        });
        assert!(
            !has_data,
            "out-only port must not deliver stdout as port data (got {msgs:?})"
        );
    }

    // ------------------------------------------------------------------
    // port_info links / memory (BEAM-compat observability)
    // ------------------------------------------------------------------

    // OTP 29.0.5 probe:
    //   P = open_port({spawn, "cat"}, []),
    //   erlang:port_info(P, links) -> {links, [<0.10.0>]}   -- opener pid
    //   erlang:port_info(P, memory) -> {memory, 48}          -- non-zero
    //
    // The owner pid is always linked to its port at open time
    // (`erts/emulator/beam/erl_bif_port.c` lines 92-100).  DREAM stubbed
    // `links` as `[]` and `memory` as `0`.  Both must now return real values.

    #[test]
    fn port_info_2_links_includes_owner_pid() {
        // OTP: `port_info(Port, links)` returns `{links, [OwnerPid]}` when the
        // only linked process is the opener.  The opener is linked atomically at
        // `open_port` time (`erl_bif_port.c:92-100`).
        //
        // OTP 29.0.5 probe:
        //   P = open_port({spawn, "cat"}, []),
        //   erlang:port_info(P, links) -> {links, [<0.10.0>]}
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = test_owner(&table);
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("links"), &table);
        assert!(result.is_ok(), "port_info links must not error");
        let t = result.unwrap();
        let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
            panic!("port_info links must return a {{links, List}} tuple");
        };
        assert_eq!(elems.len(), 2, "links tuple must be 2-element");
        match elems[0].view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "links"),
            other => panic!("links key must be atom, got {other:?}"),
        }
        // The value must be a non-empty list containing the owner pid.
        let mut found_owner = false;
        let mut cur = elems[1].clone();
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    if let ReprView::Pid(p) = cell_h.view()
                        && p == &owner
                    {
                        found_owner = true;
                    }
                    cur = cell_t;
                }
                other => panic!("links value must be a proper list, got {other:?}"),
            }
        }
        assert!(
            found_owner,
            "port_info links must include the owner pid (OTP: opener is linked at open_port \
             time -- erl_bif_port.c:92-100)"
        );
    }

    #[test]
    fn port_info_2_memory_is_nonzero() {
        // OTP: `port_info(Port, memory)` returns `{memory, Bytes}` where
        // `Bytes > 0`.  OTP 29.0.5 returns 48 for a fresh spawn port (the
        // initial link-struct overhead + port control block baseline).
        //
        // OTP source: `erl_bif_info.c` line 3825:
        //   `erts_port_data_size(prt) + sizeof(Port) + link_sizes + ...`.
        //
        // OTP 29.0.5 probe:
        //   P = open_port({spawn, "cat"}, []),
        //   erlang:port_info(P, memory) -> {memory, 48}
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("memory"), &table);
        assert!(result.is_ok(), "port_info memory must not error");
        let t = result.unwrap();
        let ReprOwned::Tuple(elems) = t.into_repr_owned() else {
            panic!("port_info memory must return a {{memory, Bytes}} tuple");
        };
        assert_eq!(elems.len(), 2, "memory tuple must be 2-element");
        match elems[0].view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "memory"),
            other => panic!("memory key must be atom, got {other:?}"),
        }
        match elems[1].view() {
            ReprView::Int(n) if n > 0 => {}
            ReprView::Int(0) => panic!(
                "port_info memory must be > 0 (OTP returns 48 for a fresh port; \
                 DREAM returned 0 -- stub not fixed)"
            ),
            other => panic!("memory value must be a positive integer, got {other:?}"),
        }
    }

    #[test]
    fn port_info_1_links_includes_owner_pid() {
        // port_info/1 must include the `links` key with the owner pid,
        // matching the port_info/2 contract.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = test_owner(&table);
        let port_term = make_cat_port(&mut table, &handle);

        let list = port_info_1(port_term, &table).expect("port_info/1 must succeed");
        let mut links_value: Option<Term> = None;
        let mut cur = list;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    if let ReprOwned::Tuple(elems) = cell_h.into_repr_owned()
                        && elems.len() == 2
                        && let ReprView::Atom(a) = elems[0].view()
                        && a.atom().as_str() == "links"
                    {
                        links_value = Some(elems[1].clone());
                    }
                    cur = cell_t;
                }
                _ => break,
            }
        }
        let links = links_value.expect("port_info/1 must contain a links key");
        let mut found_owner = false;
        let mut cur2 = links;
        loop {
            match cur2.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    if let ReprView::Pid(p) = cell_h.view()
                        && p == &owner
                    {
                        found_owner = true;
                    }
                    cur2 = cell_t;
                }
                _ => break,
            }
        }
        assert!(found_owner, "port_info/1 links must include the owner pid");
    }
}
