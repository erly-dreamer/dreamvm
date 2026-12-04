//! Decoding of `supervisor` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_which_children_reply`]: decodes `which_children/1` list of 4-tuples.
//! - [`parse_which_child_reply`]: decodes `which_child/2` ok/not-found reply.
//! - [`parse_count_children_reply`]: decodes `count_children/1` proplist.
//! - [`parse_get_childspec_reply`]: decodes `get_childspec/2` ok/error.
//!
//! All three BIFs have distinct wire shapes; no decoder aliasing.
//! The `{error, not_found}` reply from `get_childspec` maps to `Ok(None)`,
//! not an error.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{Term, describe_term, term_to_u64};
use erly_symbols::{Atom, Pid};

use crate::supervisor::error::SupervisorError;
use crate::supervisor::types::{
    ChildCounts, ChildInfo, ChildModules, ChildMutationReason, ChildSpecValidation, ChildState,
    ChildType, RestartChildOk, StartChildResult,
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
/// - `Id` is preserved verbatim as a `Term`. The atom `undefined` appears
///   in two cases: `simple_one_for_one` supervisors use it automatically
///   as a sentinel, and standard supervisors may use it when a child spec
///   sets `id := undefined`. From the wire alone these are indistinguishable;
///   callers needing to distinguish them should query the supervisor's
///   `restart_strategy` separately.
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
    mut term: Term,
    call: &'static str,
) -> Result<Vec<ChildInfo>, SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elements = match &mut term {
        Term::Nil => return Ok(vec![]),
        // An improper tail would silently drop child entries, so the reply
        // must be a complete proper list.
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    };

    elements
        .into_iter()
        .map(|elem| decode_child_tuple(elem, call))
        .collect()
}

/// Parse the reply from `supervisor:which_child(SupRef, Id)`.
///
/// Maps `{ok, {Id, Child, Type, Modules}}` to `Some(ChildInfo)` and
/// `{error, not_found}` to `None`. The child tuple uses the same typed
/// representation as [`parse_which_children_reply`].
///
/// A simple_one_for_one supervisor answers a non-pid `Id` with
/// `{error, simple_one_for_one}` (`supervisor.erl` handle_call arm at
/// lines 1182-1185); that documented strategy error surfaces as
/// `SupervisorError::ChildMutationFailed` with
/// [`ChildMutationReason::SimpleOneForOne`], not as a wire-shape mismatch.
///
/// This query is available on OTP 28 and later.
pub fn parse_which_child_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Option<ChildInfo>, SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    // `{ok, {Id, Child, Type, Modules}}`: the child tuple is a term subtree,
    // so it moves out rather than being cloned.
    let term = match take_tagged_value(term, "ok") {
        Ok(child) => return decode_child_tuple(child, call).map(Some),
        Err(term) => term,
    };
    match &term {
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "error")
                && matches!(&fields[1], Term::Atom(atom) if atom.as_str() == "not_found") =>
        {
            Ok(None)
        }
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "error")
                && matches!(&fields[1], Term::Atom(atom) if atom.as_str() == "simple_one_for_one") =>
        {
            Err(SupervisorError::ChildMutationFailed {
                call,
                reason: ChildMutationReason::SimpleOneForOne,
            })
        }
        _ => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Parse `supervisor:check_childspecs/1,2`.
pub fn parse_check_childspecs_reply(
    mut term: Term,
    call: &'static str,
) -> Result<ChildSpecValidation, SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "ok") {
        return Ok(ChildSpecValidation::Valid);
    }
    // `{error, Reason}`: `Reason` is an arbitrary term subtree describing the
    // rejected childspec, so it moves out rather than being cloned.
    match take_tagged_value(term, "error") {
        Ok(reason) => Ok(ChildSpecValidation::Invalid { reason }),
        Err(term) => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Decode one `{Id, Child, Type, Modules}` tuple from `which_children`.
fn decode_child_tuple(mut elem: Term, call: &'static str) -> Result<ChildInfo, SupervisorError> {
    let (child, child_type, modules) = match &elem {
        Term::Tuple(fields) if fields.len() == 4 => (
            decode_child_state(&fields[1], call, &elem)?,
            decode_child_type(&fields[2], call, &elem)?,
            decode_child_modules(&fields[3], call, &elem)?,
        ),
        _ => {
            return Err(SupervisorError::DecodeChild {
                call,
                got: describe_term(&elem),
            });
        }
    };
    let Term::Tuple(fields) = &mut elem else {
        unreachable!("tuple shape validated above");
    };
    let id = std::mem::replace(&mut fields[0], Term::Nil);

    Ok(ChildInfo {
        id,
        child,
        child_type,
        modules,
    })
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
        // A truncated static list would misreport the callback module set,
        // so the list must be proper.
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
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
/// required keys is absent. Returns
/// `Err(SupervisorError::MalformedCountValue)` if a known key is present
/// but its value is not a non-negative integer. Returns
/// `Err(SupervisorError::UnexpectedReply)` for non-tuple entries or
/// entries whose key field is not an atom.
///
/// Reference: `lib/stdlib/src/supervisor.erl::handle_call(count_children, ...)`
/// lines 1213-1235.
pub fn parse_count_children_reply(
    mut term: Term,
    call: &'static str,
) -> Result<ChildCounts, SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elements = match &mut term {
        // An improper tail could hide a counter entry, so the reply must be
        // a complete proper list.
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        // OTP never returns an empty list for `count_children` (always 4
        // entries), but handle it so the right error is `MissingCountKey`
        // rather than `UnexpectedReply`.
        Term::Nil => vec![],
        _ => {
            return Err(SupervisorError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    };

    let mut specs: Option<u64> = None;
    let mut active: Option<u64> = None;
    let mut supervisors: Option<u64> = None;
    let mut workers: Option<u64> = None;

    for item in elements {
        // Extract key and value term from the item, surfacing UnexpectedReply
        // for any shape that is not a 2-tuple with an atom key.
        let (key, value_term) = match &item {
            Term::Tuple(pair) if pair.len() == 2 => match &pair[0] {
                Term::Atom(atom) => (atom.as_str(), &pair[1]),
                _ => {
                    return Err(SupervisorError::UnexpectedReply {
                        call,
                        term: Box::new(item),
                    });
                }
            },
            _ => {
                return Err(SupervisorError::UnexpectedReply {
                    call,
                    term: Box::new(item),
                });
            }
        };
        let key: &'static str = match key {
            "specs" => "specs",
            "active" => "active",
            "supervisors" => "supervisors",
            "workers" => "workers",
            _ => continue,
        };
        // First occurrence wins (OTP's proplist lookup convention selects
        // the first matching property), and a filled slot is skipped
        // BEFORE the duplicate's value is decoded: a later row with an
        // invalid value must not fail a reply whose counter was already
        // decoded.
        let slot_filled = match key {
            "specs" => specs.is_some(),
            "active" => active.is_some(),
            "supervisors" => supervisors.is_some(),
            _ => workers.is_some(),
        };
        if slot_filled {
            continue;
        }
        let value =
            extract_nonneg_int(value_term).ok_or_else(|| SupervisorError::MalformedCountValue {
                call,
                key,
                got: describe_term(value_term),
            })?;
        match key {
            "specs" => specs = Some(value),
            "active" => active = Some(value),
            "supervisors" => supervisors = Some(value),
            _ => workers = Some(value),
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
/// Delegates to [`erly_etf::term_to_u64`] which handles all three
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
    mut term: Term,
    call: &'static str,
) -> Result<Option<Term>, SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    if matches!(
        &term,
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "ok")
    ) {
        let Term::Tuple(fields) = &mut term else {
            unreachable!("validated get_childspec success tuple");
        };
        return Ok(Some(
            fields.pop().expect("validated get_childspec spec field"),
        ));
    }
    if matches!(
        &term,
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "error")
                && matches!(&fields[1], Term::Atom(atom) if atom.as_str() == "not_found")
    ) {
        return Ok(None);
    }
    Err(SupervisorError::UnexpectedReply {
        call,
        term: Box::new(term),
    })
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
    mut term: Term,
    call: &'static str,
) -> Result<StartChildResult, SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }

    enum Shape {
        Started(Option<Pid>),
        StartedWithInfo(Option<Pid>),
        Error,
        Unexpected,
    }

    let shape = match &term {
        Term::Tuple(fields) if fields.len() == 2 => match &fields[0] {
            Term::Atom(atom) if atom.as_str() == "ok" => {
                decode_child_pid_or_undefined(&fields[1]).map_or(Shape::Unexpected, Shape::Started)
            }
            Term::Atom(atom) if atom.as_str() == "error" => Shape::Error,
            _ => Shape::Unexpected,
        },
        Term::Tuple(fields) if fields.len() == 3 => match &fields[0] {
            Term::Atom(atom) if atom.as_str() == "ok" => decode_child_pid_or_undefined(&fields[1])
                .map_or(Shape::Unexpected, Shape::StartedWithInfo),
            _ => Shape::Unexpected,
        },
        _ => Shape::Unexpected,
    };

    match shape {
        Shape::Started(child) => Ok(StartChildResult::Started { child }),
        Shape::StartedWithInfo(child) => {
            let Term::Tuple(fields) = &mut term else {
                unreachable!("validated start_child info tuple");
            };
            let info = fields.pop().expect("validated start_child info field");
            Ok(StartChildResult::StartedWithInfo { child, info })
        }
        Shape::Error => {
            let Term::Tuple(fields) = &mut term else {
                unreachable!("validated start_child error tuple");
            };
            let reason = fields.pop().expect("validated start_child error reason");
            decode_start_child_error(reason, call)
        }
        Shape::Unexpected => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Decode a `Child` field from a `start_child` reply.
///
/// OTP's `startchild_ret()` makes the `Child` slot a closed type: `pid()` or
/// the atom `undefined` (the ignore case), nothing else. So `pid() ->
/// Some(Some(Pid))`, `undefined -> Some(None)`, and ANY other term ->
/// `None` -- a wire shape with no OTP contract, which the caller must surface
/// as `UnexpectedReply` rather than fabricate an ignore-case `child: None`
/// (resilience: no coercion at a format boundary).
fn decode_child_pid_or_undefined(t: &Term) -> Option<Option<Pid>> {
    match t {
        Term::Pid(p) => Some(Some(p.clone())),
        Term::Atom(a) if a.as_str() == "undefined" => Some(None),
        _ => None,
    }
}

/// Decode the error payload from `{error, Reason}` in a `start_child` reply.
fn decode_start_child_error(
    reason: Term,
    call: &'static str,
) -> Result<StartChildResult, SupervisorError> {
    if matches!(&reason, Term::Atom(atom) if atom.as_str() == "already_present") {
        return Ok(StartChildResult::AlreadyPresent);
    }
    if let Term::Tuple(fields) = &reason {
        if fields.len() == 2
            && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "already_started")
        {
            // Only the complete known shape (`Child` is a `pid()` or
            // `undefined`) classifies as `AlreadyStarted`. OTP forwards the
            // start function's error reason verbatim, so an
            // `{already_started, Other}` tuple is an opaque callback reason
            // that falls through to `StartError` with the reason preserved --
            // not a wire violation.
            if let Some(child) = decode_child_pid_or_undefined(&fields[1]) {
                return Ok(StartChildResult::AlreadyStarted { child });
            }
        }
    }
    Ok(StartChildResult::StartError { reason })
}

// ---------------------------------------------------------------------------
// restart_child / terminate_child / delete_child (destructive verbs)
// ---------------------------------------------------------------------------

/// Parse the reply from `supervisor:restart_child(SupRef, Id)`.
///
/// OTP returns `{ok, Child} | {ok, Child, Info} | {error, Reason}` where
/// `Child :: 'undefined' | pid()` (`supervisor.erl::child/0` at line 341)
/// and Reason is `running | restarting | not_found | simple_one_for_one |
/// term()`. The `undefined` case mirrors `start_child`: the supervisor
/// reuses `handle_do_start_child_i_result` for restart, which maps
/// `ignore` -> `{ok, undefined}` (`supervisor.erl:1049-1054`); the
/// `handle_call({restart_child, ...}, ...)` arm at lines 1116-1122
/// forwards `{ok, Pid}` / `{ok, Pid, Extra}` without an `is_pid` guard.
/// The `simple_one_for_one` error arm fires for any `restart_child`
/// call against a `simple_one_for_one` supervisor
/// (`supervisor.erl:1113-1114`). The `term()` arm carries arbitrary
/// start-link error details for forward compat.
///
/// Mapping:
/// - `{ok, pid()}` -> `RestartChildOk { child: Some(pid), info: None }`
/// - `{ok, undefined}` -> `RestartChildOk { child: None, info: None }`
/// - `{ok, pid(), Info}` -> `RestartChildOk { child: Some(pid), info: Some(Info) }`
/// - `{ok, undefined, Info}` -> `RestartChildOk { child: None, info: Some(Info) }`
/// - Any other shape in the `Child` slot -> `Err(UnexpectedReply)`
///
/// Reference: `lib/stdlib/src/supervisor.erl::restart_child/2`
/// (spec at lines 677-685).
pub fn parse_restart_child_reply(
    mut term: Term,
    call: &'static str,
) -> Result<RestartChildOk, SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }

    enum Shape {
        Restarted { child: Option<Pid>, has_info: bool },
        Error,
        Unexpected,
    }

    let shape = match &term {
        Term::Tuple(fields) if fields.len() == 2 || fields.len() == 3 => {
            match (&fields[0], fields.len()) {
                (Term::Atom(atom), len) if atom.as_str() == "ok" => {
                    decode_child_pid_or_undefined(&fields[1]).map_or(Shape::Unexpected, |child| {
                        Shape::Restarted {
                            child,
                            has_info: len == 3,
                        }
                    })
                }
                (Term::Atom(atom), 2) if atom.as_str() == "error" => Shape::Error,
                _ => Shape::Unexpected,
            }
        }
        _ => Shape::Unexpected,
    };

    match shape {
        Shape::Restarted { child, has_info } => {
            let info = if has_info {
                let Term::Tuple(fields) = &mut term else {
                    unreachable!("validated restart_child info tuple");
                };
                Some(fields.pop().expect("validated restart_child info field"))
            } else {
                None
            };
            Ok(RestartChildOk { child, info })
        }
        Shape::Error => {
            let Term::Tuple(fields) = &mut term else {
                unreachable!("validated restart_child error tuple");
            };
            let reason = fields.pop().expect("validated restart_child error reason");
            Err(SupervisorError::ChildMutationFailed {
                call,
                reason: decode_restart_child_reason(reason),
            })
        }
        Shape::Unexpected => Err(SupervisorError::UnexpectedReply {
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
pub fn parse_terminate_child_reply(
    mut term: Term,
    call: &'static str,
) -> Result<(), SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    if matches!(&term, Term::Atom(a) if a.as_str() == "ok") {
        return Ok(());
    }
    match take_tagged_value(term, "error") {
        Ok(reason) => Err(SupervisorError::ChildMutationFailed {
            call,
            reason: decode_terminate_child_reason(reason),
        }),
        Err(term) => Err(SupervisorError::UnexpectedReply {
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
pub fn parse_delete_child_reply(mut term: Term, call: &'static str) -> Result<(), SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    if matches!(&term, Term::Atom(a) if a.as_str() == "ok") {
        return Ok(());
    }
    match take_tagged_value(term, "error") {
        Ok(reason) => Err(SupervisorError::ChildMutationFailed {
            call,
            reason: decode_delete_child_reason(reason),
        }),
        Err(term) => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Parse the reply from `supervisor:stop/1,3`.
///
/// OTP returns the atom `ok` after the supervisor and its process tree have
/// stopped. RPC failures are lifted before reply-shape validation.
pub fn parse_stop_reply(mut term: Term, call: &'static str) -> Result<(), SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(atom) if atom.as_str() == "ok" => Ok(()),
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
    mut term: Term,
    call: &'static str,
) -> Result<Atom, SupervisorError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SupervisorError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(module) => Ok(module.clone()),
        _ => Err(SupervisorError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

fn decode_restart_child_reason(term: Term) -> ChildMutationReason {
    match &term {
        Term::Atom(a) => match a.as_str() {
            "running" => ChildMutationReason::Running,
            "restarting" => ChildMutationReason::Restarting,
            "not_found" => ChildMutationReason::NotFound,
            // `restart_child` on a simple_one_for_one supervisor always
            // returns {error, simple_one_for_one} -- handle_call clause
            // at supervisor.erl:1113-1114 fires for any id. The atom is
            // in the documented Error type at supervisor.erl:683.
            "simple_one_for_one" => ChildMutationReason::SimpleOneForOne,
            _ => ChildMutationReason::Other(Box::new(term)),
        },
        _ => ChildMutationReason::Other(Box::new(term)),
    }
}

fn decode_terminate_child_reason(term: Term) -> ChildMutationReason {
    match &term {
        Term::Atom(a) => match a.as_str() {
            "not_found" => ChildMutationReason::NotFound,
            "simple_one_for_one" => ChildMutationReason::SimpleOneForOne,
            _ => ChildMutationReason::Other(Box::new(term)),
        },
        _ => ChildMutationReason::Other(Box::new(term)),
    }
}

fn decode_delete_child_reason(term: Term) -> ChildMutationReason {
    match &term {
        Term::Atom(a) => match a.as_str() {
            "running" => ChildMutationReason::Running,
            "restarting" => ChildMutationReason::Restarting,
            "not_found" => ChildMutationReason::NotFound,
            "simple_one_for_one" => ChildMutationReason::SimpleOneForOne,
            _ => ChildMutationReason::Other(Box::new(term)),
        },
        _ => ChildMutationReason::Other(Box::new(term)),
    }
}

/// Take the value out of an owned `{Tag, Value}` reply tuple, or hand the
/// whole term back when the shape does not match.
///
/// `Term`'s manual `Drop` blocks destructuring an owned term (E0509), so the
/// value moves out via a field-level `pop` through `&mut`. `erly-etf`'s
/// `into_tuple` is the wrong fit here: every caller's mismatch path needs the
/// original term for `SupervisorError::UnexpectedReply`, not a
/// `TermDescription`. Checking the shape on a shared borrow first keeps the
/// `&mut` confined to the arm that actually moves something.
fn take_tagged_value(mut term: Term, tag: &str) -> Result<Term, Term> {
    let tagged = matches!(&term, Term::Tuple(fields)
        if fields.len() == 2
            && matches!(&fields[0], Term::Atom(a) if a.as_str() == tag));
    if !tagged {
        return Err(term);
    }
    let Term::Tuple(fields) = &mut term else {
        unreachable!("checked as a tuple above");
    };
    Ok(fields.pop().expect("checked as arity 2"))
}
