//! Immutable configuration sources and their one canonical cache transaction.

use dreamvm_term::{OwnedTerm, VmIdentityDomain};
use std::{collections::HashMap, sync::Arc};

#[derive(Debug)]
pub(super) struct ConfigFdCache {
    version: u64,
    state: ConfigFdCacheState,
}

#[derive(Debug)]
pub(super) enum ConfigFdCacheState {
    Launch(HashMap<i32, Arc<erly_etf::Term>>),
    Canonical {
        domain: VmIdentityDomain,
        map: OwnedTerm,
    },
}

pub(super) enum ConfigFdSnapshot {
    Launch {
        version: u64,
        entries: Vec<(i32, Arc<erly_etf::Term>)>,
    },
    Canonical {
        version: u64,
        map: OwnedTerm,
    },
}

#[derive(Debug)]
pub(super) enum ConfigFdCacheFailure {
    Capacity,
    ForeignVm,
}

/// One call retains its authored sources across cache-version conflicts.
/// Detached sources and plans carry no process execution roots. Only the
/// existing cohort detach session contributes a temporary resident suffix.
pub(super) struct ConfigFdCall {
    pub(super) init: Arc<super::InitArgs>,
    pub(super) domain: VmIdentityDomain,
    pub(super) set: bool,
    pub(super) snapshot: ConfigFdSnapshot,
    pub(super) detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    pub(super) sources: Option<dreamvm_term::OwnedTermCohort>,
}

impl ConfigFdCall {
    pub(super) fn root_count(&self) -> usize {
        self.detach.as_ref().map_or(0, |detach| detach.root_count())
    }

    pub(super) fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut dreamvm_term::ExecutionWord),
    ) {
        if let Some(detach) = self.detach.as_mut() {
            detach.visit_roots_mut(|root| visit(root));
        }
    }
}

/// The caller retains the write lock through terminal and cache publication.
/// This credit performs no allocation, callback, or resource retirement.
pub(super) struct ConfigFdPublicationCredit<'a> {
    cache: &'a mut ConfigFdCache,
    next_version: u64,
    domain: VmIdentityDomain,
}

impl Default for ConfigFdCache {
    fn default() -> Self {
        Self {
            version: 0,
            state: ConfigFdCacheState::Launch(HashMap::new()),
        }
    }
}

impl ConfigFdCache {
    pub(super) fn seed(&mut self, descriptors: impl IntoIterator<Item = (i32, erly_etf::Term)>) {
        let ConfigFdCacheState::Launch(entries) = &mut self.state else {
            panic!("configuration artifacts are seeded before VM cache publication");
        };
        entries.extend(
            descriptors
                .into_iter()
                .map(|(id, term)| (id, Arc::new(term))),
        );
    }

    pub(super) fn snapshot(
        &self,
        domain: &VmIdentityDomain,
    ) -> Result<ConfigFdSnapshot, ConfigFdCacheFailure> {
        match &self.state {
            ConfigFdCacheState::Launch(entries) => {
                let mut snapshot = Vec::new();
                snapshot
                    .try_reserve_exact(entries.len())
                    .map_err(|_| ConfigFdCacheFailure::Capacity)?;
                snapshot.extend(entries.iter().map(|(id, source)| (*id, Arc::clone(source))));
                // Scalar launch keys have their canonical integer order. No
                // authored key or value graph is traversed while locked.
                snapshot.sort_unstable_by_key(|(id, _)| *id);
                Ok(ConfigFdSnapshot::Launch {
                    version: self.version,
                    entries: snapshot,
                })
            }
            ConfigFdCacheState::Canonical { domain: owner, map } => {
                if !owner.same_vm(domain) {
                    return Err(ConfigFdCacheFailure::ForeignVm);
                }
                Ok(ConfigFdSnapshot::Canonical {
                    version: self.version,
                    map: map.clone(),
                })
            }
        }
    }

    pub(super) fn publication_credit(
        &mut self,
        version: u64,
        domain: &VmIdentityDomain,
    ) -> Result<Option<ConfigFdPublicationCredit<'_>>, ConfigFdCacheFailure> {
        if let ConfigFdCacheState::Canonical { domain: owner, .. } = &self.state {
            if !owner.same_vm(domain) {
                return Err(ConfigFdCacheFailure::ForeignVm);
            }
        }
        if self.version != version {
            return Ok(None);
        }
        let next_version = self
            .version
            .checked_add(1)
            .ok_or(ConfigFdCacheFailure::Capacity)?;
        Ok(Some(ConfigFdPublicationCredit {
            cache: self,
            next_version,
            domain: domain.clone(),
        }))
    }
}

impl ConfigFdPublicationCredit<'_> {
    /// Move displaced ownership out so it can retire after the lock is released.
    pub(super) fn publish(self, map: OwnedTerm) -> ConfigFdCacheState {
        let displaced = core::mem::replace(
            &mut self.cache.state,
            ConfigFdCacheState::Canonical {
                domain: self.domain,
                map,
            },
        );
        self.cache.version = self.next_version;
        displaced
    }
}
