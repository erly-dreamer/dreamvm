//! BIF body implementations for `erlang:open_port/2`, `port_command/2`,
//! `port_close/1`, and `port_info/1-2`.
//!
//! All functions take DREAM `Term` arguments and return `Result<Term, Exception>`.
//! They are standalone (no `#[bif]` macro at v0.3: the port BIFs need a mutable
//! reference to `PortTable` and a `tokio::runtime::Handle`, which are not part
//! of the current `#[bif]` macro signature.  See the deferral note in the scope
//! doc).
//!
//! ## OTP citations (per BIF)
//!
//! - `open_port/2`: `erts/preloaded/src/erlang.erl` line 7960;
//!   `erts/emulator/beam/io.c` `open_driver`.
//! - `port_command/2`: `erts/preloaded/src/erlang.erl` line 11944;
//!   `erts/emulator/beam/erl_port.c` `erts_port_command`.
//! - `port_close/1`: `erts/preloaded/src/erlang.erl` line 12105;
//!   `erts/emulator/beam/erl_port.c` `close_port`.
//! - `port_info/1-2`: `erts/preloaded/src/erlang.erl` line 12248;
//!   `erts/emulator/beam/erl_bif_port.c` `erts_internal_port_info_1/2`;
//!   `erts/emulator/beam/erl_bif_info.c` `erts_bld_port_info` line 3661.

use std::sync::OnceLock;

use dreamvm_error::{BifReturn, Exception};
use dreamvm_term::{Port, Repr, Term};
use erly_symbols::Port as ErlPort;
use erly_symbols::{Atom, Pid as ErlPid};

use crate::port::{PacketMode, PortConfig};
use crate::table::PortTable;

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

fn atom(name: &str) -> Atom {
    // OnceLock cache per atom-literal call site -- avoids repeated allocations.
    Atom::from_utf8(name.as_bytes()).unwrap_or_else(|_| panic!("atom({name:?}) is not valid UTF-8"))
}

fn atom_term(name: &str) -> Term {
    Term::atom(atom(name))
}

fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

// ---------------------------------------------------------------------------
// Message-shape builders
// ---------------------------------------------------------------------------

/// Build `{Port, {data, Bin}}` -- the standard port data message.
///
/// OTP: `erts/emulator/beam/io.c` `deliver_read_message`:
/// `TUPLE2(hp, port_term, TUPLE2(hp2, am_data, bin_term))`.
pub fn port_data_message(port_id: &ErlPort, data: Vec<u8>) -> Term {
    let port_term = Term::from(Port::new(port_id.clone()));
    let data_atom = atom_term("data");
    let bin_term = Term(Repr::Binary(data));
    let inner = Term(Repr::Tuple(vec![data_atom, bin_term]));
    Term(Repr::Tuple(vec![port_term, inner]))
}

/// Build `{Port, eof}`.
///
/// OTP: `erts/emulator/beam/io.c` `deliver_read_message` EOF path.
pub fn port_eof_message(port_id: &ErlPort) -> Term {
    let port_term = Term::from(Port::new(port_id.clone()));
    let eof = atom_term("eof");
    Term(Repr::Tuple(vec![port_term, eof]))
}

/// Build `{Port, closed}`.
///
/// OTP: `erts/emulator/beam/erl_port.c` close-port delivery path.
pub fn port_closed_message(port_id: &ErlPort) -> Term {
    let port_term = Term::from(Port::new(port_id.clone()));
    let closed = atom_term("closed");
    Term(Repr::Tuple(vec![port_term, closed]))
}

/// Build `{Port, {exit_status, N}}`.
///
/// OTP: `erts/emulator/beam/io.c` `deliver_exit_status`.
pub fn port_exit_status_message(port_id: &ErlPort, status: i32) -> Term {
    let port_term = Term::from(Port::new(port_id.clone()));
    let exit_status_atom = atom_term("exit_status");
    let status_term = Term::from(status as i64);
    let inner = Term(Repr::Tuple(vec![exit_status_atom, status_term]));
    Term(Repr::Tuple(vec![port_term, inner]))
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
/// Returns `Term(Repr::Port(...))` on success.
///
/// Raises `error:badarg` on invalid arguments or if the OS process cannot be
/// spawned.
///
/// OTP: `erlang:open_port(PortName, PortSettings)` --
/// `erts/preloaded/src/erlang.erl` line 7960.
pub fn open_port(
    port_name: Term,
    opts: Term,
    owner_pid: erly_symbols::Pid,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<Term, Exception> {
    let (program, spawn_args, name_tag) = parse_port_name(port_name)?;
    let config = parse_port_opts(program, spawn_args, name_tag, opts)?;
    let port_id = table
        .open_port(&config, owner_pid, handle)
        .map_err(|_| badarg())?;
    Ok(Term::from(Port::new(port_id)))
}

/// Whether the port name specifies shell-invocation (`spawn`) or direct exec
/// (`spawn_executable`).
///
/// This is returned by `parse_port_name` so that `parse_port_opts` can
/// enforce OTP's rule that `{args, [...]}` is only valid for
/// `spawn_executable` (passing explicit args to a `spawn` port has no OTP
/// equivalent; OTP ignores them or raises `badarg` depending on the version).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PortNameTag {
    /// `{spawn, Cmd}` -- run `Cmd` via `/bin/sh -c Cmd`.
    Spawn,
    /// `{spawn_executable, Path}` -- exec `Path` directly with explicit args.
    SpawnExecutable,
}

/// Parse the `PortName` argument.
///
/// Accepts `{spawn, Cmd}` and `{spawn_executable, Path}`.
///
/// For `{spawn, Cmd}` (OTP: `erts/preloaded/src/erlang.erl` line 7960,
/// `spawn` case): the command string is passed to `/bin/sh -c Cmd` so that
/// shell metacharacters (`|`, `;`, `&&`, `$VAR`, etc.) work identically to
/// how they do in C BEAM. The returned `(program, args)` is
/// `("/bin/sh", ["-c", cmd])`.
///
/// For `{spawn_executable, Path}`: the path is used as-is and the argument
/// list comes from the `{args, [...]}` option.
///
/// Returns `(program_string, args_from_spawn_name, tag)`.
fn parse_port_name(t: Term) -> Result<(String, Vec<String>, PortNameTag), Exception> {
    let Repr::Tuple(elems) = t.into_repr() else {
        return Err(badarg());
    };
    if elems.len() != 2 {
        return Err(badarg());
    }

    let tag = match &elems[0].0 {
        Repr::Atom(idx) => idx.clone(),
        _ => return Err(badarg()),
    };
    let tag_str = tag.atom().as_str();

    match tag_str {
        "spawn" => {
            // OTP: `{spawn, Command}` runs Command through the shell.
            // Equivalent to C BEAM's `erts/emulator/beam/io.c` `open_driver`
            // `spawn` path which invokes `sh -c Command` on POSIX systems.
            let cmd = term_to_string(&elems[1])?;
            Ok((
                "/bin/sh".to_string(),
                vec!["-c".to_string(), cmd],
                PortNameTag::Spawn,
            ))
        }
        "spawn_executable" => {
            let program = term_to_string(&elems[1])?;
            Ok((program, vec![], PortNameTag::SpawnExecutable))
        }
        _ => Err(badarg()),
    }
}

/// Parse the `PortSettings` option list.
///
/// Recognises `{args, [String]}`, `{cd, Dir}`, `binary`, `eof`,
/// `exit_status`, and `{packet, N}`.  Raises `badarg` on any unrecognised
/// option, matching OTP semantics (`erts/preloaded/src/erlang.erl` line 7960).
///
/// `{args, [...]}` is only valid for `spawn_executable`; for `spawn` it
/// raises `badarg` (OTP raises `badarg` in this case too -- the shell gets
/// the full command string and explicit `{args, [...]}` has no defined
/// semantics there).
fn parse_port_opts(
    program: String,
    mut args: Vec<String>,
    name_tag: PortNameTag,
    opts: Term,
) -> Result<PortConfig, Exception> {
    let mut cd: Option<String> = None;
    let mut binary_mode = false;
    let mut eof = false;
    let mut exit_status = false;
    let mut packet: Option<PacketMode> = None;
    let mut env: Vec<(String, Option<String>)> = Vec::new();
    let mut stderr_to_stdout = false;

    // Walk the proper list.
    let mut cur = opts;
    loop {
        match cur.into_repr() {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                parse_one_opt(
                    &head,
                    name_tag,
                    &mut args,
                    &mut cd,
                    &mut binary_mode,
                    &mut eof,
                    &mut exit_status,
                    &mut packet,
                    &mut env,
                    &mut stderr_to_stdout,
                )?;
                cur = tail;
            }
            _ => return Err(badarg()), // improper list
        }
    }

    Ok(PortConfig {
        program,
        args,
        cd,
        binary_mode,
        eof,
        exit_status,
        packet: packet.unwrap_or_default(),
        env,
        stderr_to_stdout,
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_one_opt(
    opt: &Term,
    name_tag: PortNameTag,
    args: &mut Vec<String>,
    cd: &mut Option<String>,
    binary_mode: &mut bool,
    eof: &mut bool,
    exit_status: &mut bool,
    packet: &mut Option<PacketMode>,
    env: &mut Vec<(String, Option<String>)>,
    stderr_to_stdout: &mut bool,
) -> Result<(), Exception> {
    match &opt.0 {
        // Recognised atom options.
        Repr::Atom(idx) => match idx.atom().as_str() {
            "binary" => *binary_mode = true,
            "eof" => *eof = true,
            "exit_status" => *exit_status = true,
            // `hide` is a Windows-only option that suppresses the console window.
            // On Linux it is a documented no-op.
            //
            // OTP: `erts/preloaded/src/erlang.erl` line 7960 `hide` option:
            // "On MS Windows, this option will hide the window of the next
            //  created process. On other platforms, the option is ignored."
            "hide" => {}
            // `stderr_to_stdout`: merge child stderr into the same pipe as
            // stdout. peer.erl passes this when spawning child nodes.
            //
            // OTP: `erts/preloaded/src/erlang.erl` line 7960
            // `stderr_to_stdout` option.
            "stderr_to_stdout" => *stderr_to_stdout = true,
            // `use_stdio` / `nouse_stdio`: whether the child uses fd 0/1
            // (use_stdio, the default for spawned ports) or fd 3/4
            // (nouse_stdio).  DREAM always spawns via stdio pipes on Unix,
            // so both are accepted and ignored.
            //
            // OTP: `erts/emulator/beam/erl_bif_port.c` lines 981-988;
            // `erts/preloaded/src/erlang.erl` lines 7974-7975.
            "use_stdio" | "nouse_stdio" => {}
            // OTP raises badarg on unknown options
            // (`erts/preloaded/src/erlang.erl` line 7960).
            _ => return Err(badarg()),
        },
        // Recognised tuple options.
        Repr::Tuple(elems) if elems.len() == 2 => {
            let key_str = match &elems[0].0 {
                Repr::Atom(k) => k.atom().as_str().to_string(),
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
                "cd" => {
                    *cd = Some(term_to_string(&elems[1])?);
                }
                "packet" => {
                    *packet = Some(parse_packet_mode(&elems[1])?);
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
                    *env = parse_env_list(&elems[1])?;
                }
                "line" => {
                    // `{line, MaxLineLen}` -- enable line-mode delivery; each port
                    // message delivers one complete newline-terminated line (up to
                    // MaxLineLen bytes).  This is the form rebar_utils:sh/2 uses:
                    // `open_port({spawn, Cmd}, [{line, 16384}, ...])`.
                    //
                    // OTP: `erts/emulator/beam/erl_bif_port.c` line 862:
                    //   `} else if (option == am_line) { linebuf = signed_val(*tp); }`
                    // MaxLineLen must be a positive integer; we accept and use Line
                    // mode but do not cap at the caller's limit (DREAM's line reader
                    // already handles arbitrary lengths).
                    match &elems[1].0 {
                        Repr::Int(n) if *n > 0 => {}
                        _ => return Err(badarg()),
                    }
                    *packet = Some(PacketMode::Line);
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
/// OTP: `erts/preloaded/src/erlang.erl` line 7960 `env` option;
/// `erts/emulator/sys/unix/sys_drivers.c` `open_driver` env-handling path.
fn parse_env_list(t: &Term) -> Result<Vec<(String, Option<String>)>, Exception> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                // Each element must be a 2-tuple `{Key, Val | false}`.
                let Repr::Tuple(pair) = head.into_repr() else {
                    return Err(badarg());
                };
                if pair.len() != 2 {
                    return Err(badarg());
                }
                let key = term_to_string(&pair[0])?;
                // Val is either a string (charlist/binary) or the atom `false`.
                let val = match &pair[1].0 {
                    Repr::Atom(a) if a.atom().as_str() == "false" => None,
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

/// Parse the `{packet, N}` option value.
///
/// OTP accepts `0` (raw/disabled), `1`, `2`, `4` (length-prefix sizes in
/// bytes), and `line` (deliver data line by line up to `line_length`).
/// `raw` and `0` are synonyms.
///
/// OTP: `erts/preloaded/src/erlang.erl` port option `{packet, PacketType}`.
fn parse_packet_mode(t: &Term) -> Result<PacketMode, Exception> {
    match &t.0 {
        Repr::Int(n) => match n {
            0 => Ok(PacketMode::Raw),
            1 => Ok(PacketMode::N1),
            2 => Ok(PacketMode::N2),
            4 => Ok(PacketMode::N4),
            _ => Err(badarg()),
        },
        Repr::Atom(a) => match a.atom().as_str() {
            "raw" => Ok(PacketMode::Raw),
            "line" => Ok(PacketMode::Line),
            _ => Err(badarg()),
        },
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// port_command/2
// ---------------------------------------------------------------------------

/// Write `data` to a port's stdin.
///
/// `port_term` must be a `Repr::Port(...)` term.
/// `data` must be a binary or a proper iolist of binaries/bytes.
///
/// Returns `Ok(BifReturn::Trap(future))` on the scheduler hot path (parks the
/// caller until the write completes). Returns `Ok(BifReturn::Term(true_atom))`
/// off-slot (unit tests, synchronous `block_on`). Raises `error:badarg` if the
/// port is unknown, closed, or if the write fails.
///
/// OTP: `erlang:port_command(Port, Data)` --
/// `erts/preloaded/src/erlang.erl` line 11944;
/// `erts/emulator/beam/erl_port.c` `erts_port_command`.
pub fn port_command(
    port_term: Term,
    data: Term,
    table: &mut PortTable,
) -> Result<BifReturn, Exception> {
    let port_id = extract_port_id(&port_term)?;
    let bytes = flatten_iodata(data)?;
    // `PortTable::write` uses `trap_io` (chunk 5): on the scheduler hot path
    // this returns `BifReturn::Trap(future)` which parks the caller until the
    // write completes. Off-slot (tests) it falls back to `block_on` and
    // returns `BifReturn::Term(result)`. The inner term is the `true` atom on
    // success, or `error` atom on write failure.
    let bif_return = table.write(port_id, &bytes)?;
    // For the off-slot (BifReturn::Term) path: map `error` atom to badarg.
    // For the on-slot (BifReturn::Trap) path: the future resolves to the `true`
    // atom directly; the scheduler writes it into X[0] on resume.
    match &bif_return {
        BifReturn::Term(t) => match &t.0 {
            dreamvm_term::Repr::Atom(a) if a.atom().as_str() == "error" => Err(badarg()),
            _ => Ok(bif_return),
        },
        BifReturn::Trap(_) => Ok(bif_return),
        BifReturn::ApplyFunCall { .. } => {
            // port write BIFs are not HO BIFs; ApplyFunCall is architecturally
            // impossible here. Treat as a passthrough the same as Trap.
            unreachable!("port write BIF returned ApplyFunCall -- port BIFs are not HO BIFs")
        }
    }
}

// ---------------------------------------------------------------------------
// port_close/1
// ---------------------------------------------------------------------------

/// Close a port.
///
/// Returns `true`.  Raises `error:badarg` if the port is unknown.
///
/// The `{Port, closed}` message is delivered to the owner mailbox by the
/// caller after this function returns, using the returned `(ErlPort, ErlPid)`
/// from `PortTable::close_port`.
///
/// OTP: `erlang:port_close(Port)` -- `erts/preloaded/src/erlang.erl` line 12105.
pub fn port_close(
    port_term: Term,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<(Term, Option<(ErlPort, ErlPid)>), Exception> {
    let port_id = extract_port_id(&port_term)?;
    let closed = table.close_port(port_id, handle);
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
// port_info/1-2
// ---------------------------------------------------------------------------

/// Return a list of `{Item, Value}` pairs for all info items.
///
/// The returned proplist follows `ERTS_PORT_INFO_1_ITEMS` from
/// `erts/emulator/beam/erl_port.h` line 100:
/// `registered_name`, `name`, `links`, `id`, `connected`, `input`, `output`,
/// `os_pid`.  If the port has no registered name (the common case), OTP omits
/// the `registered_name` pair -- this matches the behaviour in `io.c`
/// `make_port_info_term` lines 4803-4806 where `value[0] == am_undefined`
/// causes `start++` / `len--`.
///
/// Returns the atom `undefined` if the port is not found (dead port).
///
/// OTP: `erts/preloaded/src/erlang.erl` line 12261;
/// `erts/emulator/beam/io.c` `make_port_info_term` line 4788;
/// `erts/emulator/beam/erl_port.h` `ERTS_PORT_INFO_1_ITEMS` line 100.
pub fn port_info_1(port_term: Term, table: &PortTable) -> Result<Term, Exception> {
    let port_id = extract_port_id(&port_term)?;
    let Some(port) = table.get(port_id) else {
        return Ok(atom_term("undefined"));
    };

    // OTP ERTS_PORT_INFO_1_ITEMS order: registered_name (first, omitted if
    // unregistered), name, links, id, connected, input, output, os_pid.
    // DREAM does not yet track registered_name per port, so we skip it (matches
    // OTP's "start++" path for unregistered ports).
    let mut pairs = vec![
        // `name` is a charlist in OTP (`buf_to_intlist`), not a binary.
        info_pair("name", string_to_charlist(&port.name)),
        info_pair("links", Term(Repr::Nil)),
        info_pair("id", Term::from(port.id.id() as i64)),
        info_pair(
            "connected",
            Term(Repr::Pid(dreamvm_term::Pid::new(port.owner_pid.clone()))),
        ),
        // input/output: bytes transferred.  DREAM does not yet instrument
        // per-port byte counters; stub as 0 (matching OTP's prt->bytes_in /
        // prt->bytes_out -- `erl_bif_info.c` lines 3787-3799).
        info_pair("input", Term::from(0i64)),
        info_pair("output", Term::from(0i64)),
        match port.os_pid {
            Some(pid) => info_pair("os_pid", Term::from(pid as i64)),
            None => info_pair("os_pid", atom_term("undefined")),
        },
    ];
    // Build a proper Erlang list [{K,V}] from the tail.
    let mut list = Term(Repr::Nil);
    for pair in pairs.drain(..).rev() {
        list = Term(Repr::Cons(Box::new((pair, list))));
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
/// | `input`          | bytes received   | stub 0 |
/// | `links`          | link table       | stub [] |
/// | `locking`        | driver flags     | stub `port_level` |
/// | `memory`         | port alloc size  | stub 0 |
/// | `monitored_by`   | monitor list     | stub [] |
/// | `monitors`       | monitor tree     | stub [] |
/// | `name`           | `port.name`      | real  |
/// | `os_pid`         | `port.os_pid`    | real  |
/// | `output`         | bytes sent       | stub 0 |
/// | `parallelism`    | sched flags      | stub `false` |
/// | `queue_size`     | output queue     | stub 0 |
/// | `registered_name`| name registry    | stub [] |
///
/// Stubs are documented with the OTP line that drives the real value.
/// Returns `undefined` for an unknown key (OTP: `THE_NON_VALUE` path at
/// `erl_bif_info.c` line 3895).
/// Returns `undefined` if the port is not open (dead port).
///
/// OTP: `erts/preloaded/src/erlang.erl` line 12315;
/// `erts/emulator/beam/erl_bif_port.c` `erts_internal_port_info_2`.
pub fn port_info_2(port_term: Term, item: Term, table: &PortTable) -> Result<Term, Exception> {
    let port_id = extract_port_id(&port_term)?;
    let item_str = match &item.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(badarg()),
    };

    let Some(port) = table.get(port_id) else {
        // Dead port: OTP returns `undefined` (not `badarg`).
        // OTP: `erts_internal_port_info_2` -- `erl_bif_port.c` line 543;
        // `port_sig_info` returning `am_undefined` when port state is invalid.
        return Ok(atom_term("undefined"));
    };

    let value = match item_str.as_str() {
        // --- real-impl keys ---

        // `connected` -- owner pid.
        // OTP: `erl_bif_info.c` line 3779: `ERTS_PORT_GET_CONNECTED(prt)`.
        "connected" => Term(Repr::Pid(dreamvm_term::Pid::new(port.owner_pid.clone()))),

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
        // DREAM has no per-port name registry yet; always returns `[]`.
        "registered_name" => Term(Repr::Nil),

        // --- stub keys (not yet tracked by DREAM) ---

        // `links` -- list of linked pids.
        // OTP: `erl_bif_info.c` line 3676: traverses `ERTS_P_LINKS(prt)`.
        // DREAM does not track port link sets yet; stub as `[]`.
        "links" => Term(Repr::Nil),

        // `monitors` -- list of `{process, Pid}` for processes monitoring this port.
        // OTP: `erl_bif_info.c` line 3704: traverses `ERTS_P_MONITORS(prt)`.
        // DREAM does not track port monitor sets yet; stub as `[]`.
        "monitors" => Term(Repr::Nil),

        // `monitored_by` -- list of pids monitoring this port.
        // OTP: `erl_bif_info.c` line 3736: traverses `ERTS_P_LT_MONITORS(prt)`.
        // DREAM does not track port monitor sets yet; stub as `[]`.
        "monitored_by" => Term(Repr::Nil),

        // `input` -- bytes received from the port driver.
        // OTP: `erl_bif_info.c` line 3787: `prt->bytes_in`.
        // DREAM does not instrument per-port byte counters yet; stub as 0.
        "input" => Term::from(0i64),

        // `output` -- bytes sent to the port driver.
        // OTP: `erl_bif_info.c` line 3794: `prt->bytes_out`.
        // DREAM does not instrument per-port byte counters yet; stub as 0.
        "output" => Term::from(0i64),

        // `memory` -- bytes consumed by the port (links + monitors + queue + linebuf).
        // OTP: `erl_bif_info.c` line 3825: `erts_port_data_size(prt) + ...`.
        // DREAM does not track port memory accounting yet; stub as 0.
        "memory" => Term::from(0i64),

        // `queue_size` -- output queue size in bytes.
        // OTP: `erl_bif_info.c` line 3855: `erts_port_ioq_size(prt)`.
        // DREAM does not track port output queue yet; stub as 0.
        "queue_size" => Term::from(0i64),

        // `parallelism` -- whether parallelism scheduling hint is set.
        // OTP: `erl_bif_info.c` line 3884: `ERTS_PTS_FLG_PARALLELISM` flag.
        // DREAM has no per-port parallelism flag; stub as `false`.
        "parallelism" => atom_term("false"),

        // `locking` -- `port_level` or `driver_level` based on driver flags.
        // OTP: `erl_bif_info.c` line 3863: `ERTS_PORT_SFLG_PORT_SPECIFIC_LOCK`.
        // DREAM uses a single-scheduler model with no driver lock distinction;
        // always returns `port_level` (the default for non-driver-level ports).
        "locking" => atom_term("port_level"),

        // Unknown key: OTP returns THE_NON_VALUE which becomes `undefined`.
        // OTP: `erl_bif_info.c` line 3895.
        _ => return Ok(atom_term("undefined")),
    };

    Ok(info_pair(&item_str, value))
}

// ---------------------------------------------------------------------------
// port_connect/2
// ---------------------------------------------------------------------------

/// Metadata returned by [`port_connect`] describing the ownership transfer.
///
/// `(port_id, old_owner, new_owner)` -- the caller (BIF dispatch layer) uses
/// this to deliver `{Port, connected}` to the old owner.
pub type PortConnectInfo = (ErlPort, ErlPid, ErlPid);

/// Transfer port ownership to a new process.
///
/// Returns `(true_atom, Some(PortConnectInfo))` on success.
/// Raises `error:badarg` if the port is unknown or if
/// `new_owner_term` is not a valid Pid term.
///
/// OTP: `erlang:port_connect(Port, Pid)` --
/// `erts/preloaded/src/erlang.erl` line 12069;
/// `erts/emulator/beam/erl_port.c` `erts_port_connect`.
///
/// Note: OTP sends `{Port, connected}` to the *old* owner as acknowledgement.
/// DREAM defers that delivery to the BIF dispatch layer (which has the
/// scheduler context needed to deliver a mailbox message); this function
/// updates the owner in the table.
pub fn port_connect(
    port_term: Term,
    new_owner_term: Term,
    table: &mut PortTable,
) -> Result<(Term, Option<PortConnectInfo>), Exception> {
    let port_id = extract_port_id(&port_term)?;
    let new_owner = extract_pid(&new_owner_term)?;

    let Some(port) = table.get(port_id) else {
        return Err(badarg());
    };
    let old_owner = port.owner_pid.clone();
    let erl_port = port.id.clone();

    if !table.connect_port(port_id, new_owner.clone()) {
        return Err(badarg());
    }

    static TRUE_ATOM: OnceLock<Atom> = OnceLock::new();
    let true_atom = TRUE_ATOM
        .get_or_init(|| Atom::from_utf8(b"true").expect("true atom"))
        .clone();
    Ok((
        Term::atom(true_atom),
        Some((erl_port, old_owner, new_owner)),
    ))
}

/// Extract the `erly_symbols::Pid` from a `Repr::Pid` term.
fn extract_pid(t: &Term) -> Result<ErlPid, Exception> {
    match &t.0 {
        Repr::Pid(p) => Ok(p.inner().clone()),
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract the numeric port ID from a `Repr::Port` term.
fn extract_port_id(t: &Term) -> Result<u64, Exception> {
    match &t.0 {
        Repr::Port(p) => Ok(p.inner().id()),
        _ => Err(badarg()),
    }
}

/// Convert a `Term` to a `String` (accepts `Repr::Binary` or `Repr::Atom`).
fn term_to_string(t: &Term) -> Result<String, Exception> {
    match &t.0 {
        Repr::Binary(b) => String::from_utf8(b.clone()).map_err(|_| badarg()),
        Repr::Atom(a) => Ok(a.atom().as_str().to_string()),
        // Charlist: a proper list of unicode codepoints (integers).
        // OTP's open_port accepts charlists for the path in
        // {spawn_executable, Path} and {spawn, Cmd} -- same as file:open.
        // Collect the codepoints and build a UTF-8 string.
        Repr::Nil => Ok(String::new()),
        Repr::Cons(_) => {
            let mut chars = Vec::new();
            let mut cur = t.clone();
            loop {
                match cur.into_repr() {
                    Repr::Nil => break,
                    Repr::Cons(cell) => {
                        let (head, tail) = *cell;
                        match head.into_repr() {
                            Repr::Int(n) if (0..=0x10FFFF).contains(&n) => {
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

/// Flatten an iodata term (binary | list of binaries/bytes) to `Vec<u8>`.
fn flatten_iodata(t: Term) -> Result<Vec<u8>, Exception> {
    let mut out = Vec::new();
    flatten_iodata_inner(t, &mut out)?;
    Ok(out)
}

fn flatten_iodata_inner(t: Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match t.into_repr() {
        Repr::Binary(b) => out.extend_from_slice(&b),
        Repr::Nil => {}
        Repr::Cons(cell) => {
            let (head, tail) = *cell;
            flatten_iodata_inner(head, out)?;
            flatten_iodata_inner(tail, out)?;
        }
        Repr::Int(n) if (0..=255).contains(&n) => out.push(n as u8),
        _ => return Err(badarg()),
    }
    Ok(())
}

/// Walk a proper list of `Term`, converting each element to a `String`.
fn list_to_strings(t: &Term) -> Result<Vec<String>, Exception> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                out.push(term_to_string(&head)?);
                cur = tail;
            }
            _ => return Err(badarg()),
        }
    }
    Ok(out)
}

/// Build a `{Key, Value}` 2-tuple.
fn info_pair(key: &str, value: Term) -> Term {
    Term(Repr::Tuple(vec![atom_term(key), value]))
}

/// Build an Erlang charlist (proper list of unicode codepoint integers) from a
/// string.
///
/// OTP's `port_info` `name` field is a charlist, not a binary:
/// `erts/emulator/beam/erl_bif_info.c` `make_port_info_term` (the `am_name`
/// branch) uses `buf_to_intlist(hpp, prt->name, count, NIL)`. OTP code that
/// does `is_list(Name)` or pattern-matches `{name, [_|_]}` on the return value
/// relies on this; returning a binary is a silent BEAM divergence.
fn string_to_charlist(s: &str) -> Term {
    s.chars().rev().fold(Term(Repr::Nil), |acc, c| {
        Term(Repr::Cons(Box::new((Term::from(c as i64), acc))))
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::PortMessage;
    use crate::table::PortTable;

    fn local_handle() -> tokio::runtime::Handle {
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("rt"));
        rt.handle().clone()
    }

    fn test_owner() -> ErlPid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
        ErlPid::new(node, 1, 0, 0)
    }

    fn make_cat_port(table: &mut PortTable, handle: &tokio::runtime::Handle) -> Term {
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn_executable"),
            Term(Repr::Binary(b"/bin/cat".to_vec())),
        ]));
        open_port(port_name, Term(Repr::Nil), test_owner(), table, handle).expect("open_port")
    }

    /// Build a proper Erlang list from a `Vec<Term>`.
    fn build_list(items: Vec<Term>) -> Term {
        items.into_iter().rev().fold(Term(Repr::Nil), |acc, item| {
            Term(Repr::Cons(Box::new((item, acc))))
        })
    }

    /// Decode an Erlang charlist (proper list of codepoint integers) back to a
    /// `String`. Panics if the term is not a charlist -- used to assert that
    /// `port_info` returns `name` as a charlist, matching OTP.
    fn charlist_to_string(t: &Term) -> String {
        let mut out = String::new();
        let mut cur = t.clone();
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    match &head.0 {
                        Repr::Int(n) if (0..=0x10FFFF).contains(n) => {
                            out.push(char::from_u32(*n as u32).expect("valid codepoint"));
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
        let args_list = Term(Repr::Cons(Box::new((
            Term(Repr::Binary(b"hello".to_vec())),
            Term(Repr::Nil),
        ))));
        let args_opt = Term(Repr::Tuple(vec![atom_term("args"), args_list]));
        let opts = Term(Repr::Cons(Box::new((args_opt, Term(Repr::Nil)))));
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn_executable"),
            Term(Repr::Binary(b"/bin/echo".to_vec())),
        ]));
        open_port(port_name, opts, test_owner(), table, handle).expect("open_port echo")
    }

    // ------------------------------------------------------------------
    // open_port
    // ------------------------------------------------------------------

    #[test]
    fn open_port_spawn_executable_returns_port_term() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let result = make_cat_port(&mut table, &handle);
        assert!(
            matches!(result.0, Repr::Port(_)),
            "open_port must return a Port term"
        );
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn open_port_bad_port_name_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new();
        // {bad_type, "/bin/cat"} is not a valid port name.
        let port_name = Term(Repr::Tuple(vec![
            atom_term("bad_type"),
            Term(Repr::Binary(b"/bin/cat".to_vec())),
        ]));
        let result = open_port(
            port_name,
            Term(Repr::Nil),
            test_owner(),
            &mut table,
            &handle,
        );
        assert!(result.is_err(), "invalid port name must raise badarg");
    }

    #[test]
    fn open_port_nonexistent_executable_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn_executable"),
            Term(Repr::Binary(b"/nonexistent/program".to_vec())),
        ]));
        let result = open_port(
            port_name,
            Term(Repr::Nil),
            test_owner(),
            &mut table,
            &handle,
        );
        assert!(result.is_err(), "nonexistent program must raise badarg");
    }

    #[test]
    fn open_port_spawn_shell_cmd_runs_via_sh() {
        // {spawn, "echo hello"} must invoke /bin/sh and produce "hello\n".
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn"),
            Term(Repr::Binary(b"echo hello".to_vec())),
        ]));
        let port_term = open_port(
            port_name,
            Term(Repr::Nil),
            test_owner(),
            &mut table,
            &handle,
        )
        .expect("open_port spawn must succeed");
        assert!(matches!(port_term.0, Repr::Port(_)));

        // Give the shell time to run and echo output.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let port_id = match &port_term.0 {
            Repr::Port(p) => p.inner().id(),
            _ => panic!("expected port"),
        };
        let msgs = table.drain_port_messages();
        let data: Vec<Vec<u8>> = msgs
            .into_iter()
            .filter(|(id, _, _)| id.id() == port_id)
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
        table.close_port(port_id, &handle);
    }

    #[test]
    fn open_port_spawn_args_raises_badarg() {
        // {args, [...]} with {spawn, Cmd} must raise badarg.
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn"),
            Term(Repr::Binary(b"echo hello".to_vec())),
        ]));
        let args_opt = Term(Repr::Tuple(vec![
            atom_term("args"),
            Term(Repr::Cons(Box::new((
                Term(Repr::Binary(b"ignored".to_vec())),
                Term(Repr::Nil),
            )))),
        ]));
        let opts = Term(Repr::Cons(Box::new((args_opt, Term(Repr::Nil)))));
        let result = open_port(port_name, opts, test_owner(), &mut table, &handle);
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
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn_executable"),
            Term(Repr::Binary(b"/bin/sh".to_vec())),
        ]));
        let hide_opt = atom_term("hide");
        let opts = Term(Repr::Cons(Box::new((hide_opt, Term(Repr::Nil)))));
        let result = open_port(port_name, opts, test_owner(), &mut table, &handle);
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
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn"),
            Term(Repr::Binary(b"true".to_vec())),
        ]));
        let use_stdio_opt = atom_term("use_stdio");
        let opts = Term(Repr::Cons(Box::new((use_stdio_opt, Term(Repr::Nil)))));
        let result = open_port(port_name, opts, test_owner(), &mut table, &handle);
        assert!(
            result.is_ok(),
            "open_port with use_stdio must not raise badarg"
        );
    }

    #[test]
    fn open_port_nouse_stdio_option_is_accepted() {
        // `nouse_stdio` is the complement of `use_stdio` (selects fd 3/4).
        // DREAM accepts it as a no-op on Unix.
        //
        // OTP: `erts/emulator/beam/erl_bif_port.c` line 987;
        // `erts/preloaded/src/erlang.erl` line 7975.
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn"),
            Term(Repr::Binary(b"true".to_vec())),
        ]));
        let nouse_stdio_opt = atom_term("nouse_stdio");
        let opts = Term(Repr::Cons(Box::new((nouse_stdio_opt, Term(Repr::Nil)))));
        let result = open_port(port_name, opts, test_owner(), &mut table, &handle);
        assert!(
            result.is_ok(),
            "open_port with nouse_stdio must not raise badarg"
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
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn"),
            Term(Repr::Binary(b"true".to_vec())),
        ]));
        // Build the option list from the tail inward.
        let line_opt = Term(Repr::Tuple(vec![atom_term("line"), Term::from(16384i64)]));
        let opts = build_list(vec![
            atom_term("exit_status"),
            line_opt,
            atom_term("use_stdio"),
            atom_term("stderr_to_stdout"),
            atom_term("hide"),
            atom_term("eof"),
            atom_term("binary"),
        ]);
        let result = open_port(port_name, opts, test_owner(), &mut table, &handle);
        assert!(
            result.is_ok(),
            "open_port with rebar_utils:sh option set must not raise badarg; got: {result:?}"
        );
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
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn_executable"),
            Term(Repr::Binary(b"/usr/bin/env".to_vec())),
        ]));
        // Build [{env, [{"DREAM_TEST_VAR", "bar"}]}]
        let kv_pair = Term(Repr::Tuple(vec![
            Term(Repr::Binary(b"DREAM_TEST_VAR".to_vec())),
            Term(Repr::Binary(b"bar".to_vec())),
        ]));
        let kv_list = Term(Repr::Cons(Box::new((kv_pair, Term(Repr::Nil)))));
        let env_opt = Term(Repr::Tuple(vec![atom_term("env"), kv_list]));
        let opts = Term(Repr::Cons(Box::new((env_opt, Term(Repr::Nil)))));

        let port_term = open_port(port_name, opts, test_owner(), &mut table, &handle)
            .expect("open_port with env option must succeed");

        // Give the child time to run and produce output.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let port_id = match &port_term.0 {
            Repr::Port(p) => p.inner().id(),
            _ => panic!("expected port"),
        };
        let msgs = table.drain_port_messages();
        let output: Vec<u8> = msgs
            .into_iter()
            .filter(|(id, _, _)| id.id() == port_id)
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
        table.close_port(port_id, &handle);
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
        let mut table = PortTable::new();
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn_executable"),
            Term(Repr::Binary(b"/usr/bin/env".to_vec())),
        ]));
        // Build [{env, [{"PATH", false}]}]
        let kv_pair = Term(Repr::Tuple(vec![
            Term(Repr::Binary(b"PATH".to_vec())),
            atom_term("false"),
        ]));
        let kv_list = Term(Repr::Cons(Box::new((kv_pair, Term(Repr::Nil)))));
        let env_opt = Term(Repr::Tuple(vec![atom_term("env"), kv_list]));
        let opts = Term(Repr::Cons(Box::new((env_opt, Term(Repr::Nil)))));

        let port_term = open_port(port_name, opts, test_owner(), &mut table, &handle)
            .expect("open_port with env false must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let port_id = match &port_term.0 {
            Repr::Port(p) => p.inner().id(),
            _ => panic!("expected port"),
        };
        let msgs = table.drain_port_messages();
        let output: Vec<u8> = msgs
            .into_iter()
            .filter(|(id, _, _)| id.id() == port_id)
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
        table.close_port(port_id, &handle);
    }

    // ------------------------------------------------------------------
    // port_command
    // ------------------------------------------------------------------

    #[test]
    fn port_command_writes_to_cat_stdin() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        // Enter the runtime context so `trap_io` inside `Port::write` can
        // find the current handle and drive the write synchronously via
        // `block_on` (the off-slot fallback path).
        let data = Term(Repr::Binary(b"ping\n".to_vec()));
        let result = {
            let _guard = handle.enter();
            port_command(port_term, data, &mut table)
        };
        assert!(result.is_ok(), "port_command must succeed");
        // Off-slot path: BifReturn::Term(true_atom).
        match result.unwrap() {
            dreamvm_error::BifReturn::Term(t) => assert_eq!(t, atom_term("true")),
            dreamvm_error::BifReturn::Trap(_) => {
                panic!("expected BifReturn::Term off-slot, got Trap")
            }
            dreamvm_error::BifReturn::ApplyFunCall { .. } => {
                unreachable!("port BIFs are not HO BIFs")
            }
        }
    }

    #[test]
    fn port_command_on_closed_port_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        // Close the port first.
        let port_id = match &port_term.0 {
            Repr::Port(p) => p.inner().id(),
            _ => panic!("expected port term"),
        };
        table.close_port(port_id, &handle);

        let data = Term(Repr::Binary(b"hello".to_vec()));
        let result = port_command(port_term, data, &mut table);
        assert!(
            result.is_err(),
            "port_command on closed port must raise badarg"
        );
    }

    #[test]
    fn port_command_non_port_term_raises_badarg() {
        let mut table = PortTable::new();
        let result = port_command(
            atom_term("not_a_port"),
            Term(Repr::Binary(b"data".to_vec())),
            &mut table,
        );
        assert!(result.is_err());
    }

    // ------------------------------------------------------------------
    // port_close
    // ------------------------------------------------------------------

    #[test]
    fn port_close_returns_true() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let (result, closed) = port_close(port_term, &mut table, &handle).expect("port_close");
        assert_eq!(result, atom_term("true"));
        assert!(closed.is_some());
        assert!(table.is_empty());
    }

    #[test]
    fn port_close_unknown_port_raises_badarg() {
        let handle = local_handle();
        let mut table = PortTable::new();
        // Build a port term with a nonexistent numeric ID.
        let fake_erl_port = erly_symbols::Port::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            999999,
            0,
        );
        let port_term = Term::from(Port::new(fake_erl_port));
        let result = port_close(port_term, &mut table, &handle);
        assert!(result.is_err(), "closing unknown port must raise badarg");
    }

    // ------------------------------------------------------------------
    // port_info
    // ------------------------------------------------------------------

    #[test]
    fn port_info_2_returns_id() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("id"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        // Must be {id, N}.
        assert!(
            matches!(t.0, Repr::Tuple(_)),
            "port_info id must return a tuple"
        );
    }

    #[test]
    fn port_info_2_returns_name() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("name"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        let Repr::Tuple(elems) = t.into_repr() else {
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
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("os_pid"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        // Must be {os_pid, N} where N is an integer.
        let Repr::Tuple(elems) = t.into_repr() else {
            panic!("port_info os_pid must return tuple");
        };
        assert!(
            matches!(&elems[1].0, Repr::Int(_)),
            "os_pid must be an integer"
        );
    }

    #[test]
    fn port_info_2_returns_connected() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("connected"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        // Must be {connected, Pid}.
        let Repr::Tuple(elems) = t.into_repr() else {
            panic!("port_info connected must return tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "connected"),
            "key must be atom 'connected'"
        );
        assert!(
            matches!(&elems[1].0, Repr::Pid(_)),
            "connected value must be a Pid"
        );
    }

    #[test]
    fn port_info_1_includes_connected() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_1(port_term, &table);
        assert!(result.is_ok());
        let list = result.unwrap();
        // Walk the proplist looking for a {connected, Pid} tuple.
        let mut cur = list;
        let mut found_connected = false;
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    if let Repr::Tuple(ref elems) = head.0
                        && elems.len() == 2
                        && let Repr::Atom(a) = &elems[0].0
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
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let list = port_info_1(port_term, &table).expect("port_info/1");
        let mut cur = list;
        let mut name_val: Option<Term> = None;
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    if let Repr::Tuple(ref elems) = head.0
                        && elems.len() == 2
                        && let Repr::Atom(a) = &elems[0].0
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
            matches!(&name.0, Repr::Cons(_)),
            "name must be a charlist (cons), not a binary; got {:?}",
            name.0
        );
        assert_eq!(charlist_to_string(&name), "/bin/cat");
    }

    #[test]
    fn port_connect_changes_owner() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let new_owner_pid = {
            let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap();
            erly_symbols::Pid::new(node, 42, 0, 0)
        };
        let new_owner_term = Term(Repr::Pid(dreamvm_term::Pid::new(new_owner_pid.clone())));

        let (result, info) = port_connect(port_term.clone(), new_owner_term, &mut table)
            .expect("port_connect must succeed");
        assert_eq!(result, atom_term("true"));
        let (_, _old, new) = info.expect("port_connect must return info");
        assert_eq!(new, new_owner_pid);

        // Verify port_info/2 now shows the new owner.
        let connected = port_info_2(port_term, atom_term("connected"), &table).unwrap();
        let Repr::Tuple(elems) = connected.into_repr() else {
            panic!("must be tuple");
        };
        assert!(
            matches!(&elems[1].0, Repr::Pid(p) if p.inner() == &new_owner_pid),
            "connected must show new owner"
        );
    }

    #[test]
    fn port_info_2_unknown_item_returns_undefined() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("unknown_item"), &table);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), atom_term("undefined"));
    }

    #[test]
    fn port_info_2_closed_port_returns_undefined() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);
        let port_id = match &port_term.0 {
            Repr::Port(p) => p.inner().id(),
            _ => panic!("expected port"),
        };
        table.close_port(port_id, &handle);

        let result = port_info_2(port_term, atom_term("id"), &table);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), atom_term("undefined"));
    }

    // Stub keys: each must return {Key, StubValue} rather than `undefined`.

    #[test]
    fn port_info_2_input_returns_zero() {
        // `input` -- bytes received from port.  DREAM stubs at 0 until per-port
        // byte counters are wired (OTP: `erl_bif_info.c` line 3787: `prt->bytes_in`).
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("input"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        let Repr::Tuple(elems) = t.into_repr() else {
            panic!("port_info input must return a tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "input"),
            "key must be atom 'input'"
        );
        assert!(matches!(&elems[1].0, Repr::Int(0)), "input stub must be 0");
    }

    #[test]
    fn port_info_2_locking_returns_port_level() {
        // `locking` -- DREAM stubs as `port_level` (OTP: `erl_bif_info.c` line 3863).
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("locking"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        let Repr::Tuple(elems) = t.into_repr() else {
            panic!("port_info locking must return a tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(&elems[1].0, Repr::Atom(a) if a.atom().as_str() == "port_level"),
            "locking stub must be port_level"
        );
    }

    #[test]
    fn port_info_2_monitors_returns_empty_list() {
        // `monitors` -- DREAM stubs as `[]` until port monitor sets are tracked
        // (OTP: `erl_bif_info.c` line 3704: `ERTS_P_MONITORS(prt)`).
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("monitors"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        let Repr::Tuple(elems) = t.into_repr() else {
            panic!("port_info monitors must return a tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(&elems[1].0, Repr::Nil),
            "monitors stub must be empty list"
        );
    }

    #[test]
    fn port_info_2_registered_name_returns_empty_list_when_unregistered() {
        // `registered_name` -- returns `[]` when the port has no registered name.
        // OTP: `erl_bif_info.c` line 3820: `return NIL` when `reg == NULL`.
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let result = port_info_2(port_term, atom_term("registered_name"), &table);
        assert!(result.is_ok());
        let t = result.unwrap();
        let Repr::Tuple(elems) = t.into_repr() else {
            panic!("port_info registered_name must return a tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(
            matches!(&elems[1].0, Repr::Nil),
            "registered_name must be empty list when unregistered"
        );
    }

    #[test]
    fn port_info_1_dead_port_returns_undefined() {
        // Dead port: port_info/1 must return the atom `undefined`, not raise badarg.
        // OTP: `io.c` `port_sig_info` returning `am_undefined` for invalid port state.
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);
        let port_id = match &port_term.0 {
            Repr::Port(p) => p.inner().id(),
            _ => panic!("expected port term"),
        };
        table.close_port(port_id, &handle);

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
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let list = port_info_1(port_term, &table).expect("port_info/1 must succeed");

        // Collect key atoms from the proplist.
        let mut keys: Vec<String> = Vec::new();
        let mut cur = list;
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    if let Repr::Tuple(elems) = head.into_repr()
                        && elems.len() == 2
                        && let Repr::Atom(a) = &elems[0].0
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
        let mut table = PortTable::new();
        let port_term = make_echo_port(&mut table, &handle);
        let port_id_val = match &port_term.0 {
            Repr::Port(p) => p.inner().id(),
            _ => panic!("expected port"),
        };

        // Wait for the reader task.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let msgs = table.drain_port_messages();
        let data_entry = msgs.iter().find(|(id, _, msg)| {
            id.id() == port_id_val && matches!(msg, crate::port::PortMessage::Data(_))
        });
        assert!(data_entry.is_some(), "/bin/echo must deliver Data message");

        let (erl_port, _owner, PortMessage::Data(bytes)) = data_entry.unwrap() else {
            panic!("expected Data");
        };
        // The PortMessage::Data delivers raw bytes -- caller builds the term.
        let term = port_data_message(erl_port, bytes.clone());
        // Shape: {Port, {data, Binary}}.
        let Repr::Tuple(outer) = term.into_repr() else {
            panic!("outer must be tuple");
        };
        assert_eq!(outer.len(), 2);
        assert!(matches!(&outer[0].0, Repr::Port(_)));
        let Repr::Tuple(ref inner) = outer[1].0 else {
            panic!("inner must be tuple");
        };
        assert_eq!(inner.len(), 2);
        assert!(matches!(&inner[0].0, Repr::Atom(_)));
        assert_eq!(bytes.as_slice(), b"hello\n");

        table.close_port(port_id_val, &handle);
    }

    // ------------------------------------------------------------------
    // {Port, closed} message shape
    // ------------------------------------------------------------------

    #[test]
    fn port_closed_message_has_correct_shape() {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap();
        let erl_port = ErlPort::new(node, 1, 0);
        let msg = port_closed_message(&erl_port);
        let Repr::Tuple(elems) = msg.into_repr() else {
            panic!("must be tuple");
        };
        assert_eq!(elems.len(), 2);
        assert!(matches!(&elems[0].0, Repr::Port(_)));
        assert!(
            matches!(&elems[1].0, Repr::Atom(a) if a.atom().as_str() == "closed"),
            "second element must be atom 'closed'"
        );
    }

    // ------------------------------------------------------------------
    // iodata flattening
    // ------------------------------------------------------------------

    #[test]
    fn flatten_iodata_binary() {
        let t = Term(Repr::Binary(b"hello".to_vec()));
        let result = flatten_iodata(t).expect("flatten binary");
        assert_eq!(result, b"hello");
    }

    #[test]
    fn flatten_iodata_list_of_binaries() {
        let list = Term(Repr::Cons(Box::new((
            Term(Repr::Binary(b"hel".to_vec())),
            Term(Repr::Cons(Box::new((
                Term(Repr::Binary(b"lo".to_vec())),
                Term(Repr::Nil),
            )))),
        ))));
        let result = flatten_iodata(list).expect("flatten list");
        assert_eq!(result, b"hello");
    }

    // ------------------------------------------------------------------
    // BifReturn::Trap path (chunk 5)
    // ------------------------------------------------------------------

    #[test]
    fn port_command_returns_bif_return_trap_in_slot() {
        // Verify that `port_command` returns `BifReturn::Trap` when a
        // scheduler slot is active (simulated via `set_current_pid`).
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let fake_pid = {
            let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap();
            dreamvm_term::Pid::new(erly_symbols::Pid::new(node, 88201, 0, 0))
        };
        // Simulate a scheduler slot.
        dreamvm_resources::async_bif::set_current_pid(fake_pid);

        let data = Term(Repr::Binary(b"ping\n".to_vec()));
        let result = {
            let _guard = handle.enter();
            port_command(port_term, data, &mut table)
        };
        dreamvm_resources::async_bif::clear_current_pid();

        match result.expect("port_command must not raise in-slot") {
            dreamvm_error::BifReturn::Trap(_) => {} // correct
            dreamvm_error::BifReturn::Term(t) => {
                panic!("expected BifReturn::Trap in-slot, got BifReturn::Term({t:?})")
            }
            dreamvm_error::BifReturn::ApplyFunCall { .. } => {
                panic!("expected BifReturn::Trap in-slot, got ApplyFunCall")
            }
        }
    }

    #[test]
    fn port_command_returns_bif_return_term_off_slot() {
        // Off-slot: `owning_pid_attribution()` returns None, so `trap_io`
        // drives synchronously and returns `BifReturn::Term`.
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_term = make_cat_port(&mut table, &handle);

        let data = Term(Repr::Binary(b"ping\n".to_vec()));
        let result = {
            let _guard = handle.enter();
            port_command(port_term, data, &mut table)
        };

        match result.expect("port_command must succeed off-slot") {
            dreamvm_error::BifReturn::Term(_) => {} // correct
            dreamvm_error::BifReturn::Trap(_) => {
                panic!("expected BifReturn::Term off-slot, got BifReturn::Trap")
            }
            dreamvm_error::BifReturn::ApplyFunCall { .. } => {
                unreachable!("port BIFs are not HO BIFs")
            }
        }
    }
}
