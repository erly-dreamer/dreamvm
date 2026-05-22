//! Decoding of `supervisor` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_which_children_reply`]: decodes `which_children/1` list of 4-tuples.
//! - [`parse_count_children_reply`]: decodes `count_children/1` proplist.
//! - [`parse_get_childspec_reply`]: decodes `get_childspec/2` ok/error.
//!
//! All three BIFs have distinct wire shapes; no decoder aliasing.
//! The `{error, not_found}` reply from `get_childspec` maps to `Ok(None)`,
//! not an error.

use rizer_etf::{Term, describe_term, term_to_u64};
use rizer_symbols::{Atom, Pid};

use crate::error::SupervisorError;
use crate::types::{
    ChildCounts, ChildInfo, ChildModules, ChildMutationReason, ChildState, ChildType,
    RestartChildOk, StartChildResult,
};

// ---------------------------------------------------------------------------
// which_children
// ---------------------------------------------------------------------------

/// Parse the reply from `supervisor:which_children(SupRef)`.
///
/// OTP returns a list of `{Id, Child, Type, Modules}` 4-tuples
/// (`supervisor.erl` lines 1162-1191 for both the `simple_one_for_one`
/// and standard-supervisor shapes).
///
/// Each entry is decoded into a [`ChildInfo`] struct:
/// - `Id` is `undefined` (mapped to `None`) for `simple_one_for_one`
///   supervisors; otherwise preserved verbatim as `Some(Term)`.
/// - `Child` is decoded as [`ChildState`]: `pid()` -> `Pid(p)`,
///   `restarting` atom -> `Restarting`, `undefined` atom -> `Undefined`.
/// - `Type` is decoded as [`ChildType`]: `worker` -> `Worker`,
///   `supervisor` -> `Supervisor`. Any other value fires `DecodeChild`.
/// - `Modules` is decoded as [`ChildModules`]: `[atom()]` -> `Static(vec)`,
///   `dynamic` atom -> `Dynamic`. Any other value fires `DecodeChild`.
///
/// Returns `Ok(vec![])` for an empty list. Returns
/// `Err(SupervisorError::UnexpectedReply)` when the reply is not a list.
/// Returns `Err(SupervisorError::DecodeChild)` for a malformed child entry.
///
/// Reference: `lib/stdlib/src/supervisor.erl::handle_call(which_children, ...)`
/// lines 1162-1191.
pub fn parse_which_children_reply(
    term: Term,
    call: &'static str,
) -> Result<Vec<ChildInfo>, SupervisorError> {
    let elements = match term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, .. } => elements,
        other => {
            return Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(other),
            });
        }
    };

    elements
        .into_iter()
        .map(|elem| decode_child_tuple(elem, call))
        .collect()
}

/// Decode one `{Id, Child, Type, Modules}` tuple from `which_children`.
fn decode_child_tuple(elem: Term, call: &'static str) -> Result<ChildInfo, SupervisorError> {
    let Term::Tuple(fields) = &elem else {
        return Err(SupervisorError::DecodeChild {
            call,
            got: describe_term(&elem),
        });
    };

    if fields.len() != 4 {
        return Err(SupervisorError::DecodeChild {
            call,
            got: describe_term(&elem),
        });
    }

    let id = decode_child_id(&fields[0]);
    let child = decode_child_state(&fields[1], call, &elem)?;
    let child_type = decode_child_type(&fields[2], call, &elem)?;
    let modules = decode_child_modules(&fields[3], call, &elem)?;

    Ok(ChildInfo {
        id,
        child,
        child_type,
        modules,
    })
}

/// Map the `Id` field to `Option<Term>`: `undefined` atom -> `None`,
/// anything else -> `Some(term.clone())`.
fn decode_child_id(id: &Term) -> Option<Term> {
    match id {
        Term::Atom(a) if a.as_str() == "undefined" => None,
        other => Some(other.clone()),
    }
}

/// Map the `Child` field to [`ChildState`].
fn decode_child_state(
    child: &Term,
    call: &'static str,
    parent: &Term,
) -> Result<ChildState, SupervisorError> {
    match child {
        Term::Pid(p) => Ok(ChildState::Pid(p.clone())),
        Term::Atom(a) if a.as_str() == "restarting" => Ok(ChildState::Restarting),
        Term::Atom(a) if a.as_str() == "undefined" => Ok(ChildState::Undefined),
        _ => Err(SupervisorError::DecodeChild {
            call,
            got: describe_term(parent),
        }),
    }
}

/// Map the `Type` field to [`ChildType`].
fn decode_child_type(
    type_field: &Term,
    call: &'static str,
    parent: &Term,
) -> Result<ChildType, SupervisorError> {
    match type_field {
        Term::Atom(a) if a.as_str() == "worker" => Ok(ChildType::Worker),
        Term::Atom(a) if a.as_str() == "supervisor" => Ok(ChildType::Supervisor),
        _ => Err(SupervisorError::DecodeChild {
            call,
            got: describe_term(parent),
        }),
    }
}

/// Map the `Modules` field to [`ChildModules`].
fn decode_child_modules(
    modules: &Term,
    call: &'static str,
    parent: &Term,
) -> Result<ChildModules, SupervisorError> {
    match modules {
        Term::Atom(a) if a.as_str() == "dynamic" => Ok(ChildModules::Dynamic),
        Term::Nil => Ok(ChildModules::Static(vec![])),
        Term::List { elements, .. } => {
            let mut atoms = Vec::with_capacity(elements.len());
            for elem in elements {
                match elem {
                    Term::Atom(a) => atoms.push(a.clone()),
                    _ => {
                        return Err(SupervisorError::DecodeChild {
                            call,
                            got: describe_term(parent),
                        });
                    }
                }
            }
            Ok(ChildModules::Static(atoms))
        }
        _ => Err(SupervisorError::DecodeChild {
            call,
            got: describe_term(parent),
        }),
    }
}

// ---------------------------------------------------------------------------
// count_children
// ---------------------------------------------------------------------------

/// Parse the reply from `supervisor:count_children(SupRef)`.
///
/// OTP returns a proplist of the form
/// `[{specs,N}, {active,N}, {supervisors,N}, {workers,N}]`
/// (`supervisor.erl` lines 1213-1235). All four keys are guaranteed by the
/// OTP source; unknown extra keys are silently tolerated (future OTP
/// versions could add new counters and rejecting them would be brittle).
///
/// Returns `Err(SupervisorError::MissingCountKey)` if any of the four
/// required keys is absent.
///
/// Reference: `lib/stdlib/src/supervisor.erl::handle_call(count_children, ...)`
/// lines 1213-1235.
pub fn parse_count_children_reply(
    term: Term,
    call: &'static str,
) -> Result<ChildCounts, SupervisorError> {
    let elements = match term {
        Term::List { elements, .. } => elements,
        // OTP never returns an empty list for `count_children` (always 4
        // entries), but handle it so the right error is `MissingCountKey`
        // rather than `UnexpectedReply`.
        Term::Nil => vec![],
        other => {
            return Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(other),
            });
        }
    };

    let mut specs: Option<u64> = None;
    let mut active: Option<u64> = None;
    let mut supervisors: Option<u64> = None;
    let mut workers: Option<u64> = None;

    for item in elements {
        let Term::Tuple(pair) = item else {
            continue;
        };
        if pair.len() != 2 {
            continue;
        }
        let Term::Atom(key) = &pair[0] else {
            continue;
        };
        let value = extract_nonneg_int(&pair[1]);
        match key.as_str() {
            "specs" => specs = value,
            "active" => active = value,
            "supervisors" => supervisors = value,
            "workers" => workers = value,
            _ => {} // unknown future key; tolerated
        }
    }

    Ok(ChildCounts {
        specs: specs.ok_or(SupervisorError::MissingCountKey { call, key: "specs" })?,
        active: active.ok_or(SupervisorError::MissingCountKey {
            call,
            key: "active",
        })?,
        supervisors: supervisors.ok_or(SupervisorError::MissingCountKey {
            call,
            key: "supervisors",
        })?,
        workers: workers.ok_or(SupervisorError::MissingCountKey {
            call,
            key: "workers",
        })?,
    })
}

/// Extract a `u64` from an integer `Term`.
///
/// Delegates to [`rizer_etf::term_to_u64`] which handles all three
/// integer variants including `BigInt` (child counts are bounded in
/// practice, but using the shared helper avoids the crate being the odd
/// one out and closes the theoretical gap for free).
fn extract_nonneg_int(t: &Term) -> Option<u64> {
    term_to_u64(t)
}

// ---------------------------------------------------------------------------
// get_childspec
// ---------------------------------------------------------------------------

/// Parse the reply from `supervisor:get_childspec(SupRef, Id)`.
///
/// OTP returns `{ok, ChildSpec}` when the child exists, or
/// `{error, not_found}` when it does not
/// (`supervisor.erl` lines 752-758; `handle_call({get_childspec, Id}, ...)`
/// around line 1154).
///
/// The decoder maps:
/// - `{ok, Spec}` -> `Ok(Some(Term))` -- spec is returned opaque; deep
///   parsing of the map form is deferred to a future release.
/// - `{error, not_found}` -> `Ok(None)`.
/// - Any other shape -> `Err(SupervisorError::UnexpectedReply)`.
///
/// Reference: `lib/stdlib/src/supervisor.erl::get_childspec/2` spec,
/// lines 752-758.
pub fn parse_get_childspec_reply(
    term: Term,
    call: &'static str,
) -> Result<Option<Term>, SupervisorError> {
    match &term {
        Term::Tuple(fields) if fields.len() == 2 => match &fields[0] {
            Term::Atom(a) if a.as_str() == "ok" => Ok(Some(fields[1].clone())),
            Term::Atom(a) if a.as_str() == "error" => match &fields[1] {
                Term::Atom(b) if b.as_str() == "not_found" => Ok(None),
                _ => Err(SupervisorError::UnexpectedReply {
                    call,
                    term: Box::new(term),
                }),
            },
            _ => Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(term),
            }),
        },
        _ => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// start_child
// ---------------------------------------------------------------------------

/// Parse the reply from `supervisor:start_child(SupRef, ChildSpecOrArgs)`.
///
/// OTP's `startchild_ret()` type:
/// ```text
/// {ok, Child :: pid() | 'undefined'}  -- started (undefined = ignore case)
/// {ok, Child, Info :: term()}          -- started with extra info
/// {error, already_present}             -- spec present, no process running
/// {error, {already_started, Child}}    -- already running
/// {error, Reason :: term()}            -- start function failed / other error
/// ```
///
/// Mapping to [`StartChildResult`]:
/// - `{ok, pid()}` -> `Started { child: Some(pid) }`
/// - `{ok, undefined}` -> `Started { child: None }`
/// - `{ok, pid(), Info}` -> `StartedWithInfo { child: Some(pid), info }`
/// - `{ok, undefined, Info}` -> `StartedWithInfo { child: None, info }`
/// - `{error, already_present}` -> `AlreadyPresent`
/// - `{error, {already_started, pid()}}` -> `AlreadyStarted { child: Some(pid) }`
/// - `{error, {already_started, undefined}}` -> `AlreadyStarted { child: None }`
/// - `{error, OtherReason}` -> `StartError { reason }`
/// - Any other wire shape -> `Err(SupervisorError::UnexpectedReply)`
///
/// Reference: `lib/stdlib/src/supervisor.erl::startchild_ret/0` type,
/// lines 607-608; `handle_call({start_child, ...}, ...)` at lines 1072-1095.
pub fn parse_start_child_reply(
    term: Term,
    call: &'static str,
) -> Result<StartChildResult, SupervisorError> {
    match &term {
        Term::Tuple(fields) if fields.len() == 2 => match &fields[0] {
            Term::Atom(a) if a.as_str() == "ok" => Ok(StartChildResult::Started {
                child: decode_child_pid_or_undefined(&fields[1]),
            }),
            Term::Atom(a) if a.as_str() == "error" => Ok(decode_start_child_error(&fields[1])),
            _ => Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(term),
            }),
        },
        Term::Tuple(fields) if fields.len() == 3 => match &fields[0] {
            Term::Atom(a) if a.as_str() == "ok" => Ok(StartChildResult::StartedWithInfo {
                child: decode_child_pid_or_undefined(&fields[1]),
                info: fields[2].clone(),
            }),
            _ => Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(term),
            }),
        },
        _ => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Decode a `Child` field from a `start_child` reply: `pid()` -> `Some(Pid)`,
/// `undefined` atom -> `None`. Any other value is treated as `None` to remain
/// forward-compatible -- a new OTP shape would be exotic, but the caller sees
/// `Started { child: None }` rather than an error on unrecognised variants
/// only where the outer context is already `ok`.
fn decode_child_pid_or_undefined(t: &Term) -> Option<Pid> {
    match t {
        Term::Pid(p) => Some(p.clone()),
        Term::Atom(a) if a.as_str() == "undefined" => None,
        // Any other term in the Child slot of {ok, Child} is an unusual OTP
        // extension; treat as None (ignored child, forward-compat).
        _ => None,
    }
}

/// Decode the error payload from `{error, Reason}` in a `start_child` reply.
fn decode_start_child_error(reason: &Term) -> StartChildResult {
    match reason {
        Term::Atom(a) if a.as_str() == "already_present" => StartChildResult::AlreadyPresent,
        Term::Tuple(fields) if fields.len() == 2 => match &fields[0] {
            Term::Atom(a) if a.as_str() == "already_started" => StartChildResult::AlreadyStarted {
                child: decode_child_pid_or_undefined(&fields[1]),
            },
            _ => StartChildResult::StartError {
                reason: reason.clone(),
            },
        },
        _ => StartChildResult::StartError {
            reason: reason.clone(),
        },
    }
}

// ---------------------------------------------------------------------------
// restart_child / terminate_child / delete_child (destructive verbs)
// ---------------------------------------------------------------------------

/// Parse the reply from `supervisor:restart_child(SupRef, Id)`.
///
/// OTP returns `{ok, Pid} | {ok, Pid, Info} | {error, Reason}` where
/// Reason is `running | restarting | not_found | simple_one_for_one |
/// term()`. The `simple_one_for_one` arm fires for any `restart_child`
/// call against a `simple_one_for_one` supervisor
/// (`supervisor.erl:1113-1114`). The `term()` arm carries arbitrary
/// start-link error details for forward compat.
///
/// Reference: `lib/stdlib/src/supervisor.erl::restart_child/2`
/// (spec at lines 677-685).
pub fn parse_restart_child_reply(
    term: Term,
    call: &'static str,
) -> Result<RestartChildOk, SupervisorError> {
    match &term {
        Term::Tuple(fields) if fields.len() == 2 || fields.len() == 3 => {
            match (&fields[0], fields.len()) {
                (Term::Atom(a), 2) if a.as_str() == "ok" => match &fields[1] {
                    Term::Pid(p) => Ok(RestartChildOk {
                        pid: p.clone(),
                        info: None,
                    }),
                    _ => Err(SupervisorError::UnexpectedReply {
                        call,
                        term: Box::new(term),
                    }),
                },
                (Term::Atom(a), 3) if a.as_str() == "ok" => match &fields[1] {
                    Term::Pid(p) => Ok(RestartChildOk {
                        pid: p.clone(),
                        info: Some(fields[2].clone()),
                    }),
                    _ => Err(SupervisorError::UnexpectedReply {
                        call,
                        term: Box::new(term),
                    }),
                },
                (Term::Atom(a), 2) if a.as_str() == "error" => {
                    Err(SupervisorError::ChildMutationFailed {
                        call,
                        reason: decode_restart_child_reason(&fields[1]),
                    })
                }
                _ => Err(SupervisorError::UnexpectedReply {
                    call,
                    term: Box::new(term),
                }),
            }
        }
        _ => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Parse the reply from `supervisor:terminate_child(SupRef, Id)`.
///
/// OTP returns `ok | {error, not_found | simple_one_for_one}`.
///
/// Reference: `lib/stdlib/src/supervisor.erl::terminate_child/2`.
pub fn parse_terminate_child_reply(term: Term, call: &'static str) -> Result<(), SupervisorError> {
    match &term {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        Term::Tuple(fields) if fields.len() == 2 => match &fields[0] {
            Term::Atom(a) if a.as_str() == "error" => Err(SupervisorError::ChildMutationFailed {
                call,
                reason: decode_terminate_child_reason(&fields[1]),
            }),
            _ => Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(term),
            }),
        },
        _ => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Parse the reply from `supervisor:delete_child(SupRef, Id)`.
///
/// OTP returns `ok | {error, running | restarting | not_found |
/// simple_one_for_one}`.
///
/// Reference: `lib/stdlib/src/supervisor.erl::delete_child/2`.
pub fn parse_delete_child_reply(term: Term, call: &'static str) -> Result<(), SupervisorError> {
    match &term {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        Term::Tuple(fields) if fields.len() == 2 => match &fields[0] {
            Term::Atom(a) if a.as_str() == "error" => Err(SupervisorError::ChildMutationFailed {
                call,
                reason: decode_delete_child_reason(&fields[1]),
            }),
            _ => Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(term),
            }),
        },
        _ => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Parse the reply from `supervisor:get_callback_module(Pid)`.
///
/// OTP returns a bare `atom()` -- the callback module
/// (`lib/stdlib/src/supervisor.erl:917-929`). There is no `{ok, _}`
/// wrapper and no `undefined` case in the public contract: a non-
/// supervisor pid makes the peer-side `sys:get_status/1` fail, which
/// surfaces on this side as an RPC error, not as a decodeable reply.
/// Any non-atom reply is therefore `UnexpectedReply`.
pub fn parse_get_callback_module_reply(
    term: Term,
    call: &'static str,
) -> Result<Atom, SupervisorError> {
    match term {
        Term::Atom(module) => Ok(module),
        other => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

fn decode_restart_child_reason(t: &Term) -> ChildMutationReason {
    match t {
        Term::Atom(a) => match a.as_str() {
            "running" => ChildMutationReason::Running,
            "restarting" => ChildMutationReason::Restarting,
            "not_found" => ChildMutationReason::NotFound,
            // `restart_child` on a simple_one_for_one supervisor always
            // returns {error, simple_one_for_one} -- handle_call clause
            // at supervisor.erl:1113-1114 fires for any id. The atom is
            // in the documented Error type at supervisor.erl:683.
            "simple_one_for_one" => ChildMutationReason::SimpleOneForOne,
            _ => ChildMutationReason::Other(Box::new(t.clone())),
        },
        _ => ChildMutationReason::Other(Box::new(t.clone())),
    }
}

fn decode_terminate_child_reason(t: &Term) -> ChildMutationReason {
    match t {
        Term::Atom(a) => match a.as_str() {
            "not_found" => ChildMutationReason::NotFound,
            "simple_one_for_one" => ChildMutationReason::SimpleOneForOne,
            _ => ChildMutationReason::Other(Box::new(t.clone())),
        },
        _ => ChildMutationReason::Other(Box::new(t.clone())),
    }
}

fn decode_delete_child_reason(t: &Term) -> ChildMutationReason {
    match t {
        Term::Atom(a) => match a.as_str() {
            "running" => ChildMutationReason::Running,
            "restarting" => ChildMutationReason::Restarting,
            "not_found" => ChildMutationReason::NotFound,
            "simple_one_for_one" => ChildMutationReason::SimpleOneForOne,
            _ => ChildMutationReason::Other(Box::new(t.clone())),
        },
        _ => ChildMutationReason::Other(Box::new(t.clone())),
    }
}
