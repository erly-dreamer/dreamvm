//! Decoding of `sys` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_get_status_reply`]: decodes `{status, Pid, {module, Mod}, [SItem]}`.
//! - [`parse_get_state_reply`]: passes the raw state term through unchanged.
//! - [`parse_log_reply`]: decodes `ok` or `{ok, [system_event()]}`.
//! - [`parse_trace_reply`]: decodes `ok`.
//! - [`parse_get_log_reply`]: decodes `[system_event()]`.
//! - [`parse_statistics_reply`]: decodes `ok`, `{ok, no_statistics}`, or
//!   `{ok, [StatTuple]}`.
//! - [`parse_suspend_reply`]: decodes the bare `ok` from `sys:suspend/1`.
//! - [`parse_resume_reply`]: decodes the bare `ok` from `sys:resume/1`.
//! - [`parse_terminate_reply`]: decodes the bare `ok` from `sys:terminate/2`.
//! - [`parse_no_debug_reply`]: decodes the bare `ok` from `sys:no_debug/1`.
//! - [`parse_remove_reply`]: decodes the bare `ok` from `sys:remove/2`.
//! - [`parse_change_code_reply`]: decodes `ok` or `{error, Reason}` from
//!   `sys:change_code/4`.
//! - [`decode_datetime`]: decodes an OTP `calendar:datetime()` term.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{
    Term, TermDescription, describe_term, expect_nonneg_integer, expect_tuple_ref, term_to_u64,
};

use crate::sys::error::SysError;
use crate::sys::types::{DateTime, LogReply, Statistics, StatisticsReply, SysState, SysStatus};

// ---------------------------------------------------------------------------
// get_status
// ---------------------------------------------------------------------------

/// Parse the reply from `sys:get_status(Name)`.
///
/// OTP returns `{status, Pid, {module, Module}, [SItem]}` where `[SItem]`
/// is the positional 5-list `[PDict, SysState, Parent, Debug, Misc]`
/// constructed by `sys:get_status/5` (sys.erl lines 1005-1016).
///
/// Decodes:
/// - the outer 4-tuple shape (`status`, pid, `{module, atom}`, list);
/// - the 5-element items list by position;
/// - `SysState` atom (`running` -> `Running`, `suspended` -> `Suspended`);
/// - `pdict`, `debug`, and `misc` are preserved as opaque `Term`.
///
/// Returns `Err(SysError::UnexpectedReply)` when the outer shape is wrong.
/// Returns `Err(SysError::DecodeStatus)` when the items list length is wrong,
/// the `{module, Atom}` pair is malformed, `SysState` is unrecognised, or
/// the pid fields are not pids.
///
/// Reference: `lib/stdlib/src/sys.erl::get_status/5` lines 1005-1016.
pub fn parse_get_status_reply(mut term: Term, call: &'static str) -> Result<SysStatus, SysError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SysError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    // Outer shape: {status, Pid, {module, Module}, [SItem]}
    let Term::Tuple(outer) = &term else {
        return Err(SysError::UnexpectedReply {
            call,
            term: Box::new(term),
        });
    };
    if outer.len() != 4 {
        return Err(SysError::UnexpectedReply {
            call,
            term: Box::new(term),
        });
    }
    // outer[0] must be `status` atom
    match &outer[0] {
        Term::Atom(a) if a.as_str() == "status" => {}
        _ => {
            return Err(SysError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    }
    // outer[1] must be a pid
    let pid = match &outer[1] {
        Term::Pid(p) => p.clone(),
        _ => {
            return Err(SysError::DecodeStatus {
                call,
                got: describe_term(&outer[1]),
            });
        }
    };
    // outer[2] must be {module, Atom}
    let module = match &outer[2] {
        Term::Tuple(pair) if pair.len() == 2 => match (&pair[0], &pair[1]) {
            (Term::Atom(tag), Term::Atom(m)) if tag.as_str() == "module" => m.clone(),
            _ => {
                return Err(SysError::DecodeStatus {
                    call,
                    got: describe_term(&outer[2]),
                });
            }
        },
        _ => {
            return Err(SysError::DecodeStatus {
                call,
                got: describe_term(&outer[2]),
            });
        }
    };
    // outer[3] must be a 5-element proper list [PDict, SysState, Parent, Debug, Misc].
    // An improper list (non-Nil tail) is rejected rather than silently
    // truncated: OTP's `sys:get_status/5` constructs the items list with
    // a literal positional list (sys.erl lines 1005-1016), so an improper
    // tail signals corruption / a peer that is not OTP-faithful, not a
    // representation the codec should coerce.
    let items = match &outer[3] {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => {
            return Err(SysError::DecodeStatus {
                call,
                got: describe_term(&outer[3]),
            });
        }
    };
    if items.len() != 5 {
        return Err(SysError::DecodeStatus {
            call,
            got: describe_term(&outer[3]),
        });
    }
    let sys_state = decode_sys_state(&items[1], call)?;
    let parent = match &items[2] {
        Term::Pid(p) => p.clone(),
        _ => {
            return Err(SysError::DecodeStatus {
                call,
                got: describe_term(&items[2]),
            });
        }
    };

    // The input term is owned, so move the potentially deep opaque fields
    // out of the status list instead of cloning their complete term trees.
    let mut items = match &mut term {
        Term::Tuple(outer) => match &mut outer[3] {
            Term::List { elements, .. } => std::mem::take(elements).into_iter(),
            _ => unreachable!("status items shape was validated"),
        },
        _ => unreachable!("status outer shape was validated"),
    };
    let pdict = items.next().expect("validated five status items");
    let _sys_state = items.next().expect("validated five status items");
    let _parent = items.next().expect("validated five status items");
    let debug = items.next().expect("validated five status items");
    let misc = items.next().expect("validated five status items");

    Ok(SysStatus {
        pid,
        module,
        pdict,
        sys_state,
        parent,
        debug,
        misc,
    })
}

/// Decode the `SysState` atom from the items list.
fn decode_sys_state(term: &Term, call: &'static str) -> Result<SysState, SysError> {
    match term {
        Term::Atom(a) if a.as_str() == "running" => Ok(SysState::Running),
        Term::Atom(a) if a.as_str() == "suspended" => Ok(SysState::Suspended),
        _ => Err(SysError::DecodeStatus {
            call,
            got: describe_term(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// get_state
// ---------------------------------------------------------------------------

/// Parse the reply from `sys:get_state(Name)`.
///
/// `sys:get_state/1` unwraps `{ok, State} -> State` internally; rex returns
/// the bare `State` value. The decoder passes it through unchanged without
/// imposing any shape constraint. In particular, `{badrpc, Reason}` is a
/// legitimate state because OTP declares `State :: term()`.
///
/// The legacy rex protocol also represents remote call failures as
/// `{badrpc, Reason}`. Those two cases are indistinguishable on this wire
/// path, so state fidelity takes precedence and this decoder does not lift
/// `BadRpc`. Transport-level timeout and node-down failures still surface
/// from the blocking or Tokio RPC driver before this decoder is called.
///
/// Reference: `lib/stdlib/src/sys.erl::get_state/1` lines 338-345.
// erly-no-badrpc-check: State :: term() includes the legacy {badrpc, Reason} shape
pub fn parse_get_state_reply(term: Term, _call: &'static str) -> Result<Term, SysError> {
    Ok(term)
}

/// Parse the `ok` reply from `sys:trace/2,3`.
pub fn parse_trace_reply(term: Term, call: &'static str) -> Result<(), SysError> {
    parse_bare_ok_reply(term, call)
}

/// Parse the event list returned by `sys:get_log/1`.
///
/// The input is a debug structure, usually [`crate::sys::SysStatus::debug`].
/// Events remain opaque because OTP's `system_event()` includes an open term.
pub fn parse_get_log_reply(mut term: Term, call: &'static str) -> Result<Vec<Term>, SysError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SysError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &mut term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            Ok(std::mem::take(elements))
        }
        _ => Err(SysError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// suspend / resume
// ---------------------------------------------------------------------------

/// Parse the reply from `sys:suspend(Name)`.
///
/// OTP returns the bare atom `ok`. Anything else is a typed error -- the
/// decoder does not coerce other shapes into success.
///
/// Reference: `lib/stdlib/src/sys.erl::suspend/1`.
pub fn parse_suspend_reply(term: Term, call: &'static str) -> Result<(), SysError> {
    parse_bare_ok_reply(term, call)
}

/// Parse the reply from `sys:resume(Name)`.
///
/// OTP returns the bare atom `ok`. Anything else is a typed error.
///
/// Reference: `lib/stdlib/src/sys.erl::resume/1`.
pub fn parse_resume_reply(term: Term, call: &'static str) -> Result<(), SysError> {
    parse_bare_ok_reply(term, call)
}

fn parse_bare_ok_reply(mut term: Term, call: &'static str) -> Result<(), SysError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SysError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        _ => Err(SysError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// terminate / no_debug / remove
// ---------------------------------------------------------------------------

/// Parse the reply from `sys:terminate(Name, Reason)`.
///
/// OTP returns the bare atom `ok` unconditionally. Termination is
/// asynchronous: the reply confirms delivery of the terminate message, not
/// that the process has actually exited.
///
/// Reference: `lib/stdlib/src/sys.erl::terminate/2` spec, lines 547-551.
pub fn parse_terminate_reply(term: Term, call: &'static str) -> Result<(), SysError> {
    parse_bare_ok_reply(term, call)
}

/// Parse the reply from `sys:no_debug(Name)`.
///
/// OTP returns the bare atom `ok` unconditionally.
///
/// Reference: `lib/stdlib/src/sys.erl::no_debug/1` spec, lines 673-676.
pub fn parse_no_debug_reply(term: Term, call: &'static str) -> Result<(), SysError> {
    parse_bare_ok_reply(term, call)
}

/// Parse the reply from `sys:remove(Name, FuncOrFuncId)`.
///
/// OTP returns the bare atom `ok` unconditionally.
///
/// Reference: `lib/stdlib/src/sys.erl::remove/2` spec, lines 724-730.
pub fn parse_remove_reply(term: Term, call: &'static str) -> Result<(), SysError> {
    parse_bare_ok_reply(term, call)
}

// ---------------------------------------------------------------------------
// change_code
// ---------------------------------------------------------------------------

/// Parse the reply from `sys:change_code(Name, Module, OldVsn, Extra)`.
///
/// OTP returns `ok | {error, Reason}` (`Reason :: term()`, unclosed --
/// `Module:system_code_change/4` on the peer can return an arbitrary error
/// term). `ok` decodes to `Ok(())`; `{error, Reason}` decodes to
/// `Err(SysError::ChangeCodeFailed)` carrying the full reason term
/// verbatim. Any other shape surfaces as `UnexpectedReply`.
///
/// Reference: `lib/stdlib/src/sys.erl::change_code/4` spec, lines 517-524.
pub fn parse_change_code_reply(mut term: Term, call: &'static str) -> Result<(), SysError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SysError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "ok") {
        return Ok(());
    }
    if matches!(
        &term,
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "error")
    ) {
        let Term::Tuple(fields) = &mut term else {
            unreachable!("validated change_code error tuple");
        };
        let reason = fields.pop().expect("validated change_code error reason");
        return Err(SysError::ChangeCodeFailed {
            call,
            reason: Box::new(reason),
        });
    }
    Err(SysError::UnexpectedReply {
        call,
        term: Box::new(term),
    })
}

// ---------------------------------------------------------------------------
// log
// ---------------------------------------------------------------------------

/// Parse the reply from `sys:log(Name, Flag)`.
///
/// OTP returns:
/// - `ok` atom for `true`, `{true, N}`, `false`, `print` flags.
/// - `{ok, [system_event()]}` 2-tuple for the `get` flag.
///
/// Reference: `lib/stdlib/src/sys.erl::debug_cmd({log, ...}, ...)` clauses
/// (lines 1029-1046); the load-bearing `{log, get}` clause returning
/// `{ok, [system_event()]}` is at line 1040.
pub fn parse_log_reply(mut term: Term, call: &'static str) -> Result<LogReply, SysError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SysError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &mut term {
        Term::Atom(a) if a.as_str() == "ok" => return Ok(LogReply::Ok),
        Term::Tuple(fields) if fields.len() == 2 => {
            if let Term::Atom(tag) = &fields[0]
                && tag.as_str() == "ok"
                && let Some(events) = take_event_list(&mut fields[1])
            {
                return Ok(LogReply::Events(events));
            }
        }
        _ => {}
    }
    Err(SysError::UnexpectedReply {
        call,
        term: Box::new(term),
    })
}

/// Move the event list from `{ok, [system_event()]}`.
///
/// Rejects improper lists (non-Nil tail) rather than silently truncating
/// the tail: OTP returns the event log as a proper list of `system_event()`
/// terms, so an improper tail signals corruption or a peer whose reply
/// does not match the OTP wire shape.
fn take_event_list(term: &mut Term) -> Option<Vec<Term>> {
    match term {
        Term::Nil => Some(vec![]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            Some(std::mem::take(elements))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// DateTime
// ---------------------------------------------------------------------------

/// Decode an OTP `calendar:datetime()` term into a typed [`DateTime`].
///
/// OTP encodes `calendar:datetime()` as `{{Year, Month, Day}, {Hour, Min, Sec}}`
/// -- a 2-tuple where the first element is a 3-tuple for the date and the
/// second is a 3-tuple for the time (per `calendar.erl` type definitions for
/// `datetime()`, `date()`, and `time()`, stable across OTP 26.0+).
///
/// Validates:
/// - outer tuple arity 2, inner tuple arities 3 each;
/// - all six elements are non-negative integers (via `expect_nonneg_integer`);
/// - `month` 1-12, `day` 1-31, `hour` 0-23, `minute` 0-59, `second` 0-59.
///
/// Returns `Err(TermDescription)` on any shape or range violation so callers
/// can map the error to their crate-local typed error variant without
/// swallowing the diagnostic.
// erly-no-badrpc-check: shape helper, not a reply decoder. Returns
// TermDescription, not Result<_, SysError>; takes a borrowed Term that the
// caller has already extracted from the reply. The reply-level decoder
// (parse_statistics_reply) is the badrpc gate site.
pub fn decode_datetime(term: &Term) -> Result<DateTime, TermDescription> {
    let outer = expect_tuple_ref(term, 2)?;
    let date = expect_tuple_ref(&outer[0], 3)?;
    let time = expect_tuple_ref(&outer[1], 3)?;

    // `calendar:datetime()` declares `year() :: integer()` (unbounded;
    // calendar.erl line 170 models astronomical year numbering with year 0 =
    // 1 BCE). The reply this helper decodes carries a running-node wall-
    // clock time from `sys:statistics`, which is always a positive year on a
    // live system; rejecting negatives here narrows the decoded type to
    // `u16` without losing any value OTP would actually send for this call.
    // A generic `calendar:datetime()` decoder (one a tool builder might
    // reach for outside the `sys:statistics` reply) would need a signed
    // intermediate.
    let year = expect_nonneg_integer(&date[0])?;
    let month = expect_nonneg_integer(&date[1])?;
    let day = expect_nonneg_integer(&date[2])?;
    let hour = expect_nonneg_integer(&time[0])?;
    let minute = expect_nonneg_integer(&time[1])?;
    let second = expect_nonneg_integer(&time[2])?;

    // Range validation per calendar:datetime() / calendar:date() / calendar:time() types.
    // Each range failure surfaces the specific failing inner field via
    // describe_term so diagnostics name the bad value (e.g. month=13) rather
    // than re-describing the outer two-tuple.
    if !(1..=12).contains(&month) {
        return Err(describe_term(&date[1]));
    }
    if !(1..=31).contains(&day) {
        return Err(describe_term(&date[2]));
    }
    if hour > 23 {
        return Err(describe_term(&time[0]));
    }
    if minute > 59 {
        return Err(describe_term(&time[1]));
    }
    if second > 59 {
        return Err(describe_term(&time[2]));
    }

    // year is u64 from expect_nonneg_integer; u16 covers any practical
    // OTP-reported year (OTP won't report year > 65535).
    let year = u16::try_from(year).map_err(|_| describe_term(&date[0]))?;

    Ok(DateTime {
        year,
        month: month as u8,
        day: day as u8,
        hour: hour as u8,
        minute: minute as u8,
        second: second as u8,
    })
}

// ---------------------------------------------------------------------------
// statistics
// ---------------------------------------------------------------------------

/// Parse the reply from `sys:statistics(Name, Flag)`.
///
/// OTP returns:
/// - `ok` atom for the `true` and `false` flags.
/// - `{ok, no_statistics}` for `get` when stats are not enabled.
/// - `{ok, [StatTuple]}` for `get` when stats are enabled.
///
/// Unknown extra `{KeyAtom, Value}` entries in the statistics proplist are
/// silently tolerated. Malformed entries (non-tuples, wrong arity, non-atom
/// keys) and duplicate required keys surface as `DecodeStatistics`. Missing
/// required keys surface as `MissingStatisticsKey`.
///
/// Reference: `lib/stdlib/src/sys.erl::statistics/2` spec, lines 639-652.
pub fn parse_statistics_reply(
    mut term: Term,
    call: &'static str,
) -> Result<StatisticsReply, SysError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SysError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "ok" => return Ok(StatisticsReply::Ok),
        Term::Tuple(fields) if fields.len() == 2 => {
            if let Term::Atom(tag) = &fields[0]
                && tag.as_str() == "ok"
            {
                return decode_statistics_payload(&fields[1], call);
            }
        }
        _ => {}
    }
    Err(SysError::UnexpectedReply {
        call,
        term: Box::new(term),
    })
}

/// Decode the statistics payload: `no_statistics` atom or `[StatTuple]` list.
///
/// Rejects improper lists (non-Nil tail) rather than silently truncating
/// the tail: OTP's `sys:statistics/2 get` returns the typed
/// `[StatisticsTuple]` proplist (sys.erl `StatisticsTuple` type, lines
/// 639-650), so an improper tail signals corruption or a peer whose reply
/// does not match the OTP wire shape.
fn decode_statistics_payload(
    payload: &Term,
    call: &'static str,
) -> Result<StatisticsReply, SysError> {
    match payload {
        Term::Atom(a) if a.as_str() == "no_statistics" => Ok(StatisticsReply::NoStatistics),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            let stats = decode_statistics_proplist(elements, call)?;
            Ok(StatisticsReply::Stats(Box::new(stats)))
        }
        _ => Err(SysError::UnexpectedReply {
            call,
            term: Box::new(payload.clone()),
        }),
    }
}

/// Decode the five required keys from the statistics proplist.
fn decode_statistics_proplist(
    elements: &[Term],
    call: &'static str,
) -> Result<Statistics, SysError> {
    let mut start_time: Option<DateTime> = None;
    let mut current_time: Option<DateTime> = None;
    let mut reductions: Option<u64> = None;
    let mut messages_in: Option<u64> = None;
    let mut messages_out: Option<u64> = None;

    for item in elements {
        let Term::Tuple(pair) = item else {
            return Err(SysError::DecodeStatistics {
                call,
                got: describe_term(item),
            });
        };
        if pair.len() != 2 {
            return Err(SysError::DecodeStatistics {
                call,
                got: describe_term(item),
            });
        }
        let Term::Atom(key) = &pair[0] else {
            return Err(SysError::DecodeStatistics {
                call,
                got: describe_term(item),
            });
        };
        match key.as_str() {
            "start_time" => {
                if start_time.is_some() {
                    return Err(SysError::DecodeStatistics {
                        call,
                        got: describe_term(item),
                    });
                }
                start_time = Some(
                    decode_datetime(&pair[1])
                        .map_err(|got| SysError::DecodeStatistics { call, got })?,
                );
            }
            "current_time" => {
                if current_time.is_some() {
                    return Err(SysError::DecodeStatistics {
                        call,
                        got: describe_term(item),
                    });
                }
                current_time = Some(
                    decode_datetime(&pair[1])
                        .map_err(|got| SysError::DecodeStatistics { call, got })?,
                );
            }
            "reductions" => {
                if reductions.is_some() {
                    return Err(SysError::DecodeStatistics {
                        call,
                        got: describe_term(item),
                    });
                }
                reductions = term_to_u64(&pair[1]);
                if reductions.is_none() {
                    return Err(SysError::DecodeStatistics {
                        call,
                        got: describe_term(&pair[1]),
                    });
                }
            }
            "messages_in" => {
                if messages_in.is_some() {
                    return Err(SysError::DecodeStatistics {
                        call,
                        got: describe_term(item),
                    });
                }
                messages_in = term_to_u64(&pair[1]);
                if messages_in.is_none() {
                    return Err(SysError::DecodeStatistics {
                        call,
                        got: describe_term(&pair[1]),
                    });
                }
            }
            "messages_out" => {
                if messages_out.is_some() {
                    return Err(SysError::DecodeStatistics {
                        call,
                        got: describe_term(item),
                    });
                }
                messages_out = term_to_u64(&pair[1]);
                if messages_out.is_none() {
                    return Err(SysError::DecodeStatistics {
                        call,
                        got: describe_term(&pair[1]),
                    });
                }
            }
            _ => {} // unknown future `{Atom, Value}` pair; tolerated
        }
    }

    Ok(Statistics {
        start_time: start_time.ok_or(SysError::MissingStatisticsKey {
            call,
            key: "start_time",
        })?,
        current_time: current_time.ok_or(SysError::MissingStatisticsKey {
            call,
            key: "current_time",
        })?,
        reductions: reductions.ok_or(SysError::MissingStatisticsKey {
            call,
            key: "reductions",
        })?,
        messages_in: messages_in.ok_or(SysError::MissingStatisticsKey {
            call,
            key: "messages_in",
        })?,
        messages_out: messages_out.ok_or(SysError::MissingStatisticsKey {
            call,
            key: "messages_out",
        })?,
    })
}
