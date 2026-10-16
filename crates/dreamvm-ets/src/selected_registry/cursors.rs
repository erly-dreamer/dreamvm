//! Resumable ETS cursors: raw-key, slot, raw-lookup, and binary-info walks.

use dreamvm_term::{
    BinaryRefcInfo, OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor,
    OwnedTermRolePath, OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection, ResidentEtsHashSnapshot,
    ResidentEtsHashSnapshotStep, ResidentEtsObjectCursor,
};

// Keep the frozen traversal state inline. Boxing introduces another allocation
// refusal when admitting a cursor without changing its retained table owners.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentEtsBinaryInfoSource {
    Hash(ResidentEtsHashSnapshot),
    Ordered(crate::ResidentEtsOrderedSnapshotCursor),
}

// Preserve the same allocation-free transfer of an already admitted cursor
// into whole-table or selected-key binary observation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentEtsBinaryInfoObjects {
    Table(ResidentEtsBinaryInfoSource),
    HashKey(ResidentEtsObjectCursor),
    OrderedKey(crate::ResidentEtsOrderedObjectCursor),
    Empty,
}

// Keep the source in its admitted cursor instead of adding a fallible phase
// allocation. The cursor is retained by the existing cold ETS receipt.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentEtsRawKeySource {
    Hash(dreamvm_term::ResidentEtsHashKeyCursor),
    Ordered(crate::ResidentEtsOrderedSnapshotCursor),
    Neighbor(crate::selected_ordered_store::ResidentEtsOrderedNeighborCursor),
}

/// One immutable, work-bounded traversal of table keys in backend order.
///
/// A bag may yield its key more than once. The resident caller performs exact
/// comparison and skips equal keys when implementing `raw_next/2`.
#[must_use = "an ETS key cursor must be advanced or retired"]
pub struct ResidentEtsRawKeyCursor {
    pub(crate) source: ResidentEtsRawKeySource,
    pub(crate) keypos: usize,
    // A failed key projection must not consume this object on retry.
    pub(crate) pending: Option<OwnedTerm>,
}

/// Why one selected key traversal could not advance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsRawKeyRejection {
    /// The immutable snapshot or key projection could not allocate.
    Allocation,
    /// The retained object does not satisfy its table tuple contract.
    Projection,
}

/// One call-local immutable slot traversal in the selected backend topology.
#[must_use = "the slot cursor retains its exact table version"]
#[allow(
    clippy::large_enum_variant,
    reason = "the cursor retains its admitted hash traversal without another allocation"
)]
pub enum ResidentEtsSlotCursor {
    /// One of the canonical hash head's sixteen physical slots.
    Hash(dreamvm_term::ResidentEtsHashSlotCursor),
    /// Singleton ordered nodes selected by their retained physical subtree ranks.
    #[cfg(feature = "ordered-slot-rank")]
    OrderedRank(crate::ResidentEtsOrderedSlotCursor),
    /// One zero-based ordered node rank.
    Ordered {
        /// Exact ordered source publication.
        cursor: crate::ResidentEtsOrderedSnapshotCursor,
        /// Nodes remaining before the requested rank.
        skip: usize,
        /// Whether the requested object was already emitted.
        emitted: bool,
    },
}

impl ResidentEtsSlotCursor {
    /// Advance bounded source work without observing a later publication.
    ///
    /// # Errors
    /// Refuses typed source projection without consuming that object.
    pub fn advance(
        &mut self,
        budget: usize,
    ) -> Result<dreamvm_term::ResidentEtsHashSlotStep, (ResidentEtsRawKeyRejection, usize)> {
        use dreamvm_term::ResidentEtsHashSlotStep as Step;
        match self {
            #[cfg(feature = "ordered-slot-rank")]
            Self::OrderedRank(cursor) => cursor.advance(budget).map_err(|(reason, work)| {
                (
                    if reason == crate::ResidentEtsOrderedRejection::Allocation {
                        ResidentEtsRawKeyRejection::Allocation
                    } else {
                        ResidentEtsRawKeyRejection::Projection
                    },
                    work,
                )
            }),
            Self::Hash(cursor) => cursor.advance(budget).map_err(|failure| {
                if failure.rejection == dreamvm_term::ResidentEtsSetStoreRejection::Allocation {
                    (ResidentEtsRawKeyRejection::Allocation, failure.work)
                } else {
                    (ResidentEtsRawKeyRejection::Projection, failure.work)
                }
            }),
            Self::Ordered {
                cursor,
                skip,
                emitted,
            } => {
                if *emitted {
                    return Ok(Step::End { work: 0 });
                }
                for index in 0..budget {
                    let object = cursor
                        .next()
                        .map_err(|reason| {
                            if reason == crate::ResidentEtsOrderedRejection::Allocation {
                                (ResidentEtsRawKeyRejection::Allocation, index + 1)
                            } else {
                                (ResidentEtsRawKeyRejection::Projection, index + 1)
                            }
                        })?
                        .ok_or((ResidentEtsRawKeyRejection::Projection, index + 1))?;
                    if *skip != 0 {
                        *skip -= 1;
                        continue;
                    }
                    *emitted = true;
                    return Ok(Step::Object {
                        object,
                        work: index + 1,
                    });
                }
                Ok(Step::Pending { work: budget })
            }
        }
    }
}

/// Objects belonging to one selected key in the same immutable navigation version.
#[must_use = "the selected bucket retains its immutable source"]
pub enum ResidentEtsRawLookupCursor {
    /// Exact hash bucket, including bag multiplicity.
    Hash(ResidentEtsObjectCursor),
    /// Exact ordered node object vector.
    Ordered(crate::ResidentEtsOrderedObjectCursor),
}

impl ResidentEtsRawLookupCursor {
    /// Number of retained objects.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Hash(cursor) => cursor.len(),
            Self::Ordered(cursor) => cursor.len(),
        }
    }

    /// Whether the selected bucket is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Advance one object without observing a newer table version.
    ///
    /// # Errors
    /// Retains the selected object on source projection refusal.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<OwnedTerm>, ResidentEtsRawKeyRejection> {
        match self {
            Self::Hash(cursor) => cursor.next().map_err(|reason| match reason {
                dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                    ResidentEtsRawKeyRejection::Allocation
                }
                _ => ResidentEtsRawKeyRejection::Projection,
            }),
            Self::Ordered(cursor) => Ok(cursor.next()),
        }
    }
}

impl ResidentEtsRawKeyCursor {
    /// Whether the retained ordered search has selected its physical neighbor.
    #[must_use]
    pub fn ordered_neighbor_ready(&self) -> bool {
        matches!(&self.source, ResidentEtsRawKeySource::Neighbor(cursor) if cursor.ready())
    }

    /// Whether the next ordered search step needs an upper semantic comparison.
    #[must_use]
    pub fn ordered_neighbor_needs_comparison(&self) -> bool {
        match &self.source {
            ResidentEtsRawKeySource::Neighbor(cursor) => cursor.needs_comparison(),
            _ => true,
        }
    }

    /// Advance one retained ordered search or physical subtree edge.
    pub fn advance_ordered_neighbor(&mut self, order: std::cmp::Ordering) {
        if let ResidentEtsRawKeySource::Neighbor(cursor) = &mut self.source {
            cursor.advance(order);
        }
    }

    /// Freeze the current canonical key and its objects from one cursor version.
    ///
    /// # Errors
    /// Refusal preserves the current seat and traversal state.
    pub fn selected_lookup(
        &self,
    ) -> Result<(OwnedTerm, ResidentEtsRawLookupCursor), ResidentEtsRawKeyRejection> {
        match &self.source {
            ResidentEtsRawKeySource::Hash(cursor) => cursor
                .current_key_objects()
                .map(|(key, objects)| (key, ResidentEtsRawLookupCursor::Hash(objects)))
                .map_err(|reason| match reason {
                    dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                        ResidentEtsRawKeyRejection::Allocation
                    }
                    _ => ResidentEtsRawKeyRejection::Projection,
                }),
            ResidentEtsRawKeySource::Neighbor(cursor) => {
                let key = cursor
                    .candidate()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                let objects = cursor
                    .current_objects()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                Ok((key, ResidentEtsRawLookupCursor::Ordered(objects)))
            }
            ResidentEtsRawKeySource::Ordered(cursor) => {
                let objects = cursor
                    .current_objects()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                let mut probe = cursor
                    .current_objects()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                let object = probe.next().ok_or(ResidentEtsRawKeyRejection::Projection)?;
                let path = OwnedTermRolePath::root()
                    .tuple_field(self.keypos - 1)
                    .map_err(|_| ResidentEtsRawKeyRejection::Allocation)?;
                let roles = object
                    .select_same_backing_roles(Box::new([path]))
                    .map_err(|failure| match failure.rejection {
                        dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                            ResidentEtsRawKeyRejection::Allocation
                        }
                        _ => ResidentEtsRawKeyRejection::Projection,
                    })?
                    .into_roles();
                let key = roles
                    .into_iter()
                    .next()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                Ok((key, ResidentEtsRawLookupCursor::Ordered(objects)))
            }
        }
    }

    /// Advance one canonical key seat, retaining deleted-anchor qualification.
    /// `live = false` validates a navigation anchor but is never a returned row.
    ///
    /// # Errors
    /// Returns source admission or projection refusal without consuming that key.
    ///
    /// # Panics
    /// Panics if the hash branch reaches the ordered-only projection path.
    pub fn next_with_liveness(
        &mut self,
    ) -> Result<Option<(OwnedTerm, bool)>, ResidentEtsRawKeyRejection> {
        if let ResidentEtsRawKeySource::Hash(keys) = &mut self.source {
            return keys.next().map_err(|reason| match reason {
                dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                    ResidentEtsRawKeyRejection::Allocation
                }
                _ => ResidentEtsRawKeyRejection::Projection,
            });
        }
        if let ResidentEtsRawKeySource::Neighbor(cursor) = &self.source {
            return Ok(cursor.candidate().map(|key| (key, true)));
        }
        let path = OwnedTermRolePath::root()
            .tuple_field(self.keypos - 1)
            .map_err(|_| ResidentEtsRawKeyRejection::Allocation)?;
        let object = match self.pending.take() {
            Some(object) => Some(object),
            None => match &mut self.source {
                ResidentEtsRawKeySource::Hash(_) => {
                    unreachable!("hash key seats were handled above")
                }
                ResidentEtsRawKeySource::Neighbor(_) => {
                    unreachable!("neighbor seats handled above")
                }
                ResidentEtsRawKeySource::Ordered(rows) => rows.next().map_err(|reason| {
                    if reason == crate::ResidentEtsOrderedRejection::Allocation {
                        ResidentEtsRawKeyRejection::Allocation
                    } else {
                        ResidentEtsRawKeyRejection::Projection
                    }
                })?,
            },
        };
        let Some(object) = object else {
            return Ok(None);
        };
        let roles = match object.select_same_backing_roles(Box::new([path])) {
            Ok(selection) => selection.into_roles(),
            Err(failure) => {
                self.pending = Some(failure.source);
                return Err(match failure.rejection {
                    dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                        ResidentEtsRawKeyRejection::Allocation
                    }
                    _ => ResidentEtsRawKeyRejection::Projection,
                });
            }
        };
        roles
            .into_iter()
            .next()
            .ok_or(ResidentEtsRawKeyRejection::Projection)
            .map(|key| Some((key, true)))
    }
}

/// One work-bounded, version-bound observation of table-owned binary leases.
#[must_use = "an ETS binary-info cursor must be advanced or retired"]
pub struct ResidentEtsBinaryInfoCursor {
    pub(crate) source: ResidentEtsBinaryInfoObjects,
    pub(crate) current: Option<OwnedTermVisitCursor>,
}

/// One bounded binary-info traversal outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsBinaryInfoProgress {
    /// The frozen table graph has more work.
    Pending {
        /// Exact semantic events consumed in this slice.
        work_charged: usize,
        /// Physical hash snapshot steps attempted in this slice.
        scan_work: usize,
    },
    /// One retained binary occurrence was observed.
    Descriptor {
        /// Opaque retained allocation data for this occurrence.
        info: BinaryRefcInfo,
        /// Exact semantic events consumed in this slice.
        work_charged: usize,
        /// Physical hash snapshot steps attempted in this slice.
        scan_work: usize,
    },
    /// The frozen table graph is complete.
    End {
        /// Physical hash snapshot steps attempted before exhaustion.
        scan_work: usize,
    },
}

/// Why a version-bound binary-info traversal could not continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsBinaryInfoRejection {
    /// Host-only traversal storage could not grow.
    Allocation,
    /// The immutable table or term graph failed its sealed contract.
    Projection,
}

/// Binary observation refusal and its attempted physical scan work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentEtsBinaryInfoFailure {
    /// Original observation refusal.
    pub rejection: ResidentEtsBinaryInfoRejection,
    /// Physical hash snapshot steps attempted before refusal.
    pub scan_work: usize,
}

#[derive(Default)]
struct ResidentEtsBinaryInfoObserver {
    info: Option<BinaryRefcInfo>,
}

impl OwnedTermBoundedVisitor for ResidentEtsBinaryInfoObserver {
    type Error = core::convert::Infallible;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::BeginBinary {
                refc_info: Some(info),
                ..
            } => {
                debug_assert!(self.info.is_none(), "one work unit emits at most one event");
                self.info = Some(info);
            }
            // Resource custody is validated by the diagnostic cursor, but
            // native handles are not off-heap binary allocations.
            OwnedTermBoundedVisitEvent::Resource => {}
            _ => {}
        }
        Ok(())
    }
}

impl ResidentEtsBinaryInfoCursor {
    /// Observe only the exact hash key selected by the resident ETS route.
    pub fn from_hash_key(objects: ResidentEtsObjectCursor) -> Self {
        Self {
            source: ResidentEtsBinaryInfoObjects::HashKey(objects),
            current: None,
        }
    }

    /// Observe only the exact ordered key selected by the resident ETS route.
    pub fn from_ordered_key(objects: crate::ResidentEtsOrderedObjectCursor) -> Self {
        Self {
            source: ResidentEtsBinaryInfoObjects::OrderedKey(objects),
            current: None,
        }
    }

    /// An exact key absent from a live table has no binary references.
    pub fn empty_key() -> Self {
        Self {
            source: ResidentEtsBinaryInfoObjects::Empty,
            current: None,
        }
    }

    /// Advance at most one semantic graph event.
    ///
    /// Every object and all internal traversal owners remain held by the
    /// frozen source. MagicRef recovery hooks are not published because this
    /// diagnostic does not export any reference identity.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` when snapshot or semantic traversal storage is
    /// refused, or `Projection` when the frozen object cannot be observed by
    /// the binary-info cursor.
    ///
    /// # Panics
    ///
    /// Panics if the internal current-object state is absent after selection.
    pub fn advance(
        &mut self,
    ) -> Result<ResidentEtsBinaryInfoProgress, ResidentEtsBinaryInfoFailure> {
        if self.current.is_none() {
            let object = match &mut self.source {
                ResidentEtsBinaryInfoObjects::Table(ResidentEtsBinaryInfoSource::Hash(cursor)) => {
                    let step =
                        cursor
                            .advance(1)
                            .map_err(|failure| ResidentEtsBinaryInfoFailure {
                                rejection: if failure.rejection
                                    == dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                                {
                                    ResidentEtsBinaryInfoRejection::Allocation
                                } else {
                                    ResidentEtsBinaryInfoRejection::Projection
                                },
                                scan_work: failure.work,
                            })?;
                    return Ok(match step {
                        ResidentEtsHashSnapshotStep::Pending { work } => {
                            ResidentEtsBinaryInfoProgress::Pending {
                                work_charged: 0,
                                scan_work: work,
                            }
                        }
                        ResidentEtsHashSnapshotStep::End { work } => {
                            ResidentEtsBinaryInfoProgress::End { scan_work: work }
                        }
                        ResidentEtsHashSnapshotStep::Object { object, work } => {
                            self.current =
                                Some(OwnedTermVisitCursor::new_for_diagnostic_observation(object));
                            ResidentEtsBinaryInfoProgress::Pending {
                                work_charged: 0,
                                scan_work: work,
                            }
                        }
                    });
                }
                ResidentEtsBinaryInfoObjects::Table(ResidentEtsBinaryInfoSource::Ordered(
                    cursor,
                )) => match cursor.next() {
                    Ok(object) => object,
                    Err(crate::ResidentEtsOrderedRejection::Allocation) => {
                        return Err(ResidentEtsBinaryInfoFailure {
                            rejection: ResidentEtsBinaryInfoRejection::Allocation,
                            scan_work: 0,
                        });
                    }
                    Err(_) => {
                        return Err(ResidentEtsBinaryInfoFailure {
                            rejection: ResidentEtsBinaryInfoRejection::Projection,
                            scan_work: 0,
                        });
                    }
                },
                ResidentEtsBinaryInfoObjects::HashKey(cursor) => match cursor.next() {
                    Ok(object) => object,
                    Err(dreamvm_term::ResidentEtsSetStoreRejection::Allocation) => {
                        return Err(ResidentEtsBinaryInfoFailure {
                            rejection: ResidentEtsBinaryInfoRejection::Allocation,
                            scan_work: 0,
                        });
                    }
                    Err(_) => {
                        return Err(ResidentEtsBinaryInfoFailure {
                            rejection: ResidentEtsBinaryInfoRejection::Projection,
                            scan_work: 0,
                        });
                    }
                },
                ResidentEtsBinaryInfoObjects::OrderedKey(cursor) => cursor.next(),
                ResidentEtsBinaryInfoObjects::Empty => None,
            };
            let Some(object) = object else {
                return Ok(ResidentEtsBinaryInfoProgress::End { scan_work: 0 });
            };
            self.current = Some(OwnedTermVisitCursor::new_for_diagnostic_observation(object));
        }

        self.advance_current()
            .map_err(|rejection| ResidentEtsBinaryInfoFailure {
                rejection,
                scan_work: 0,
            })
    }

    fn advance_current(
        &mut self,
    ) -> Result<ResidentEtsBinaryInfoProgress, ResidentEtsBinaryInfoRejection> {
        let cursor = self.current.as_mut().expect("a table object was selected");
        let mut observer = ResidentEtsBinaryInfoObserver::default();
        let progress =
            cursor
                .resume(&mut observer, 1)
                .map_err(|failure| match failure.rejection {
                    OwnedTermVisitCursorRejection::Storage => {
                        ResidentEtsBinaryInfoRejection::Allocation
                    }
                    OwnedTermVisitCursorRejection::Visitor(error) => match error {},
                    OwnedTermVisitCursorRejection::EmptyWorkBudget
                    | OwnedTermVisitCursorRejection::Projection
                    | OwnedTermVisitCursorRejection::Resource
                    | OwnedTermVisitCursorRejection::PrivateTerm
                    | OwnedTermVisitCursorRejection::MagicReferenceSave(_)
                    | OwnedTermVisitCursorRejection::Terminal => {
                        ResidentEtsBinaryInfoRejection::Projection
                    }
                })?;
        let (work_charged, ready) = match progress {
            OwnedTermVisitCursorProgress::Pending { work_charged } => (work_charged, false),
            OwnedTermVisitCursorProgress::Ready { work_charged } => (work_charged, true),
            OwnedTermVisitCursorProgress::NeedCapacity {
                work_charged,
                required,
            } => {
                cursor
                    .reserve_work_capacity(required)
                    .map_err(|rejection| match rejection {
                        OwnedTermVisitCursorCapacityRejection::Storage => {
                            ResidentEtsBinaryInfoRejection::Allocation
                        }
                        OwnedTermVisitCursorCapacityRejection::CapacityShrink
                        | OwnedTermVisitCursorCapacityRejection::Terminal => {
                            ResidentEtsBinaryInfoRejection::Projection
                        }
                    })?;
                return Ok(ResidentEtsBinaryInfoProgress::Pending {
                    work_charged,
                    scan_work: 0,
                });
            }
        };
        if ready {
            drop(
                self.current
                    .take()
                    .expect("a ready cursor remains installed"),
            );
        }
        Ok(match observer.info {
            Some(info) => ResidentEtsBinaryInfoProgress::Descriptor {
                info,
                work_charged,
                scan_work: 0,
            },
            None => ResidentEtsBinaryInfoProgress::Pending {
                work_charged,
                scan_work: 0,
            },
        })
    }
}
