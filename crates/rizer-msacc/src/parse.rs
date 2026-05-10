//! ETF / `Term` parser and shape classifier.

use rizer_etf::{Sign, Term};
use rizer_symbols::Atom;

use crate::error::MsaccError;
use crate::types::{MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType};

pub(crate) fn parse_term_inner(term: Term) -> Result<MsaccData, MsaccError> {
    let elements = match term {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(MsaccError::InvalidShape {
                    detail: "top-level list is improper".to_string(),
                });
            }
            elements
        }
        other => {
            return Err(MsaccError::InvalidShape {
                detail: format!("top-level term is not a list: {other:?}"),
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
fn decode_thread(term: Term) -> Result<(MsaccKind, MsaccThread), MsaccError> {
    let pairs = match term {
        Term::Map(pairs) => pairs,
        other => {
            return Err(MsaccError::InvalidShape {
                detail: format!("thread entry is not a map: {other:?}"),
            });
        }
    };

    let mut kind: Option<MsaccKind> = None;
    let mut thread_type: Option<MsaccThreadType> = None;
    let mut id: Option<u32> = None;
    let mut counters_term: Option<Term> = None;
    let mut system_percent: Option<f64> = None;

    for (k, v) in pairs {
        let Term::Atom(key_atom) = k else {
            return Err(MsaccError::InvalidShape {
                detail: format!("thread map key is not an atom: {k:?}"),
            });
        };
        match key_atom.as_str() {
            "$type" => kind = Some(decode_kind(v)?),
            "type" => thread_type = Some(decode_thread_type(v)?),
            "id" => id = Some(decode_u32(&v, "thread.id")?),
            "counters" => counters_term = Some(v),
            "system" => {
                system_percent = Some(decode_float(&v, "thread.system")?);
            }
            _ => {
                // Unknown thread-map key: forward-compatible ignore.
            }
        }
    }

    let kind = kind.ok_or_else(|| MsaccError::InvalidShape {
        detail: "thread map missing `$type` key".to_string(),
    })?;
    let thread_type = thread_type.ok_or_else(|| MsaccError::InvalidShape {
        detail: "thread map missing `type` key".to_string(),
    })?;
    let id = id.ok_or_else(|| MsaccError::InvalidShape {
        detail: "thread map missing `id` key".to_string(),
    })?;
    let counters_term = counters_term.ok_or_else(|| MsaccError::InvalidShape {
        detail: "thread map missing `counters` key".to_string(),
    })?;

    let counters = decode_counters(counters_term, kind)?;

    // `system` is required for Stats and forbidden for Data.
    match (kind, system_percent) {
        (MsaccKind::Stats, Some(_)) => {}
        (MsaccKind::Stats, None) => {
            return Err(MsaccError::InvalidShape {
                detail: "msacc_stats thread map missing `system` key".to_string(),
            });
        }
        (MsaccKind::Data, None) => {}
        (MsaccKind::Data, Some(_)) => {
            // OTP itself never produces this; document and ignore.
            // No reject; tolerant forward-compat.
        }
    }

    Ok((
        kind,
        MsaccThread {
            thread_type,
            id,
            system_percent: if matches!(kind, MsaccKind::Stats) {
                system_percent
            } else {
                None
            },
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
    term: Term,
    kind: MsaccKind,
) -> Result<Vec<(MsaccState, MsaccCounter)>, MsaccError> {
    let pairs = match term {
        Term::Map(pairs) => pairs,
        other => {
            return Err(MsaccError::InvalidShape {
                detail: format!("counters value is not a map: {other:?}"),
            });
        }
    };

    let mut out = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let Term::Atom(key_atom) = k else {
            return Err(MsaccError::InvalidShape {
                detail: format!("counters map key is not an atom: {k:?}"),
            });
        };
        let state = decode_state(key_atom);
        let counter = match kind {
            MsaccKind::Data => decode_data_counter(v)?,
            MsaccKind::Stats => decode_stats_counter(v)?,
        };
        out.push((state, counter));
    }
    Ok(out)
}

fn decode_state(atom: Atom) -> MsaccState {
    match atom.as_str() {
        "alloc" => MsaccState::Alloc,
        "aux" => MsaccState::Aux,
        "bif" => MsaccState::Bif,
        "busy_wait" => MsaccState::BusyWait,
        "check_io" => MsaccState::CheckIo,
        "emulator" => MsaccState::Emulator,
        "ets" => MsaccState::Ets,
        "gc" => MsaccState::Gc,
        "gc_fullsweep" => MsaccState::GcFullsweep,
        "nif" => MsaccState::Nif,
        "other" => MsaccState::Other,
        "port" => MsaccState::Port,
        "send" => MsaccState::Send,
        "sleep" => MsaccState::Sleep,
        "timers" => MsaccState::Timers,
        _ => MsaccState::Unknown(atom),
    }
}

fn decode_data_counter(term: Term) -> Result<MsaccCounter, MsaccError> {
    let n = term_to_u64(&term).ok_or_else(|| MsaccError::InvalidInteger {
        field: "counter.us",
        detail: format!("not a non-negative integer: {term:?}"),
    })?;
    Ok(MsaccCounter::Microseconds(n))
}

fn decode_stats_counter(term: Term) -> Result<MsaccCounter, MsaccError> {
    let pairs = match term {
        Term::Map(pairs) => pairs,
        other => {
            return Err(MsaccError::InvalidShape {
                detail: format!("stats counter is not a map: {other:?}"),
            });
        }
    };

    let mut thread: Option<f64> = None;
    let mut system: Option<f64> = None;
    for (k, v) in pairs {
        let Term::Atom(key_atom) = k else {
            return Err(MsaccError::InvalidShape {
                detail: format!("stats counter map key is not an atom: {k:?}"),
            });
        };
        match key_atom.as_str() {
            "thread" => thread = Some(decode_float(&v, "counter.thread")?),
            "system" => system = Some(decode_float(&v, "counter.system")?),
            _ => {
                // Forward-compat: ignore unknown keys.
            }
        }
    }

    let thread = thread.ok_or_else(|| MsaccError::InvalidShape {
        detail: "stats counter missing `thread` key".to_string(),
    })?;
    let system = system.ok_or_else(|| MsaccError::InvalidShape {
        detail: "stats counter missing `system` key".to_string(),
    })?;
    Ok(MsaccCounter::Percent { thread, system })
}

fn atom_or_err(term: Term, field: &str) -> Result<Atom, MsaccError> {
    match term {
        Term::Atom(a) => Ok(a),
        other => Err(MsaccError::InvalidShape {
            detail: format!("{field} is not an atom: {other:?}"),
        }),
    }
}

fn decode_u32(term: &Term, field: &'static str) -> Result<u32, MsaccError> {
    let n = term_to_u64(term).ok_or_else(|| MsaccError::InvalidInteger {
        field,
        detail: format!("not a non-negative integer: {term:?}"),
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
            detail: format!("not a float: {other:?}"),
        }),
    }
}

fn term_to_u64(term: &Term) -> Option<u64> {
    match term {
        Term::SmallInteger(n) => Some(u64::from(*n)),
        Term::Integer(n) => u64::try_from(*n).ok(),
        Term::BigInt(b) => {
            if b.sign == Sign::Negative {
                return None;
            }
            if b.digits.len() > 8 {
                return None;
            }
            let mut val: u64 = 0;
            for (i, &byte) in b.digits.iter().enumerate() {
                val |= (u64::from(byte)) << (i * 8);
            }
            Some(val)
        }
        _ => None,
    }
}
