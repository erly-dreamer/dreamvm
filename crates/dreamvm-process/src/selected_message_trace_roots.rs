//! Resident words for one original send or receive trace primitive.
//!
//! Program progress, source recipes and rootless continuations stay with the
//! scheduler transaction. This holder contributes the concrete word seats and
//! the same yielding slab and semantic-pair workspace to the process census.

use core::num::NonZeroU64;

use dreamvm_error::{YieldingBifContinuation, YieldingBifStart, YieldingResumeFailure};
use dreamvm_term::ExecutionWord;

use crate::yielding_roots::{ResidentYieldingRootSlab, ResidentYieldingSemanticPair};

pub struct SelectedMessageTraceRoots {
    pub generation: NonZeroU64,
    pub arguments: Vec<ExecutionWord>,
    pub result: ExecutionWord,
    pub yielding: Option<ResidentYieldingRootSlab>,
    pub semantic_pair: ResidentYieldingSemanticPair,
    pub detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
}

impl SelectedMessageTraceRoots {
    pub fn prepare(
        generation: NonZeroU64,
        argument_count: usize,
        nil: ExecutionWord,
    ) -> Result<Self, std::collections::TryReserveError> {
        let mut arguments = Vec::new();
        arguments.try_reserve_exact(argument_count)?;
        arguments.resize(argument_count, nil);
        Ok(Self {
            generation,
            arguments,
            result: nil,
            yielding: None,
            semantic_pair: ResidentYieldingSemanticPair::new(),
            detach: None,
        })
    }

    /// Bind only after the complete original slab exists. A preparation
    /// refusal leaves the scheduler's admission seed and argument seats intact.
    pub fn prepare_yielding(
        &mut self,
        start: &mut Option<YieldingBifStart>,
        nil: ExecutionWord,
    ) -> Result<
        (
            Box<dyn YieldingBifContinuation>,
            Vec<dreamvm_error::YieldingRootId>,
        ),
        YieldingResumeFailure,
    > {
        if self.yielding.is_some() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let seed = start.as_ref().ok_or(YieldingResumeFailure::InvalidRoot)?;
        // TRACE comparison and list-walk primitives retain only root IDs.
        // Map-query primitives use their original query authority instead.
        if seed.map_snapshot_seed_count() != 0 {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let (roots, ids, _) =
            ResidentYieldingRootSlab::prepare(self.generation, seed, &self.arguments, false, nil)?;
        let continuation = start
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?
            .bind(&ids, &[])?;
        self.yielding = Some(roots);
        self.arguments.clear();
        Ok((continuation, ids))
    }

    pub fn root_count(&self) -> usize {
        self.arguments
            .len()
            .checked_add(1)
            .and_then(|count| {
                count.checked_add(
                    self.yielding
                        .as_ref()
                        .map_or(0, ResidentYieldingRootSlab::root_count),
                )
            })
            .and_then(|count| count.checked_add(self.semantic_pair.semantic_roots.len()))
            .and_then(|count| {
                count.checked_add(self.detach.as_ref().map_or(0, |detach| detach.root_count()))
            })
            .expect("message trace root count fits usize")
    }

    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ExecutionWord),
        retain_pair: impl FnOnce(
            u64,
            usize,
            usize,
            usize,
            usize,
            &'roots mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        ),
    ) {
        let prefix = self
            .arguments
            .len()
            .checked_add(1)
            .expect("message trace prefix fits usize");
        for argument in &mut self.arguments {
            visit(argument);
        }
        visit(&mut self.result);
        let slab_count = self
            .yielding
            .as_ref()
            .map_or(0, ResidentYieldingRootSlab::root_count);
        let pair_source = self.semantic_pair.identity.map(|(left, right, _)| {
            let slab = self
                .yielding
                .as_ref()
                .expect("a message pair retains its original slab");
            (
                prefix
                    .checked_add(
                        slab.category_ordinal(left)
                            .expect("the pair's left ID belongs to the original slab"),
                    )
                    .expect("message pair ordinal fits usize"),
                prefix
                    .checked_add(
                        slab.category_ordinal(right)
                            .expect("the pair's right ID belongs to the original slab"),
                    )
                    .expect("message pair ordinal fits usize"),
            )
        });
        if let Some(slab) = &mut self.yielding {
            slab.visit_roots_mut(&mut visit);
        }
        if let Some((left, right)) = pair_source {
            let pair = &mut self.semantic_pair;
            pair.postcollection_left_category_ordinal = Some(left);
            pair.postcollection_right_category_ordinal = Some(right);
            let semantic_start = prefix
                .checked_add(slab_count)
                .expect("message pair semantic ordinal fits usize");
            let semantic_count = pair.semantic_roots.len();
            for word in &mut pair.semantic_roots {
                visit(word);
            }
            retain_pair(
                self.generation.get(),
                left,
                right,
                semantic_start,
                semantic_count,
                &mut pair.semantics,
            );
        } else {
            assert!(self.semantic_pair.semantic_roots.is_empty());
        }
        if let Some(detach) = &mut self.detach {
            detach.visit_roots_mut(visit);
        }
    }
}

pub struct SelectedMessageTraceRootsFlight {
    generation: NonZeroU64,
    arguments: Vec<ExecutionWord>,
    result: ExecutionWord,
    yielding: Option<ResidentYieldingRootSlab>,
    semantic_pair: crate::yielding_roots::ResidentYieldingSemanticPairOwnerFlight,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSessionTransfer>,
}

pub struct SelectedMessageTraceRootsForward {
    pair: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSessionOwnerTransferStorage>,
}

pub struct SelectedMessageTraceRootsInverse {
    pair: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage>,
}

impl SelectedMessageTraceRoots {
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (
            SelectedMessageTraceRootsForward,
            SelectedMessageTraceRootsInverse,
        ),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (pair_forward, pair_inverse) = self
            .semantic_pair
            .prepare_owner_transfer_storage(scope, lease)?;
        let detach_forward = self
            .detach
            .as_ref()
            .map(|detach| detach.prepare_owner_transfer_storage(scope, lease))
            .transpose()?;
        let detach_inverse = self
            .detach
            .as_ref()
            .map(|detach| detach.prepare_owner_rollback_storage(scope, lease))
            .transpose()?;
        Ok((
            SelectedMessageTraceRootsForward {
                pair: pair_forward,
                detach: detach_forward,
            },
            SelectedMessageTraceRootsInverse {
                pair: pair_inverse,
                detach: detach_inverse,
            },
        ))
    }

    pub fn into_prepared_owner_transfer(
        self,
        storage: SelectedMessageTraceRootsForward,
    ) -> SelectedMessageTraceRootsFlight {
        let Self {
            generation,
            arguments,
            result,
            yielding,
            semantic_pair,
            detach,
        } = self;
        let detach = match (detach, storage.detach) {
            (Some(detach), Some(storage)) => Some(detach.into_prepared_owner_transfer(storage)),
            (None, None) => None,
            _ => panic!("the original message detach retains its prepared transfer"),
        };
        SelectedMessageTraceRootsFlight {
            generation,
            arguments,
            result,
            yielding,
            semantic_pair: semantic_pair.into_prepared_owner_transfer(storage.pair),
            detach,
        }
    }
}

impl SelectedMessageTraceRootsFlight {
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        SelectedMessageTraceRootsInverse,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        Ok(SelectedMessageTraceRootsInverse {
            pair: self
                .semantic_pair
                .prepare_owner_restore_storage(scope, lease)?,
            detach: self
                .detach
                .as_ref()
                .map(|detach| detach.prepare_owner_restore_storage(scope, lease))
                .transpose()?,
        })
    }

    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        self.semantic_pair.validate_owner_restore(scope, lease)?;
        if let Some(detach) = &self.detach {
            detach.validate_owner_restore(scope, lease)?;
        }
        Ok(())
    }

    pub fn into_prepared_owner_restore(
        self,
        storage: SelectedMessageTraceRootsInverse,
    ) -> SelectedMessageTraceRoots {
        let Self {
            generation,
            arguments,
            result,
            yielding,
            semantic_pair,
            detach,
        } = self;
        let detach = match (detach, storage.detach) {
            (Some(detach), Some(storage)) => Some(detach.into_prepared_owner_restore(storage)),
            (None, None) => None,
            _ => panic!("the original message detach retains its prepared restoration"),
        };
        SelectedMessageTraceRoots {
            generation,
            arguments,
            result,
            yielding,
            semantic_pair: semantic_pair.into_prepared_owner_restore(storage.pair),
            detach,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedMessageTraceKind {
    Send,
    Receive,
}

#[derive(Clone, Debug)]
pub struct SelectedMessageTraceRootRequest {
    owner: dreamvm_term::Pid,
    kind: SelectedMessageTraceKind,
    generation: NonZeroU64,
}

pub struct SelectedMessageTraceRootBanks {
    owner: dreamvm_term::Pid,
    next_generation: Option<NonZeroU64>,
    pub send: Option<SelectedMessageTraceRoots>,
    pub receive: Option<SelectedMessageTraceRoots>,
}

pub struct SelectedMessageTraceRootBanksOwner(Box<[SelectedMessageTraceRootBanks; 1]>);

impl SelectedMessageTraceRootBanksOwner {
    pub fn prepare(owner: dreamvm_term::Pid) -> Result<Self, std::collections::TryReserveError> {
        let mut storage = Vec::new();
        storage.try_reserve_exact(1)?;
        storage.push(SelectedMessageTraceRootBanks {
            owner,
            next_generation: Some(NonZeroU64::MIN),
            send: None,
            receive: None,
        });
        Ok(Self(storage.into_boxed_slice().try_into().unwrap_or_else(
            |_| unreachable!("one message trace bank allocation retains one element"),
        )))
    }

    pub fn prepare_primitive(
        &mut self,
        kind: SelectedMessageTraceKind,
        argument_count: usize,
        nil: ExecutionWord,
    ) -> Result<SelectedMessageTraceRootRequest, YieldingResumeFailure> {
        let banks = &mut self.0[0];
        let slot = match kind {
            SelectedMessageTraceKind::Send => &mut banks.send,
            SelectedMessageTraceKind::Receive => &mut banks.receive,
        };
        if slot.is_some() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let generation = banks
            .next_generation
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let roots = SelectedMessageTraceRoots::prepare(generation, argument_count, nil)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        *slot = Some(roots);
        banks.next_generation = generation.get().checked_add(1).and_then(NonZeroU64::new);
        Ok(SelectedMessageTraceRootRequest {
            owner: banks.owner.clone(),
            kind,
            generation,
        })
    }

    pub fn roots_mut(
        &mut self,
        request: &SelectedMessageTraceRootRequest,
    ) -> Result<&mut SelectedMessageTraceRoots, YieldingResumeFailure> {
        let banks = &mut self.0[0];
        if banks.owner != request.owner {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let roots = match request.kind {
            SelectedMessageTraceKind::Send => banks.send.as_mut(),
            SelectedMessageTraceKind::Receive => banks.receive.as_mut(),
        }
        .ok_or(YieldingResumeFailure::InvalidRoot)?;
        if roots.generation != request.generation {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(roots)
    }

    pub fn finish_primitive(
        &mut self,
        request: &SelectedMessageTraceRootRequest,
    ) -> Result<SelectedMessageTraceRoots, YieldingResumeFailure> {
        self.roots_mut(request)?;
        let banks = &mut self.0[0];
        Ok(match request.kind {
            SelectedMessageTraceKind::Send => banks.send.take(),
            SelectedMessageTraceKind::Receive => banks.receive.take(),
        }
        .expect("the exact validated message trace bank remains installed"))
    }

    pub fn banks(&self) -> &SelectedMessageTraceRootBanks {
        &self.0[0]
    }

    pub fn banks_mut(&mut self) -> &mut SelectedMessageTraceRootBanks {
        &mut self.0[0]
    }
}

pub struct SelectedMessageTraceRootBanksForward {
    send: Option<SelectedMessageTraceRootsForward>,
    receive: Option<SelectedMessageTraceRootsForward>,
}

pub struct SelectedMessageTraceRootBanksInverse {
    original: Vec<SelectedMessageTraceRootBanks>,
    send: Option<SelectedMessageTraceRootsInverse>,
    receive: Option<SelectedMessageTraceRootsInverse>,
}

pub struct SelectedMessageTraceRootBanksFlight {
    owner: dreamvm_term::Pid,
    next_generation: Option<NonZeroU64>,
    send: Option<SelectedMessageTraceRootsFlight>,
    receive: Option<SelectedMessageTraceRootsFlight>,
}

impl SelectedMessageTraceRootBanksOwner {
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (
            SelectedMessageTraceRootBanksForward,
            SelectedMessageTraceRootBanksInverse,
        ),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let banks = self.banks();
        let send = banks
            .send
            .as_ref()
            .map(|roots| roots.prepare_owner_transfer_storage(scope, lease))
            .transpose()?;
        let receive = banks
            .receive
            .as_ref()
            .map(|roots| roots.prepare_owner_transfer_storage(scope, lease))
            .transpose()?;
        let (send_forward, send_inverse) = match send {
            Some((forward, inverse)) => (Some(forward), Some(inverse)),
            None => (None, None),
        };
        let (receive_forward, receive_inverse) = match receive {
            Some((forward, inverse)) => (Some(forward), Some(inverse)),
            None => (None, None),
        };
        Ok((
            SelectedMessageTraceRootBanksForward {
                send: send_forward,
                receive: receive_forward,
            },
            SelectedMessageTraceRootBanksInverse {
                original: Vec::new(),
                send: send_inverse,
                receive: receive_inverse,
            },
        ))
    }

    pub fn into_prepared_owner_transfer(
        self,
        storage: SelectedMessageTraceRootBanksForward,
        inverse: &mut SelectedMessageTraceRootBanksInverse,
    ) -> SelectedMessageTraceRootBanksFlight {
        let original: Box<[SelectedMessageTraceRootBanks]> = self.0;
        let mut original = original.into_vec();
        let SelectedMessageTraceRootBanks {
            owner,
            next_generation,
            send,
            receive,
        } = original
            .pop()
            .expect("one original message trace bank allocation");
        inverse.original = original;
        let send = match (send, storage.send) {
            (Some(roots), Some(storage)) => Some(roots.into_prepared_owner_transfer(storage)),
            (None, None) => None,
            _ => panic!("send roots retain their exact prepared transfer"),
        };
        let receive = match (receive, storage.receive) {
            (Some(roots), Some(storage)) => Some(roots.into_prepared_owner_transfer(storage)),
            (None, None) => None,
            _ => panic!("receive roots retain their exact prepared transfer"),
        };
        SelectedMessageTraceRootBanksFlight {
            owner,
            next_generation,
            send,
            receive,
        }
    }
}

impl SelectedMessageTraceRootBanksFlight {
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        SelectedMessageTraceRootBanksInverse,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let send = self
            .send
            .as_ref()
            .map(|roots| roots.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let receive = self
            .receive
            .as_ref()
            .map(|roots| roots.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let mut original = Vec::new();
        original
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        Ok(SelectedMessageTraceRootBanksInverse {
            original,
            send,
            receive,
        })
    }

    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(roots) = &self.send {
            roots.validate_owner_restore(scope, lease)?;
        }
        if let Some(roots) = &self.receive {
            roots.validate_owner_restore(scope, lease)?;
        }
        Ok(())
    }

    pub fn into_prepared_owner_restore(
        self,
        inverse: SelectedMessageTraceRootBanksInverse,
    ) -> SelectedMessageTraceRootBanksOwner {
        let SelectedMessageTraceRootBanksInverse {
            mut original,
            send: send_storage,
            receive: receive_storage,
        } = inverse;
        let Self {
            owner,
            next_generation,
            send,
            receive,
        } = self;
        let send = match (send, send_storage) {
            (Some(roots), Some(storage)) => Some(roots.into_prepared_owner_restore(storage)),
            (None, None) => None,
            _ => panic!("send roots retain their exact prepared restoration"),
        };
        let receive = match (receive, receive_storage) {
            (Some(roots), Some(storage)) => Some(roots.into_prepared_owner_restore(storage)),
            (None, None) => None,
            _ => panic!("receive roots retain their exact prepared restoration"),
        };
        assert!(original.is_empty() && original.capacity() >= 1);
        original.push(SelectedMessageTraceRootBanks {
            owner,
            next_generation,
            send,
            receive,
        });
        SelectedMessageTraceRootBanksOwner(original.into_boxed_slice().try_into().unwrap_or_else(
            |_| unreachable!("one restored message trace bank allocation retains one element"),
        ))
    }
}
