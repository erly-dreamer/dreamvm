//! ETF frames retain inert coordinates under the original process heap fence.

#![forbid(unsafe_code)]

use super::*;
use dreamvm_etf::{SelectedEtfEncodeEvent as Event, SelectedEtfEncodeStream};
use dreamvm_term::{
    LexicalTermClass as Class, RegionSetEtfEncodeIdentity as Identity, RegionSetEtfEncodeMapCursor,
    RegionSetEtfEncodeStep as Step, RegionSetEtfEncodeValue as Value,
    RegionSetTermProjectionRejection as Projection, RegionSetTermReadLoan as Reader,
};

mod sort;

type MapCursor = RegionSetEtfEncodeMapCursor;

#[cfg(test)]
thread_local! {
    static REFUSE_MAP_CURSOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn try_map_cursor() -> Option<MapCursor> {
    #[cfg(test)]
    if REFUSE_MAP_CURSOR.with(|refuse| refuse.replace(false)) {
        return None;
    }
    Some(RegionSetEtfEncodeMapCursor::default())
}

pub(super) enum ColdFrame {
    Fun {
        source: Value,
        count: usize,
        next: usize,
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

fn try_cold(cold: ColdFrame) -> Option<Box<[ColdFrame]>> {
    let mut storage = Vec::new();
    storage.try_reserve_exact(1).ok()?;
    storage.push(cold);
    Some(storage.into_boxed_slice())
}

pub(super) enum Frame {
    Value(Value),
    Tuple {
        source: Value,
        arity: usize,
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
        count: u32,
        prefix: u32,
    },
    ListEmit {
        cursor: Value,
        remaining: usize,
    },
    ListBegin {
        source: Value,
        prefix: u32,
    },
    ListStream {
        cursor: Value,
        count: u32,
    },
    ListEnd {
        count: u32,
    },
    Cold(Box<[ColdFrame]>),
}

const _: () = assert!(core::mem::size_of::<Frame>() <= 32);

fn project<T>(result: Result<T, Projection>) -> Result<T, YieldingResumeFailure> {
    result.map_err(|error| match error {
        Projection::Allocation => YieldingResumeFailure::Allocation,
        _ => YieldingResumeFailure::Projection,
    })
}

fn required<T>(value: Option<T>) -> Result<T, YieldingResumeFailure> {
    value.ok_or(YieldingResumeFailure::Projection)
}

#[inline]
fn push(stream: &mut SelectedEtfEncodeStream, event: Event) -> SelectedEtfEncodeAdvance {
    SelectedEtfContinuation::push_encode_event(stream, event)
}

#[inline]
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

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn advance_value_cold(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    size_only: bool,
    deterministic: bool,
    source: Value,
    step: Step,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
    match step {
        Step::BigInt { sign, limb_count } => {
            let result = push(stream, Event::BeginBigInt { sign, limb_count });
            if retry(&result) {
                frames.push(Frame::Value(source));
            } else if size_only {
                let high = required(project(
                    reader.etf_encode_bigint_limb(
                        &source,
                        limb_count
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
                    count: limb_count,
                    next: 0,
                });
            }
            Ok(result)
        }
        Step::Identity(identity) => {
            let event = match identity {
                Identity::Reference(value) => Event::Reference(value),
                Identity::MagicReference { reference, payload } => {
                    Event::MagicReference { reference, payload }
                }
                Identity::Port(value) => Event::Port(value),
                Identity::Pid(value) => Event::Pid(value),
            };
            let result = push(stream, event);
            if retry(&result) {
                frames.push(Frame::Value(source));
            }
            Ok(result)
        }
        Step::Function => {
            let header = required(project(reader.etf_encode_fun_header(&source))?)?;
            let count = header.env_len;
            let fun_source = project(source.try_clone())?;
            let Some(cold) = try_cold(ColdFrame::Fun {
                source: fun_source,
                count,
                next: 0,
            }) else {
                frames.push(Frame::Value(source));
                return Ok(SelectedEtfEncodeAdvance::Retry);
            };
            let result = push(stream, Event::BeginFun(header));
            if retry(&result) {
                frames.push(Frame::Value(source));
            } else {
                frames.push(Frame::Cold(cold));
            }
            Ok(result)
        }
        Step::Map { pairs: count } => {
            // Admit the cursor and cold frame before the map header changes the stream.
            let Some(cursor) = try_map_cursor() else {
                frames.push(Frame::Value(source));
                return Ok(SelectedEtfEncodeAdvance::Retry);
            };
            let map_source = project(source.try_clone())?;
            let Some(cold) = try_cold(if deterministic && !size_only {
                ColdFrame::MapCollect {
                    source: map_source,
                    cursor,
                    pairs: Vec::new(),
                    count,
                    pending: None,
                }
            } else {
                ColdFrame::MapStream {
                    source: map_source,
                    cursor,
                    remaining: count,
                    pending: None,
                }
            }) else {
                frames.push(Frame::Value(source));
                return Ok(SelectedEtfEncodeAdvance::Retry);
            };
            let result = push(stream, Event::BeginMap { pair_count: count });
            if retry(&result) {
                frames.push(Frame::Value(source));
            } else {
                frames.push(Frame::Cold(cold));
            }
            Ok(result)
        }
        Step::NativeRecord { .. } => {
            let header = required(project(reader.etf_encode_record_header(&source))?)?;
            let field_count = header.field_names.len();
            let record_source = project(source.try_clone())?;
            let Some(cold) = try_cold(ColdFrame::Record {
                source: record_source,
                fields: header.field_names,
                field: 0,
                value: 0,
                announced: false,
            }) else {
                frames.push(Frame::Value(source));
                return Ok(SelectedEtfEncodeAdvance::Retry);
            };
            let result = push(
                stream,
                Event::BeginNativeRecord {
                    module: header.module,
                    name: header.name,
                    is_exported: header.is_exported,
                    field_count,
                },
            );
            if retry(&result) {
                frames.push(Frame::Value(source));
            } else {
                frames.push(Frame::Cold(cold));
            }
            Ok(result)
        }
        Step::Resource => Ok(SelectedEtfEncodeAdvance::Badarg),
        Step::Small(_)
        | Step::Float(_)
        | Step::Atom(_)
        | Step::Nil
        | Step::Tuple { .. }
        | Step::Binary { .. }
        | Step::ListCell => unreachable!("hot step handled in advance"),
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn advance_binary_cold(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    scattered: &mut Vec<SelectedEtfIovecSource>,
    size_only: bool,
    units: &mut i64,
    source: Value,
    bit_len: u64,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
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
                usize::try_from(bit_len / 8).map_err(|_| YieldingResumeFailure::Projection)?,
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
    if !scatter && !size_only && bit_len.is_multiple_of(8) && !stream.uses_iovec_layout() {
        let copy = bit_len.div_ceil(8) > ((*units).max(0) as u64).saturating_mul(8);
        if !copy
            && let Some(res) = project(
                reader.with_etf_encode_aligned_binary_bytes(&source, |bytes| {
                    stream.push_aligned_binary_bytes(bytes)
                }),
            )?
        {
            let result = SelectedEtfContinuation::encode_event_result(res);
            if retry(&result) {
                frames.push(Frame::Value(source));
            }
            return Ok(result);
        }
    }
    if size_only && !scatter && bit_len.is_multiple_of(8) {
        let byte_len =
            usize::try_from(bit_len / 8).map_err(|_| YieldingResumeFailure::Projection)?;
        let result = SelectedEtfContinuation::encode_event_result(
            stream.count_aligned_binary_bytes(byte_len),
        );
        if retry(&result) {
            frames.push(Frame::Value(source));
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
    Ok(result)
}

#[cold]
#[inline(never)]
fn advance_bigint(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    source: Value,
    count: usize,
    next: usize,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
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

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn advance_binary_frame(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    units: &mut i64,
    source: Value,
    bit_len: u64,
    next: u64,
    copy: bool,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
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
    let (bits, mut width) = required(project(reader.etf_encode_binary_chunk(&source, next))?)?;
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

#[cold]
#[inline(never)]
fn advance_list_emit(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    cursor: Value,
    remaining: usize,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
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

#[cold]
#[inline(never)]
fn advance_cold_frame(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    size_only: bool,
    units: &mut i64,
    mut cold: Box<[ColdFrame]>,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
    match &mut cold[0] {
        ColdFrame::Fun {
            source,
            count,
            next,
        } => {
            if *next == *count {
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::Cold(cold));
                }
                return Ok(result);
            }
            let child = project(reader.etf_encode_child(source, *next))?;
            *next += 1;
            frames.push(Frame::Cold(cold));
            frames.push(Frame::Value(child));
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
        ColdFrame::MapStream {
            source,
            cursor,
            remaining,
            pending,
        } => {
            let selected = match pending.take() {
                Some(selected) => Some(selected),
                None => project(reader.etf_encode_map_next(source, cursor))?
                    .map(|pair| (pair, cursor.take_internal_bitmap_work())),
            };
            if let Some((pair, mut internal)) = selected {
                if *remaining == 0 {
                    return Err(YieldingResumeFailure::Projection);
                }
                if !pay_map_internal(&mut internal, size_only, units) {
                    *pending = Some((pair, internal));
                    frames.push(Frame::Cold(cold));
                    return Ok(SelectedEtfEncodeAdvance::Trapped);
                }
                // The common pre-pop reserve admits these three seats before
                // progress. LIFO visits the complete key, then its value,
                // before selecting another pair from the original provider.
                *remaining -= 1;
                frames.push(Frame::Cold(cold));
                frames.push(Frame::Value(pair.1));
                frames.push(Frame::Value(pair.0));
                Ok(SelectedEtfEncodeAdvance::Advanced)
            } else {
                if *remaining != 0 {
                    return Err(YieldingResumeFailure::Projection);
                }
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::Cold(cold));
                }
                Ok(result)
            }
        }
        ColdFrame::MapCollect {
            source,
            cursor,
            pairs,
            count,
            pending,
        } => {
            pairs
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let selected = match pending.take() {
                Some(selected) => Some(selected),
                None => project(reader.etf_encode_map_next(source, cursor))?
                    .map(|pair| (pair, cursor.take_internal_bitmap_work())),
            };
            if let Some((pair, mut internal)) = selected {
                if !pay_map_internal(&mut internal, size_only, units) {
                    *pending = Some((pair, internal));
                    frames.push(Frame::Cold(cold));
                    return Ok(SelectedEtfEncodeAdvance::Trapped);
                }
                pairs.push(pair);
                frames.push(Frame::Cold(cold));
            } else {
                if pairs.len() != *count {
                    return Err(YieldingResumeFailure::Projection);
                }
                let count = *count;
                let collected = std::mem::take(pairs);
                cold[0] = if count == 0 {
                    ColdFrame::Map {
                        pairs: collected,
                        next: 0,
                        value: false,
                    }
                } else {
                    ColdFrame::MapSort {
                        sort: sort::MapSort::new(collected)?,
                    }
                };
                frames.push(Frame::Cold(cold));
            }
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
        ColdFrame::MapSort { sort } => {
            if sort.advance(reader, units)? {
                let ColdFrame::MapSort { sort } = std::mem::replace(
                    &mut cold[0],
                    ColdFrame::Map {
                        pairs: Vec::new(),
                        next: 0,
                        value: false,
                    },
                ) else {
                    unreachable!()
                };
                cold[0] = ColdFrame::Map {
                    pairs: sort.into_pairs(),
                    next: 0,
                    value: false,
                };
                frames.push(Frame::Cold(cold));
                Ok(SelectedEtfEncodeAdvance::Advanced)
            } else {
                frames.push(Frame::Cold(cold));
                Ok(SelectedEtfEncodeAdvance::Trapped)
            }
        }
        ColdFrame::Map { pairs, next, value } => {
            if *next == pairs.len() {
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::Cold(cold));
                }
                return Ok(result);
            }
            let child = project(if *value {
                pairs[*next].1.try_clone()
            } else {
                pairs[*next].0.try_clone()
            })?;
            *next += usize::from(*value);
            *value = !*value;
            frames.push(Frame::Cold(cold));
            frames.push(Frame::Value(child));
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
        ColdFrame::Record {
            source,
            fields,
            field,
            value,
            announced,
        } => {
            if let Some(atom) = fields.get(*field) {
                let result = push(stream, Event::NativeRecordField { atom: atom.clone() });
                *field += usize::from(!retry(&result));
                frames.push(Frame::Cold(cold));
                return Ok(result);
            }
            if *value == fields.len() {
                let result = push(stream, Event::End);
                if retry(&result) {
                    frames.push(Frame::Cold(cold));
                }
                return Ok(result);
            }
            if !*announced {
                let result = push(stream, Event::NativeRecordValue);
                *announced = !retry(&result);
                frames.push(Frame::Cold(cold));
                return Ok(result);
            }
            let child = project(reader.etf_encode_child(source, *value))?;
            *value += 1;
            *announced = false;
            frames.push(Frame::Cold(cold));
            frames.push(Frame::Value(child));
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
    }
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
    let mut steps_used = 1usize;
    advance_bounded(
        reader,
        stream,
        frames,
        scattered,
        size_only,
        deterministic,
        units,
        64,
        &mut steps_used,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn advance_bounded(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    scattered: &mut Vec<SelectedEtfIovecSource>,
    size_only: bool,
    deterministic: bool,
    units: &mut i64,
    max_batch: usize,
    steps_used: &mut usize,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
    advance_bounded_inner(
        reader,
        stream,
        frames,
        scattered,
        size_only,
        deterministic,
        units,
        max_batch,
        steps_used,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn advance_bounded_inner(
    reader: &Reader<'_>,
    stream: &mut SelectedEtfEncodeStream,
    frames: &mut Vec<Frame>,
    scattered: &mut Vec<SelectedEtfIovecSource>,
    size_only: bool,
    deterministic: bool,
    units: &mut i64,
    max_batch: usize,
    steps_used: &mut usize,
    mut largest_binary: Option<&mut usize>,
) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
    *steps_used = 1;
    let batch_limit = max_batch.clamp(1, 64);
    if frames.capacity() - frames.len() < 2 && frames.try_reserve(2).is_err() {
        return Ok(SelectedEtfEncodeAdvance::Retry);
    }
    let Some(frame) = frames.pop() else {
        return Ok(SelectedEtfEncodeAdvance::Complete);
    };
    match frame {
        Frame::Value(source) => {
            let event = match project(reader.etf_encode_step(&source))? {
                Step::Small(value) => Event::Small(value),
                Step::Float(value) => Event::Float(value),
                Step::Atom(atom) => Event::Atom(atom),
                Step::Nil => Event::Nil,
                Step::Tuple { arity } => {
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
                Step::Binary { bit_len } => {
                    if let Some(largest) = largest_binary.as_mut() {
                        **largest = (**largest)
                            .max(usize::try_from(bit_len.div_ceil(8)).unwrap_or(usize::MAX));
                    }
                    if !stream.uses_iovec_layout() && bit_len.is_multiple_of(8) {
                        if size_only {
                            let byte_len = usize::try_from(bit_len / 8)
                                .map_err(|_| YieldingResumeFailure::Projection)?;
                            let result = SelectedEtfContinuation::encode_event_result(
                                stream.count_aligned_binary_bytes(byte_len),
                            );
                            if retry(&result) {
                                frames.push(Frame::Value(source));
                            }
                            return Ok(result);
                        }
                        let copy = bit_len.div_ceil(8) > ((*units).max(0) as u64).saturating_mul(8);
                        if !copy
                            && let Some(res) = project(
                                reader.with_etf_encode_aligned_binary_bytes(&source, |bytes| {
                                    stream.push_aligned_binary_bytes(bytes)
                                }),
                            )?
                        {
                            let result = SelectedEtfContinuation::encode_event_result(res);
                            if retry(&result) {
                                frames.push(Frame::Value(source));
                            }
                            return Ok(result);
                        }
                    }
                    return advance_binary_cold(
                        reader, stream, frames, scattered, size_only, units, source, bit_len,
                    );
                }
                Step::ListCell => {
                    let cursor = project(source.try_clone())?;
                    frames.push(Frame::ListScan {
                        source,
                        cursor,
                        count: 0,
                        prefix: 0,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced);
                }
                cold => {
                    return advance_value_cold(
                        reader,
                        stream,
                        frames,
                        size_only,
                        deterministic,
                        source,
                        cold,
                    );
                }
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
            mut next,
        } => {
            let mut batched = 0usize;
            while next < arity && *units > 1 && batched < batch_limit {
                let child = project(reader.etf_encode_tuple_child_fast(&source, next))?;
                let result = match project(reader.etf_encode_step(&child))? {
                    Step::Small(value) => push(stream, Event::Small(value)),
                    Step::Float(value) => push(stream, Event::Float(value)),
                    Step::Atom(atom) => push(stream, Event::Atom(atom)),
                    Step::Nil => push(stream, Event::Nil),
                    Step::Binary { bit_len }
                        if bit_len.is_multiple_of(8) && !stream.uses_iovec_layout() =>
                    {
                        if let Some(largest) = largest_binary.as_mut() {
                            **largest =
                                (**largest).max(usize::try_from(bit_len / 8).unwrap_or(usize::MAX));
                        }
                        if size_only {
                            let byte_len = usize::try_from(bit_len / 8)
                                .map_err(|_| YieldingResumeFailure::Projection)?;
                            SelectedEtfContinuation::encode_event_result(
                                stream.count_aligned_binary_bytes(byte_len),
                            )
                        } else {
                            let copy = bit_len.div_ceil(8)
                                > ((*units - 1).max(0) as u64).saturating_mul(8);
                            if copy {
                                *steps_used = batched + 1;
                                frames.push(Frame::Tuple {
                                    source,
                                    arity,
                                    next: next + 1,
                                });
                                frames.push(Frame::Value(child));
                                return Ok(SelectedEtfEncodeAdvance::Advanced);
                            }
                            let Some(res) = project(
                                reader.with_etf_encode_aligned_binary_bytes(&child, |bytes| {
                                    stream.push_aligned_binary_bytes(bytes)
                                }),
                            )?
                            else {
                                *steps_used = batched + 1;
                                frames.push(Frame::Tuple {
                                    source,
                                    arity,
                                    next: next + 1,
                                });
                                frames.push(Frame::Value(child));
                                return Ok(SelectedEtfEncodeAdvance::Advanced);
                            };
                            SelectedEtfContinuation::encode_event_result(res)
                        }
                    }
                    _ => {
                        *steps_used = batched + 1;
                        frames.push(Frame::Tuple {
                            source,
                            arity,
                            next: next + 1,
                        });
                        frames.push(Frame::Value(child));
                        return Ok(SelectedEtfEncodeAdvance::Advanced);
                    }
                };
                if retry(&result) {
                    *steps_used = batched.max(1);
                    frames.push(Frame::Tuple {
                        source,
                        arity,
                        next,
                    });
                    return Ok(result);
                }
                if !matches!(result, SelectedEtfEncodeAdvance::Advanced) {
                    *steps_used = batched.max(1);
                    return Ok(result);
                }
                *units -= 1;
                next += 1;
                batched += 1;
            }
            if next == arity {
                *steps_used = batched.max(1);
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
            if batched > 0 {
                *steps_used = batched;
                frames.push(Frame::Tuple {
                    source,
                    arity,
                    next,
                });
                return Ok(SelectedEtfEncodeAdvance::Advanced);
            }
            let child = project(reader.etf_encode_tuple_child_fast(&source, next))?;
            frames.push(Frame::Tuple {
                source,
                arity,
                next: next + 1,
            });
            frames.push(Frame::Value(child));
            Ok(SelectedEtfEncodeAdvance::Advanced)
        }
        Frame::BigInt {
            source,
            count,
            next,
        } => advance_bigint(reader, stream, frames, source, count, next),
        Frame::Binary {
            source,
            bit_len,
            next,
            copy,
        } => advance_binary_frame(reader, stream, frames, units, source, bit_len, next, copy),
        Frame::ListScan {
            source,
            cursor,
            count,
            prefix,
        } => {
            if let Some((_head, tail, head_byte)) =
                project(reader.etf_encode_list_cell(&cursor, true))?
            {
                let byte = count < u32::from(u16::MAX) && head_byte.is_some();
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
            let byte_len = count as usize;
            let result = push(stream, Event::BeginString { byte_len });
            if retry(&result) {
                frames.push(Frame::ListScan {
                    source,
                    cursor,
                    count,
                    prefix,
                });
            } else {
                *units -= if size_only {
                    i64::from(prefix / 2)
                } else {
                    i64::from(prefix)
                };
                if size_only {
                    return Ok(SelectedEtfContinuation::encode_event_result(
                        stream.count_string_payload(),
                    ));
                }
                frames.push(Frame::ListEmit {
                    cursor: source,
                    remaining: byte_len,
                });
            }
            Ok(result)
        }
        Frame::ListBegin { source, prefix } => {
            let result = push(stream, Event::BeginStreamingList);
            if retry(&result) {
                frames.push(Frame::ListBegin { source, prefix });
            } else {
                *units -= i64::from(prefix / 2);
                frames.push(Frame::ListStream {
                    cursor: source,
                    count: 0,
                });
            }
            Ok(result)
        }
        Frame::ListStream {
            mut cursor,
            mut count,
        } => {
            let mut batched = 0usize;
            while batched < batch_limit && *units > 1 {
                let Some((head, tail, _)) = project(reader.etf_encode_list_cell(&cursor, false))?
                else {
                    *steps_used = batched + 1;
                    frames.push(Frame::ListEnd { count });
                    frames.push(Frame::Value(cursor));
                    return Ok(SelectedEtfEncodeAdvance::Advanced);
                };
                let next_count = count
                    .checked_add(1)
                    .ok_or(YieldingResumeFailure::Projection)?;
                let event = match project(reader.etf_encode_step(&head))? {
                    Step::Small(value) => Event::Small(value),
                    Step::Float(value) => Event::Float(value),
                    Step::Atom(atom) => Event::Atom(atom),
                    Step::Nil => Event::Nil,
                    Step::Tuple { arity } => {
                        *steps_used = batched + 1;
                        let result = push(stream, Event::BeginTuple { arity });
                        if retry(&result) {
                            frames.push(Frame::ListStream {
                                cursor: tail,
                                count: next_count,
                            });
                            frames.push(Frame::Value(head));
                        } else if matches!(result, SelectedEtfEncodeAdvance::Advanced) {
                            *units -= 1;
                            frames.push(Frame::ListStream {
                                cursor: tail,
                                count: next_count,
                            });
                            frames.push(Frame::Tuple {
                                source: head,
                                arity,
                                next: 0,
                            });
                        }
                        return Ok(result);
                    }
                    _ => {
                        *steps_used = batched + 1;
                        frames.push(Frame::ListStream {
                            cursor: tail,
                            count: next_count,
                        });
                        frames.push(Frame::Value(head));
                        return Ok(SelectedEtfEncodeAdvance::Advanced);
                    }
                };
                let result = push(stream, event);
                if retry(&result) {
                    *steps_used = batched.max(1);
                    frames.push(Frame::ListStream { cursor, count });
                    return Ok(result);
                }
                if !matches!(result, SelectedEtfEncodeAdvance::Advanced) {
                    *steps_used = batched.max(1);
                    return Ok(result);
                }
                *units -= 1;
                cursor = tail;
                count = next_count;
                batched += 1;
            }
            if batched > 0 {
                *steps_used = batched;
                frames.push(Frame::ListStream { cursor, count });
                return Ok(SelectedEtfEncodeAdvance::Advanced);
            }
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
            advance_list_emit(reader, stream, frames, cursor, remaining)
        }
        Frame::Cold(cold) => advance_cold_frame(reader, stream, frames, size_only, units, cold),
    }
}

/// Drain the existing semantic writer within one caller-derived allowance.
/// No recovery association or heap mutation publishes on refusal.
#[cfg(test)]
pub(super) fn synchronous(
    reader: &Reader<'_>,
    source: Value,
    sizing_options: dreamvm_etf::SelectedEtfEncodeOptions,
    options: dreamvm_etf::SelectedEtfEncodeOptions,
    deterministic: bool,
    remaining: u32,
) -> Option<(Vec<u8>, u32)> {
    synchronous_bounded(
        reader,
        source,
        sizing_options,
        options,
        deterministic,
        remaining,
        usize::MAX,
    )
}

/// Drain the existing semantic writer within one caller-derived allowance and
/// host-step bound. No recovery association or heap mutation publishes on
/// refusal.
pub(super) fn synchronous_bounded(
    reader: &Reader<'_>,
    source: Value,
    sizing_options: dreamvm_etf::SelectedEtfEncodeOptions,
    options: dreamvm_etf::SelectedEtfEncodeOptions,
    deterministic: bool,
    remaining: u32,
    max_steps: usize,
) -> Option<(Vec<u8>, u32)> {
    if sizing_options.matches_uncompressed_nonlocal(&options) {
        match synchronous_single_pass(
            reader,
            source.try_clone().ok()?,
            options.clone(),
            deterministic,
            remaining,
            max_steps,
        )? {
            SinglePass::Complete(bytes, reductions) => return Some((bytes, reductions)),
            SinglePass::Reference => {}
        }
    }
    synchronous_two_pass(
        reader,
        source,
        sizing_options,
        options,
        deterministic,
        remaining,
        max_steps,
    )
}

/// Reference path for local/compressed output and precise allowance edges.
fn synchronous_two_pass(
    reader: &Reader<'_>,
    source: Value,
    sizing_options: dreamvm_etf::SelectedEtfEncodeOptions,
    options: dreamvm_etf::SelectedEtfEncodeOptions,
    deterministic: bool,
    remaining: u32,
    max_steps: usize,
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
    frames
        .try_reserve(32)
        .or_else(|_| frames.try_reserve(1))
        .ok()?;
    frames.push(Frame::Value(source.try_clone().ok()?));
    let mut scattered = Vec::new();
    let mut entry_paid = false;
    let mut sizing = SelectedEtfEncodeStream::new_external_size(sizing_options);
    let mut sizing_steps = 0usize;
    loop {
        if sizing_steps >= max_steps && !frames.is_empty() {
            return None;
        }
        if !admit_entry(&frames, true, &mut entry_paid, &mut units) {
            return None;
        }
        let max_batch = max_steps.saturating_sub(sizing_steps).clamp(1, 64);
        let mut step_work = 1usize;
        match advance_bounded(
            reader,
            &mut sizing,
            &mut frames,
            &mut scattered,
            true,
            deterministic,
            &mut units,
            max_batch,
            &mut step_work,
        )
        .ok()?
        {
            SelectedEtfEncodeAdvance::Advanced if units >= 0 => {
                sizing_steps = sizing_steps.saturating_add(step_work);
            }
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
    stream.reserve_single_buffer(size);
    frames.push(Frame::Value(source));
    entry_paid = true;
    if simple {
        units = i64::MAX;
    }
    loop {
        if !admit_entry(&frames, false, &mut entry_paid, &mut units) {
            return None;
        }
        let mut step_work = 1;
        match advance_bounded(
            reader,
            &mut stream,
            &mut frames,
            &mut scattered,
            false,
            deterministic,
            &mut units,
            64,
            &mut step_work,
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

enum SinglePass {
    Complete(Vec<u8>, u32),
    Reference,
}

/// Emit once while reconstructing the reference size and encode receipts.
/// A conservative admission keeps all reference entry/bitmap checks positive
/// and all binary copies uncharged. Edges rejoin the exact two-pass path.
fn synchronous_single_pass(
    reader: &Reader<'_>,
    source: Value,
    options: dreamvm_etf::SelectedEtfEncodeOptions,
    deterministic: bool,
    remaining: u32,
    max_steps: usize,
) -> Option<SinglePass> {
    let after_base = remaining.saturating_sub(1);
    let initial = (i64::from(after_base) * 32).min(65_536);
    if initial <= 0 {
        return None;
    }
    let byte_envelope = usize::try_from(initial).ok()?.checked_mul(16)?;
    let mut stream = SelectedEtfEncodeStream::new(options, byte_envelope);
    stream.keep_single_buffer().ok()?;
    let mut frames = Vec::new();
    frames
        .try_reserve(32)
        .or_else(|_| frames.try_reserve(1))
        .ok()?;
    frames.push(Frame::Value(source));
    let mut scattered = Vec::new();
    let mut entry_paid = true;
    let mut sizing_units = 1i64; // Encoding's root entry is prepaid.
    let mut encode_units = 0i64;
    let mut steps = 0usize;
    let mut largest_binary = 0usize;
    loop {
        if let Some(Frame::Cold(cold)) = frames.last()
            && matches!(
                cold[0],
                ColdFrame::MapCollect { .. } | ColdFrame::MapSort { .. }
            )
        {
            // Size traversal does not sort. Retain the map's separate sort
            // receipt and host limit rather than estimate data-dependent work.
            return Some(SinglePass::Reference);
        }
        if steps >= max_steps && !frames.is_empty() {
            return Some(SinglePass::Reference);
        }
        let scanning_string = matches!(frames.last(), Some(Frame::ListScan { .. }));
        let mut units = i64::MAX;
        if !admit_entry(&frames, false, &mut entry_paid, &mut units) {
            return None;
        }
        let mut step_work = 1;
        let result = advance_bounded_inner(
            reader,
            &mut stream,
            &mut frames,
            &mut scattered,
            false,
            deterministic,
            &mut units,
            64,
            &mut step_work,
            Some(&mut largest_binary),
        )
        .ok()?;
        let debit = i64::MAX - units;
        encode_units += debit;
        sizing_units += debit;
        if scanning_string && let Some(Frame::ListEmit { remaining, .. }) = frames.last() {
            let bytes = i64::try_from(*remaining).ok()?;
            sizing_units -= bytes - bytes / 2;
        }
        // Both reference passes can finish with zero after a string debit,
        // but entry and bitmap admission are strict. Leave those edges to
        // the reference rather than making a speculative success visible.
        if sizing_units >= initial || sizing_units + encode_units >= initial {
            return Some(SinglePass::Reference);
        }
        match result {
            SelectedEtfEncodeAdvance::Advanced => steps = steps.saturating_add(step_work),
            SelectedEtfEncodeAdvance::Complete => break,
            // A bignum can shrink its tentative LARGE_BIG_EXT header at
            // completion. Let exact sizing resolve a temporary byte-cap miss.
            SelectedEtfEncodeAdvance::SystemLimit | SelectedEtfEncodeAdvance::Badarg => {
                return Some(SinglePass::Reference);
            }
            _ => return None,
        }
    }
    let mut finish = stream.finish().ok()?;
    let encoded = loop {
        let (encoded, _) = finish.resume_in_place(byte_envelope).ok()?;
        if let Some(encoded) = encoded {
            break encoded;
        }
    };
    let size = encoded.wire_len();
    let simple = size <= 64;
    let left = initial - sizing_units - encode_units;
    if steps.saturating_add(1) > max_steps
        || (!simple
            && (initial - sizing_units < sizing_units
                || left <= 1
                || largest_binary > usize::try_from(left).ok()?.saturating_mul(8)))
    {
        return Some(SinglePass::Reference);
    }
    // The encoding step count bounds the size walker: scalar payload and
    // ListEmit steps disappear there, and the positive allowance preserves
    // identical tuple/list batching. The largest binary fits even the final
    // allowance, so none can enter the reference's budget-dependent copy lane.
    let reductions = if simple {
        2
    } else {
        1 + SelectedEtfEncodeBudget::Active {
            initial,
            remaining: left,
            trap_reductions: after_base,
        }
        .completed_reductions()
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
    match bytes {
        dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes) => {
            Some(SinglePass::Complete(bytes, reductions))
        }
        dreamvm_etf::SelectedEtfEncodedBytes::Chunks(_) => None,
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
        .try_reserve(32)
        .or_else(|_| frames.try_reserve(1))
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
