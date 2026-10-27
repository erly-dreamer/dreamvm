//! Owner-transfer storage for send-source and native-mailbox detach sessions.

use super::*;

/// Empty nested custody storage, with no roots or heap ownership.
#[doc(hidden)]
pub struct ResidentSendSourceDetachSessionOwnerTransferStorage(
    Option<dreamvm_gc::ProcessOwnedTermCohortDetachSessionOwnerTransferStorage>,
    Option<dreamvm_term::RegionSetFragmentDetachSessionOwnerTransferStorage>,
);

/// Empty nested custody storage, with no roots or heap ownership.
#[doc(hidden)]
pub struct ResidentSendSourceDetachSessionOwnerRestoreStorage(
    Option<dreamvm_gc::ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage>,
    Option<dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage>,
);

impl ResidentSendSourceDetachSession {
    /// Admit conversion buffers before consuming the unchanged transaction.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentSendSourceDetachSessionOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let detach = self
            .detach
            .as_ref()
            .map(|detach| detach.prepare_owner_transfer_storage(scope, lease))
            .transpose()?;
        let owned = self
            .native_owned
            .as_ref()
            .map(|owned| owned.prepare_owner_transfer_storage(scope, lease))
            .transpose()?;
        Ok(ResidentSendSourceDetachSessionOwnerTransferStorage(
            detach, owned,
        ))
    }

    /// Convert the unchanged transaction using its admitted buffers.
    ///
    /// # Panics
    /// Panics if the storage does not match the unchanged transaction shape.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: ResidentSendSourceDetachSessionOwnerTransferStorage,
    ) -> ResidentSendSourceDetachSessionTransfer {
        let Self {
            detach,
            copy_seat,
            payload,
            prepared_token,
            defer_token_commit,
            native_local_copy,
            native_acceptance,
            native_token_accepted,
            native_copy_settled,
            native_label_failed,
            native_owned,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count,
            authored_trace_targets,
        } = self;
        let detach = match (detach, storage.0) {
            (None, None) => None,
            (Some(detach), Some(storage)) => Some(detach.into_prepared_owner_transfer(storage)),
            _ => panic!("custody storage must match its unchanged source"),
        };
        let native_owned = match (native_owned, storage.1) {
            (None, None) => None,
            (Some(owned), Some(storage)) => Some(owned.into_prepared_owner_transfer(storage)),
            _ => panic!("custody storage must match its unchanged source"),
        };
        ResidentSendSourceDetachSessionTransfer {
            detach,
            copy_seat,
            payload,
            prepared_token,
            defer_token_commit,
            native_local_copy,
            native_acceptance,
            native_token_accepted,
            native_copy_settled,
            native_label_failed,
            native_owned,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count,
            authored_trace_targets,
        }
    }
}

impl ResidentSendSourceDetachSessionTransfer {
    /// Admit conversion buffers before consuming the unchanged transaction.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentSendSourceDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let detach = self
            .detach
            .as_ref()
            .map(|detach| detach.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let owned = self
            .native_owned
            .as_ref()
            .map(|owned| owned.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        Ok(ResidentSendSourceDetachSessionOwnerRestoreStorage(
            detach, owned,
        ))
    }

    /// Convert the unchanged transaction using its admitted buffers.
    ///
    /// # Panics
    /// Panics if the storage does not match the unchanged transaction shape.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: ResidentSendSourceDetachSessionOwnerRestoreStorage,
    ) -> ResidentSendSourceDetachSession {
        let Self {
            detach,
            copy_seat,
            payload,
            prepared_token,
            defer_token_commit,
            native_local_copy,
            native_acceptance,
            native_token_accepted,
            native_copy_settled,
            native_label_failed,
            native_owned,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count,
            authored_trace_targets,
        } = self;
        let detach = match (detach, storage.0) {
            (None, None) => None,
            (Some(detach), Some(storage)) => Some(detach.into_prepared_owner_restore(storage)),
            _ => panic!("custody storage must match its unchanged source"),
        };
        let native_owned = match (native_owned, storage.1) {
            (None, None) => None,
            (Some(owned), Some(storage)) => Some(owned.into_prepared_owner_restore(storage)),
            _ => panic!("inverse custody storage must match its unchanged source"),
        };
        ResidentSendSourceDetachSession {
            detach,
            copy_seat,
            payload,
            prepared_token,
            defer_token_commit,
            native_local_copy,
            native_acceptance,
            native_token_accepted,
            native_copy_settled,
            native_label_failed,
            native_owned,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count,
            authored_trace_targets,
        }
    }
}

impl ResidentSendSourceDetachSession {
    /// Admit empty inverse buffers while the complete source remains intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_rollback_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentSendSourceDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let detach = self
            .detach
            .as_ref()
            .map(|detach| detach.prepare_owner_rollback_storage(scope, lease))
            .transpose()?;
        let owned = self
            .native_owned
            .as_ref()
            .map(|owned| owned.prepare_owner_rollback_storage(scope, lease))
            .transpose()?;
        Ok(ResidentSendSourceDetachSessionOwnerRestoreStorage(
            detach, owned,
        ))
    }
}

impl ResidentSendSourceDetachSessionTransfer {
    /// Revalidate exact custody without allocating inverse buffers.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(detach) = &self.detach {
            detach.validate_owner_restore(scope, lease)?;
        }
        if let Some(owned) = &self.native_owned {
            owned.validate_owner_restore(scope, lease)?;
        }
        Ok(())
    }
}

/// Inert custody of the exact native mailbox detach and candidate.
///
/// This supplies no mailbox removal, heap projection or root inventory authority.
#[doc(hidden)]
pub struct ResidentNativeMailboxDetachSessionTransfer {
    detach: dreamvm_gc::ProcessOwnedTermCohortDetachSessionTransfer,
    candidate: ResidentNativeMailboxCandidate,
    live_token: bool,
}

/// Preadmitted conversion storage for the original detach transaction.
#[doc(hidden)]
pub struct ResidentNativeMailboxDetachSessionForward(
    dreamvm_gc::ProcessOwnedTermCohortDetachSessionOwnerTransferStorage,
);

/// Source-local original inverse storage, or preadmitted destination storage.
#[doc(hidden)]
pub struct ResidentNativeMailboxDetachSessionInverse(
    dreamvm_gc::ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
);

impl ResidentNativeMailboxDetachSession {
    /// Qualify the original transaction and admit both conversion directions.
    ///
    /// # Errors
    /// Returns canonical owner or storage refusal with every original field intact.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (
            ResidentNativeMailboxDetachSessionForward,
            ResidentNativeMailboxDetachSessionInverse,
        ),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let forward = self.detach.prepare_owner_transfer_storage(scope, lease)?;
        let inverse = self.detach.prepare_owner_rollback_storage(scope, lease)?;
        Ok((
            ResidentNativeMailboxDetachSessionForward(forward),
            ResidentNativeMailboxDetachSessionInverse(inverse),
        ))
    }

    /// Move every original field using already admitted conversion storage.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        forward: ResidentNativeMailboxDetachSessionForward,
    ) -> ResidentNativeMailboxDetachSessionTransfer {
        let Self {
            detach,
            candidate,
            live_token,
        } = self;
        ResidentNativeMailboxDetachSessionTransfer {
            detach: detach.into_prepared_owner_transfer(forward.0),
            candidate,
            live_token,
        }
    }
}

impl ResidentNativeMailboxDetachSessionTransfer {
    /// Qualify the seated original heap and admit the complete inverse before use.
    ///
    /// # Errors
    /// Returns canonical owner or storage refusal without consuming custody.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentNativeMailboxDetachSessionInverse,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.detach
            .prepare_owner_restore_storage(scope, lease)
            .map(ResidentNativeMailboxDetachSessionInverse)
    }

    /// Revalidate original inverse custody without allocation or consumption.
    ///
    /// # Errors
    /// Returns the exact canonical owner qualification refusal.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        self.detach.validate_owner_restore(scope, lease)
    }

    /// Restore the exact original session with its already admitted inverse.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        inverse: ResidentNativeMailboxDetachSessionInverse,
    ) -> ResidentNativeMailboxDetachSession {
        let Self {
            detach,
            candidate,
            live_token,
        } = self;
        ResidentNativeMailboxDetachSession {
            detach: detach.into_prepared_owner_restore(inverse.0),
            candidate,
            live_token,
        }
    }
}
