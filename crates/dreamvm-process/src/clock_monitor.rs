//! VM-owned target locators for persistent time-offset monitors.
//!
//! The observing process owns its outgoing monitor, tag roots, priority and
//! aliases. This registry owns only the matching target-side identities. Its
//! guard serializes cohort changes with the final clock commit: acquire this
//! guard before the clock commit guard, never in the opposite order.

use std::sync::{Mutex, MutexGuard};

use dreamvm_term::{Pid, Ref};

/// Target-side locator paired with one process-owned time-offset monitor.
#[derive(Debug)]
#[doc(hidden)]
pub struct ClockMonitorLocator {
    pub observer: Pid,
    pub reference: Ref,
}

/// Refusal before an original monitor cohort changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ClockMonitorRegistryRejection {
    Allocation,
    GenerationExhausted,
    DuplicateReference,
}

#[derive(Default)]
struct Cohort {
    entries: Vec<ClockMonitorLocator>,
    generation: u64,
}

/// The sole VM target cohort for time-offset monitors.
#[derive(Default)]
#[doc(hidden)]
pub struct ClockMonitorRegistry {
    cohort: Mutex<Cohort>,
}

/// Exclusive borrowed original cohort, containing no process heap roots.
#[doc(hidden)]
pub struct ClockMonitorRegistryGuard<'registry> {
    cohort: MutexGuard<'registry, Cohort>,
}

impl ClockMonitorRegistry {
    /// Borrow the original cohort for preparation or qualified publication.
    pub fn lock(&self) -> ClockMonitorRegistryGuard<'_> {
        ClockMonitorRegistryGuard {
            // Plain push/remove/assign after every check, so poison carries no information.
            cohort: self
                .cohort
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        }
    }
}

impl ClockMonitorRegistryGuard<'_> {
    /// Exact revision to revalidate after notification source preparation.
    pub fn generation(&self) -> u64 {
        self.cohort.generation
    }

    /// Borrow original locators without cloning a registry or message owner.
    pub fn entries(&self) -> &[ClockMonitorLocator] {
        &self.cohort.entries
    }

    /// Preadmit an insertion before committing the process-owned monitor.
    pub fn prepare_insert(&mut self, reference: &Ref) -> Result<(), ClockMonitorRegistryRejection> {
        if self
            .cohort
            .entries
            .iter()
            .any(|entry| &entry.reference == reference)
        {
            return Err(ClockMonitorRegistryRejection::DuplicateReference);
        }
        // Reserve generation space for insertion and every eventual individual
        // withdrawal, so terminal cleanup cannot encounter exhaustion.
        let live = u64::try_from(self.cohort.entries.len())
            .map_err(|_| ClockMonitorRegistryRejection::GenerationExhausted)?;
        self.cohort
            .generation
            .checked_add(live)
            .and_then(|n| n.checked_add(2))
            .ok_or(ClockMonitorRegistryRejection::GenerationExhausted)?;
        self.cohort
            .entries
            .try_reserve(1)
            .map_err(|_| ClockMonitorRegistryRejection::Allocation)
    }

    /// Publish an insertion under the same guard that admitted it.
    ///
    /// # Panics
    /// Panics if the caller did not preadmit this unique insertion under this
    /// guard before committing its corresponding outgoing monitor.
    pub fn insert_prepared(&mut self, locator: ClockMonitorLocator) {
        assert!(self.cohort.entries.len() < self.cohort.entries.capacity());
        assert!(
            !self
                .cohort
                .entries
                .iter()
                .any(|entry| entry.reference == locator.reference)
        );
        let generation = self
            .next_generation()
            .expect("preadmitted clock monitor generation");
        self.cohort.entries.push(locator);
        self.cohort.generation = generation;
    }

    /// Preadmit an exact removal before withdrawing the process-owned monitor.
    pub fn prepare_remove(
        &self,
        observer: &Pid,
        reference: &Ref,
    ) -> Result<bool, ClockMonitorRegistryRejection> {
        let present = self
            .cohort
            .entries
            .iter()
            .any(|entry| &entry.observer == observer && &entry.reference == reference);
        if present {
            self.next_generation()?;
        }
        Ok(present)
    }

    /// Withdraw the exact admitted locator for retirement after unlocking.
    ///
    /// # Panics
    /// Panics if removal was not preadmitted under this guard.
    pub fn remove_prepared(&mut self, observer: &Pid, reference: &Ref) -> ClockMonitorLocator {
        let index = self
            .cohort
            .entries
            .iter()
            .position(|entry| &entry.observer == observer && &entry.reference == reference)
            .expect("preadmitted original clock monitor locator");
        let generation = self
            .next_generation()
            .expect("preadmitted clock monitor generation");
        let locator = self.cohort.entries.remove(index);
        self.cohort.generation = generation;
        locator
    }

    /// Preadmit all owner-exit withdrawals into the caller's original cleanup.
    pub fn prepare_owner_exit(
        &self,
        observer: &Pid,
        retired: &mut Vec<ClockMonitorLocator>,
    ) -> Result<(), ClockMonitorRegistryRejection> {
        let count = self
            .cohort
            .entries
            .iter()
            .filter(|entry| &entry.observer == observer)
            .count();
        if count != 0 {
            self.next_generation()?;
        }
        retired
            .try_reserve(count)
            .map_err(|_| ClockMonitorRegistryRejection::Allocation)
    }

    /// Move an admitted owner's original locators into off-guard retirement.
    ///
    /// # Panics
    /// Panics if the caller did not preadmit this withdrawal under this guard.
    pub fn withdraw_owner_prepared(
        &mut self,
        observer: &Pid,
        retired: &mut Vec<ClockMonitorLocator>,
    ) {
        let count = self
            .cohort
            .entries
            .iter()
            .filter(|entry| &entry.observer == observer)
            .count();
        if count == 0 {
            return;
        }
        assert!(retired.capacity() - retired.len() >= count);
        let generation = self
            .next_generation()
            .expect("preadmitted clock monitor generation");
        let mut index = 0;
        while index < self.cohort.entries.len() {
            if &self.cohort.entries[index].observer == observer {
                retired.push(self.cohort.entries.remove(index));
            } else {
                index += 1;
            }
        }
        self.cohort.generation = generation;
    }

    fn next_generation(&self) -> Result<u64, ClockMonitorRegistryRejection> {
        self.cohort
            .generation
            .checked_add(1)
            .ok_or(ClockMonitorRegistryRejection::GenerationExhausted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_insert_credit_preserves_exact_terminal_withdrawal() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let observer = domain.mint_pid(1, 0).expect("local observer");
        let reference = domain.mint_ref([1, 0, 0]).expect("original reference");
        let next_reference = domain.mint_ref([2, 0, 0]).expect("next reference");
        let registry = ClockMonitorRegistry::default();
        let mut cohort = registry.lock();
        cohort.cohort.generation = u64::MAX - 2;
        cohort
            .prepare_insert(&reference)
            .expect("last admitted origin");
        cohort.insert_prepared(ClockMonitorLocator {
            observer: observer.clone(),
            reference: reference.clone(),
        });
        assert_eq!(cohort.generation(), u64::MAX - 1);
        assert_eq!(
            cohort.prepare_insert(&next_reference),
            Err(ClockMonitorRegistryRejection::GenerationExhausted),
        );
        assert_eq!(cohort.generation(), u64::MAX - 1);
        assert_eq!(cohort.entries().len(), 1);
        assert_eq!(cohort.entries()[0].reference, reference);
        assert!(
            cohort
                .prepare_remove(&observer, &reference)
                .expect("reserved withdrawal")
        );
        let retired = cohort.remove_prepared(&observer, &reference);
        assert_eq!(cohort.generation(), u64::MAX);
        assert!(cohort.entries().is_empty());
        drop(cohort);
        assert_eq!(retired.observer, observer);
        assert_eq!(retired.reference, reference);
    }

    #[test]
    fn a_panic_while_the_cohort_is_held_does_not_poison_later_callers() {
        let registry = ClockMonitorRegistry::default();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _cohort = registry.lock();
            panic!("contained");
        }));
        assert!(panicked.is_err());
        assert!(registry.cohort.is_poisoned());

        let cohort = registry.lock();
        assert!(cohort.entries().is_empty());
    }
}
