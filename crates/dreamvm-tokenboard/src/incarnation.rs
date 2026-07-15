//! VM-owned restart counters for Tokenboard's supervised Rust services.
//!
//! The counters live in the VM's persistent-term table because their lifetime
//! is wider than either child process but narrower than the host executable.
//! A supervisor restart therefore advances the relevant counter, while a new
//! `Dream` starts from one even when both VMs share a process.

use dreamvm_persistent_term::PersistentTermTable;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

/// The independently restarted Tokenboard services.
#[derive(Clone, Copy)]
pub(crate) enum Service {
    PoolManager,
    DocWatcher,
}

impl Service {
    fn key(self) -> &'static str {
        match self {
            Self::PoolManager => "$dreamvm_tokenboard_pool_manager_incarnation",
            Self::DocWatcher => "$dreamvm_tokenboard_doc_watcher_incarnation",
        }
    }
}

fn key(service: Service) -> Term {
    Term::atom(Atom::known(service.key()))
}

/// Advance one service's counter in the owning VM.
///
/// The scheduler executes native-child factories serially. The pool manager's
/// registered initializer advances the counter after claiming its name; the
/// document watcher reserves immediately before its named spawn and rolls the
/// value back if that spawn fails. That makes this read/write pair one logical
/// increment without adding a second application-state registry to the runtime.
pub(crate) fn next(table: &PersistentTermTable, service: Service) -> i64 {
    let key = key(service);
    let current = table
        .get(&key)
        .and_then(|term| match term.view() {
            ReprView::Int(value) => Some(value),
            _ => None,
        })
        .unwrap_or(0);
    let incarnation = current.saturating_add(1);
    table.put(key, Term::int(incarnation));
    incarnation
}

/// Undo a reservation when a fiber failed before its registered body started.
///
/// The fiber home cannot run arbitrary code inside its registration step, so
/// it reserves immediately before spawning and restores the prior value if the
/// named spawn fails. Both operations run in one scheduler factory turn, before
/// another native-child request can observe the reservation.
pub(crate) fn rollback(table: &PersistentTermTable, service: Service, incarnation: i64) {
    let key = key(service);
    let still_reserved = table
        .get(&key)
        .is_some_and(|term| matches!(term.view(), ReprView::Int(value) if value == incarnation));
    if !still_reserved {
        return;
    }
    if incarnation <= 1 {
        table.erase(&key);
    } else {
        table.put(key, Term::int(incarnation - 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_sched::Scheduler;

    fn vm() -> Scheduler {
        Scheduler::new(Default::default(), BifTable::new())
    }

    #[test]
    fn restart_counters_are_isolated_between_vm_instances() {
        let first_vm = vm();
        let second_vm = vm();

        assert_eq!(
            next(first_vm.persistent_term_table(), Service::PoolManager),
            1
        );
        assert_eq!(
            next(first_vm.persistent_term_table(), Service::PoolManager),
            2
        );
        assert_eq!(
            next(second_vm.persistent_term_table(), Service::PoolManager),
            1
        );

        assert_eq!(
            next(first_vm.persistent_term_table(), Service::DocWatcher),
            1
        );
        assert_eq!(
            next(first_vm.persistent_term_table(), Service::DocWatcher),
            2
        );
        assert_eq!(
            next(second_vm.persistent_term_table(), Service::DocWatcher),
            1
        );
    }

    #[test]
    fn failed_fiber_start_restores_its_reserved_incarnation() {
        let vm = vm();
        let table = vm.persistent_term_table();
        let reserved = next(table, Service::DocWatcher);
        rollback(table, Service::DocWatcher, reserved);
        assert_eq!(next(table, Service::DocWatcher), 1);
    }
}
