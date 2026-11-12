//! Native committed-generation records, seals, and receipts.

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, Weak};

use erly_symbols::Atom;
use thiserror::Error;

use crate::ActivatedExecutionModule;

use super::*;

// Native committed-generation authority.

/// Code-server-owned lifecycle of one sealed native-capable generation.
///
/// This value is maintainer diagnostics only. It carries no generation
/// identity and grants no access to the retained module or seal.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommittedGenerationLifecycle {
    /// The generation is the callable current version.
    Current,
    /// The generation is retained as old code.
    Old,
    /// The generation was discarded by rollback or failed post-load work.
    Replaced,
    /// Purge has closed new use and is retiring the generation.
    Purging,
    /// The generation is terminal and cannot authorize native work.
    Retired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GenerationRecordState {
    Prepared,
    Abandoned,
    Sealed(CommittedGenerationLifecycle),
}

#[derive(Debug)]
pub(super) struct GenerationLifecycleState {
    pub(super) state: GenerationRecordState,
    pub(super) revision: u64,
    revision_exhausted: bool,
}

pub(super) struct NativeGenerationAuthority {
    pub(super) _service: dreamvm_native_code::NativeCodeCodeServerWitness,
}

pub(super) struct GenerationRecord {
    pub(super) authority: Arc<NativeGenerationAuthority>,
    _generation: NonZeroU64,
    pub(super) module: Arc<ActivatedExecutionModule>,
    pub(super) lifecycle: Mutex<GenerationLifecycleState>,
}

impl std::fmt::Debug for GenerationRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GenerationRecord")
            .field("lifecycle", &self.snapshot())
            .finish_non_exhaustive()
    }
}

impl GenerationRecord {
    pub(super) fn prepared(
        authority: Arc<NativeGenerationAuthority>,
        generation: NonZeroU64,
        module: Arc<ActivatedExecutionModule>,
    ) -> Self {
        Self {
            authority,
            _generation: generation,
            module,
            lifecycle: Mutex::new(GenerationLifecycleState {
                state: GenerationRecordState::Prepared,
                revision: 0,
                revision_exhausted: false,
            }),
        }
    }

    pub(super) fn seal_current(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            lifecycle.state,
            GenerationRecordState::Prepared,
            "only one prepared generation record can be sealed"
        );
        lifecycle.revision = 1;
        lifecycle.state = GenerationRecordState::Sealed(CommittedGenerationLifecycle::Current);
    }

    pub(super) fn abandon_prepared(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if lifecycle.state == GenerationRecordState::Prepared {
            lifecycle.state = GenerationRecordState::Abandoned;
        }
    }

    pub(super) fn is_prepared(&self) -> bool {
        self.lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state
            == GenerationRecordState::Prepared
    }

    pub(super) fn transition(&self, next: CommittedGenerationLifecycle) -> bool {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let legal = matches!(
            (lifecycle.state, next),
            (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Current),
                CommittedGenerationLifecycle::Old | CommittedGenerationLifecycle::Replaced
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Old),
                CommittedGenerationLifecycle::Current | CommittedGenerationLifecycle::Purging
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Replaced),
                CommittedGenerationLifecycle::Retired
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Purging),
                CommittedGenerationLifecycle::Retired
            )
        );
        if !legal {
            return lifecycle.state
                == GenerationRecordState::Sealed(CommittedGenerationLifecycle::Retired)
                && next == CommittedGenerationLifecycle::Retired;
        }
        let Some(revision) = lifecycle.revision.checked_add(1) else {
            lifecycle.revision_exhausted = true;
            lifecycle.state = GenerationRecordState::Sealed(CommittedGenerationLifecycle::Retired);
            return false;
        };
        lifecycle.revision = revision;
        lifecycle.state = GenerationRecordState::Sealed(next);
        true
    }

    // Callable purge closes entry before native retirement. Advance the
    // existing lifecycle revision even if the displayed state remains Old;
    // abort reopens the route but cannot resurrect a prior binding claim.
    pub(super) fn invalidate_binding_admission(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if lifecycle.state != GenerationRecordState::Sealed(CommittedGenerationLifecycle::Old) {
            return;
        }
        match lifecycle.revision.checked_add(1) {
            Some(revision) => lifecycle.revision = revision,
            None => {
                lifecycle.revision_exhausted = true;
                lifecycle.state =
                    GenerationRecordState::Sealed(CommittedGenerationLifecycle::Retired);
            }
        }
    }

    pub(super) fn snapshot(&self) -> CommittedGenerationSnapshot {
        let lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = match lifecycle.state {
            GenerationRecordState::Prepared | GenerationRecordState::Abandoned => None,
            GenerationRecordState::Sealed(state) => Some(state),
        };
        CommittedGenerationSnapshot {
            state,
            revision: lifecycle.revision,
            revision_exhausted: lifecycle.revision_exhausted,
        }
    }
}

/// The sole durable native capability for one completely published generation.
///
/// The value is retained privately by the code-server generation slot. It is
/// deliberately non-`Clone`, exposes no module or identity query, and has no
/// public take-by-name path. Later binding work must receive an exact
/// postcommit generation lease rather than reconstructing this value.
pub(super) struct CommittedGenerationSeal {
    pub(super) record: Arc<GenerationRecord>,
    pub(super) binding_open_issued: bool,
}

impl std::fmt::Debug for CommittedGenerationSeal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommittedGenerationSeal")
            .field("lifecycle", &self.record.snapshot())
            .finish_non_exhaustive()
    }
}

impl Drop for CommittedGenerationSeal {
    fn drop(&mut self) {
        let state = self.record.snapshot().state;
        match state {
            Some(CommittedGenerationLifecycle::Current)
            | Some(CommittedGenerationLifecycle::Old) => {
                let intermediate = if state == Some(CommittedGenerationLifecycle::Old) {
                    CommittedGenerationLifecycle::Purging
                } else {
                    CommittedGenerationLifecycle::Replaced
                };
                if self.record.transition(intermediate) {
                    let _ = self
                        .record
                        .transition(CommittedGenerationLifecycle::Retired);
                }
            }
            Some(CommittedGenerationLifecycle::Replaced)
            | Some(CommittedGenerationLifecycle::Purging) => {
                let _ = self
                    .record
                    .transition(CommittedGenerationLifecycle::Retired);
            }
            Some(CommittedGenerationLifecycle::Retired) | None => {}
        }
    }
}

/// Value-only maintainer snapshot of one retained committed generation.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommittedGenerationSnapshot {
    /// Current lifecycle, or `None` before the postcommit seal point.
    pub state: Option<CommittedGenerationLifecycle>,
    /// Checked route/lifecycle revision. It never wraps.
    pub revision: u64,
    /// Whether a requested transition exhausted the revision space and closed
    /// the capability instead of wrapping.
    pub revision_exhausted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GenerationReservationState {
    Reserved,
    NativeServiceDisabled,
    GenerationExhausted,
}

pub(super) struct ReservedGenerationRecord {
    pub(super) module: Atom,
    pub(super) record: Arc<GenerationRecord>,
}

pub(super) struct GenerationReceiptRecord {
    pub(super) module: Atom,
    pub(super) record: Weak<GenerationRecord>,
}

pub(super) struct PreparedStagedCommit {
    pub(super) interception: Option<(&'static NifInterception, Option<String>)>,
    pub(super) opened_pending_resource_types: bool,
}

/// Allocation-complete CodeServer side of one joined generation publication.
///
/// This value retains the sole mutable CodeServer borrow. Dropping it before
/// commit reverses any pending resource publication and aborts every exact
/// staged token. Its commit methods only move preallocated values.
#[doc(hidden)]
#[must_use = "dropping a prepared generation publication aborts its staged cohort"]
pub struct PreparedGenerationPublication<'a> {
    pub(super) server: &'a mut CodeServer,
    pub(super) _permission: &'a crate::CodePermission,
    pub(super) tokens: Option<Vec<StagedModuleToken>>,
    pub(super) prepared_commits: Option<Vec<PreparedStagedCommit>>,
    pub(super) generation_records: Option<Vec<ReservedGenerationRecord>>,
    pub(super) receipt: Option<GenerationCommitReceipt>,
    pub(super) results: Option<Vec<LoadResult>>,
}

impl PreparedGenerationPublication<'_> {
    fn commit_inner(&mut self) -> (Vec<LoadResult>, GenerationCommitReceipt) {
        self.commit_inner_observing(|_| {})
    }

    fn commit_inner_observing(
        &mut self,
        mut after_member: impl FnMut(usize),
    ) -> (Vec<LoadResult>, GenerationCommitReceipt) {
        let _publication = self.server.links.suspend_admission();
        let tokens = self
            .tokens
            .take()
            .expect("a prepared generation publication commits once");
        let prepared_commits = self
            .prepared_commits
            .take()
            .expect("a prepared generation publication retains its metadata");
        let generation_records = self
            .generation_records
            .take()
            .expect("a prepared generation publication retains native records");
        let mut results = self
            .results
            .take()
            .expect("a prepared generation publication retains result capacity");
        for (index, (token, prepared)) in tokens.into_iter().zip(prepared_commits).enumerate() {
            let native_record = generation_records.get(index).map(|reserved| {
                debug_assert_eq!(reserved.module, token.module);
                &reserved.record
            });
            results.push(self.server.commit_prepared_staged_module(
                token,
                prepared,
                native_record,
                None,
            ));
            after_member(index);
        }
        drop(generation_records);
        let receipt = self
            .receipt
            .take()
            .expect("a prepared generation publication retains its receipt");
        (results, receipt)
    }

    /// Commit callable current while returning its exact postcommit receipt.
    pub fn commit(mut self) -> (Vec<LoadResult>, GenerationCommitReceipt) {
        self.commit_inner()
    }

    #[cfg(test)]
    pub(super) fn commit_observing(
        mut self,
        after_member: impl FnMut(usize),
    ) -> (Vec<LoadResult>, GenerationCommitReceipt) {
        self.commit_inner_observing(after_member)
    }

    /// Commit callable current and seal its exact native generation records.
    ///
    /// Preparation validated the whole batch and retained the CodeServer
    /// borrow, so neither step allocates, retries, or observes an intervening
    /// mutation.
    pub fn commit_and_seal(mut self) -> (Vec<LoadResult>, GenerationSealCompletion) {
        let (results, receipt) = self.commit_inner();
        let completion = self
            .server
            .finish_prevalidated_generation_publication(receipt);
        (results, completion)
    }
}

impl Drop for PreparedGenerationPublication<'_> {
    fn drop(&mut self) {
        let Some(tokens) = self.tokens.take() else {
            return;
        };
        let prepared = self
            .prepared_commits
            .take()
            .expect("an uncommitted publication retains rollback metadata");
        for (token, prepared) in tokens.iter().zip(&prepared) {
            self.server
                .roll_back_staged_commit_preparation(token, prepared);
        }
        self.server.terminalize_failed_publication_batch(&tokens);
    }
}

/// Exact non-cloneable receipt retained from code-server commit through the
/// scheduler's dispatch, generation, and epoch publication steps.
///
/// The code server owns every prepared record in its exact module slot; the
/// receipt carries only weak one-shot references, so it cannot pin a torn-down
/// server. Dropping the receipt terminalizes each still-prepared record without
/// changing the already committed interpreter generation. Only
/// [`CodeServer::finish_generation_publication`] can consume it into durable
/// seals, and that operation first validates the complete batch before
/// installing any member.
#[doc(hidden)]
#[must_use = "dropping the receipt leaves the committed generation native-incapable"]
pub struct GenerationCommitReceipt {
    pub(super) code_server_id: u64,
    pub(super) state: GenerationReservationState,
    pub(super) records: Vec<GenerationReceiptRecord>,
}

impl std::fmt::Debug for GenerationCommitReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GenerationCommitReceipt")
            .field("state", &self.state)
            .field("generations", &self.records.len())
            .finish_non_exhaustive()
    }
}

impl Drop for GenerationCommitReceipt {
    fn drop(&mut self) {
        for prepared in &self.records {
            if let Some(record) = prepared.record.upgrade() {
                record.abandon_prepared();
            }
        }
    }
}

/// Typed result of consuming one exact postcommit generation receipt.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationSealCompletion {
    /// Every reserved generation was sealed as one all-or-none batch.
    Sealed {
        /// Number of exact generation records installed.
        generations: usize,
    },
    /// This VM has no native-code service and therefore mints no seals.
    NativeServiceDisabled,
    /// Native generation identity was exhausted before interpreter mutation.
    GenerationExhausted,
}

/// An exact postcommit receipt could not be consumed.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum GenerationSealError {
    /// The receipt belongs to another code server.
    #[error("generation commit receipt belongs to another code server")]
    ForeignReceipt,
    /// A committed generation changed before the complete publication point.
    #[error("committed generation for module {module} changed before sealing")]
    StaleGeneration {
        /// Module whose exact current generation no longer matches.
        module: Atom,
    },
    /// One batch named the same module more than once.
    #[error("generation publication batch contains duplicate module {module}")]
    DuplicateModule {
        /// Duplicated module name.
        module: Atom,
    },
    /// A later activation claim owns one module in this receipt.
    #[error("module {module} has an activation reservation")]
    ActivationReserved {
        /// Module whose postcommit publication must finish before reloading.
        module: Atom,
    },
}

/// A publication-aware staged commit could not complete.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum GenerationCommitError {
    /// No staged token remains in the caller's single-token owner.
    #[error("generation publication token is absent")]
    MissingToken,
    /// Permission refusal leaves the caller's staged tokens untouched.
    #[error(transparent)]
    Permission(#[from] crate::CodePermissionRejection),
    /// Ordinary staged-candidate validation or NIF publication failed.
    #[error(transparent)]
    Pending(#[from] PendingModuleError),
    /// One atomic batch named the same staged module more than once.
    #[error("generation publication batch contains duplicate module {module}")]
    DuplicateModule {
        /// Duplicated module name.
        module: Atom,
    },
}

impl CodeServer {
    pub(super) fn prepare_staged_module_metadata(
        &self,
        token: &StagedModuleToken,
    ) -> PreparedStagedCommit {
        let pending = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.pending.as_ref())
            .expect("a validated publication token retains its candidate");
        debug_assert_eq!(pending.generation, token.generation);
        let interception =
            if let Some(entry) = crate::nif_interception::by_module(token.module.as_str()) {
                let vsn = crate::nif_interception::vsn_from_module(pending.module.module());
                Some((entry, vsn))
            } else {
                None
            };
        PreparedStagedCommit {
            interception,
            opened_pending_resource_types: false,
        }
    }

    pub(super) fn publish_staged_module_resource_types(
        &mut self,
        token: &StagedModuleToken,
        prepared: &mut PreparedStagedCommit,
    ) -> Result<(), PendingModuleError> {
        let pending = self
            .modules
            .get_mut(&token.module)
            .and_then(|entry| entry.pending.as_mut())
            .expect("prepared publication metadata retains its candidate");
        debug_assert_eq!(pending.generation, token.generation);
        prepared.opened_pending_resource_types = match pending.nif.as_mut() {
            Some(nif) => {
                nif.publish_resource_types()
                    .map_err(|source| PendingModuleError::ResourceType {
                        module: token.module.clone(),
                        source,
                    })?
            }
            None => false,
        };
        Ok(())
    }

    fn roll_back_staged_commit_preparation(
        &mut self,
        token: &StagedModuleToken,
        prepared: &PreparedStagedCommit,
    ) {
        if !prepared.opened_pending_resource_types {
            return;
        }
        let Some(pending) = self
            .modules
            .get_mut(&token.module)
            .and_then(|entry| entry.pending.as_mut())
            .filter(|pending| pending.generation == token.generation)
        else {
            return;
        };
        if let Some(nif) = &mut pending.nif {
            nif.unlink_resource_types();
        }
    }

    pub(super) fn abort_staged_module_ref(
        &mut self,
        token: &StagedModuleToken,
    ) -> Result<(), PendingModuleError> {
        let name = &token.module;
        if token.code_server_id != self.code_server_id {
            return Err(PendingModuleError::StaleCandidate {
                module: name.clone(),
            });
        }
        let remove_entry = {
            let entry =
                self.modules
                    .get_mut(name)
                    .ok_or_else(|| PendingModuleError::NoCandidate {
                        module: name.clone(),
                    })?;
            let pending =
                entry
                    .pending
                    .as_ref()
                    .ok_or_else(|| PendingModuleError::NoCandidate {
                        module: name.clone(),
                    })?;
            if pending.generation != token.generation {
                return Err(PendingModuleError::StaleCandidate {
                    module: name.clone(),
                });
            }
            let mut candidate = entry.pending.take().expect("candidate was just observed");
            if let Some(nif) = &mut candidate.nif {
                nif.unlink_resource_types();
            }
            !entry.has_generation()
        };
        if remove_entry {
            self.modules.remove(name);
        }
        Ok(())
    }

    fn terminalize_failed_publication_batch(&mut self, tokens: &[StagedModuleToken]) {
        for token in tokens {
            // An exact offered candidate has lost its sole token and therefore
            // must not remain pending. Foreign or stale tokens cannot remove a
            // newer candidate and are deliberately ignored here.
            let _ = self.abort_staged_module_ref(token);
        }
    }

    pub(super) fn commit_prepared_staged_module(
        &mut self,
        token: StagedModuleToken,
        prepared: PreparedStagedCommit,
        native_record: Option<&Arc<GenerationRecord>>,
        started: Option<std::time::Instant>,
    ) -> LoadResult {
        let _publication = self.links.suspend_admission();
        let name = token.module;
        // The candidate ordinal this transaction consumed is also the exact
        // committed generation's ordinal: staging issues it once from a
        // nonwrapping cursor and never reuses it, so two loads of identical
        // bytes carry distinct callable identities.
        let generation = token.generation;
        let code_server = self.code_server_identity();
        let result = {
            let entry = self
                .modules
                .get_mut(&name)
                .expect("a prepared staged commit retains its module entry");
            let pending = entry
                .pending
                .as_ref()
                .expect("a prepared staged commit retains its candidate");
            assert_eq!(
                pending.generation, token.generation,
                "a prepared staged commit retains its exact candidate"
            );
            let PendingModule {
                module,
                callable,
                info,
                source_path,
                nif,
                generation: _,
                on_load: _,
                mut on_load_wait,
                literal_publisher,
            } = entry.pending.take().expect("candidate was just observed");

            let result = if entry.curr.is_some() {
                entry.demote_current();
                LoadResult::Upgraded
            } else {
                LoadResult::Loaded
            };
            debug_assert_eq!(callable.identity.code_server, code_server);
            debug_assert_eq!(callable.identity.generation, generation);
            debug_assert!(Arc::ptr_eq(&callable.module, &module));
            entry.set_callable(Some(callable));
            entry.curr = Some(module);
            entry.curr_literal_publisher = literal_publisher;
            entry.info = Some(info);
            entry.source_path = source_path;
            entry.nif = nif;
            entry.native_generation_record = native_record.map(Arc::clone);
            debug_assert!(
                entry.native_generation.is_none(),
                "a newly committed current generation is unsealed until postcommit"
            );
            entry.debug_assert_callable_pairing();
            on_load_wait.complete();
            result
        };

        if let Some((entry, vsn)) = prepared.interception {
            self.record_nif_interception(entry, name.as_str(), vsn.as_deref());
        }
        if let Some(started) = started {
            let outcome = match &result {
                LoadResult::Loaded => "loaded",
                LoadResult::Upgraded => "upgraded",
                LoadResult::NotPurged => "not_purged",
            };
            tracing::trace!(
                target: "dreamvm_code_server::load",
                module = name.as_str(),
                outcome,
                publish_us = started.elapsed().as_micros(),
                "module generation published"
            );
        }
        result
    }

    fn reserve_generation_records(
        &mut self,
        modules: Vec<(Atom, Arc<ActivatedExecutionModule>)>,
    ) -> (Vec<ReservedGenerationRecord>, GenerationCommitReceipt) {
        let Some(authority) = self.native_generation_authority.as_ref().map(Arc::clone) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::NativeServiceDisabled,
                    records: Vec::new(),
                },
            );
        };
        let Ok(count) = u64::try_from(modules.len()) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::GenerationExhausted,
                    records: Vec::new(),
                },
            );
        };
        let Some(next_native_generation) = self.next_native_generation.checked_add(count) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::GenerationExhausted,
                    records: Vec::new(),
                },
            );
        };

        // Allocate every record and the complete receipt vector before the
        // caller mutates any interpreter generation. `Arc::new` is the only
        // owner allocation; postcommit sealing only moves these values.
        let mut records = Vec::with_capacity(modules.len());
        let mut receipt_records = Vec::with_capacity(modules.len());
        for (offset, (module, exact_owner)) in modules.into_iter().enumerate() {
            let offset = u64::try_from(offset).expect("offset is bounded by the converted count");
            let generation = NonZeroU64::new(
                self.next_native_generation
                    .checked_add(offset)
                    .expect("the complete identity range was checked"),
            )
            .expect("native generation identities start at one");
            let record = Arc::new(GenerationRecord::prepared(
                Arc::clone(&authority),
                generation,
                exact_owner,
            ));
            receipt_records.push(GenerationReceiptRecord {
                module: module.clone(),
                record: Arc::downgrade(&record),
            });
            records.push(ReservedGenerationRecord { module, record });
        }
        self.next_native_generation = next_native_generation;
        (
            records,
            GenerationCommitReceipt {
                code_server_id: self.code_server_id,
                state: GenerationReservationState::Reserved,
                records: receipt_records,
            },
        )
    }

    /// Prepare staged modules while retaining the sole CodeServer mutation.
    ///
    /// Every token and native identity is validated and reserved before the
    /// first interpreter generation changes. NIF resource publication,
    /// interception metadata, and result/container capacity are prepared in
    /// that same precommit interval. A validation or preparation failure
    /// reverses resource publication already performed for earlier batch
    /// members and terminal-aborts every exact offered candidate because its
    /// token has been consumed. Foreign and stale tokens cannot remove a newer
    /// candidate. Once preparation completes, the whole code-server commit
    /// only moves preallocated values. The returned owner retains the exact
    /// postcommit receipt and the sole CodeServer borrow. Ordinary callers may
    /// commit it and later consume the receipt through
    /// [`Self::finish_generation_publication`]. A joined scheduler publication
    /// instead seals through its infallible commit before exposing dispatch.
    /// Dropping the prepared owner aborts the still-pending cohort. The exact
    /// mutation permission remains borrowed through preparation and commit.
    /// Permission refusal preserves the caller's token vector unchanged;
    /// admitted preparation withdraws it before ordinary validation.
    #[doc(hidden)]
    pub fn prepare_staged_modules_for_publication<'a>(
        &'a mut self,
        permission: &'a crate::CodePermission,
        tokens: &mut Vec<StagedModuleToken>,
    ) -> Result<PreparedGenerationPublication<'a>, GenerationCommitError> {
        self.require_mutation_permission(permission)?;
        let tokens = std::mem::take(tokens);
        for token in &tokens {
            self.reconcile_abandoned_hard_purge(&token.module);
        }
        let mut names = HashSet::with_capacity(tokens.len());
        let mut modules = Vec::with_capacity(tokens.len());
        for token in &tokens {
            if !names.insert(token.module.clone()) {
                let error = GenerationCommitError::DuplicateModule {
                    module: token.module.clone(),
                };
                self.terminalize_failed_publication_batch(&tokens);
                return Err(error);
            }
            let module = match self.validate_staged_publication_token(token) {
                Ok(module) => module,
                Err(error) => {
                    self.terminalize_failed_publication_batch(&tokens);
                    return Err(error.into());
                }
            };
            modules.push((token.module.clone(), Arc::clone(module)));
        }
        let (generation_records, receipt) = self.reserve_generation_records(modules);
        self.observed_nif_interceptions.reserve(tokens.len());
        let mut prepared_commits = Vec::with_capacity(tokens.len());
        let results = Vec::with_capacity(tokens.len());
        for token in &tokens {
            prepared_commits.push(self.prepare_staged_module_metadata(token));
        }
        for index in 0..tokens.len() {
            if let Err(error) = self
                .publish_staged_module_resource_types(&tokens[index], &mut prepared_commits[index])
            {
                for (prepared_token, prepared) in
                    tokens[..index].iter().zip(&prepared_commits[..index])
                {
                    self.roll_back_staged_commit_preparation(prepared_token, prepared);
                }
                self.terminalize_failed_publication_batch(&tokens);
                return Err(error.into());
            }
        }
        Ok(PreparedGenerationPublication {
            server: self,
            _permission: permission,
            tokens: Some(tokens),
            prepared_commits: Some(prepared_commits),
            generation_records: Some(generation_records),
            receipt: Some(receipt),
            results: Some(results),
        })
    }

    /// Commit staged modules while retaining exact native postcommit receipts.
    ///
    /// This convenience boundary prepares the whole transaction first, then
    /// consumes its allocation-free commit. Joined scheduler publication uses
    /// [`Self::prepare_staged_modules_for_publication`] directly so its other
    /// registry leg can be prepared before either current owner is visible.
    #[doc(hidden)]
    pub fn commit_staged_modules_for_publication(
        &mut self,
        permission: &crate::CodePermission,
        tokens: &mut Vec<StagedModuleToken>,
    ) -> Result<(Vec<LoadResult>, GenerationCommitReceipt), GenerationCommitError> {
        Ok(self
            .prepare_staged_modules_for_publication(permission, tokens)?
            .commit())
    }

    fn finish_prevalidated_generation_publication(
        &mut self,
        mut receipt: GenerationCommitReceipt,
    ) -> GenerationSealCompletion {
        debug_assert_eq!(receipt.code_server_id, self.code_server_id);
        match receipt.state {
            GenerationReservationState::NativeServiceDisabled => {
                return GenerationSealCompletion::NativeServiceDisabled;
            }
            GenerationReservationState::GenerationExhausted => {
                return GenerationSealCompletion::GenerationExhausted;
            }
            GenerationReservationState::Reserved => {}
        }

        let generations = receipt.records.len();
        let records = std::mem::take(&mut receipt.records);
        for prepared in records {
            let record = prepared
                .record
                .upgrade()
                .expect("the prevalidated record remains owned by its committed entry");
            debug_assert!(record.is_prepared());
            record.seal_current();
            let entry = self
                .modules
                .get_mut(&prepared.module)
                .expect("the prevalidated generation retains its module entry");
            debug_assert!(
                entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record))
            );
            debug_assert!(
                entry
                    .curr
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record.module))
            );
            entry.native_generation = Some(CommittedGenerationSeal {
                record,
                binding_open_issued: false,
            });
        }
        GenerationSealCompletion::Sealed { generations }
    }

    /// Consume an exact receipt after the complete scheduler publication.
    ///
    /// The method validates the whole batch before installing any seal. Once
    /// validation succeeds, sealing is allocation-free and infallible because
    /// every record and identity was reserved before interpreter mutation.
    #[doc(hidden)]
    pub fn finish_generation_publication(
        &mut self,
        mut receipt: GenerationCommitReceipt,
    ) -> Result<GenerationSealCompletion, GenerationSealError> {
        if receipt.code_server_id != self.code_server_id {
            return Err(GenerationSealError::ForeignReceipt);
        }
        match receipt.state {
            GenerationReservationState::NativeServiceDisabled => {
                return Ok(GenerationSealCompletion::NativeServiceDisabled);
            }
            GenerationReservationState::GenerationExhausted => {
                return Ok(GenerationSealCompletion::GenerationExhausted);
            }
            GenerationReservationState::Reserved => {}
        }

        for (index, prepared) in receipt.records.iter().enumerate() {
            if cfg!(debug_assertions)
                && receipt.records[..index]
                    .iter()
                    .any(|earlier| earlier.module == prepared.module)
            {
                return Err(GenerationSealError::DuplicateModule {
                    module: prepared.module.clone(),
                });
            }
            if self.module_activation_is_reserved(&prepared.module) {
                return Err(GenerationSealError::ActivationReserved {
                    module: prepared.module.clone(),
                });
            }
            let Some(entry) = self.modules.get(&prepared.module) else {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            };
            let Some(record) = prepared.record.upgrade() else {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            };
            if entry.native_generation.is_some()
                || !entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record))
                || !entry
                    .curr
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record.module))
                || !self
                    .native_generation_authority
                    .as_ref()
                    .is_some_and(|authority| Arc::ptr_eq(authority, &record.authority))
                || !record.is_prepared()
            {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            }
        }

        let generations = receipt.records.len();
        let records = std::mem::take(&mut receipt.records);
        for prepared in records {
            let record = prepared
                .record
                .upgrade()
                .expect("the validated code-server record remains owned by its entry");
            record.seal_current();
            let entry = self
                .modules
                .get_mut(&prepared.module)
                .expect("the complete receipt batch was validated");
            debug_assert!(
                entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record))
            );
            entry.native_generation = Some(CommittedGenerationSeal {
                record,
                binding_open_issued: false,
            });
        }
        Ok(GenerationSealCompletion::Sealed { generations })
    }

    /// Observe lifecycle only; this grants no seal or generation identity.
    #[doc(hidden)]
    pub fn committed_generation_snapshot(
        &self,
        name: &Atom,
        generation: ModuleGeneration,
    ) -> Option<CommittedGenerationSnapshot> {
        let entry = self.modules.get(name)?;
        match generation {
            ModuleGeneration::Current => entry.native_generation.as_ref(),
            ModuleGeneration::Old => entry
                .old
                .as_ref()
                .and_then(|old| old.native_generation.as_ref()),
        }
        .map(|seal| seal.record.snapshot())
    }

    /// The exact callable identity this server stamped onto one of `name`'s
    /// generations: `(code server, generation ordinal)`.
    ///
    /// Maintainer evidence for the generation lifecycle. `None` means the slot
    /// holds no published generation. Unlike the native seal this exists in
    /// every VM, because interpreter execution is what the authority admits.
    #[doc(hidden)]
    pub fn callable_generation_snapshot(
        &self,
        name: &Atom,
        generation: ModuleGeneration,
    ) -> Option<CallableGenerationSnapshot> {
        let entry = self.modules.get(name)?;
        let (record, lifecycle) = match generation {
            ModuleGeneration::Current => (entry.callable()?, CallableGenerationLifecycle::Current),
            ModuleGeneration::Old => {
                let generation = entry.old_callable()?;
                if !generation.is_logically_resident() {
                    return None;
                }
                (generation.record(), generation.lifecycle())
            }
        };
        Some(CallableGenerationSnapshot {
            code_server: record.identity.code_server,
            generation: record.identity.generation,
            lifecycle,
            live_leases: Arc::strong_count(record).saturating_sub(1),
        })
    }
}
