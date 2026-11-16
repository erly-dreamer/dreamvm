//! Boot-load plan positions and notification records.

use super::*;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::Arc;

use erly_symbols::Atom;

/// One successful boot load, preserving its published filesystem name.
#[derive(Clone, Debug)]
pub struct BootLoadedEntry {
    /// Canonical module identity.
    pub module: Atom,
    /// The exact loader-resolved native filesystem path.
    pub filename: PathBuf,
}

/// Why a boot-load notification or fetch could not be prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootLoadedRejection {
    /// Another fetch retains the current cohort until its result publishes.
    Busy,
    /// Metadata or notification capacity could not be reserved.
    Allocation,
    /// The nonwrapping fetch generation was exhausted.
    GenerationExhausted,
    /// The receipt did not belong to this registry or exact current claim.
    Invariant,
}

/// Allocation-complete notification retained until its module publishes.
#[must_use = "a boot-load notice must publish with its module or retire"]
pub struct BootLoadedNotification {
    pub(super) server: u64,
    pub(super) generation: NonZeroU64,
    pub(super) entries: Vec<RecordedBootLoad>,
}

/// An exclusive, nondestructive claim of the current boot-loaded prefix.
#[must_use = "a boot-loaded claim must commit or cancel"]
pub struct BootLoadedClaim {
    pub(super) server: u64,
    pub(super) generation: u64,
    pub(super) entries: Vec<RecordedBootLoad>,
}

impl BootLoadedClaim {
    /// Retained entries in OTP's most-recent-notification-first order.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &BootLoadedEntry> {
        self.entries.iter().map(|record| record.entry.as_ref())
    }
}

/// An issuing boot-script position bound to this registry's immutable plan.
#[derive(Clone)]
pub struct BootLoadPosition {
    pub(super) server: u64,
    pub(super) module: Atom,
    pub(super) group: u64,
    pub(super) ordinal: usize,
}

#[derive(Clone)]
pub(super) struct RecordedBootLoad {
    pub(super) entry: Arc<BootLoadedEntry>,
    pub(super) group: u64,
    pub(super) ordinal: usize,
    pub(super) singleton: bool,
}

impl CodeServer {
    /// Install the actual boot script's prim-load positions before admission.
    /// Existing fetch claims and notifications keep their earlier identities.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if the position count overflows or storage cannot
    /// be reserved, or `GenerationExhausted` if a load-group identity is
    /// unavailable. Rejection leaves the installed plan and cursor unchanged.
    pub fn prepare_boot_load_plan(
        &mut self,
        script: &crate::BootScript,
    ) -> Result<(), BootLoadedRejection> {
        let count = script
            .instructions
            .iter()
            .try_fold(0usize, |count, instruction| match instruction {
                crate::BootInstruction::PrimLoad(modules) => count.checked_add(modules.len()),
                _ => Some(count),
            })
            .ok_or(BootLoadedRejection::Allocation)?;
        let mut plan = Vec::new();
        plan.try_reserve_exact(count)
            .map_err(|_| BootLoadedRejection::Allocation)?;
        let mut next = self.next_boot_load_group;
        for instruction in &script.instructions {
            if let crate::BootInstruction::PrimLoad(modules) = instruction {
                let group = next.ok_or(BootLoadedRejection::GenerationExhausted)?;
                next = group.checked_add(1);
                for (ordinal, module) in modules.iter().enumerate() {
                    plan.push(BootLoadPosition {
                        server: self.code_server_id,
                        module: module.clone(),
                        group,
                        ordinal,
                    });
                }
            }
        }
        self.boot_load_plan = plan;
        self.boot_load_cursor = 0;
        self.next_boot_load_group = next;
        Ok(())
    }

    /// Consume one exact script position, including already-loaded requests.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the next script position is absent or names a
    /// different module. Rejection does not advance the cursor.
    pub fn admit_boot_load_position(
        &mut self,
        module: &Atom,
    ) -> Result<BootLoadPosition, BootLoadedRejection> {
        let position = self
            .boot_load_plan
            .get(self.boot_load_cursor)
            .filter(|position| &position.module == module)
            .ok_or(BootLoadedRejection::Invariant)?
            .clone();
        self.boot_load_cursor += 1;
        Ok(position)
    }

    /// Prepare a successful boot-origin load notification before publication.
    /// Only the exact pending generation's filesystem source produces notices.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the token and position do not identify this
    /// registry's exact pending module generation, or `Allocation` if filename
    /// or notification storage cannot be reserved. No notice is published on
    /// rejection. A pending generation without a filesystem path returns `None`.
    pub fn prepare_boot_loaded_notification(
        &mut self,
        token: &StagedModuleToken,
        position: &BootLoadPosition,
    ) -> Result<Option<BootLoadedNotification>, BootLoadedRejection> {
        if token.code_server_id != self.code_server_id
            || position.server != self.code_server_id
            || token.module() != &position.module
        {
            return Err(BootLoadedRejection::Invariant);
        }
        let module = token.module();
        let pending = self
            .modules
            .get(module)
            .and_then(|entry| entry.pending.as_ref())
            .filter(|pending| pending.generation == token.generation)
            .ok_or(BootLoadedRejection::Invariant)?;
        let Some(LoadedFilename::Path(path)) = pending.source_path.as_ref() else {
            return Ok(None);
        };
        let on_load = pending.on_load.is_some();
        let mut filename = std::ffi::OsString::new();
        filename
            .try_reserve_exact(path.as_os_str().len())
            .map_err(|_| BootLoadedRejection::Allocation)?;
        filename.push(path.as_os_str());
        let entry = Arc::new(BootLoadedEntry {
            module: module.clone(),
            filename: PathBuf::from(filename),
        });
        let count = if on_load { 2 } else { 1 };
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|_| BootLoadedRejection::Allocation)?;
        self.boot_loaded
            .try_reserve(count)
            .map_err(|_| BootLoadedRejection::Allocation)?;
        entries.push(RecordedBootLoad {
            entry: Arc::clone(&entry),
            group: position.group,
            ordinal: position.ordinal,
            singleton: false,
        });
        if on_load {
            // init:do_load_modules announces the initial cohort; load_rest then
            // announces each successfully completed on-load member separately.
            entries.push(RecordedBootLoad {
                entry,
                group: position.group,
                ordinal: position.ordinal,
                singleton: true,
            });
        }
        Ok(Some(BootLoadedNotification {
            server: self.code_server_id,
            generation: token.generation,
            entries,
        }))
    }

    /// Prepare all notices and reserve their combined publication capacity.
    /// Positions and tokens have the same authored order. No notice publishes
    /// until the entire callable cohort is committed.
    ///
    /// # Errors
    /// Returns the single-notice refusals or rejects unequal cohort lengths.
    pub fn prepare_boot_loaded_notifications(
        &mut self,
        tokens: &[StagedModuleToken],
        positions: &[BootLoadPosition],
    ) -> Result<Vec<BootLoadedNotification>, BootLoadedRejection> {
        if tokens.len() != positions.len() {
            return Err(BootLoadedRejection::Invariant);
        }
        let mut notices = Vec::new();
        notices
            .try_reserve_exact(tokens.len())
            .map_err(|_| BootLoadedRejection::Allocation)?;
        let mut count = 0usize;
        for (token, position) in tokens.iter().zip(positions) {
            if let Some(notice) = self.prepare_boot_loaded_notification(token, position)? {
                count = count
                    .checked_add(notice.entries.len())
                    .ok_or(BootLoadedRejection::Allocation)?;
                notices.push(notice);
            }
        }
        self.boot_loaded
            .try_reserve(count)
            .map_err(|_| BootLoadedRejection::Allocation)?;
        Ok(notices)
    }

    /// Publish a complete reserved notification cohort after callable commit.
    ///
    /// # Errors
    /// Rejects invalid generations or insufficient storage before any notice
    /// is appended.
    pub fn commit_boot_loaded_notifications(
        &mut self,
        notices: Vec<BootLoadedNotification>,
    ) -> Result<(), BootLoadedRejection> {
        let mut count = 0usize;
        for notice in &notices {
            if notice.server != self.code_server_id
                || notice.entries.is_empty()
                || self
                    .modules
                    .get(&notice.entries[0].entry.module)
                    .and_then(|entry| entry.callable())
                    .is_none_or(|callable| callable.identity.generation != notice.generation)
            {
                return Err(BootLoadedRejection::Invariant);
            }
            count = count
                .checked_add(notice.entries.len())
                .ok_or(BootLoadedRejection::Allocation)?;
        }
        if self.boot_loaded.capacity() - self.boot_loaded.len() < count {
            return Err(BootLoadedRejection::Invariant);
        }
        for notice in notices {
            self.boot_loaded.extend(notice.entries);
        }
        Ok(())
    }

    /// Publish preallocated notices under the same module-publication lock.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the notice belongs to another registry, is empty,
    /// does not name the current callable generation, or lacks reserved storage.
    /// Rejection publishes no notification.
    pub fn commit_boot_loaded_notification(
        &mut self,
        notice: BootLoadedNotification,
    ) -> Result<(), BootLoadedRejection> {
        if notice.server != self.code_server_id
            || notice.entries.is_empty()
            || self
                .modules
                .get(&notice.entries[0].entry.module)
                .and_then(|entry| entry.callable())
                .is_none_or(|callable| callable.identity.generation != notice.generation)
            || self.boot_loaded.capacity() - self.boot_loaded.len() < notice.entries.len()
        {
            return Err(BootLoadedRejection::Invariant);
        }
        self.boot_loaded.extend(notice.entries);
        Ok(())
    }

    /// Claim the exact current prefix without removing any notification.
    /// Concurrent publication can append entries while this claim is retained.
    ///
    /// # Errors
    ///
    /// Returns `Busy` while another claim is retained, `GenerationExhausted`
    /// when no claim identity remains, or `Allocation` if the retained prefix
    /// cannot be reserved. Rejection leaves notifications and claim state intact.
    pub fn claim_boot_loaded(&mut self) -> Result<BootLoadedClaim, BootLoadedRejection> {
        if self.boot_loaded_claim.is_some() {
            return Err(BootLoadedRejection::Busy);
        }
        let generation = self
            .next_boot_loaded_claim
            .ok_or(BootLoadedRejection::GenerationExhausted)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(self.boot_loaded.len())
            .map_err(|_| BootLoadedRejection::Allocation)?;
        entries.extend(self.boot_loaded.iter().cloned());
        // Only scalar script positions are compared. No execution words or
        // arbitrary term graph is read while the registry is locked.
        entries.sort_unstable_by(|left, right| {
            right
                .group
                .cmp(&left.group)
                .then_with(|| right.singleton.cmp(&left.singleton))
                .then_with(|| {
                    if left.singleton {
                        right.ordinal.cmp(&left.ordinal)
                    } else {
                        left.ordinal.cmp(&right.ordinal)
                    }
                })
        });
        self.next_boot_loaded_claim = generation.checked_add(1);
        self.boot_loaded_claim = Some(generation);
        Ok(BootLoadedClaim {
            server: self.code_server_id,
            generation,
            entries,
        })
    }

    /// Clear only the claimed prefix after its process result publishes.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the claim belongs to another registry, is not
    /// the current claim, or exceeds the retained notification count. Rejection
    /// leaves the notifications and current claim unchanged.
    pub fn commit_boot_loaded_claim(
        &mut self,
        claim: BootLoadedClaim,
    ) -> Result<(), BootLoadedRejection> {
        if claim.server != self.code_server_id
            || self.boot_loaded_claim != Some(claim.generation)
            || claim.entries.len() > self.boot_loaded.len()
        {
            return Err(BootLoadedRejection::Invariant);
        }
        self.boot_loaded.drain(..claim.entries.len());
        self.boot_loaded_claim = None;
        Ok(())
    }

    /// Cancel a claim without discarding any successful boot notification.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the claim does not identify this registry's
    /// current claim. Rejection leaves that claim and all notifications intact.
    pub fn cancel_boot_loaded_claim(
        &mut self,
        claim: BootLoadedClaim,
    ) -> Result<(), BootLoadedRejection> {
        if claim.server != self.code_server_id || self.boot_loaded_claim != Some(claim.generation) {
            return Err(BootLoadedRejection::Invariant);
        }
        self.boot_loaded_claim = None;
        Ok(())
    }
}
