//! Decoding of `erlang:ports/0`, `erlang:port_info/1`, and
//! `erlang:port_info/2` RPC replies.
//!
//! Three public entry points:
//! - [`parse_ports_reply`]: decodes the `ports()` port list.
//! - [`parse_port_info_reply`]: decodes the `port_info/1` proplist. Returns
//!   `Ok(None)` when the port is dead (OTP returns atom `undefined`).
//! - [`parse_port_info_item_reply`]: decodes the `port_info/2` single-key
//!   reply. Returns `Ok(None)` when the port is dead.
//!
//! Any unexpected shape returns a typed error carrying a `TermDescription`
//! of the bad term; the decoder never substitutes a default value.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{
    Term, expect_atom as etf_expect_atom, expect_bool as etf_expect_bool,
    expect_nonneg_integer as etf_expect_nonneg_integer, expect_pid as etf_expect_pid,
};
use erly_symbols::{Atom, Pid, Port};

use crate::port_info::error::{PortInfoError, describe_term};
use crate::port_info::item::Item;
use crate::port_info::types::{Locking, PortInfo, PortInfoItem};

// ---------------------------------------------------------------------------
// erlang:ports/0
// ---------------------------------------------------------------------------

/// Parse the reply from `erlang:ports()`.
///
/// Reply is a list of port identifiers. Returns `Ok(vec![])` for an empty
/// list.
///
/// Returns `Err(PortInfoError::UnexpectedReply)` when the term is not a list.
/// Returns `Err(PortInfoError::WrongValueType)` when a list element is not a
/// port term.
///
/// Reference: `erts/preloaded/src/erlang.erl:5085-5087`.
pub fn parse_ports_reply(mut term: Term, call: &'static str) -> Result<Vec<Port>, PortInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PortInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elements = match &mut term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(PortInfoError::UnexpectedReply {
                    call,
                    got: describe_term(tail),
                });
            }
            std::mem::take(elements)
        }
        _ => {
            return Err(PortInfoError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    };
    let mut ports = Vec::with_capacity(elements.len());
    for elem in elements {
        // Term's custom Drop makes deeply nested ETF destruction stack-safe,
        // so Rust does not permit moving a variant field out of it.
        match &elem {
            Term::Port(p) => ports.push(p.clone()),
            other => {
                return Err(PortInfoError::WrongValueType {
                    key: "port element",
                    call,
                    got: describe_term(other),
                });
            }
        }
    }
    Ok(ports)
}

// ---------------------------------------------------------------------------
// erlang:port_info/1
// ---------------------------------------------------------------------------

/// Parse the reply from `erlang:port_info(Port)`.
///
/// Returns:
/// - `Ok(None)` when OTP returned the atom `undefined` (port is not open).
/// - `Ok(Some(info))` when OTP returned a proplist.
/// - `Err(...)` on any shape mismatch.
///
/// Unknown proplist keys are silently ignored (forward-compatibility with
/// newer OTP).
///
/// `port_info/1` returns `[ResultItem] | undefined` (spec at
/// `erts/preloaded/src/erlang.erl:12248-12259`): a live port always yields a
/// non-empty proplist, never a bare `[]`. A top-level `Term::Nil` is therefore
/// not a valid `/1` reply and surfaces as `UnexpectedReply`. The `[]` shape
/// for a missing `registered_name` belongs to the `/2` item path, handled in
/// [`parse_port_info_item_reply`].
///
/// Reference: `erts/preloaded/src/erlang.erl:12248-12267`.
pub fn parse_port_info_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Option<PortInfo>, PortInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PortInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "undefined" => return Ok(None),
        Term::List { .. } => {}
        _ => {
            return Err(PortInfoError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    }

    let elements = match &mut term {
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(PortInfoError::UnexpectedReply {
                    call,
                    got: describe_term(tail),
                });
            }
            std::mem::take(elements)
        }
        _ => unreachable!("matched above"),
    };

    let mut info = PortInfo::default();

    for element in &elements {
        match element {
            Term::Tuple(elems) if elems.len() == 2 => {
                let key = match &elems[0] {
                    Term::Atom(a) => a.as_str(),
                    other => {
                        return Err(PortInfoError::MalformedPropertyList {
                            call,
                            got: describe_term(other),
                        });
                    }
                };
                apply_port_info_entry(&mut info, key, &elems[1], call)?;
            }
            other => {
                return Err(PortInfoError::MalformedPropertyList {
                    call,
                    got: describe_term(other),
                });
            }
        }
    }

    Ok(Some(info))
}

// ---------------------------------------------------------------------------
// erlang:port_info/2
// ---------------------------------------------------------------------------

/// Parse the reply from `erlang:port_info(Port, Item)`.
///
/// Returns:
/// - `Ok(None)` when OTP returned atom `undefined` (port is dead).
/// - `Ok(Some(item))` when the port is alive and the reply is a `{Key, Val}`
///   tuple. For `registered_name`, OTP returns `[]` when the port has no
///   name; this decodes to `Some(PortInfoItem::RegisteredName(None))`.
/// - `Err(...)` on shape mismatch.
///
/// Reference: `erts/preloaded/src/erlang.erl:12269-12322`.
pub fn parse_port_info_item_reply(
    mut term: Term,
    item: &Item,
    call: &'static str,
) -> Result<Option<PortInfoItem>, PortInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PortInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        // Port is dead.
        Term::Atom(a) if a.as_str() == "undefined" => return Ok(None),
        // `registered_name` when port has no name: OTP returns `[]`.
        Term::Nil if matches!(item, Item::RegisteredName) => {
            return Ok(Some(PortInfoItem::RegisteredName(None)));
        }
        Term::Tuple(_) => {}
        other => {
            return Err(PortInfoError::UnexpectedReply {
                call,
                got: describe_term(other),
            });
        }
    }

    let (key_term, val_term) = match &mut term {
        Term::Tuple(elems) if elems.len() == 2 => {
            let val = elems.remove(1);
            let key = elems.remove(0);
            (key, val)
        }
        _ => {
            return Err(PortInfoError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    };

    // Verify the key atom matches what we asked for.
    match &key_term {
        Term::Atom(a) if a.as_str() == item.as_str() => {}
        other => {
            return Err(PortInfoError::UnexpectedReply {
                call,
                got: describe_term(other),
            });
        }
    }

    let result = decode_item_value(item, val_term, call)?;
    Ok(Some(result))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Apply one `{Key, Value}` proplist entry to the `PortInfo` being built.
/// Unknown keys are silently ignored for forward-compatibility.
fn apply_port_info_entry(
    info: &mut PortInfo,
    key: &str,
    value: &Term,
    call: &'static str,
) -> Result<(), PortInfoError> {
    match key {
        "id" => {
            info.id = Some(require_nonneg_integer(value, "id", call)?);
        }
        "connected" => {
            info.connected = Some(require_pid(value, "connected", call)?);
        }
        "links" => {
            info.links = require_pid_list(value, "links", call)?;
        }
        "name" => {
            info.name = Some(require_charlist_string(value, "name", call)?);
        }
        "input" => {
            info.input = Some(require_nonneg_integer(value, "input", call)?);
        }
        "output" => {
            info.output = Some(require_nonneg_integer(value, "output", call)?);
        }
        "registered_name" => {
            info.registered_name = Some(require_atom(value, "registered_name", call)?);
        }
        "os_pid" => {
            // OTP: `{os_pid, non_neg_integer() | 'undefined'}`.
            // The key is always emitted (OTP 26-29); only the value differs:
            // `undefined` for non-spawned ports, a non-neg integer otherwise.
            info.os_pid = match value {
                Term::Atom(a) if a.as_str() == "undefined" => None,
                other => Some(require_nonneg_integer(other, "os_pid", call)?),
            };
        }
        // Unknown keys: silently skip for forward-compatibility.
        _ => {}
    }
    Ok(())
}

/// Decode the value side of a `port_info/2` reply tuple.
fn decode_item_value(
    item: &Item,
    val: Term,
    call: &'static str,
) -> Result<PortInfoItem, PortInfoError> {
    match item {
        Item::Connected => {
            let pid = require_pid(&val, "connected", call)?;
            Ok(PortInfoItem::Connected(pid))
        }
        Item::Id => {
            let n = require_nonneg_integer(&val, "id", call)?;
            Ok(PortInfoItem::Id(n))
        }
        Item::Input => {
            let n = require_nonneg_integer(&val, "input", call)?;
            Ok(PortInfoItem::Input(n))
        }
        Item::Links => {
            let pids = require_pid_list(&val, "links", call)?;
            Ok(PortInfoItem::Links(pids))
        }
        Item::Locking => {
            let locking = require_locking(&val, call)?;
            Ok(PortInfoItem::Locking(locking))
        }
        Item::Memory => {
            let n = require_nonneg_integer(&val, "memory", call)?;
            Ok(PortInfoItem::Memory(n))
        }
        Item::Monitors => {
            let pids = require_monitor_list(&val, "monitors", call)?;
            Ok(PortInfoItem::Monitors(pids))
        }
        Item::MonitoredBy => {
            let pids = require_pid_list(&val, "monitored_by", call)?;
            Ok(PortInfoItem::MonitoredBy(pids))
        }
        Item::Name => {
            let s = require_charlist_string(&val, "name", call)?;
            Ok(PortInfoItem::Name(s))
        }
        Item::OsPid => {
            let inner = match &val {
                Term::Atom(a) if a.as_str() == "undefined" => None,
                other => Some(require_nonneg_integer(other, "os_pid", call)?),
            };
            Ok(PortInfoItem::OsPid(inner))
        }
        Item::Output => {
            let n = require_nonneg_integer(&val, "output", call)?;
            Ok(PortInfoItem::Output(n))
        }
        Item::Parallelism => {
            let b = require_boolean(&val, "parallelism", call)?;
            Ok(PortInfoItem::Parallelism(b))
        }
        Item::QueueSize => {
            let n = require_nonneg_integer(&val, "queue_size", call)?;
            Ok(PortInfoItem::QueueSize(n))
        }
        Item::RegisteredName => {
            // `{registered_name, Atom}` -- the `[]` case is handled
            // before entering this function (see the `Term::Nil` arm in
            // `parse_port_info_item_reply`).
            let atom = require_atom(&val, "registered_name", call)?;
            Ok(PortInfoItem::RegisteredName(Some(atom)))
        }
    }
}

// ---------------------------------------------------------------------------
// Primitive value helpers -- each returns a typed error on failure
// ---------------------------------------------------------------------------

fn require_nonneg_integer(
    t: &Term,
    key: &'static str,
    call: &'static str,
) -> Result<u64, PortInfoError> {
    etf_expect_nonneg_integer(t).map_err(|got| PortInfoError::WrongValueType { key, call, got })
}

fn require_pid(t: &Term, key: &'static str, call: &'static str) -> Result<Pid, PortInfoError> {
    etf_expect_pid(t).map_err(|got| PortInfoError::WrongValueType { key, call, got })
}

fn require_atom(t: &Term, key: &'static str, call: &'static str) -> Result<Atom, PortInfoError> {
    etf_expect_atom(t).map_err(|got| PortInfoError::WrongValueType { key, call, got })
}

fn require_boolean(t: &Term, key: &'static str, call: &'static str) -> Result<bool, PortInfoError> {
    etf_expect_bool(t).map_err(|got| PortInfoError::WrongValueType { key, call, got })
}

fn require_locking(t: &Term, call: &'static str) -> Result<Locking, PortInfoError> {
    match t {
        // The three documented atoms per the OTP type spec
        // (erts/preloaded/src/erlang.erl:12284).
        Term::Atom(a) if a.as_str() == "false" => Ok(Locking::None),
        Term::Atom(a) if a.as_str() == "port_level" => Ok(Locking::PortLevel),
        Term::Atom(a) if a.as_str() == "driver_level" => Ok(Locking::DriverLevel),
        Term::Atom(a) => Err(PortInfoError::UnknownLockingValue {
            value: a.as_str().to_owned(),
            call,
        }),
        other => Err(PortInfoError::WrongValueType {
            key: "locking",
            call,
            got: describe_term(other),
        }),
    }
}

/// Decode a proper list of pids.
fn require_pid_list(
    t: &Term,
    key: &'static str,
    call: &'static str,
) -> Result<Vec<Pid>, PortInfoError> {
    let elements = match t {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, .. } => elements,
        other => {
            return Err(PortInfoError::WrongValueType {
                key,
                call,
                got: describe_term(other),
            });
        }
    };
    let mut pids = Vec::with_capacity(elements.len());
    for elem in elements {
        // Term's custom Drop makes deeply nested ETF destruction stack-safe,
        // so Rust does not permit moving a variant field out of it.
        match elem {
            Term::Pid(p) => pids.push(p.clone()),
            other => {
                return Err(PortInfoError::NonPidInList {
                    key,
                    call,
                    got: describe_term(other),
                });
            }
        }
    }
    Ok(pids)
}

/// Decode `[{process, Pid}]` from a `monitors` value.
///
/// OTP documents `{monitors, [{process, Pid}]}`. Each entry is a two-element
/// tuple `{process, Pid}`; we extract the pid.
fn require_monitor_list(
    t: &Term,
    key: &'static str,
    call: &'static str,
) -> Result<Vec<Pid>, PortInfoError> {
    let elements = match t {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, .. } => elements,
        other => {
            return Err(PortInfoError::WrongValueType {
                key,
                call,
                got: describe_term(other),
            });
        }
    };
    let mut pids = Vec::with_capacity(elements.len());
    for elem in elements {
        // The enclosing Term's custom Drop requires cloning identity fields.
        match elem {
            Term::Tuple(fields) if fields.len() == 2 => match (&fields[0], &fields[1]) {
                (Term::Atom(a), Term::Pid(p)) if a.as_str() == "process" => {
                    pids.push(p.clone());
                }
                // Whole-entry diagnostic so a `{badtag, Pid}` doesn't
                // surface as "non-pid: pid <0.1.0>" (which contradicts
                // itself). Describing the full entry preserves the tag
                // for the reader.
                _ => {
                    return Err(PortInfoError::NonPidInList {
                        key,
                        call,
                        got: describe_term(elem),
                    });
                }
            },
            _ => {
                return Err(PortInfoError::NonPidInList {
                    key,
                    call,
                    got: describe_term(elem),
                });
            }
        }
    }
    Ok(pids)
}

/// Decode an OTP charlist (`[integer()]`) to a Rust `String`.
///
/// OTP's `port_info(P, name)` returns the command name as a charlist --
/// a list of character code integers. Each element must be a non-negative
/// integer in the range 0..=1114111 (valid Unicode scalar value).
fn require_charlist_string(
    t: &Term,
    key: &'static str,
    call: &'static str,
) -> Result<String, PortInfoError> {
    let elements = match t {
        Term::Nil => return Ok(String::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements,
        Term::List { elements, .. } => {
            // Improper charlist: tail is not Nil.  Report via WrongValueType
            // with the element count rather than silently decoding the prefix.
            return Err(PortInfoError::WrongValueType {
                key,
                call,
                got: erly_etf::TermDescription::List {
                    length: elements.len(),
                },
            });
        }
        other => {
            return Err(PortInfoError::WrongValueType {
                key,
                call,
                got: describe_term(other),
            });
        }
    };
    let mut s = String::with_capacity(elements.len());
    for elem in elements {
        let code = match elem {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => *n as u32,
            other => {
                return Err(PortInfoError::WrongValueType {
                    key,
                    call,
                    got: describe_term(other),
                });
            }
        };
        let ch = char::from_u32(code).ok_or(PortInfoError::WrongValueType {
            key,
            call,
            // The code was a valid non-neg integer but not a valid Unicode
            // scalar -- report as OtherShape since we have no better descriptor.
            got: erly_etf::TermDescription::OtherShape,
        })?;
        s.push(ch);
    }
    Ok(s)
}
