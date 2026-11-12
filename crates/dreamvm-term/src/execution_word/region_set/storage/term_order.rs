//! Term order over the equality reader's existing immutable source loan.
//!
//! Map normalization owns only call-local borrowed coordinates. Key sorting
//! suspends on this same stack, including when a key contains another map.

#![forbid(unsafe_code)]

use super::super::lexical_semantic::compare_arithmetic_scalars;
use super::*;

#[derive(Clone, Copy)]
pub(super) enum OrderMode {
    Total,
    Arithmetic,
}

#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy)]
struct Operand<'a> {
    side: Side,
    node: ExactNode<'a>,
}

#[derive(Clone, Copy)]
struct Object<'a> {
    side: Side,
    object: ExactObject<'a>,
}

impl<'a> Object<'a> {
    fn field(self, index: usize) -> Operand<'a> {
        Operand {
            side: self.side,
            node: ExactNode::Field(self.object, index),
        }
    }
}

struct Pair<'a> {
    left: Operand<'a>,
    right: Operand<'a>,
    mode: OrderMode,
}

fn source<'a>(
    side: Side,
    left: &'a ExactSource<'a>,
    right: &'a ExactSource<'a>,
) -> &'a ExactSource<'a> {
    match side {
        Side::Left => left,
        Side::Right => right,
    }
}

#[derive(Clone, Copy)]
struct Entry<'a> {
    key: Operand<'a>,
    value: Operand<'a>,
}

/// Wide native Flat maps are valid. Their physical order differs from
/// semantic order only within the atom run; repeatedly projecting a canonical
/// ordinal would rebuild that run's sort for every key and value.
fn wide_flat<'a>(
    source: &'a ExactSource<'a>,
    object: ExactObject<'a>,
) -> Result<Option<FlatMapView<'a>>, PersistentMapRejection> {
    // The existing field projection uses inline atom scratch through 32.
    // This selects a read strategy, never an admission or relation work cap.
    Ok(source
        .resident_flat_map(object)?
        .filter(|map| map.pair_count() > 32))
}

struct MapInput<'a> {
    entries: Vec<Entry<'a>>,
    sort: Option<core::ops::Range<usize>>,
}

fn map_entries<'a>(
    map: ExactMap<'a>,
    side: Side,
    flat: Option<FlatMapView<'a>>,
) -> Result<MapInput<'a>, PersistentMapRejection> {
    let mut entries = Vec::new();
    let sort = if let Some(flat) = flat {
        let mut atom_start = None;
        let mut atom_end = 0;
        for index in 0..flat.pair_count() {
            let key = flat.loader_field_word(index)?;
            let value = flat.loader_field_word(index + flat.pair_count())?;
            if matches!(
                key.decode()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?,
                DecodedExecutionWord::Atom(_)
            ) {
                atom_start.get_or_insert(index);
                atom_end = index + 1;
            }
            push(
                &mut entries,
                Entry {
                    key: Operand {
                        side,
                        node: ExactNode::ResidentWord(key),
                    },
                    value: Operand {
                        side,
                        node: ExactNode::ResidentWord(value),
                    },
                },
            )?;
        }
        if entries.len() != flat.pair_count() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        atom_start
            .filter(|start| atom_end - start > 1)
            .map(|start| start..atom_end)
    } else {
        let mut selected = map.entries()?;
        while let Some((key, value, _)) = selected.next()? {
            push(
                &mut entries,
                Entry {
                    key: Operand { side, node: key },
                    value: Operand { side, node: value },
                },
            )?;
        }
        (!map.is_indexed()).then_some(0..entries.len())
    };
    Ok(MapInput { entries, sort })
}

/// One bottom-up merge pass. A pending key comparison returns to the caller's
/// ordinary order stack; no Rust comparator recursively enters term order.
#[derive(Default)]
struct Sort {
    start: usize,
    limit: usize,
    width: usize,
    block: usize,
    middle: usize,
    end: usize,
    left: usize,
    right: usize,
    output: usize,
    waiting: bool,
}

impl Sort {
    fn new(range: core::ops::Range<usize>) -> Self {
        Self {
            start: range.start,
            limit: range.end,
            width: 1,
            block: range.start,
            middle: range.start,
            end: range.start,
            left: range.start,
            right: range.start,
            output: range.start,
            waiting: false,
        }
    }

    fn resume<'a>(
        &mut self,
        entries: &mut Vec<Entry<'a>>,
        scratch: &mut Vec<Entry<'a>>,
        order: Ordering,
    ) -> Option<Pair<'a>> {
        if self.waiting {
            let selected = if order != Ordering::Greater {
                let selected = self.left;
                self.left += 1;
                selected
            } else {
                let selected = self.right;
                self.right += 1;
                selected
            };
            scratch[self.output] = entries[selected];
            self.output += 1;
            self.waiting = false;
        }
        let len = self.limit;
        let range_len = len - self.start;
        loop {
            if self.width >= range_len {
                return None;
            }
            if self.output == self.end {
                self.block = self.end;
                if self.block == len {
                    core::mem::swap(entries, scratch);
                    self.width = self.width.saturating_mul(2);
                    self.block = self.start;
                    if self.width >= range_len {
                        return None;
                    }
                }
                self.middle = self.block.saturating_add(self.width).min(len);
                self.end = self.middle.saturating_add(self.width).min(len);
                self.left = self.block;
                self.right = self.middle;
                self.output = self.block;
            }
            if self.left < self.middle && self.right < self.end {
                self.waiting = true;
                return Some(Pair {
                    left: entries[self.left].key,
                    right: entries[self.right].key,
                    mode: OrderMode::Total,
                });
            }
            while self.left < self.middle {
                scratch[self.output] = entries[self.left];
                self.left += 1;
                self.output += 1;
            }
            while self.right < self.end {
                scratch[self.output] = entries[self.right];
                self.right += 1;
                self.output += 1;
            }
        }
    }
}

enum MapPhase {
    SortLeft,
    SortRight,
    Keys(usize),
    Values(usize),
}

struct MapFrame<'a> {
    left: Vec<Entry<'a>>,
    right: Vec<Entry<'a>>,
    scratch: Vec<Entry<'a>>,
    sort: Sort,
    phase: MapPhase,
    waiting: bool,
    mode: OrderMode,
    right_sort: Option<core::ops::Range<usize>>,
}

enum MapStep<'a> {
    Compare(Pair<'a>),
    Done(Ordering),
}

impl<'a> MapFrame<'a> {
    fn new(
        left: MapInput<'a>,
        right: MapInput<'a>,
        mode: OrderMode,
    ) -> Result<Self, PersistentMapRejection> {
        if left.entries.is_empty() || left.entries.len() != right.entries.len() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let (phase, sort, right_sort) = if let Some(range) = left.sort {
            (MapPhase::SortLeft, Sort::new(range), right.sort)
        } else if let Some(range) = right.sort {
            (MapPhase::SortRight, Sort::new(range), None)
        } else {
            (MapPhase::Keys(0), Sort::default(), None)
        };
        let mut scratch = Vec::new();
        scratch.try_reserve_exact(left.entries.len()).map_err(|_| {
            PersistentMapRejection::Storage {
                stage: "borrowed map order scratch",
            }
        })?;
        // Preserve coordinates outside a partial atom-run sort across swaps.
        scratch.extend_from_slice(if matches!(phase, MapPhase::SortRight) {
            &right.entries
        } else {
            &left.entries
        });
        Ok(Self {
            left: left.entries,
            right: right.entries,
            scratch,
            sort,
            phase,
            waiting: false,
            mode,
            right_sort,
        })
    }

    fn resume(&mut self, order: Ordering) -> MapStep<'a> {
        loop {
            match self.phase {
                MapPhase::SortLeft => {
                    if let Some(pair) = self.sort.resume(&mut self.left, &mut self.scratch, order) {
                        return MapStep::Compare(pair);
                    }
                    self.phase = if let Some(range) = self.right_sort.take() {
                        self.sort = Sort::new(range);
                        self.scratch.copy_from_slice(&self.right);
                        MapPhase::SortRight
                    } else {
                        MapPhase::Keys(0)
                    };
                }
                MapPhase::SortRight => {
                    if let Some(pair) = self.sort.resume(&mut self.right, &mut self.scratch, order)
                    {
                        return MapStep::Compare(pair);
                    }
                    self.phase = MapPhase::Keys(0);
                }
                MapPhase::Keys(index) | MapPhase::Values(index) => {
                    let keys = matches!(self.phase, MapPhase::Keys(_));
                    let index = if self.waiting {
                        self.waiting = false;
                        if order != Ordering::Equal {
                            return MapStep::Done(order);
                        }
                        index + 1
                    } else {
                        index
                    };
                    if index == self.left.len() {
                        if keys {
                            self.phase = MapPhase::Values(0);
                            continue;
                        }
                        return MapStep::Done(Ordering::Equal);
                    }
                    self.phase = if keys {
                        MapPhase::Keys(index)
                    } else {
                        MapPhase::Values(index)
                    };
                    self.waiting = true;
                    return MapStep::Compare(Pair {
                        left: if keys {
                            self.left[index].key
                        } else {
                            self.left[index].value
                        },
                        right: if keys {
                            self.right[index].key
                        } else {
                            self.right[index].value
                        },
                        mode: if keys { OrderMode::Total } else { self.mode },
                    });
                }
            }
        }
    }
}

enum Frame<'a> {
    Fields {
        left: Object<'a>,
        right: Object<'a>,
        next: usize,
        count: usize,
        exact_keys: usize,
        mode: OrderMode,
    },
    Map(MapFrame<'a>),
}

pub(super) fn order<'a>(
    left: &'a ExactSource<'a>,
    right: &'a ExactSource<'a>,
    mode: OrderMode,
) -> Result<Ordering, PersistentMapRejection> {
    #[cfg(feature = "test-observability")]
    crate::storage_access_observation::note_order_comparison();
    let mut stack = Vec::new();
    let mut next = Some(Pair {
        left: Operand {
            side: Side::Left,
            node: ExactNode::Root,
        },
        right: Operand {
            side: Side::Right,
            node: ExactNode::Root,
        },
        mode,
    });
    let mut result = Ordering::Equal;
    loop {
        if let Some(pair) = next.take() {
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::note_order_pair();
            let a_source = source(pair.left.side, left, right);
            let b_source = source(pair.right.side, left, right);
            result = match (
                a_source.value(pair.left.node)?,
                b_source.value(pair.right.node)?,
            ) {
                (SemanticValue::Scalar(a), SemanticValue::Scalar(b)) => match pair.mode {
                    OrderMode::Total => compare_scalars(&a, &b),
                    OrderMode::Arithmetic => compare_arithmetic_scalars(&a, &b)?,
                },
                (SemanticValue::Scalar(a), SemanticValue::Object(b)) => {
                    let header = b_source.object_header(b)?;
                    let rank = scalar_rank(&a).cmp(&header.rank());
                    if rank == Ordering::Equal && matches!(a, SemanticScalar::EmptyTuple) {
                        crate::execution_word::persistent_map_store::empty_tuple_header_order(
                            header,
                        )?
                    } else {
                        rank
                    }
                }
                (SemanticValue::Object(a), SemanticValue::Scalar(b)) => {
                    let header = a_source.object_header(a)?;
                    let rank = header.rank().cmp(&scalar_rank(&b));
                    if rank == Ordering::Equal && matches!(b, SemanticScalar::EmptyTuple) {
                        crate::execution_word::persistent_map_store::empty_tuple_header_order(
                            header,
                        )?
                        .reverse()
                    } else {
                        rank
                    }
                }
                (SemanticValue::Object(a), SemanticValue::Object(b)) => {
                    if a_source.same_source(b_source) && a == b {
                        Ordering::Equal
                    } else {
                        let a_header = a_source.object_header(a)?;
                        let b_header = b_source.object_header(b)?;
                        let a_object = Object {
                            side: pair.left.side,
                            object: a,
                        };
                        let b_object = Object {
                            side: pair.right.side,
                            object: b,
                        };
                        let header =
                            compare_object_headers(a_source, a, a_header, b_source, b, b_header)?;
                        if header != Ordering::Equal {
                            header
                        } else {
                            let count = a_header.value_count();
                            if count != b_header.value_count() {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                            if let SemanticObjectHeader::Map { pair_count, .. } = a_header {
                                if pair_count != 0 {
                                    let a_map = a_source.map(a, pair_count)?;
                                    let b_map = b_source.map(b, pair_count)?;
                                    let a_flat = wide_flat(a_source, a)?;
                                    let b_flat = wide_flat(b_source, b)?;
                                    // Indexed means semantic order, not raw pair order:
                                    // resident Flat fields use their checked canonical order;
                                    // Fragment fields use the actual root's canonical
                                    // publication schedule, also used by literals.
                                    if matches!(
                                        (a_map, b_map),
                                        (ExactMap::Indexed(..), ExactMap::Indexed(..))
                                    ) && a_flat.is_none()
                                        && b_flat.is_none()
                                    {
                                        push(
                                            &mut stack,
                                            Frame::Fields {
                                                left: a_object,
                                                right: b_object,
                                                next: 0,
                                                count,
                                                exact_keys: pair_count,
                                                mode: pair.mode,
                                            },
                                        )?;
                                    } else {
                                        push(
                                            &mut stack,
                                            Frame::Map(MapFrame::new(
                                                map_entries(a_map, pair.left.side, a_flat)?,
                                                map_entries(b_map, pair.right.side, b_flat)?,
                                                pair.mode,
                                            )?),
                                        )?;
                                    }
                                }
                            } else if count != 0 {
                                push(
                                    &mut stack,
                                    Frame::Fields {
                                        left: a_object,
                                        right: b_object,
                                        next: 0,
                                        count,
                                        exact_keys: 0,
                                        mode: pair.mode,
                                    },
                                )?;
                            }
                            Ordering::Equal
                        }
                    }
                }
            };
        }
        loop {
            let Some(frame) = stack.pop() else {
                return Ok(result);
            };
            match frame {
                Frame::Fields {
                    left,
                    right,
                    next: index,
                    count,
                    exact_keys,
                    mode,
                } => {
                    if result != Ordering::Equal || index == count {
                        continue;
                    }
                    if index + 1 < count {
                        push(
                            &mut stack,
                            Frame::Fields {
                                left,
                                right,
                                next: index + 1,
                                count,
                                exact_keys,
                                mode,
                            },
                        )?;
                    }
                    next = Some(Pair {
                        left: left.field(index),
                        right: right.field(index),
                        mode: if index < exact_keys {
                            OrderMode::Total
                        } else {
                            mode
                        },
                    });
                    break;
                }
                Frame::Map(mut frame) => match frame.resume(result) {
                    MapStep::Done(order) => result = order,
                    MapStep::Compare(pair) => {
                        push(&mut stack, Frame::Map(frame))?;
                        next = Some(pair);
                        break;
                    }
                },
            }
        }
    }
}

impl RegionSetTermRef<'_> {
    fn borrowed_order(
        &self,
        other: &RegionSetTermRef<'_>,
        mode: OrderMode,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.borrowed_order_typed(other, mode)
            .map_err(term_ref::map_live_semantic_rejection)
    }

    pub(in crate::execution_word::region_set::storage) fn compare_map_build_key(
        &self,
        other: &RegionSetTermRef<'_>,
    ) -> Result<Ordering, PersistentMapRejection> {
        self.borrowed_order_typed(other, OrderMode::Total)
    }

    fn borrowed_order_typed(
        &self,
        other: &RegionSetTermRef<'_>,
        mode: OrderMode,
    ) -> Result<Ordering, PersistentMapRejection> {
        if core::ptr::eq(self.owner, other.owner) && self.word == other.word {
            return Ok(Ordering::Equal);
        }
        let left_source = SocketMessageSource {
            live: self.semantic_source()?,
        };
        let right_source = SocketMessageSource {
            live: other.semantic_source()?,
        };
        let left = ExactSource::Resident(&left_source);
        let right = ExactSource::Resident(&right_source);
        order(&left, &right, mode)
    }

    fn borrowed_order_activated(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
        mode: OrderMode,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        let left_source = SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        };
        let left = ExactSource::Resident(&left_source);
        let right = ExactSource::Activated(other);
        order(&left, &right, mode).map_err(term_ref::map_live_semantic_rejection)
    }

    /// Compare terms by exact numeric type and canonical BEAM key order.
    ///
    /// # Errors
    ///
    /// Rejects malformed storage or fallible local scratch reservation.
    pub fn total_cmp(
        &self,
        other: &RegionSetTermRef<'_>,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.borrowed_order(other, OrderMode::Total)
    }

    /// Compare terms with arithmetic numeric ties, as BEAM's `<` operator.
    ///
    /// # Errors
    ///
    /// Rejects malformed storage or fallible local scratch reservation.
    pub fn arithmetic_cmp(
        &self,
        other: &RegionSetTermRef<'_>,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.borrowed_order(other, OrderMode::Arithmetic)
    }

    /// Compare a resident term with an activated literal in exact key order.
    ///
    /// # Errors
    ///
    /// Rejects malformed storage or fallible local scratch reservation.
    pub fn total_cmp_activated(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.borrowed_order_activated(other, OrderMode::Total)
    }

    /// Compare a resident term with a literal using arithmetic numeric ties.
    ///
    /// # Errors
    ///
    /// Rejects malformed storage or fallible local scratch reservation.
    pub fn arithmetic_cmp_activated(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.borrowed_order_activated(other, OrderMode::Arithmetic)
    }
}

impl ActivatedModuleLiteralTermRef<'_> {
    /// Compare activated literal terms in exact key order.
    ///
    /// # Errors
    ///
    /// Rejects malformed storage or fallible local scratch reservation.
    pub fn total_cmp(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        let left = ExactSource::Activated(self);
        let right = ExactSource::Activated(other);
        order(&left, &right, OrderMode::Total).map_err(term_ref::map_live_semantic_rejection)
    }

    /// Compare activated literals with arithmetic numeric ties.
    ///
    /// # Errors
    ///
    /// Rejects malformed storage or fallible local scratch reservation.
    pub fn arithmetic_cmp(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        let left = ExactSource::Activated(self);
        let right = ExactSource::Activated(other);
        order(&left, &right, OrderMode::Arithmetic).map_err(term_ref::map_live_semantic_rejection)
    }
}
