//! Permanent VM-local call links. Publications observe generations weakly.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::{ArcSwap, ArcSwapOption};
use erly_symbols::Atom;

use super::callable::CallableGenerationRecord;
use super::{CallableGenerationLease, CallableGenerationObserver};

/// Read-mostly link directory belonging to one code server.
///
/// Interning uses a private writer lock during module preparation. Dispatch
/// reads immutable snapshots and never takes that lock. Links retain no code.
#[doc(hidden)]
#[derive(Default)]
pub struct CodeServerLinkDirectory {
    modules: ArcSwap<HashMap<Atom, Arc<ModuleLinkCell>>>,
    writer: Mutex<LinkWriter>,
    publications: Arc<AtomicUsize>,
}

#[derive(Default)]
struct LinkWriter {
    exports: HashMap<(Atom, Atom, u32), Arc<ExportLinkCell>>,
}

/// Defers lock-free entry until a serialized code publication is complete.
///
/// This guard grants no code or mutation authority. Nested code-server and
/// scheduler scopes keep admission closed through their complete joined commit.
#[doc(hidden)]
#[must_use = "retain the guard until joined code publication is complete"]
pub struct CallLinkPublicationGuard {
    publications: Arc<AtomicUsize>,
}

impl Drop for CallLinkPublicationGuard {
    fn drop(&mut self) {
        let previous = self.publications.fetch_sub(1, Ordering::Release);
        debug_assert!(previous > 0, "a publication guard releases its own scope");
    }
}

impl CodeServerLinkDirectory {
    /// Observe whether a joined code publication is currently in progress.
    #[inline]
    #[must_use]
    pub fn is_admission_suspended(&self) -> bool {
        self.publications.load(Ordering::Acquire) != 0
    }

    pub(super) fn suspend_admission(&self) -> CallLinkPublicationGuard {
        self.publications
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |depth| {
                depth.checked_add(1)
            })
            .expect("serialized code publication nesting cannot exhaust usize");
        CallLinkPublicationGuard {
            publications: Arc::clone(&self.publications),
        }
    }

    pub(crate) fn intern_module(&self, module: &Atom) -> Arc<ModuleLinkCell> {
        let _writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.intern_module_locked(module)
    }

    fn intern_module_locked(&self, module: &Atom) -> Arc<ModuleLinkCell> {
        let current = self.modules.load();
        if let Some(cell) = current.get(module) {
            return Arc::clone(cell);
        }
        let cell = Arc::new(ModuleLinkCell {
            current: ArcSwapOption::empty(),
            publications: Arc::clone(&self.publications),
            epoch: Arc::new(AtomicU64::new(0)),
        });
        let mut next = HashMap::clone(&current);
        next.insert(module.clone(), Arc::clone(&cell));
        self.modules.store(Arc::new(next));
        cell
    }

    pub(crate) fn intern_export(
        &self,
        module: &Atom,
        function: &Atom,
        arity: u32,
    ) -> Arc<ExportLinkCell> {
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (module.clone(), function.clone(), arity);
        Arc::clone(writer.exports.entry(key).or_insert_with(|| {
            Arc::new(ExportLinkCell {
                module: self.intern_module_locked(module),
                function: function.clone(),
                arity,
                resolved: ArcSwapOption::empty(),
            })
        }))
    }

    /// Borrow a permanent module cell through the current directory snapshot.
    /// Absence grants no fallback admission.
    pub fn with_module_cell<T>(
        &self,
        module: &Atom,
        f: impl FnOnce(&ModuleLinkCell) -> T,
    ) -> Option<T> {
        let modules = self.modules.load();
        Some(f(modules.get(module)?))
    }

    /// Return the permanent per-module epoch counter for `module`, interning a
    /// permanent slot if `module` has not yet been registered.
    #[must_use]
    pub fn module_epoch(&self, module: &Atom) -> Arc<AtomicU64> {
        if let Some(cell) = self.modules.load().get(module) {
            return Arc::clone(&cell.epoch);
        }
        Arc::clone(&self.intern_module(module).epoch)
    }

    /// Advance every allocated per-module epoch counter (e.g. on a wildcard
    /// `erlang:trace_pattern` code barrier).
    pub fn bump_all_module_epochs(&self) {
        let modules = self.modules.load();
        for cell in modules.values() {
            cell.bump_epoch();
        }
    }
}

/// Latest callable publication for one module, independent of other modules.
#[doc(hidden)]
#[derive(Debug)]
pub struct ModuleLinkCell {
    current: ArcSwapOption<CallableGenerationObserver>,
    publications: Arc<AtomicUsize>,
    epoch: Arc<AtomicU64>,
}

impl ModuleLinkCell {
    /// Borrow this module's permanent lifetime epoch counter.
    #[inline]
    #[must_use]
    pub fn epoch(&self) -> &Arc<AtomicU64> {
        &self.epoch
    }

    #[inline]
    pub(crate) fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::Release);
    }
    pub(super) fn publish(&self, record: Option<&Arc<CallableGenerationRecord>>) {
        // The observer is allocated when its record is staged. Publication
        // only moves/clones preallocated handles, including during rollback.
        self.current
            .store(record.map(|record| Arc::clone(&record.publication)));
    }

    /// Admit only a generation that is still current after acquiring its lease.
    /// A previously loaded weak snapshot alone cannot admit demoted old code.
    #[must_use]
    pub fn admit(&self) -> Option<CallableGenerationLease> {
        if self.publications.load(Ordering::Acquire) != 0 {
            return None;
        }
        let observed = self.current.load();
        let lease = observed.as_ref()?.upgrade()?;
        self.matches(&lease).then_some(lease)
    }

    /// Qualify an already active owner against the current publication.
    #[inline]
    #[must_use]
    pub fn matches(&self, lease: &CallableGenerationLease) -> bool {
        self.current
            .load()
            .as_ref()
            .is_some_and(|current| current.matches(lease))
            // Read after the synchronized current observation: seeing a new
            // member must also see its earlier suspension or the completed
            // joined publication. A precheck alone permits partial batches.
            && self.publications.load(Ordering::Acquire) == 0
    }
}

/// Permanent per-MFA link, with a weak resolution for the current generation.
///
/// The module cell is the publication authority. A cached entry is usable only
/// when its exact observer matches that publication, so demotion or deletion
/// invalidates every export without per-export allocation or an epoch sweep.
#[doc(hidden)]
pub struct ExportLinkCell {
    module: Arc<ModuleLinkCell>,
    function: Atom,
    arity: u32,
    resolved: ArcSwapOption<ResolvedExport>,
}

struct ResolvedExport {
    observer: CallableGenerationObserver,
    entry_ip: usize,
}

impl ExportLinkCell {
    /// Borrow the target module's permanent lifetime epoch counter.
    #[inline]
    #[must_use]
    pub fn module_epoch(&self) -> &Arc<AtomicU64> {
        &self.module.epoch
    }

    /// Reuse an active owner only when it remains the linked current target.
    #[inline]
    #[must_use]
    pub fn entry_for_current(&self, lease: &CallableGenerationLease) -> Option<usize> {
        if !self.module.matches(lease) {
            return None;
        }
        let entry_ip = self.entry_for_admitted(lease)?;
        self.module.matches(lease).then_some(entry_ip)
    }

    /// Qualify an already admitted lease against this export's module cell.
    #[inline]
    #[must_use]
    pub fn matches_current(&self, lease: &CallableGenerationLease) -> bool {
        self.module.matches(lease)
    }

    fn entry_for_admitted(&self, lease: &CallableGenerationLease) -> Option<usize> {
        let cached = self.resolved.load();
        if let Some(cached) = cached
            .as_ref()
            .filter(|target| target.observer.matches(lease))
        {
            return Some(cached.entry_ip);
        }
        let entry_ip = lease
            .module()
            .module()
            .resolve_exported_function(&self.function, self.arity)?;
        self.resolved.store(Some(Arc::new(ResolvedExport {
            observer: lease.observe(),
            entry_ip,
        })));
        Some(entry_ip)
    }

    /// Admit a previously resolved current export without warming a new route.
    /// Native preflight uses this observation before its canonical entry check.
    #[must_use]
    pub fn cached_admit(&self) -> Option<(CallableGenerationLease, usize)> {
        let lease = self.module.admit()?;
        let cached = self.resolved.load();
        let target = cached
            .as_ref()
            .filter(|target| target.observer.matches(&lease))?;
        self.module
            .matches(&lease)
            .then_some((lease, target.entry_ip))
    }

    /// Admit the exact latest callable generation and resolve its exported MFA.
    #[must_use]
    pub fn admit(&self) -> Option<(CallableGenerationLease, usize)> {
        let lease = self.module.admit()?;
        let entry_ip = self.entry_for_admitted(&lease)?;
        self.module.matches(&lease).then_some((lease, entry_ip))
    }
}
