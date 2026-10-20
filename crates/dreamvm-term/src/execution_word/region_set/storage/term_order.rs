//! Term order over the equality reader's existing immutable source loan.
//!
//! Map normalization owns only call-local borrowed coordinates. Key sorting
//! suspends on this same stack, including when a key contains another map.

#![forbid(unsafe_code)]

use super::super::lexical_semantic::compare_arithmetic_scalars;
use super::*;

#[derive(Clone, Copy)]
enum OrderMode {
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

fn map_entries<'a>(
    map: ExactMap<'a>,
    side: Side,
) -> Result<Vec<Entry<'a>>, PersistentMapRejection> {
    let mut entries = Vec::new();
    for (key, value, _) in map.entries() {
        push(
            &mut entries,
            Entry {
                key: Operand { side, node: key },
                value: Operand { side, node: value },
            },
        )?;
    }
    Ok(entries)
}

/// One bottom-up merge pass. A pending key comparison returns to the caller's
/// ordinary order stack; no Rust comparator recursively enters term order.
#[derive(Default)]
struct Sort {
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
    fn new() -> Self {
        Self {
            width: 1,
            ..Self::default()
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
        let len = entries.len();
        loop {
            if self.width >= len {
                return None;
            }
            if self.output == self.end {
                self.block = self.end;
                if self.block == len {
                    core::mem::swap(entries, scratch);
                    self.width = self.width.saturating_mul(2);
                    self.block = 0;
                    if self.width >= len {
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
    right_sorted: bool,
}

enum MapStep<'a> {
    Compare(Pair<'a>),
    Done(Ordering),
}

impl<'a> MapFrame<'a> {
    fn new(
        left: ExactMap<'a>,
        left_side: Side,
        right: ExactMap<'a>,
        right_side: Side,
        mode: OrderMode,
    ) -> Result<Self, PersistentMapRejection> {
        let left_sorted = matches!(left, ExactMap::Indexed(..));
        let right_sorted = matches!(right, ExactMap::Indexed(..));
        let left = map_entries(left, left_side)?;
        let right = map_entries(right, right_side)?;
        if left.is_empty() || left.len() != right.len() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(left.len())
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "borrowed map order scratch",
            })?;
        scratch.resize(left.len(), left[0]);
        Ok(Self {
            left,
            right,
            scratch,
            sort: Sort::new(),
            phase: if left_sorted {
                MapPhase::SortRight
            } else {
                MapPhase::SortLeft
            },
            waiting: false,
            mode,
            right_sorted,
        })
    }

    fn resume(&mut self, order: Ordering) -> MapStep<'a> {
        loop {
            match self.phase {
                MapPhase::SortLeft => {
                    if let Some(pair) = self.sort.resume(&mut self.left, &mut self.scratch, order) {
                        return MapStep::Compare(pair);
                    }
                    self.sort = Sort::new();
                    self.phase = MapPhase::SortRight;
                }
                MapPhase::SortRight => {
                    if !self.right_sorted {
                        if let Some(pair) =
                            self.sort.resume(&mut self.right, &mut self.scratch, order)
                        {
                            return MapStep::Compare(pair);
                        }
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

fn order<'a>(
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
                    scalar_rank(&a).cmp(&b_source.object_header(b)?.rank())
                }
                (SemanticValue::Object(a), SemanticValue::Scalar(b)) => {
                    a_source.object_header(a)?.rank().cmp(&scalar_rank(&b))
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
                                    // Indexed means semantic order, not raw pair order:
                                    // resident Flat fields use flat_map_field_word;
                                    // Fragment fields use the actual root's canonical
                                    // publication schedule, also used by literals.
                                    if matches!(
                                        (a_map, b_map),
                                        (ExactMap::Indexed(..), ExactMap::Indexed(..))
                                    ) {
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
                                                a_map,
                                                pair.left.side,
                                                b_map,
                                                pair.right.side,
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
        if core::ptr::eq(self.owner, other.owner) && self.word == other.word {
            return Ok(Ordering::Equal);
        }
        let left = ExactSource::Resident(SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        });
        let right = ExactSource::Resident(SocketMessageSource {
            live: other
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        });
        order(&left, &right, mode).map_err(term_ref::map_live_semantic_rejection)
    }

    fn borrowed_order_activated(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
        mode: OrderMode,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        let left = ExactSource::Resident(SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        });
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
