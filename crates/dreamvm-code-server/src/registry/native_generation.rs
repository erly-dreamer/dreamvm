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
    pub(super) interception_module: String,
    pub(super) vsn: Option<String>,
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
