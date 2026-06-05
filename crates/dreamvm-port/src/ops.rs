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
use erly_symbols::Atom;
use erly_symbols::Port as ErlPort;

use crate::port::PortConfig;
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
    owner_id: u64,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<Term, Exception> {
    let (program, spawn_args) = parse_port_name(port_name)?;
    let config = parse_port_opts(program, spawn_args, opts)?;
    let port_id = table
        .open_port(&config, owner_id, handle)
        .map_err(|_| badarg())?;
    Ok(Term::from(Port::new(port_id)))
}

/// Parse the `PortName` argument.
///
/// Accepts `{spawn, Cmd}` (Cmd is a binary or atom -- extracts the string as
/// the executable, no args) and `{spawn_executable, Path}`.
///
/// Returns `(program_string, args_from_spawn_name)`.  For `{spawn, Cmd}` the
/// returned args are empty (the shell-split behaviour is deferred to v0.4);
/// for `{spawn_executable, Path}` args come from the `{args, [...]}` option.
fn parse_port_name(t: Term) -> Result<(String, Vec<String>), Exception> {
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
        "spawn" | "spawn_executable" => {
            // Second element must be a binary (path/cmd string).
            let program = term_to_string(&elems[1])?;
            Ok((program, vec![]))
        }
        _ => Err(badarg()),
    }
}

/// Parse the `PortSettings` option list.
///
/// Recognises `{args, [String]}`, `{cd, Dir}`, `binary`, `eof`, and
/// `exit_status`.  Raises `badarg` on any unrecognised option, matching OTP
/// semantics (`erts/preloaded/src/erlang.erl` line 7960).
fn parse_port_opts(
    program: String,
    mut args: Vec<String>,
    opts: Term,
) -> Result<PortConfig, Exception> {
    let mut cd: Option<String> = None;
    let mut binary_mode = false;
    let mut eof = false;
    let mut exit_status = false;

    // Walk the proper list.
    let mut cur = opts;
    loop {
        match cur.into_repr() {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                parse_one_opt(
                    &head,
                    &mut args,
                    &mut cd,
                    &mut binary_mode,
                    &mut eof,
                    &mut exit_status,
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
    })
}

fn parse_one_opt(
    opt: &Term,
    args: &mut Vec<String>,
    cd: &mut Option<String>,
    binary_mode: &mut bool,
    eof: &mut bool,
    exit_status: &mut bool,
) -> Result<(), Exception> {
    match &opt.0 {
        // Recognised atom options.
        Repr::Atom(idx) => match idx.atom().as_str() {
            "binary" => *binary_mode = true,
            "eof" => *eof = true,
            "exit_status" => *exit_status = true,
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
                    *args = list_to_strings(&elems[1])?;
                }
                "cd" => {
                    *cd = Some(term_to_string(&elems[1])?);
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
/// caller after this function returns, using the returned `(ErlPort, u64)`
/// from `PortTable::close_port`.
///
/// OTP: `erlang:port_close(Port)` -- `erts/preloaded/src/erlang.erl` line 12105.
pub fn port_close(
    port_term: Term,
    table: &mut PortTable,
    handle: &tokio::runtime::Handle,
) -> Result<(Term, Option<(ErlPort, u64)>), Exception> {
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
/// `port_info/1` returns a list of `{id, Id}`, `{name, Name}`,
/// `{os_pid, OsPid | undefined}`, `{links, []}`.
/// At v0.3 `connected` is not emitted: the owner is tracked as a raw `u64`
/// and cannot be reconstructed into a full `Pid` term without the scheduler
/// context; wiring defers to G1 when the scheduler context is available.
///
/// Returns `undefined` if the port is not found (OTP behaviour: returns
/// `undefined` for closed ports).
///
/// OTP: `erlang:port_info(Port)` -- `erts/preloaded/src/erlang.erl` line 12248.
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
/// Recognised items: `id`, `name`, `os_pid`.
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

    fn make_cat_port(table: &mut PortTable, handle: &tokio::runtime::Handle) -> Term {
        let port_name = Term(Repr::Tuple(vec![
            atom_term("spawn_executable"),
            Term(Repr::Binary(b"/bin/cat".to_vec())),
        ]));
        open_port(port_name, Term(Repr::Nil), 1, table, handle).expect("open_port")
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
        open_port(port_name, opts, 1, table, handle).expect("open_port echo")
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
        let result = open_port(port_name, Term(Repr::Nil), 1, &mut table, &handle);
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
        let result = open_port(port_name, Term(Repr::Nil), 1, &mut table, &handle);
        assert!(result.is_err(), "nonexistent program must raise badarg");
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
