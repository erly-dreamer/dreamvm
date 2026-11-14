//! ETF frames retain inert coordinates under the original process heap fence.

use super::*;
use dreamvm_etf::{SelectedEtfEncodeEvent as Event, SelectedEtfEncodeStream};
use dreamvm_term::{
    LexicalTermClass as Class, RegionSetEtfEncodeIdentity as Identity, RegionSetEtfEncodeMapCursor,
    RegionSetEtfEncodeValue as Value, RegionSetTermProjectionRejection as Projection,
    RegionSetTermReadLoan as Reader,
};

mod sort;

type MapCursor = Vec<RegionSetEtfEncodeMapCursor>;

#[cfg(test)]
thread_local! {
    static REFUSE_MAP_CURSOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn try_map_cursor() -> Option<MapCursor> {
    #[cfg(test)]
    if REFUSE_MAP_CURSOR.with(|refuse| refuse.replace(false)) {
        return None;
    }
    let mut storage = Vec::new();
    storage.try_reserve_exact(1).ok()?;
    storage.push(RegionSetEtfEncodeMapCursor::default());
    Some(storage)
}

pub(super) enum Frame {
    Value(Value),
    Tuple {
        source: Value,
        arity: usize,
        next: usize,
    },
    Fun {
        source: Value,
        count: usize,
        next: usize,
    },
    BigInt {
        source: Value,
        count: usize,
        next: usize,
    },
    Binary {
        source: Value,
        bit_len: u64,
        next: u64,
        copy: bool,
    },
    ListScan {
        source: Value,
        cursor: Value,
        count: usize,
        prefix: usize,
    },
    ListEmit {
        cursor: Value,
        remaining: usize,
    },
    ListBegin {
        source: Value,
        prefix: usize,
    },
    ListStream {
        cursor: Value,
        count: u32,
    },
    ListEnd {
        count: u32,
    },
    MapStream {
        source: Value,
        cursor: MapCursor,
        remaining: usize,
        pending: Option<((Value, Value), usize)>,
    },
    MapCollect {
        source: Value,
        cursor: MapCursor,
        pairs: Vec<(Value, Value)>,
        count: usize,
        pending: Option<((Value, Value), usize)>,
    },
    MapSort {
        sort: sort::MapSort,
    },
    Map {
        pairs: Vec<(Value, Value)>,
        next: usize,
        value: bool,
    },
    Record {
        source: Value,
        fields: Box<[erly_symbols::Atom]>,
        field: usize,
        value: usize,
        announced: bool,
    },
}

fn project<T>(result: Result<T, Projection>) -> Result<T, YieldingResumeFailure> {
    result.map_err(|error| match error {
        Projection::Allocation => YieldingResumeFailure::Allocation,
        _ => YieldingResumeFailure::Projection,
    })
}

fn required<T>(value: Option<T>) -> Result<T, YieldingResumeFailure> {
    value.ok_or(YieldingResumeFailure::Projection)
}

fn push(stream: &mut SelectedEtfEncodeStream, event: Event) -> SelectedEtfEncodeAdvance {
    SelectedEtfContinuation::push_encode_event(stream, event)
}

fn retry(advance: &SelectedEtfEncodeAdvance) -> bool {
    matches!(advance, SelectedEtfEncodeAdvance::Retry)
}

/// Size traversal retries an exhausted entry check; encoding retains the
/// already consumed bitmap entry. Both callers preserve this exact receipt.
fn pay_map_internal(internal: &mut usize, size_only: bool, units: &mut i64) -> bool {
    while *internal > 0 {
        *units -= 1;
        if !size_only {
            *internal -= 1;
        }
        if *units <= 0 {
            return false;
        }
        if size_only {
            *internal -= 1;
        }
    }
    true
}

/// The common enc_term_int entry debit, including its prepaid output root.
#[inline]
pub(super) fn admit_entry(
    frames: &[Frame],
    sizing: bool,
    entry_paid: &mut bool,
    units: &mut i64,
) -> bool {
    if matches!(frames.last(), Some(Frame::Value(_))) {
        if sizing || !*entry_paid {
            *units -= 1;
            if *units <= 0 {
                *entry_paid = !sizing;
                return false;
            }
        }
        *entry_paid = false;
    }
    true
}

/// Advance one existing frame without installing anything in the process heap.
/// Frame-stack reservation precedes withdrawal. A refused map cursor
/// admission restores the source before the stream receives its header.
pub(super) fn advance(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    scattered: &mut Vec<SelectedEtfIovecSource>,
    size_only: bool,
    deterministic: bool,
    units: &mut i64,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
    if frames.try_reserve(2).is_err() {
        return Ok(SelectedEtfEncodeAdvance::Retry);
    }
    let Some(frame) = frames.pop() else {
        return Ok(SelectedEtfEncodeAdvance::Complete);
    };
    match frame {
        Frame::Value(source) => {
            let class = project(reader.etf_encode_class(&source))?;
            let event = match class {
                Class::Integer => {
                    if let Some(value) = project(reader.etf_encode_small(&source))? {
                        Event::Small(value)
                    } else {
                        let (sign, count) =
                            required(project(reader.etf_encode_bigint_header(&source))?)?;
                        let result = push(
                            stream,
                            Event::BeginBigInt {
                                sign,
                                limb_count: count,
                            },
                        );
                        if retry(&result) {
                            frames.push(Frame::Value(source));
                        } else if size_only {
                            let high = required(project(
                                reader.etf_encode_bigint_limb(
                                    &source,
                                    count
                                        .checked_sub(1)
                                        .ok_or(YieldingResumeFailure::Projection)?,
                                ),
                            )?)?;
                            return Ok(SelectedEtfContinuation::encode_event_result(
                                stream.count_bigint_payload(high),
                            ));
                        } else {
                            frames.push(Frame::BigInt {
                                source,
                                count,
                                next: 0,
                            });
                        }
                        return Ok(result);
                    }
                }
                Class::Float => Event::Float(required(project(reader.etf_encode_float(&source))?)?),
                Class::Atom => Event::Atom(required(project(reader.etf_encode_atom(&source))?)?),
                Class::Nil => Event::Nil,
                Class::Reference | Class::Port | Class::Pid => {
                    match required(project(reader.etf_encode_identity(&source))?)? {
                        Identity::Reference(value) => Event::Reference(value),
                        Identity::MagicReference { reference, payload } => {
                            Event::MagicReference { reference, payload }
                        }
                        Identity::Port(value) => Event::Port(value),
                        Identity::Pid(value) => Event::Pid(value),
                    }
                }
                Class::Tuple { arity } => {
                    let result = push(stream, Event::BeginTuple { arity });
                    if retry(&result) {
                        frames.push(Frame::Value(source));
                    } else {
                        frames.push(Frame::Tuple {
                            source,
                            arity,
                            next: 0,
                        });
                    }
                    return Ok(result);
                }
                Class::Function => {
                    let header = required(project(reader.etf_encode_fun_header(&source))?)?;
                    let count = header.env_len;
                    let result = push(stream, Event::BeginFun(header));
                    if retry(&result) {
                        frames.push(Frame::Value(source));
                    } else {
                        frames.push(Frame::Fun {
                            source,
                            count,
                            next: 0,
                        });
                    }
                    return Ok(result);
                }
                Class::Binary { bit_len } => {
                    let scatter = stream.uses_iovec_layout()
                        && required(project(reader.etf_encode_iovec_scattered(&source))?)?;
                    let range = if scatter {
                        if scattered.try_reserve(1).is_err() {
                            frames.push(Frame::Value(source));
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Some(required(project(reader.etf_encode_binary_range(&source))?)?)
                    } else {
                        None
                    };
                    let original = if scatter && !size_only && bit_len.is_multiple_of(8) {
                        match source.try_clone() {
                            Ok(source) => SelectedEtfIovecSourceOrigin::Raw(source),
                            Err(Projection::Allocation) => {
                                frames.push(Frame::Value(source));
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(_) => return Err(YieldingResumeFailure::Projection),
                        }
                    } else {
                        SelectedEtfIovecSourceOrigin::Backing
                    };
                    if scatter && stream.retains_iovec_binary_payload() {
                        let range = range.ok_or(YieldingResumeFailure::Projection)?;
                        let trailing = if bit_len.is_multiple_of(8) {
                            None
                        } else {
                            Some(required(project(
                                reader.etf_encode_binary_chunk(&source, bit_len - bit_len % 8),
                            )?)?)
                        };
                        let prefix = range
                            .checked_driver_byte_subrange(
                                0,
                                usize::try_from(bit_len / 8)
                                    .map_err(|_| YieldingResumeFailure::Projection)?,
                            )
                            .map_err(|_| YieldingResumeFailure::Projection)?;
                        let result = SelectedEtfContinuation::encode_event_result(
                            stream.push_iovec_binary_range(&prefix, trailing),
                        );
                        if retry(&result) {
                            frames.push(Frame::Value(source));
                        } else if matches!(result, SelectedEtfEncodeAdvance::Advanced) {
                            scattered.push(SelectedEtfIovecSource {
                                range,
                                origin: original,
                            });
                        }
                        return Ok(result);
                    }
                    let result = push(
                        stream,
                        Event::BeginBinary {
                            bit_len,
                            iovec_scatter: scatter,
                        },
                    );
                    if retry(&result) {
                        frames.push(Frame::Value(source));
                    } else if size_only {
                        return Ok(SelectedEtfContinuation::encode_event_result(
                            stream.count_binary_payload(),
                        ));
                    } else {
                        if let Some(range) = range {
                            scattered.push(SelectedEtfIovecSource {
                                range,
                                origin: original,
                            });
                        }
                        let copy = !size_only
                            && !scatter
                            && bit_len.div_ceil(8) > ((*units).max(0) as u64).saturating_mul(8);
                        frames.push(Frame::Binary {
                            source,
                            bit_len,
                            next: 0,
                            copy,
                        });
                    }
                    return Ok(result);
                }
                Class::ListCell => {
                    let cursor = project(source.try_clone())?;
                    frames.push(Frame::ListScan {
                        source,
                        cursor,
                        count: 0,
                        prefix: 0,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced);
                }
                Class::Map { pairs: count } => {
                    // Admit the cursor before the map header changes the stream.
                    let Some(cursor) = try_map_cursor() else {
                        frames.push(Frame::Value(source));
                        return Ok(SelectedEtfEncodeAdvance::Retry);
                    };
                    let result = push(stream, Event::BeginMap { pair_count: count });
                    if retry(&result) {
                        frames.push(Frame::Value(source));
                    } else {
                        frames.push(if deterministic && !size_only {
                            Frame::MapCollect {
                                source,
                                cursor,
                                pairs: Vec::new(),
                                count,
                                pending: None,
                            }
                        } else {
                            Frame::MapStream {
                                source,
                                cursor,
                                remaining: count,
                                pending: None,
                            }
                        });
                    }
                    return Ok(result);
                }
                Class::NativeRecord { .. } => {
                    let header = required(project(reader.etf_encode_record_header(&source))?)?;
                    let result = push(
                        stream,
                        Event::BeginNativeRecord {
                            module: header.module,
                            name: header.name,
                            is_exported: header.is_exported,
                            field_count: header.field_names.len(),
                        },
                    );
                    if retry(&result) {
                        frames.push(Frame::Value(source));
                    } else {
                        frames.push(Frame::Record {
                            source,
                            fields: header.field_names,
                            field: 0,
                            value: 0,
                            announced: false,
                        });
                    }
                    return Ok(result);
                }
                Class::Resource => return Ok(SelectedEtfEncodeAdvance::Badarg),
            };
            let result = push(stream, event);
            if retry(&result) {
                frames.push(Frame::Value(source));
            }
            Ok(result)
        }
        Frame::Tuple {
            source,
            arity,
            next,
        } => {
            if next == arity {
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::Tuple {
                        source,
                        arity,
                        next,
                    });
                }
                return Ok(result);
            }
            let child = project(reader.etf_encode_child(&source, next))?;
            frames.push(Frame::Tuple {
                source,
                arity,
                next: next + 1,
            });
            frames.push(Frame::Value(child));
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
        Frame::Fun {
            source,
            count,
            next,
        } => {
            if next == count {
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::Fun {
                        source,
                        count,
                        next,
                    });
                }
                return Ok(result);
            }
            let child = project(reader.etf_encode_child(&source, next))?;
            frames.push(Frame::Fun {
                source,
                count,
                next: next + 1,
            });
            frames.push(Frame::Value(child));
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
        Frame::BigInt {
            source,
            count,
            next,
        } => {
            if next == count {
                let result = push(stream, Event::EndBigInt);
                if retry(&result) {
                    frames.push(Frame::BigInt {
                        source,
                        count,
                        next,
                    });
                }
                return Ok(result);
            }
            let limb = required(project(reader.etf_encode_bigint_limb(&source, next))?)?;
            let result = push(stream, Event::BigIntLimb(limb));
            frames.push(Frame::BigInt {
                source,
                count,
                next: next + usize::from(!retry(&result)),
            });
            Ok(result)
        }
        Frame::Binary {
            source,
            bit_len,
            next,
            copy,
        } => {
            if next == bit_len {
                let result = push(stream, Event::EndBinary);
                if retry(&result) {
                    frames.push(Frame::Binary {
                        source,
                        bit_len,
                        next,
                        copy,
                    });
                }
                return Ok(result);
            }
            if copy && *units <= 0 {
                frames.push(Frame::Binary {
                    source,
                    bit_len,
                    next,
                    copy,
                });
                return Ok(SelectedEtfEncodeAdvance::Trapped);
            }
            let (bits, mut width) =
                required(project(reader.etf_encode_binary_chunk(&source, next))?)?;
            if copy {
                width = width.min((*units as u64).saturating_mul(8).min(64) as u8);
            }
            let result = push(stream, Event::BinaryChunk { bits, width });
            frames.push(Frame::Binary {
                source,
                bit_len,
                next: next + if retry(&result) { 0 } else { u64::from(width) },
                copy,
            });
            if copy && !retry(&result) {
                *units -= i64::from(width / 8);
            }
            Ok(result)
        }
        Frame::ListScan {
            source,
            cursor,
            count,
            prefix,
        } => {
            if let Some((_head, tail, head_byte)) =
                project(reader.etf_encode_list_cell(&cursor, true))?
            {
                let byte = count < u16::MAX as usize && head_byte.is_some();
                let prefix = if head_byte.is_some() {
                    prefix + 1
                } else {
                    prefix
                };
                let count = count
                    .checked_add(1)
                    .ok_or(YieldingResumeFailure::Projection)?;
                if !byte {
                    frames.push(Frame::ListBegin { source, prefix });
                    return Ok(SelectedEtfEncodeAdvance::Advanced);
                }
                frames.push(Frame::ListScan {
                    source,
                    cursor: tail,
                    count,
                    prefix,
                });
                return Ok(SelectedEtfEncodeAdvance::Advanced);
            }
            let terminal_class = project(reader.etf_encode_class(&cursor))?;
            if terminal_class != Class::Nil {
                frames.push(Frame::ListBegin { source, prefix });
                return Ok(SelectedEtfEncodeAdvance::Advanced);
            }
            let result = push(stream, Event::BeginString { byte_len: count });
            if retry(&result) {
                frames.push(Frame::ListScan {
                    source,
                    cursor,
                    count,
                    prefix,
                });
            } else {
                *units -= if size_only {
                    (prefix / 2) as i64
                } else {
                    prefix as i64
                };
                if size_only {
                    return Ok(SelectedEtfContinuation::encode_event_result(
                        stream.count_string_payload(),
                    ));
                }
                frames.push(Frame::ListEmit {
                    cursor: source,
                    remaining: count,
                });
            }
            Ok(result)
        }
        Frame::ListBegin { source, prefix } => {
            let result = push(stream, Event::BeginStreamingList);
            if retry(&result) {
                frames.push(Frame::ListBegin { source, prefix });
            } else {
                *units -= (prefix / 2) as i64;
                frames.push(Frame::ListStream {
                    cursor: source,
                    count: 0,
                });
            }
            Ok(result)
        }
        Frame::ListStream { cursor, count } => {
            if let Some((head, tail, _)) = project(reader.etf_encode_list_cell(&cursor, false))? {
                let count = count
                    .checked_add(1)
                    .ok_or(YieldingResumeFailure::Projection)?;
                frames.push(Frame::ListStream {
                    cursor: tail,
                    count,
                });
                frames.push(Frame::Value(head));
            } else {
                frames.push(Frame::ListEnd { count });
                frames.push(Frame::Value(cursor));
            }
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
        Frame::ListEnd { count } => {
            let result = push(stream, Event::EndStreamingList { length: count });
            if retry(&result) {
                frames.push(Frame::ListEnd { count });
            }
            Ok(result)
        }
        Frame::ListEmit { cursor, remaining } => {
            if remaining == 0 {
                let result = push(stream, Event::EndString);
                if retry(&result) {
                    frames.push(Frame::ListEmit { cursor, remaining });
                }
                return Ok(result);
            }
            let mut next = project(cursor.try_clone())?;
            let count = remaining.min(256);
            let mut chunk = Vec::new();
            if chunk.try_reserve_exact(count).is_err() {
                frames.push(Frame::ListEmit { cursor, remaining });
                return Ok(SelectedEtfEncodeAdvance::Retry);
            }
            for _ in 0..count {
                let (_, tail, byte) = required(project(reader.etf_encode_list_cell(&next, true))?)?;
                chunk.push(required(byte)?);
                next = tail;
            }
            let result = push(stream, Event::StringChunk(chunk.into_boxed_slice()));
            frames.push(Frame::ListEmit {
                cursor: if retry(&result) { cursor } else { next },
                remaining: remaining - if retry(&result) { 0 } else { count },
            });
            Ok(result)
        }
        Frame::MapStream {
            source,
            mut cursor,
            remaining,
            pending,
        } => {
            let selected = match pending {
                Some(selected) => Some(selected),
                None => project(reader.etf_encode_map_next(&source, &mut cursor[0]))?
                    .map(|pair| (pair, cursor[0].take_internal_bitmap_work())),
            };
            if let Some((pair, mut internal)) = selected {
                if remaining == 0 {
                    return Err(YieldingResumeFailure::Projection);
                }
                if !pay_map_internal(&mut internal, size_only, units) {
                    frames.push(Frame::MapStream {
                        source,
                        cursor,
                        remaining,
                        pending: Some((pair, internal)),
                    });
                    return Ok(SelectedEtfEncodeAdvance::Trapped);
                }
                // The common pre-pop reserve admits these three seats before
                // progress. LIFO visits the complete key, then its value,
                // before selecting another pair from the original provider.
                frames.push(Frame::MapStream {
                    source,
                    cursor,
                    remaining: remaining - 1,
                    pending: None,
                });
                frames.push(Frame::Value(pair.1));
                frames.push(Frame::Value(pair.0));
                Ok(SelectedEtfEncodeAdvance::Advanced)
            } else {
                if remaining != 0 {
                    return Err(YieldingResumeFailure::Projection);
                }
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::MapStream {
                        source,
                        cursor,
                        remaining,
                        pending: None,
                    });
                }
                Ok(result)
            }
        }
        Frame::MapCollect {
            source,
            mut cursor,
            mut pairs,
            count,
            pending,
        } => {
            pairs
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let selected = match pending {
                Some(selected) => Some(selected),
                None => project(reader.etf_encode_map_next(&source, &mut cursor[0]))?
                    .map(|pair| (pair, cursor[0].take_internal_bitmap_work())),
            };
            if let Some((pair, mut internal)) = selected {
                if !pay_map_internal(&mut internal, size_only, units) {
                    frames.push(Frame::MapCollect {
                        source,
                        cursor,
                        pairs,
                        count,
                        pending: Some((pair, internal)),
                    });
                    return Ok(SelectedEtfEncodeAdvance::Trapped);
                }
                pairs.push(pair);
                frames.push(Frame::MapCollect {
                    source,
                    cursor,
                    pairs,
                    count,
                    pending: None,
                });
            } else {
                if pairs.len() != count {
                    return Err(YieldingResumeFailure::Projection);
                }
                if count == 0 {
                    frames.push(Frame::Map {
                        pairs,
                        next: 0,
                        value: false,
                    });
                } else {
                    frames.push(Frame::MapSort {
                        sort: sort::MapSort::new(pairs)?,
                    });
                }
            }
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }

        Frame::MapSort { sort: mut sorting } => {
            if sorting.advance(reader, units)? {
                frames.push(Frame::Map {
                    pairs: sorting.into_pairs(),
                    next: 0,
                    value: false,
                });
                Ok(SelectedEtfEncodeAdvance::Advanced)
            } else {
                frames.push(Frame::MapSort { sort: sorting });
                Ok(SelectedEtfEncodeAdvance::Trapped)
            }
        }
        Frame::Map { pairs, next, value } => {
            if next == pairs.len() {
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::Map { pairs, next, value });
                }
                return Ok(result);
            }
            let child = project(if value {
                pairs[next].1.try_clone()
            } else {
                pairs[next].0.try_clone()
            })?;
            frames.push(Frame::Map {
                pairs,
                next: next + usize::from(value),
                value: !value,
            });
            frames.push(Frame::Value(child));
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
        Frame::Record {
            source,
            fields,
            field,
            value,
            announced,
        } => {
            if let Some(atom) = fields.get(field) {
                let result = push(stream, Event::NativeRecordField { atom: atom.clone() });
                frames.push(Frame::Record {
                    source,
                    fields,
                    field: field + usize::from(!retry(&result)),
                    value,
                    announced,
                });
                return Ok(result);
            }
            if value == fields.len() {
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::Record {
                        source,
                        fields,
                        field,
                        value,
                        announced,
                    });
                }
                return Ok(result);
            }
            if !announced {
                let result = push(stream, Event::NativeRecordValue);
                frames.push(Frame::Record {
                    source,
                    fields,
                    field,
                    value,
                    announced: !retry(&result),
                });
                return Ok(result);
            }
            let child = project(reader.etf_encode_child(&source, value))?;
            frames.push(Frame::Record {
                source,
                fields,
                field,
                value: value + 1,
                announced: false,
            });
            frames.push(Frame::Value(child));
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
    }
}

/// Drain the existing semantic writer within one caller-derived allowance.
/// No recovery association or heap mutation publishes on refusal.
pub(super) fn synchronous(
    reader: &Reader<'_>,
    source: Value,
    sizing_options: dreamvm_etf::SelectedEtfEncodeOptions,
    options: dreamvm_etf::SelectedEtfEncodeOptions,
    deterministic: bool,
    remaining: u32,
) -> Option<(Vec<u8>, u32)> {
    use dreamvm_etf::{SelectedEtfEncodeFinishWork as Work, SelectedEtfEncodedBytes};
    let after_base = remaining.saturating_sub(1);
    let initial = (i64::from(after_base) * 32).min(65_536);
    if initial <= 0 {
        return None;
    }
    // A physical byte envelope adds no fee and admits the canonical corpus.
    let byte_envelope = usize::try_from(initial).ok()?.checked_mul(16)?;
    let mut units = initial;
    let mut frames = Vec::new();
    frames.try_reserve(1).ok()?;
    frames.push(Frame::Value(source.try_clone().ok()?));
    let mut scattered = Vec::new();
    let mut entry_paid = false;
    let mut sizing = SelectedEtfEncodeStream::new_external_size(sizing_options);
    loop {
        if !admit_entry(&frames, true, &mut entry_paid, &mut units) {
            return None;
        }
        match advance(
            reader,
            &mut sizing,
            &mut frames,
            &mut scattered,
            true,
            deterministic,
            &mut units,
        )
        .ok()?
        {
            SelectedEtfEncodeAdvance::Advanced if units >= 0 => {}
            SelectedEtfEncodeAdvance::Complete => break,
            _ => return None,
        }
    }
    let size = sizing.finish_external_size().ok()?;
    if size > byte_envelope {
        return None;
    }
    let simple = size <= 64;
    if !simple && units < initial - units {
        return None;
    }
    let mut stream = SelectedEtfEncodeStream::new(options, size);
    frames.push(Frame::Value(source));
    entry_paid = true;
    if simple {
        units = i64::MAX;
    }
    loop {
        if !admit_entry(&frames, false, &mut entry_paid, &mut units) {
            return None;
        }
        match advance(
            reader,
            &mut stream,
            &mut frames,
            &mut scattered,
            false,
            deterministic,
            &mut units,
        )
        .ok()?
        {
            SelectedEtfEncodeAdvance::Advanced if units >= 0 => {}
            SelectedEtfEncodeAdvance::Complete => break,
            _ => return None,
        }
    }
    let mut finish = stream.finish().ok()?;
    let mut receipt = SelectedEtfEncodeBudget::Active {
        initial,
        remaining: if simple { initial } else { units },
        trap_reductions: after_base,
    };
    let mut before_compression = 0;
    loop {
        let kind = finish.work_kind();
        if kind == Work::Compression && !simple && receipt.compression_allowance().is_none() {
            let (worked, next) = receipt.begin_compression(after_base);
            before_compression = worked;
            receipt = next?;
        }
        let bytes = match kind {
            Work::Copy => size,
            Work::LocalHash if simple => usize::MAX,
            Work::LocalHash => usize::try_from(receipt.parts().1.max(0))
                .ok()?
                .saturating_mul(128),
            Work::Compression if simple => usize::MAX,
            Work::Compression => {
                receipt.compression_byte_budget(finish.compression_output_remaining())?
            }
        };
        let (encoded, work) = finish.resume_in_place(bytes).ok()?;
        if kind == Work::LocalHash && !simple {
            let SelectedEtfEncodeBudget::Active { remaining, .. } = &mut receipt else {
                return None;
            };
            *remaining -= i64::try_from(work / 128).ok()?;
            if *remaining < 0 {
                return None;
            }
        }
        let Some(encoded) = encoded else {
            // Flatten and framing both report Copy. The full measured body
            // fits this byte allowance, so the following framing step is
            // bounded even when the public work category stays unchanged.
            if finish.work_kind() == kind && kind != Work::Copy {
                return None;
            }
            continue;
        };
        let reductions = if simple {
            2
        } else {
            1u32.saturating_add(if kind == Work::Compression {
                before_compression.saturating_add(
                    SelectedEtfEncodeBudget::compression_completed_reductions(work),
                )
            } else {
                receipt.completed_reductions()
            })
        };
        let (bytes, magic, segments) = encoded.into_buffered_iovec_parts();
        if !segments.is_empty()
            || !matches!(
                magic.take_next(),
                dreamvm_etf::SelectedEtfMagicSaveStep::Complete
            )
        {
            return None;
        }
        return match bytes {
            SelectedEtfEncodedBytes::Buffer(bytes) => Some((bytes, reductions)),
            SelectedEtfEncodedBytes::Chunks(chunks) => {
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(size).ok()?;
                for chunk in chunks {
                    bytes.extend_from_slice(chunk.as_ref());
                }
                Some((bytes, reductions))
            }
        };
    }
}

pub(super) fn external_size(
    reader: &Reader<'_>,
    source: Value,
    options: dreamvm_etf::SelectedEtfEncodeOptions,
) -> Result<usize, SelectedEtfEncodeAdvance> {
    let mut stream = SelectedEtfEncodeStream::new_external_size(options);
    let mut frames = Vec::new();
    frames
        .try_reserve(1)
        .map_err(|_| SelectedEtfEncodeAdvance::SystemLimit)?;
    frames.push(Frame::Value(source));
    let mut scattered = Vec::new();
    loop {
        let mut unlimited = i64::MAX;
        match advance(
            reader,
            &mut stream,
            &mut frames,
            &mut scattered,
            true,
            false,
            &mut unlimited,
        ) {
            Ok(SelectedEtfEncodeAdvance::Advanced) => {}
            Ok(SelectedEtfEncodeAdvance::Complete) => {
                return stream
                    .finish_external_size()
                    .map_err(|_| SelectedEtfEncodeAdvance::SystemLimit);
            }
            Ok(SelectedEtfEncodeAdvance::Retry) | Err(YieldingResumeFailure::Allocation) => {
                return Err(SelectedEtfEncodeAdvance::SystemLimit);
            }
            Ok(error) => return Err(error),
            Err(_) => return Err(SelectedEtfEncodeAdvance::Badarg),
        }
    }
}

#[cfg(test)]
mod streaming_tests;
