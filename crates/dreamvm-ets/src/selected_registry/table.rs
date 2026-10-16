//! Resident ETS table: options, metadata, storage, and the table object with its lookup result.

use std::fmt;
use std::sync::{Arc, RwLock};

use dreamvm_term::{OwnedTerm, Pid};
use erly_symbols::Atom;

use crate::{
    AccessMode, ResidentEtsHashTable, ResidentEtsOrderedTable, TableId, TableType,
    WriteConcurrency, effective_write_concurrency,
};

use super::cursors::{
    ResidentEtsBinaryInfoCursor, ResidentEtsBinaryInfoObjects, ResidentEtsBinaryInfoRejection,
    ResidentEtsBinaryInfoSource, ResidentEtsRawKeyCursor, ResidentEtsRawKeyRejection,
    ResidentEtsRawKeySource, ResidentEtsSlotCursor,
};
use super::fixation::{
    ResidentEtsFixation, ResidentEtsFixationObservation, ResidentEtsFixationRejection,
    ResidentEtsFixationSnapshot,
};
use super::handles::{ResidentEtsPublicHandle, ResidentEtsTid};
use super::info::{
    ResidentEtsInfoItem, ResidentEtsInfoSnapshot, ResidentEtsInfoStatistics, ResidentEtsInfoValue,
};

pub(crate) struct ResidentEtsTableOptions {
    pub(crate) table_type: TableType,
    pub(crate) named_table: bool,
    pub(crate) keypos: usize,
    pub(crate) read_concurrency: bool,
    pub(crate) write_concurrency: WriteConcurrency,
    pub(crate) compressed: bool,
    pub(crate) decentralized_counters: bool,
}

pub(crate) struct ResidentEtsTableMetadata {
    pub(crate) access: AccessMode,
    pub(crate) name: Atom,
    pub(crate) owner: Pid,
    pub(crate) heir: Option<(Pid, Option<OwnedTerm>)>,
    pub(crate) fixation: ResidentEtsFixation,
}

/// One selected table with typed metadata and table-owned Store state.
pub struct ResidentEtsTable {
    pub(crate) id: TableId,
    pub(crate) tid: ResidentEtsTid,
    pub(crate) options: ResidentEtsTableOptions,
    pub(crate) metadata: RwLock<ResidentEtsTableMetadata>,
    pub(crate) storage: ResidentEtsTableStorage,
}

pub(crate) enum ResidentEtsTableStorage {
    Hash(ResidentEtsHashTable),
    Ordered(ResidentEtsOrderedTable),
}

impl ResidentEtsTable {
    const INFO_BASE_WORDS: u64 = 300;
    const INFO_PER_OBJECT_WORDS: u64 = 6;

    /// Internal table identity.
    #[must_use]
    pub const fn id(&self) -> TableId {
        self.id
    }

    /// Admit a bounded fixation observation without copying the process list.
    /// Scalar roles are captured under one revision; scratch admission occurs
    /// outside the metadata guard and later copies revalidate that revision.
    ///
    /// # Errors
    /// Returns scratch refusal before copying any process identity.
    #[doc(hidden)]
    pub fn prepare_fixation_observation(
        self: &Arc<Self>,
    ) -> Result<ResidentEtsFixationObservation, ResidentEtsFixationRejection> {
        let (revision, length, total, time) = {
            let metadata = self
                .metadata
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                metadata.fixation.revision,
                metadata.fixation.processes.len(),
                metadata.fixation.total,
                metadata.fixation.time,
            )
        };
        let mut processes = Vec::new();
        processes
            .try_reserve_exact(length)
            .map_err(|_| ResidentEtsFixationRejection::Allocation)?;
        Ok(ResidentEtsFixationObservation {
            table: Arc::clone(self),
            revision,
            length,
            next: 0,
            snapshot: ResidentEtsFixationSnapshot {
                processes,
                total,
                time,
            },
        })
    }

    /// Clone the current canonical table name.
    #[must_use]
    pub fn name(&self) -> Atom {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .name
            .clone()
    }

    /// Logical table kind.
    #[must_use]
    pub const fn table_type(&self) -> TableType {
        self.options.table_type
    }

    /// One-based tuple key field.
    #[must_use]
    pub const fn keypos(&self) -> usize {
        self.options.keypos
    }

    /// Clone this table's stable anonymous identity for a continuation.
    /// The handle grants no lookup or access permission by itself.
    #[doc(hidden)]
    #[must_use]
    pub fn continuation_tid(&self) -> ResidentEtsTid {
        self.tid.clone()
    }

    /// Current public handle shape.
    #[must_use]
    pub fn public_handle(&self) -> ResidentEtsPublicHandle {
        if self.options.named_table {
            ResidentEtsPublicHandle::Named(self.name())
        } else {
            ResidentEtsPublicHandle::Anonymous(self.tid.clone())
        }
    }

    /// Clone the current owner identity.
    #[must_use]
    pub fn owner(&self) -> Pid {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .owner
            .clone()
    }

    pub(crate) fn owned_by(&self, owner: &Pid) -> bool {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .owner
            == *owner
    }

    /// Read the current access policy.
    #[must_use]
    pub fn access(&self) -> AccessMode {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .access
    }

    /// Parsed read-concurrency hint.
    #[must_use]
    pub const fn read_concurrency(&self) -> bool {
        self.options.read_concurrency
    }

    /// Parsed write-concurrency hint.
    #[must_use]
    pub const fn write_concurrency(&self) -> WriteConcurrency {
        self.options.write_concurrency
    }

    /// Parsed compressed-storage hint.
    #[must_use]
    pub const fn compressed(&self) -> bool {
        self.options.compressed
    }

    /// Parsed decentralized-counter hint.
    #[must_use]
    pub const fn decentralized_counters(&self) -> bool {
        self.options.decentralized_counters
    }

    /// Clone the current heir and independently owned transfer data.
    #[must_use]
    pub fn heir(&self) -> Option<(Pid, Option<OwnedTerm>)> {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .heir
            .clone()
    }

    /// Freeze the ordinary info fields in OTP's construction order.
    ///
    /// # Errors
    /// Returns a storage refusal before any metadata result is retained.
    ///
    /// # Panics
    /// Panics if an ordinary scalar metadata field has no scalar value.
    pub fn snapshot_info_all(
        &self,
    ) -> Result<ResidentEtsInfoValue, std::collections::TryReserveError> {
        use ResidentEtsInfoItem as Item;
        // erl_db.c::ets_info_1 prepends these fields to its result list.
        const ITEMS: [(&str, Item); 15] = [
            ("protection", Item::Protection),
            ("keypos", Item::Keypos),
            ("type", Item::Type),
            ("named_table", Item::NamedTable),
            ("node", Item::Node),
            ("size", Item::Size),
            ("name", Item::Name),
            ("heir", Item::Heir),
            ("owner", Item::Owner),
            ("memory", Item::Memory),
            ("compressed", Item::Compressed),
            ("write_concurrency", Item::WriteConcurrency),
            ("read_concurrency", Item::ReadConcurrency),
            ("decentralized_counters", Item::DecentralizedCounters),
            ("id", Item::Id),
        ];
        let mut fields = Vec::new();
        fields.try_reserve_exact(ITEMS.len())?;
        let metadata = self
            .metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = match &self.storage {
            ResidentEtsTableStorage::Hash(table) => table.object_count(),
            ResidentEtsTableStorage::Ordered(table) => table.object_count(),
        };
        for (name, item) in ITEMS {
            let value = match item {
                Item::Protection => {
                    ResidentEtsInfoValue::Atom(Atom::known(match metadata.access {
                        AccessMode::Public => "public",
                        AccessMode::Protected => "protected",
                        AccessMode::Private => "private",
                    }))
                }
                Item::WriteConcurrency => {
                    ResidentEtsInfoValue::WriteConcurrency(effective_write_concurrency(
                        self.options.table_type,
                        metadata.access,
                        self.options.write_concurrency,
                    ))
                }
                Item::Name => ResidentEtsInfoValue::Atom(metadata.name.clone()),
                Item::Owner => ResidentEtsInfoValue::Pid(metadata.owner.clone()),
                Item::Node => ResidentEtsInfoValue::Atom(metadata.owner.node_atom()),
                Item::Heir => match metadata.heir.as_ref() {
                    Some((heir, _)) => ResidentEtsInfoValue::Pid(heir.clone()),
                    None => ResidentEtsInfoValue::Atom(Atom::known("none")),
                },
                Item::Size => ResidentEtsInfoValue::Unsigned(count as u64),
                Item::Memory => ResidentEtsInfoValue::Unsigned(
                    Self::INFO_BASE_WORDS
                        .saturating_add((count as u64).saturating_mul(Self::INFO_PER_OBJECT_WORDS)),
                ),
                _ => self
                    .snapshot_info(item)
                    .value
                    .expect("ordinary info fields are scalar metadata"),
            };
            fields.push((Atom::known(name), value));
        }
        Ok(ResidentEtsInfoValue::Fields(fields))
    }

    /// Freeze one metadata or scalar `ets:info/2` result from this live table.
    ///
    /// `binary`, `stats`, `safe_fixed`, and `safe_fixed_monotonic_time`
    /// return no scalar value. Their bounded observations are driven separately
    /// so neither row nor fixer traversal monopolizes a scheduler slice.
    /// Use [`Self::prepare_fixation_observation`] for fixation fields.
    pub fn snapshot_info(&self, item: ResidentEtsInfoItem) -> ResidentEtsInfoSnapshot {
        let object_count = || match &self.storage {
            ResidentEtsTableStorage::Hash(table) => table.object_count(),
            ResidentEtsTableStorage::Ordered(table) => table.object_count(),
        };
        let value = match item {
            ResidentEtsInfoItem::Binary => None,
            ResidentEtsInfoItem::Compressed => {
                Some(ResidentEtsInfoValue::Boolean(self.options.compressed))
            }
            ResidentEtsInfoItem::DecentralizedCounters => Some(ResidentEtsInfoValue::Boolean(
                self.options.decentralized_counters,
            )),
            ResidentEtsInfoItem::Fixed => {
                let metadata = self
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some(ResidentEtsInfoValue::Boolean(metadata.fixation.total != 0))
            }
            ResidentEtsInfoItem::SafeFixed | ResidentEtsInfoItem::SafeFixedMonotonicTime => None,
            ResidentEtsInfoItem::Heir => {
                let metadata = self
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some(match metadata.heir.as_ref() {
                    Some((heir, _)) => ResidentEtsInfoValue::Pid(heir.clone()),
                    None => ResidentEtsInfoValue::Atom(Atom::known("none")),
                })
            }
            ResidentEtsInfoItem::Id => Some(ResidentEtsInfoValue::Tid(self.tid.clone())),
            ResidentEtsInfoItem::Keypos => {
                Some(ResidentEtsInfoValue::Unsigned(self.options.keypos as u64))
            }
            ResidentEtsInfoItem::Memory => {
                let words = Self::INFO_BASE_WORDS.saturating_add(
                    (object_count() as u64).saturating_mul(Self::INFO_PER_OBJECT_WORDS),
                );
                Some(ResidentEtsInfoValue::Unsigned(words))
            }
            ResidentEtsInfoItem::Name => Some(ResidentEtsInfoValue::Atom(self.name())),
            ResidentEtsInfoItem::NamedTable => {
                Some(ResidentEtsInfoValue::Boolean(self.options.named_table))
            }
            ResidentEtsInfoItem::Node => {
                let metadata = self
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some(ResidentEtsInfoValue::Atom(metadata.owner.node_atom()))
            }
            ResidentEtsInfoItem::Owner => {
                let metadata = self
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some(ResidentEtsInfoValue::Pid(metadata.owner.clone()))
            }
            ResidentEtsInfoItem::Protection => Some(ResidentEtsInfoValue::Atom(Atom::known(
                match self.access() {
                    AccessMode::Public => "public",
                    AccessMode::Protected => "protected",
                    AccessMode::Private => "private",
                },
            ))),
            ResidentEtsInfoItem::ReadConcurrency => {
                Some(ResidentEtsInfoValue::Boolean(self.options.read_concurrency))
            }
            ResidentEtsInfoItem::Size => {
                Some(ResidentEtsInfoValue::Unsigned(object_count() as u64))
            }
            ResidentEtsInfoItem::Stats => Some(match &self.storage {
                ResidentEtsTableStorage::Ordered(_) => ResidentEtsInfoValue::Boolean(false),
                ResidentEtsTableStorage::Hash(table) => {
                    let statistics = table.snapshot().statistics();
                    ResidentEtsInfoValue::Statistics(ResidentEtsInfoStatistics {
                        active_slots: statistics.active_slots,
                        average: statistics.average,
                        real_deviation: statistics.real_deviation,
                        expected_deviation: statistics.expected_deviation,
                        minimum: statistics.minimum,
                        maximum: statistics.maximum,
                        kept_items: statistics.kept_items,
                        locks: 1,
                    })
                }
            }),
            ResidentEtsInfoItem::Type => Some(ResidentEtsInfoValue::Atom(Atom::known(match self
                .options
                .table_type
            {
                TableType::Set => "set",
                TableType::Bag => "bag",
                TableType::DuplicateBag => "duplicate_bag",
                TableType::OrderedSet => "ordered_set",
            }))),
            ResidentEtsInfoItem::WriteConcurrency => Some(ResidentEtsInfoValue::WriteConcurrency(
                effective_write_concurrency(
                    self.options.table_type,
                    self.access(),
                    self.options.write_concurrency,
                ),
            )),
        };
        ResidentEtsInfoSnapshot { item, value }
    }

    /// Freeze this exact storage publication for a bounded `info/2` binary
    /// lease walk.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if the frozen backend cursor cannot reserve storage,
    /// or `Projection` if the immutable backend cannot supply its object cursor.
    pub fn begin_binary_info(
        &self,
    ) -> Result<ResidentEtsBinaryInfoCursor, ResidentEtsBinaryInfoRejection> {
        let source = match &self.storage {
            ResidentEtsTableStorage::Hash(table) => {
                ResidentEtsBinaryInfoSource::Hash(table.snapshot().begin_objects(false).map_err(
                    |rejection| match rejection {
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                            ResidentEtsBinaryInfoRejection::Allocation
                        }
                        _ => ResidentEtsBinaryInfoRejection::Projection,
                    },
                )?)
            }
            ResidentEtsTableStorage::Ordered(table) => ResidentEtsBinaryInfoSource::Ordered(
                table
                    .snapshot()
                    .begin_objects(false)
                    .map_err(|rejection| match rejection {
                        crate::ResidentEtsOrderedRejection::Allocation => {
                            ResidentEtsBinaryInfoRejection::Allocation
                        }
                        _ => ResidentEtsBinaryInfoRejection::Projection,
                    })?,
            ),
        };
        Ok(ResidentEtsBinaryInfoCursor {
            source: ResidentEtsBinaryInfoObjects::Table(source),
            current: None,
        })
    }

    /// Freeze one selected `slot/2` source after ordinary table access checks.
    /// Hash coordinates name physical head slots; ordered coordinates name
    /// zero-based node ranks. `None` is the exact terminal coordinate.
    ///
    /// # Errors
    /// `Projection` means an out-of-range coordinate or invalid source;
    /// `Allocation` leaves the original request available for retry.
    pub fn begin_slot(
        &self,
        slot: usize,
    ) -> Result<Option<ResidentEtsSlotCursor>, ResidentEtsRawKeyRejection> {
        match &self.storage {
            ResidentEtsTableStorage::Hash(table) => {
                let source = table.snapshot();
                if slot > 16 {
                    return Err(ResidentEtsRawKeyRejection::Projection);
                }
                if slot == 16 {
                    return Ok(None);
                }
                let cursor = source.begin_slots(slot).map_err(|reason| {
                    if reason == dreamvm_term::ResidentEtsSetStoreRejection::Allocation {
                        ResidentEtsRawKeyRejection::Allocation
                    } else {
                        ResidentEtsRawKeyRejection::Projection
                    }
                })?;
                Ok(Some(ResidentEtsSlotCursor::Hash(cursor)))
            }
            ResidentEtsTableStorage::Ordered(table) => {
                let source = table.snapshot();
                let count = source.object_count();
                if slot > count {
                    return Err(ResidentEtsRawKeyRejection::Projection);
                }
                if slot == count {
                    source.end_navigation();
                    return Ok(None);
                }
                #[cfg(feature = "ordered-slot-rank")]
                if source.object_count() == source.key_count() {
                    let cursor = source.begin_slot_rank(slot).map_err(|reason| {
                        if reason == crate::ResidentEtsOrderedRejection::Allocation {
                            ResidentEtsRawKeyRejection::Allocation
                        } else {
                            ResidentEtsRawKeyRejection::Projection
                        }
                    })?;
                    return Ok(Some(ResidentEtsSlotCursor::OrderedRank(cursor)));
                }
                let cursor = source.begin_navigation_objects(false).map_err(|reason| {
                    if reason == crate::ResidentEtsOrderedRejection::Allocation {
                        ResidentEtsRawKeyRejection::Allocation
                    } else {
                        ResidentEtsRawKeyRejection::Projection
                    }
                })?;
                Ok(Some(ResidentEtsSlotCursor::Ordered {
                    cursor,
                    skip: slot,
                    emitted: false,
                }))
            }
        }
    }

    /// Freeze one backend-order traversal for selected key navigation.
    /// Ordered tables traverse backward when `reverse` is true. Hash tables
    /// retain forward backend order, since their last/previous operations are
    /// synonymous with first/next. Access and live-table checks belong to the
    /// caller before this snapshot is taken.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if the frozen backend cursor cannot reserve storage,
    /// or `Projection` if the immutable backend cannot supply its object cursor.
    pub fn begin_raw_keys(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsRawKeyCursor, ResidentEtsRawKeyRejection> {
        let source = match &self.storage {
            ResidentEtsTableStorage::Hash(table) => {
                ResidentEtsRawKeySource::Hash(table.snapshot().begin_keys().map_err(|reason| {
                    match reason {
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                            ResidentEtsRawKeyRejection::Allocation
                        }
                        _ => ResidentEtsRawKeyRejection::Projection,
                    }
                })?)
            }
            ResidentEtsTableStorage::Ordered(table) => ResidentEtsRawKeySource::Ordered(
                table
                    .snapshot()
                    .begin_navigation_objects(reverse)
                    .map_err(|reason| {
                        if reason == crate::ResidentEtsOrderedRejection::Allocation {
                            ResidentEtsRawKeyRejection::Allocation
                        } else {
                            ResidentEtsRawKeyRejection::Projection
                        }
                    })?,
            ),
        };
        Ok(ResidentEtsRawKeyCursor {
            source,
            keypos: self.options.keypos,
            pending: None,
        })
    }

    /// Freeze the exact ordered search topology for next or previous lookup.
    /// Hash tables retain their existing backend traversal.
    ///
    /// # Errors
    /// Returns the unchanged hash traversal admission refusal.
    pub fn begin_raw_neighbor(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsRawKeyCursor, ResidentEtsRawKeyRejection> {
        match &self.storage {
            ResidentEtsTableStorage::Ordered(table) => Ok(ResidentEtsRawKeyCursor {
                source: ResidentEtsRawKeySource::Neighbor(
                    table.snapshot().neighbor(reverse).map_err(|reason| {
                        if reason == crate::ResidentEtsOrderedRejection::Allocation {
                            ResidentEtsRawKeyRejection::Allocation
                        } else {
                            ResidentEtsRawKeyRejection::Projection
                        }
                    })?,
                ),
                keypos: self.options.keypos,
                pending: None,
            }),
            ResidentEtsTableStorage::Hash(_) => self.begin_raw_keys(reverse),
        }
    }

    /// Selected callback-free storage for a hash-backed table.
    #[must_use]
    pub fn hash(&self) -> Option<&ResidentEtsHashTable> {
        match &self.storage {
            ResidentEtsTableStorage::Hash(table) => Some(table),
            ResidentEtsTableStorage::Ordered(_) => None,
        }
    }

    /// Selected callback-free storage for an ordered table.
    #[must_use]
    pub fn ordered(&self) -> Option<&ResidentEtsOrderedTable> {
        match &self.storage {
            ResidentEtsTableStorage::Hash(_) => None,
            ResidentEtsTableStorage::Ordered(table) => Some(table),
        }
    }
}

/// Resolution of a selected table locator.
pub enum ResidentEtsTableLookup {
    /// The exact table remains live.
    Live(Arc<ResidentEtsTable>),
    /// A named table or valid ETS tid is stale.
    Missing,
    /// A reference was not an ETS tid.
    InvalidReference,
    /// The locator belongs to another VM.
    Foreign,
    /// A private identity invariant failed.
    Invariant,
}

impl fmt::Debug for ResidentEtsTableLookup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Live(table) => formatter.debug_tuple("Live").field(&table.id()).finish(),
            Self::Missing => formatter.write_str("Missing"),
            Self::InvalidReference => formatter.write_str("InvalidReference"),
            Self::Foreign => formatter.write_str("Foreign"),
            Self::Invariant => formatter.write_str("Invariant"),
        }
    }
}
