//! ETF / `Term` parser and shape classifier.

use erly_etf::{Term, describe_term, term_to_u64};
use erly_symbols::Atom;

use crate::msacc::error::MsaccError;
use crate::msacc::types::{
    MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType,
};

pub(crate) fn parse_term_inner(mut term: Term) -> Result<MsaccData, MsaccError> {
    let elements = match &mut term {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(MsaccError::InvalidShape {
                    detail: "top-level list is improper".to_string(),
                });
            }
            std::mem::take(elements)
        }
        other => {
            return Err(MsaccError::InvalidShape {
                detail: format!("top-level term is not a list: {}", describe_term(other)),
            });
        }
    };

    let mut threads = Vec::with_capacity(elements.len());
    let mut declared_kind: Option<MsaccKind> = None;

    for thread_term in elements {
        let (kind, thread) = decode_thread(thread_term)?;
        match declared_kind {
            None => declared_kind = Some(kind),
            Some(prev) if prev == kind => {}
            Some(prev) => {
                return Err(MsaccError::InvalidShape {
                    detail: format!(
                        "heterogeneous thread list: declared kind {prev:?} then encountered {kind:?}"
                    ),
                });
            }
        }
        threads.push(thread);
    }

    Ok(MsaccData {
        // Empty input: no kind to disambiguate; default to Data.
        // The parser does not invent thread entries.
        kind: declared_kind.unwrap_or(MsaccKind::Data),
        threads,
    })
}

/// Decode one thread map. Returns the kind for cross-checking and
/// the typed thread.
fn decode_thread(mut term: Term) -> Result<(MsaccKind, MsaccThread), MsaccError> {
    let pairs = match &mut term {
        Term::Map(pairs) => std::mem::take(pairs),
        other => {
            return Err(MsaccError::InvalidShape {
                detail: format!("thread entry is not a map: {}", describe_term(other)),
            });
        }
    };

    let mut kind: Option<MsaccKind> = None;
    let mut thread_type: Option<MsaccThreadType> = None;
    // `id` is optional: msacc:stats(type, Data) strips it via
    // maps:remove(id, M0) at msacc.erl:443,469.  Per-thread entries from
    // msacc:stats/0 and realtime/runtime aggregation always carry an `id`.
    let mut id: Option<u32> = None;
    let mut counters_term: Option<Term> = None;
    let mut system_percent: Option<f64> = None;

    for (k, v) in pairs {
        let Term::Atom(key_atom) = &k else {
            return Err(MsaccError::InvalidShape {
                detail: format!("thread map key is not an atom: {}", describe_term(&k)),
            });
        };
        match key_atom.as_str() {
            "$type" => kind = Some(decode_kind(v)?),
            "type" => thread_type = Some(decode_thread_type(v)?),
            "id" => {
                id = Some(decode_u32(&v, "thread.id")?);
            }
            "counters" => counters_term = Some(v),
            "system" => {
                system_percent = Some(decode_float(&v, "thread.system")?);
            }
            other => {
                return Err(MsaccError::InvalidShape {
                    detail: format!("thread map contains unknown key: {other}"),
                });
            }
        }
    }

    let kind = kind.ok_or_else(|| MsaccError::InvalidShape {
        detail: "thread map missing `$type` key".to_string(),
    })?;
    let thread_type = thread_type.ok_or_else(|| MsaccError::InvalidShape {
        detail: "thread map missing `type` key".to_string(),
    })?;
    // `id` is `Option<u32>`: None for type-merged threads, Some for per-thread.
    let counters_term = counters_term.ok_or_else(|| MsaccError::InvalidShape {
        detail: "thread map missing `counters` key".to_string(),
    })?;

    let counters = decode_counters(counters_term, kind)?;

    // `system` is required for Stats and forbidden for Data. OTP only
    // grows the key in `get_thread_perc/2`, which flips `'$type'` to
    // `msacc_stats` in the same map update (msacc.erl), so a `msacc_data`
    // map carrying `system` is a shape OTP cannot emit.
    let system_percent = match (kind, system_percent) {
        (MsaccKind::Stats, Some(pct)) => Some(pct),
        (MsaccKind::Stats, None) => {
            return Err(MsaccError::InvalidShape {
                detail: "msacc_stats thread map missing `system` key".to_string(),
            });
        }
        (MsaccKind::Data, None) => None,
        (MsaccKind::Data, Some(_)) => {
            return Err(MsaccError::InvalidShape {
                detail: "msacc_data thread map carries a `system` key".to_string(),
            });
        }
    };

    Ok((
        kind,
        MsaccThread {
            thread_type,
            id,
            system_percent,
            counters,
        },
    ))
}

fn decode_kind(term: Term) -> Result<MsaccKind, MsaccError> {
    let a = atom_or_err(term, "$type")?;
    match a.as_str() {
        "msacc_data" => Ok(MsaccKind::Data),
        "msacc_stats" => Ok(MsaccKind::Stats),
        other => Err(MsaccError::InvalidShape {
            detail: format!("unknown msacc `$type` atom: {other}"),
        }),
    }
}

fn decode_thread_type(term: Term) -> Result<MsaccThreadType, MsaccError> {
    let a = atom_or_err(term, "type")?;
    match a.as_str() {
        "aux" => Ok(MsaccThreadType::Aux),
        "async" => Ok(MsaccThreadType::Async),
        "dirty_cpu_scheduler" => Ok(MsaccThreadType::DirtyCpuScheduler),
        "dirty_io_scheduler" => Ok(MsaccThreadType::DirtyIoScheduler),
        "poll" => Ok(MsaccThreadType::Poll),
        "scheduler" => Ok(MsaccThreadType::Scheduler),
        other => Err(MsaccError::InvalidShape {
            detail: format!("unknown msacc thread type: {other}"),
        }),
    }
}

fn decode_counters(
    mut term: Term,
    kind: MsaccKind,
) -> Result<Vec<(MsaccState, MsaccCounter)>, MsaccError> {
    let pairs = match &mut term {
        Term::Map(pairs) => std::mem::take(pairs),
        other => {
            return Err(MsaccError::InvalidShape {
                detail: format!("counters value is not a map: {}", describe_term(other)),
            });
        }
    };

    let mut out = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let Term::Atom(key_atom) = &k else {
            return Err(MsaccError::InvalidShape {
                detail: format!("counters map key is not an atom: {}", describe_term(&k)),
            });
        };
        let state = decode_state(key_atom)?;
        let counter = match kind {
            MsaccKind::Data => decode_data_counter(v)?,
            MsaccKind::Stats => decode_stats_counter(v)?,
        };
        out.push((state, counter));
    }
    Ok(out)
}

fn decode_state(atom: &Atom) -> Result<MsaccState, MsaccError> {
    match atom.as_str() {
        "alloc" => Ok(MsaccState::Alloc),
        "aux" => Ok(MsaccState::Aux),
        "bif" => Ok(MsaccState::Bif),
        "busy_wait" => Ok(MsaccState::BusyWait),
        "check_io" => Ok(MsaccState::CheckIo),
        "emulator" => Ok(MsaccState::Emulator),
        "ets" => Ok(MsaccState::Ets),
        "gc" => Ok(MsaccState::Gc),
        // Wire atom is "gc_full" (erl_msacc.h:119); not the type-spec's "gc_fullsweep".
        "gc_full" => Ok(MsaccState::GcFullsweep),
        "nif" => Ok(MsaccState::Nif),
        "other" => Ok(MsaccState::Other),
        "port" => Ok(MsaccState::Port),
        "send" => Ok(MsaccState::Send),
        "sleep" => Ok(MsaccState::Sleep),
        "timers" => Ok(MsaccState::Timers),
        other => Err(MsaccError::InvalidShape {
            detail: format!("unknown msacc state: {other}"),
        }),
    }
}

fn decode_data_counter(term: Term) -> Result<MsaccCounter, MsaccError> {
    // Standard build: bare integer (microseconds-since-reset).
    // ERTS_MSACC_STATE_COUNTERS build: {PerfCount, StateCount} 2-tuple
    // (erl_msacc.c:191-194; OTP converts PerfCount to us at msacc.erl:308-312).
    match term {
        Term::Tuple(ref elems) if elems.len() == 2 => {
            let us = term_to_u64(&elems[0]).ok_or_else(|| MsaccError::InvalidInteger {
                field: "counter.us",
                detail: format!(
                    "perf_counter tuple: first element not a non-negative integer: {}",
                    describe_term(&elems[0])
                ),
            })?;
            let count = term_to_u64(&elems[1]).ok_or_else(|| MsaccError::InvalidInteger {
                field: "counter.count",
                detail: format!(
                    "perf_counter tuple: second element not a non-negative integer: {}",
                    describe_term(&elems[1])
                ),
            })?;
            Ok(MsaccCounter::MicrosecondsWithCount { us, count })
        }
        ref bare => {
            let n = term_to_u64(bare).ok_or_else(|| MsaccError::InvalidInteger {
                field: "counter.us",
                detail: format!("not a non-negative integer: {}", describe_term(bare)),
            })?;
            Ok(MsaccCounter::Microseconds(n))
        }
    }
}

fn decode_stats_counter(mut term: Term) -> Result<MsaccCounter, MsaccError> {
    let pairs = match &mut term {
        Term::Map(pairs) => std::mem::take(pairs),
        other => {
            return Err(MsaccError::InvalidShape {
                detail: format!("stats counter is not a map: {}", describe_term(other)),
            });
        }
    };

    let mut thread: Option<f64> = None;
    let mut system: Option<f64> = None;
    // `cnt` is a state-transition count emitted when OTP is compiled with
    // ERTS_MSACC_STATE_COUNTERS (msacc.erl:427-434).  Standard builds omit it.
    let mut cnt: Option<u64> = None;
    for (k, v) in pairs {
        let Term::Atom(key_atom) = &k else {
            return Err(MsaccError::InvalidShape {
                detail: format!(
                    "stats counter map key is not an atom: {}",
                    describe_term(&k)
                ),
            });
        };
        match key_atom.as_str() {
            "thread" => thread = Some(decode_float(&v, "counter.thread")?),
            "system" => system = Some(decode_float(&v, "counter.system")?),
            "cnt" => {
                cnt = Some(term_to_u64(&v).ok_or_else(|| MsaccError::InvalidInteger {
                    field: "counter.cnt",
                    detail: format!(
                        "cnt value is not a non-negative integer: {}",
                        describe_term(&v)
                    ),
                })?);
            }
            other => {
                return Err(MsaccError::InvalidShape {
                    detail: format!("stats counter map contains unknown key: {other}"),
                });
            }
        }
    }

    let thread = thread.ok_or_else(|| MsaccError::InvalidShape {
        detail: "stats counter missing `thread` key".to_string(),
    })?;
    let system = system.ok_or_else(|| MsaccError::InvalidShape {
        detail: "stats counter missing `system` key".to_string(),
    })?;
    match cnt {
        Some(count) => Ok(MsaccCounter::PercentWithCount {
            thread,
            system,
            count,
        }),
        None => Ok(MsaccCounter::Percent { thread, system }),
    }
}

fn atom_or_err(term: Term, field: &str) -> Result<Atom, MsaccError> {
    match &term {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(MsaccError::InvalidShape {
            detail: format!("{field} is not an atom: {}", describe_term(other)),
        }),
    }
}

fn decode_u32(term: &Term, field: &'static str) -> Result<u32, MsaccError> {
    let n = term_to_u64(term).ok_or_else(|| MsaccError::InvalidInteger {
        field,
        detail: format!("not a non-negative integer: {}", describe_term(term)),
    })?;
    u32::try_from(n).map_err(|_| MsaccError::InvalidInteger {
        field,
        detail: format!("value {n} exceeds u32::MAX"),
    })
}

fn decode_float(term: &Term, field: &'static str) -> Result<f64, MsaccError> {
    match term {
        Term::Float(f) => Ok(f.value()),
        // Allow integer floats since Erlang prints `0` not `0.0` in
        // some places and a probe writer may have round-tripped one.
        Term::SmallInteger(n) => Ok(f64::from(*n)),
        Term::Integer(n) => Ok(f64::from(*n)),
        other => Err(MsaccError::InvalidFloat {
            field,
            detail: format!("not a float: {}", describe_term(other)),
        }),
    }
}
