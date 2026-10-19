//! Table handles and ownership transfer: tids, public handles, give-away and owner-exit batches.

use std::fmt;
use std::sync::Arc;

use dreamvm_term::{MagicPayload, OwnedTerm, Pid, Ref};
use erly_symbols::Atom;

use crate::TableId;

use super::table::ResidentEtsTable;

pub(crate) const MAGIC_MARKER: u32 = 1 << 17;
pub(crate) const TID_LOW_MASK: u64 = (1 << 18) - 1;
pub(crate) const MAX_TID_SEQUENCE: u64 = (1 << 50) - 1;

#[derive(Debug)]
pub(crate) struct ResidentEtsTidPayload {
    pub(crate) table: TableId,
}

/// One live selected ETS anonymous-table handle.
#[derive(Clone)]
pub struct ResidentEtsTid {
    pub(crate) table: TableId,
    pub(crate) identity: Ref,
    pub(crate) payload: MagicPayload,
}

impl fmt::Debug for ResidentEtsTid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResidentEtsTid")
            .field("table", &self.table)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl ResidentEtsTid {
    /// Internal table identity carried by this handle.
    #[must_use]
    pub const fn table(&self) -> TableId {
        self.table
    }

    /// Canonical magic-reference identity to install in a process RegionSet.
    #[must_use]
    pub fn identity(&self) -> &Ref {
        &self.identity
    }

    /// Clone the private ETS marker retained by the resident magic reference.
    #[must_use]
    pub fn payload(&self) -> MagicPayload {
        self.payload.clone()
    }
}

/// Public handle shape returned by `ets:new/2` and table enumeration.
#[derive(Clone, Debug)]
pub enum ResidentEtsPublicHandle {
    /// A named table is addressed by its canonical atom.
    Named(Atom),
    /// An unnamed table is addressed by its payload-bearing reference.
    Anonymous(ResidentEtsTid),
}

/// One exact selected owner-exit transfer prepared after table ownership moved.
#[must_use = "an ETS owner transfer must be published or retired"]
pub struct ResidentEtsOwnerTransfer {
    pub(crate) recipient: Pid,
    pub(crate) handle: ResidentEtsPublicHandle,
    pub(crate) previous_owner: Pid,
    pub(crate) data: OwnedTerm,
}

impl ResidentEtsOwnerTransfer {
    /// Exact live heir which owns both the table and transfer publication.
    #[must_use]
    pub fn recipient(&self) -> &Pid {
        &self.recipient
    }

    /// Recover the recipient and every semantic message field.
    pub fn into_parts(self) -> (Pid, ResidentEtsPublicHandle, Pid, OwnedTerm) {
        (self.recipient, self.handle, self.previous_owner, self.data)
    }
}

/// Captured original recipient ingress for an already accepted table transfer.
/// Publication runs after resident and registry loans end, including source exit.
#[doc(hidden)]
pub trait ResidentEtsOwnerTransferPublisher: Send + Sync {
    /// Publish or independently retire the exact accepted notification source.
    ///
    /// # Errors
    /// Returns the first contained publication or retirement panic.
    fn publish(&self, transfer: ResidentEtsOwnerTransfer) -> std::thread::Result<()>;
}

/// Original table, caller, recipient and gift retained before ownership changes.
#[doc(hidden)]
pub struct ResidentEtsPreparedGiveAway {
    pub(crate) table: Arc<ResidentEtsTable>,
    pub(crate) locator: Option<Atom>,
    pub(crate) caller: Pid,
    pub(crate) recipient: Pid,
    pub(crate) handle: ResidentEtsPublicHandle,
    pub(crate) gift: Option<OwnedTerm>,
    pub(crate) committed: bool,
}

impl ResidentEtsPreparedGiveAway {
    /// Original recipient whose canonical liveness must qualify the commit.
    pub fn recipient(&self) -> &Pid {
        &self.recipient
    }
    /// Original table retained for ownership qualification.
    pub fn table(&self) -> &Arc<ResidentEtsTable> {
        &self.table
    }
    /// Whether the complete qualified gift graph has been detached.
    pub fn has_gift(&self) -> bool {
        self.gift.is_some()
    }
    /// Install the original detached gift without changing table ownership.
    ///
    /// # Errors
    /// Returns the unchanged graph if this receipt already holds a gift.
    pub fn install_gift(&mut self, gift: OwnedTerm) -> Result<(), OwnedTerm> {
        if self.gift.is_some() || self.committed {
            return Err(gift);
        }
        self.gift = Some(gift);
        Ok(())
    }
    /// Retire the gift and table independently outside runtime loans.
    pub fn retire(mut self) -> [std::thread::Result<()>; 2] {
        [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.gift.take()))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.table))),
        ]
    }
}

/// Complete selected ETS directory settlement for one process exit.
#[must_use = "owner-exit transfers and removed tables must be settled"]
pub struct ResidentEtsOwnerExitBatch {
    pub(crate) transfers: Vec<ResidentEtsOwnerTransfer>,
    pub(crate) retired: Vec<Arc<ResidentEtsTable>>,
}

impl ResidentEtsOwnerExitBatch {
    /// Recover transfer publications and exact removed table owners.
    #[must_use]
    pub fn into_parts(self) -> (Vec<ResidentEtsOwnerTransfer>, Vec<Arc<ResidentEtsTable>>) {
        (self.transfers, self.retired)
    }
}
