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
//!   `erts/emulator/beam/erl_bif_port.c` `port_info_1`.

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
        packet: packet.unwrap_or(PacketMode::Raw),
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
/// `port_info/1` returns a list of `{connected, Pid}`, `{id, Id}`,
/// `{name, Name}`, `{os_pid, OsPid | undefined}`, `{links, []}`.
///
/// Returns `undefined` if the port is not found (OTP behaviour: returns
/// `undefined` for closed ports).
///
/// OTP: `erlang:port_info(Port)` -- `erts/preloaded/src/erlang.erl` line 12248;
/// `erts/emulator/beam/erl_bif_port.c` `port_info_1`.  OTP includes
/// `{connected, Pid}` in the returned proplist.
pub fn port_info_1(port_term: Term, table: &PortTable) -> Result<Term, Exception> {
    let port_id = extract_port_id(&port_term)?;
    let Some(port) = table.get(port_id) else {
        static UNDEF: OnceLock<Atom> = OnceLock::new();
        let a = UNDEF
            .get_or_init(|| Atom::from_utf8(b"undefined").expect("undefined atom"))
            .clone();
        return Ok(Term::atom(a));
    };

    let mut pairs = vec![
        // OTP lists `connected` first in `port_info/1`.
        info_pair(
            "connected",
            Term(Repr::Pid(dreamvm_term::Pid::new(port.owner_pid.clone()))),
        ),
        info_pair("id", Term::from(port.id.id() as i64)),
        info_pair("name", Term(Repr::Binary(port.name.as_bytes().to_vec()))),
        match port.os_pid {
            Some(pid) => info_pair("os_pid", Term::from(pid as i64)),
            None => info_pair("os_pid", atom_term("undefined")),
        },
        info_pair("links", Term(Repr::Nil)),
    ];
    // Build proper list [{K,V}] from tail.
    let mut list = Term(Repr::Nil);
    for pair in pairs.drain(..).rev() {
        list = Term(Repr::Cons(Box::new((pair, list))));
    }
    Ok(list)
}

/// Return `{Item, Value}` for a specific info item, or `undefined`.
///
/// Recognised items: `connected`, `id`, `name`, `os_pid`, `links`.
///
/// Returns `undefined` if the port is not found or if `Item` is unknown.
///
/// OTP: `erlang:port_info(Port, Item)` -- `erts/preloaded/src/erlang.erl` line 12248.
pub fn port_info_2(port_term: Term, item: Term, table: &PortTable) -> Result<Term, Exception> {
    let port_id = extract_port_id(&port_term)?;
    let item_str = match &item.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(badarg()),
    };

    let Some(port) = table.get(port_id) else {
        return Ok(atom_term("undefined"));
    };

    let value = match item_str.as_str() {
        "connected" => Term(Repr::Pid(dreamvm_term::Pid::new(port.owner_pid.clone()))),
        "id" => Term::from(port.id.id() as i64),
        "name" => Term(Repr::Binary(port.name.as_bytes().to_vec())),
        "os_pid" => match port.os_pid {
            Some(pid) => Term::from(pid as i64),
            None => atom_term("undefined"),
        },
        "links" => Term(Repr::Nil),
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
        // name must be the binary "/bin/cat".
        assert!(
            matches!(&elems[1].0, Repr::Binary(b) if b.starts_with(b"/bin/cat")),
            "port name must contain the program path"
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
