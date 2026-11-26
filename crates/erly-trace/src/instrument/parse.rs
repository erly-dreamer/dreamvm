//! ETF / `Term` parser for `instrument:allocations/0,1` and
//! `instrument:carriers/0,1` outputs.

use erly_etf::{Term, describe_term, expect_atom, expect_bool, expect_nonneg_integer};
use erly_symbols::Atom;

use crate::instrument::error::InstrumentError;
use crate::instrument::types::{
    AllocationOrigin, Allocations, CarrierAllocation, CarrierEntry, Carriers, OriginEntry,
    TypeHistogram,
};

pub(crate) fn parse_allocations_inner(term: Term) -> Result<Allocations, InstrumentError> {
    let inner = unwrap_ok_envelope(term)?;
    let (hist_start, unscanned, origins_term) =
        unwrap_3_tuple(inner, "{HistogramStart, UnscannedSize, Origins}")?;

    let histogram_start = decode_u64(&hist_start, "histogram_start")?;
    // OTP's public wrappers enforce 1 <= HistStart <= (1 bsl 28) in the
    // Erlang dispatch_gather guard (instrument.erl:379). Values outside
    // this range cannot be emitted by a conforming OTP node, so we
    // reject them here.
    if histogram_start == 0 || histogram_start > (1u64 << 28) {
        return Err(InstrumentError::InvalidInteger {
            field: "histogram_start",
            detail: format!(
                "value {histogram_start} is outside OTP-documented range 1..={} \
                 (1 to 2^28 inclusive)",
                1u64 << 28
            ),
        });
    }
    let unscanned_size = decode_u64(&unscanned, "unscanned_size")?;
    let mut origins_term = origins_term;
    let origins_pairs = match &mut origins_term {
        Term::Map(pairs) => std::mem::take(pairs),
        other => {
            return Err(InstrumentError::InvalidShape {
                detail: format!("origins is not a map: {}", describe_term(other)),
            });
        }
    };

    let mut origins = Vec::with_capacity(origins_pairs.len());
    for (origin_term, mut types_term) in origins_pairs {
        let origin = decode_origin(origin_term)?;
        let type_pairs = match &mut types_term {
            Term::Map(pairs) => std::mem::take(pairs),
            other => {
                return Err(InstrumentError::InvalidShape {
                    detail: format!("origin types value is not a map: {}", describe_term(other)),
                });
            }
        };

        let mut types = Vec::with_capacity(type_pairs.len());
        for (type_atom_term, hist_term) in type_pairs {
            let block_type = atom_or_err(type_atom_term, "block_type")?;
            let buckets = decode_histogram_tuple(hist_term, "block_histogram")?;
            types.push(TypeHistogram {
                block_type,
                buckets,
            });
        }
        origins.push(OriginEntry { origin, types });
    }

    Ok(Allocations {
        histogram_start,
        unscanned_size,
        origins,
    })
}

pub(crate) fn parse_carriers_inner(term: Term) -> Result<Carriers, InstrumentError> {
    let inner = unwrap_ok_envelope(term)?;
    let (hist_start, list_term) = unwrap_2_tuple(inner, "{HistogramStart, [Carrier...]}")?;

    let histogram_start = decode_u64(&hist_start, "histogram_start")?;
    // OTP's public wrappers enforce 1 <= HistStart <= (1 bsl 28) in the
    // Erlang dispatch_gather guard (instrument.erl:379). Values outside
    // this range cannot be emitted by a conforming OTP node, so we
    // reject them here.
    if histogram_start == 0 || histogram_start > (1u64 << 28) {
        return Err(InstrumentError::InvalidInteger {
            field: "histogram_start",
            detail: format!(
                "value {histogram_start} is outside OTP-documented range 1..={} \
                 (1 to 2^28 inclusive)",
                1u64 << 28
            ),
        });
    }
    let entries = list_elements(list_term, "carrier list")?;

    let mut carriers = Vec::with_capacity(entries.len());
    for entry in entries {
        carriers.push(decode_carrier(entry)?);
    }

    Ok(Carriers {
        histogram_start,
        carriers,
    })
}

/// Strip the documented `{ok, Inner} | {error, not_enabled}`
/// envelope, surfacing `not_enabled` as a typed error.
fn unwrap_ok_envelope(mut term: Term) -> Result<Term, InstrumentError> {
    match &mut term {
        Term::Tuple(elems) if elems.len() == 2 => {
            let mut elems = std::mem::take(elems);
            let tag = elems.remove(0);
            let payload = elems.remove(0);
            let tag_atom = atom_or_err(tag, "envelope tag")?;
            match tag_atom.as_str() {
                "ok" => Ok(payload),
                "error" => match &payload {
                    Term::Atom(reason) if reason.as_str() == "not_enabled" => {
                        Err(InstrumentError::NotEnabled)
                    }
                    other => Err(InstrumentError::InvalidShape {
                        detail: format!("unrecognised error reason: {}", describe_term(other)),
                    }),
                },
                other => Err(InstrumentError::InvalidShape {
                    detail: format!("envelope tag is neither `ok` nor `error`: {other}"),
                }),
            }
        }
        other => Err(InstrumentError::InvalidShape {
            detail: format!(
                "top-level term is not a 2-tuple envelope: {}",
                describe_term(other)
            ),
        }),
    }
}

fn unwrap_2_tuple(mut term: Term, what: &'static str) -> Result<(Term, Term), InstrumentError> {
    match &mut term {
        Term::Tuple(elems) if elems.len() == 2 => {
            let mut elems = std::mem::take(elems);
            let b = elems.pop().unwrap();
            let a = elems.pop().unwrap();
            Ok((a, b))
        }
        other => Err(InstrumentError::InvalidShape {
            detail: format!("expected {what}, got {}", describe_term(other)),
        }),
    }
}

fn unwrap_3_tuple(
    mut term: Term,
    what: &'static str,
) -> Result<(Term, Term, Term), InstrumentError> {
    match &mut term {
        Term::Tuple(elems) if elems.len() == 3 => {
            let mut elems = std::mem::take(elems);
            let c = elems.pop().unwrap();
            let b = elems.pop().unwrap();
            let a = elems.pop().unwrap();
            Ok((a, b, c))
        }
        other => Err(InstrumentError::InvalidShape {
            detail: format!("expected {what}, got {}", describe_term(other)),
        }),
    }
}

fn list_elements(mut term: Term, what: &'static str) -> Result<Vec<Term>, InstrumentError> {
    match &mut term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(InstrumentError::InvalidShape {
                    detail: format!("{what} is improper"),
                });
            }
            Ok(std::mem::take(elements))
        }
        other => Err(InstrumentError::InvalidShape {
            detail: format!("{what} is not a list: {}", describe_term(other)),
        }),
    }
}

fn decode_origin(mut term: Term) -> Result<AllocationOrigin, InstrumentError> {
    match &mut term {
        Term::Atom(a) => Ok(AllocationOrigin::Named(a.clone())),
        Term::Pid(pid) => Ok(AllocationOrigin::Pid(pid.clone())),
        Term::Port(port) => Ok(AllocationOrigin::Port(port.clone())),
        Term::Tuple(elems) if elems.len() == 3 => {
            let elems = std::mem::take(elems);
            let mut it = elems.into_iter();
            let module = atom_or_err(it.next().unwrap(), "mfa.module")?;
            let function = atom_or_err(it.next().unwrap(), "mfa.function")?;
            let arity_term = it.next().unwrap();
            let arity = decode_u32(&arity_term, "mfa.arity")?;
            Ok(AllocationOrigin::Mfa {
                module,
                function,
                arity,
            })
        }
        other => Err(InstrumentError::InvalidOrigin {
            detail: format!("not atom / pid / port / 3-tuple: {}", describe_term(other)),
        }),
    }
}

fn decode_carrier(mut term: Term) -> Result<CarrierEntry, InstrumentError> {
    let elems = match &mut term {
        Term::Tuple(elems) if elems.len() == 6 => std::mem::take(elems),
        other => {
            return Err(InstrumentError::InvalidShape {
                detail: format!("carrier is not a 6-tuple: {}", describe_term(other)),
            });
        }
    };

    let mut it = elems.into_iter();
    let allocator_type = atom_or_err(it.next().unwrap(), "carrier.allocator_type")?;
    let in_pool = decode_bool(it.next().unwrap(), "carrier.in_pool")?;
    let total_size = decode_u64(&it.next().unwrap(), "carrier.total_size")?;
    let unscanned_size = decode_u64(&it.next().unwrap(), "carrier.unscanned_size")?;
    let allocations = decode_carrier_allocations(it.next().unwrap())?;
    let free_blocks = decode_histogram_tuple(it.next().unwrap(), "carrier.free_blocks")?;

    Ok(CarrierEntry {
        allocator_type,
        in_pool,
        total_size,
        unscanned_size,
        allocations,
        free_blocks,
    })
}

fn decode_carrier_allocations(term: Term) -> Result<Vec<CarrierAllocation>, InstrumentError> {
    let entries = list_elements(term, "carrier.allocations")?;
    let mut out = Vec::with_capacity(entries.len());
    for mut entry in entries {
        let elems = match &mut entry {
            Term::Tuple(elems) if elems.len() == 3 => std::mem::take(elems),
            other => {
                return Err(InstrumentError::InvalidShape {
                    detail: format!(
                        "carrier allocation is not a 3-tuple: {}",
                        describe_term(other)
                    ),
                });
            }
        };
        let mut it = elems.into_iter();
        let block_type = atom_or_err(it.next().unwrap(), "carrier.allocation.block_type")?;
        let count = decode_u64(&it.next().unwrap(), "carrier.allocation.count")?;
        let total_bytes = decode_u64(&it.next().unwrap(), "carrier.allocation.size")?;
        out.push(CarrierAllocation {
            block_type,
            count,
            total_bytes,
        });
    }
    Ok(out)
}

fn decode_histogram_tuple(
    mut term: Term,
    field: &'static str,
) -> Result<Vec<u64>, InstrumentError> {
    let elems = match &mut term {
        Term::Tuple(elems) => std::mem::take(elems),
        other => {
            return Err(InstrumentError::InvalidShape {
                detail: format!("{field} is not a tuple: {}", describe_term(other)),
            });
        }
    };

    // Local acceptance: OTP's public wrappers validate HistWidth in
    // [1, 32] before the internal gather BIF (instrument.erl
    // dispatch_gather), so a supported call always emits
    // configured-width histograms; buckets that saw no blocks carry
    // zero counts. The native emitter does have a zero-width branch
    // (erl_alloc_util.c emits an empty tuple when hist_slot_count ==
    // 0), but a public call cannot reach it. We accept arity 0
    // defensively and only reject arity > 32.
    if elems.len() > 32 {
        return Err(InstrumentError::InvalidInteger {
            field,
            detail: format!("histogram arity {} exceeds OTP maximum of 32", elems.len()),
        });
    }

    let mut buckets = Vec::with_capacity(elems.len());
    for (i, e) in elems.into_iter().enumerate() {
        let n = expect_nonneg_integer(&e).map_err(|got| InstrumentError::InvalidInteger {
            field,
            detail: format!("bucket {i} is not a non-negative integer: {got}"),
        })?;
        buckets.push(n);
    }
    Ok(buckets)
}

fn decode_bool(term: Term, field: &'static str) -> Result<bool, InstrumentError> {
    expect_bool(&term).map_err(|got| InstrumentError::InvalidShape {
        detail: format!("{field} is not a boolean atom: {got}"),
    })
}

fn atom_or_err(term: Term, field: &str) -> Result<Atom, InstrumentError> {
    expect_atom(&term).map_err(|got| InstrumentError::InvalidShape {
        detail: format!("{field} is not an atom: {got}"),
    })
}

fn decode_u32(term: &Term, field: &'static str) -> Result<u32, InstrumentError> {
    let n = expect_nonneg_integer(term).map_err(|got| InstrumentError::InvalidInteger {
        field,
        detail: format!("not a non-negative integer: {got}"),
    })?;
    u32::try_from(n).map_err(|_| InstrumentError::InvalidInteger {
        field,
        detail: format!("value {n} exceeds u32::MAX"),
    })
}

fn decode_u64(term: &Term, field: &'static str) -> Result<u64, InstrumentError> {
    expect_nonneg_integer(term).map_err(|got| InstrumentError::InvalidInteger {
        field,
        detail: format!("not a non-negative integer: {got}"),
    })
}
