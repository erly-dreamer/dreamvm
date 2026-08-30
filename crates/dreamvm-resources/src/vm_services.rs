//! Logging bridge owned by one VM.
//!
//! The concrete backend lives above this crate in the layer graph, so this
//! crate cannot name it. A single purpose-named, type-erased slot lets the
//! composition layer attach that backend while the current-VM installation
//! remains the only thread-context source. This is deliberately not a keyed or
//! extensible service locator.

use std::any::Any;
use std::sync::{Arc, OnceLock};

type ErasedLoggingBackend = dyn Any + Send + Sync;
#[cfg(feature = "term-heap-kernel-migration")]
type ErasedPgService = dyn Any + Send + Sync;

#[cfg(feature = "term-heap-kernel-migration")]
struct PgServiceSlot {
    service: Arc<ErasedPgService>,
    take: Box<dyn Fn() -> Option<crate::pg_service::SelectedPgNotification> + Send + Sync>,
    restore: Box<dyn Fn(crate::pg_service::SelectedPgNotification) + Send + Sync>,
    cleanup: Box<dyn Fn(&dreamvm_term::Pid) + Send + Sync>,
}

/// One VM's higher-layer logging bridge.
#[derive(Default)]
pub struct VmServices {
    logging: OnceLock<Arc<ErasedLoggingBackend>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pg: OnceLock<PgServiceSlot>,
}

impl VmServices {
    /// Construct an empty service set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach the VM's logging backend exactly once.
    ///
    /// # Errors
    ///
    /// Returns `Err` carrying the supplied handle unchanged when a backend is
    /// already installed. The slot is single-assignment for the life of the VM,
    /// so a second install is a caller ordering error rather than a transient
    /// failure; the handle comes back so the caller can drop or reuse it.
    ///
    /// # Panics
    ///
    /// Never panics. On the already-installed path the rejected `Arc` is the
    /// same `service: Arc<T>` erased to `Arc<dyn Any + Send + Sync>` a few
    /// lines above, so downcasting it back to `T` always succeeds.
    pub fn install_logging<T>(&self, service: Arc<T>) -> Result<(), Arc<T>>
    where
        T: Any + Send + Sync,
    {
        let erased: Arc<ErasedLoggingBackend> = service;
        self.logging.set(erased).map_err(|erased| {
            Arc::downcast::<T>(erased).expect("failed logging service retains its concrete type")
        })
    }

    /// Borrow the attached logging backend as its concrete type.
    #[must_use]
    pub fn logging<T>(&self) -> Option<&T>
    where
        T: Any + Send + Sync,
    {
        self.logging.get()?.as_ref().downcast_ref::<T>()
    }

    /// Clone the attached logging backend as its concrete type.
    ///
    /// This is the ownership-preserving form used by process-global adapters:
    /// they may discover the current VM through thread context, but must not
    /// return a borrow tied to that context callback.
    #[must_use]
    pub fn logging_arc<T>(&self) -> Option<Arc<T>>
    where
        T: Any + Send + Sync,
    {
        Arc::downcast::<T>(Arc::clone(self.logging.get()?)).ok()
    }

    /// Attach one VM's process-group host and its exact scheduler callbacks.
    ///
    /// The slot is purpose-named and single-assignment. It is not a provider
    /// registry: only the `pg` BIF surface can recover the concrete service,
    /// while the scheduler can only drain notifications and report exits.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn install_pg<T, N, R, C>(
        &self,
        service: Arc<T>,
        next: N,
        restore: R,
        cleanup: C,
    ) -> Result<(), Arc<T>>
    where
        T: Any + Send + Sync,
        N: Fn(&T) -> Option<crate::pg_service::SelectedPgNotification> + Send + Sync + 'static,
        R: Fn(&T, crate::pg_service::SelectedPgNotification) + Send + Sync + 'static,
        C: Fn(&T, &dreamvm_term::Pid) + Send + Sync + 'static,
    {
        let next_service = Arc::clone(&service);
        let restore_service = Arc::clone(&service);
        let cleanup_service = Arc::clone(&service);
        let erased: Arc<ErasedPgService> = service;
        let slot = PgServiceSlot {
            service: erased,
            take: Box::new(move || next(next_service.as_ref())),
            restore: Box::new(move |notification| restore(restore_service.as_ref(), notification)),
            cleanup: Box::new(move |pid| cleanup(cleanup_service.as_ref(), pid)),
        };
        self.pg.set(slot).map_err(|slot| {
            Arc::downcast::<T>(slot.service).expect("failed pg service retains its concrete type")
        })
    }

    /// Clone the installed process-group host as its concrete service type.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    pub fn pg_arc<T>(&self) -> Option<Arc<T>>
    where
        T: Any + Send + Sync,
    {
        Arc::downcast::<T>(Arc::clone(&self.pg.get()?.service)).ok()
    }

    /// Take one ready process-group notification from the FIFO head.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    pub fn take_pg_notification(&self) -> Option<crate::pg_service::SelectedPgNotification> {
        (self.pg.get()?.take)()
    }

    /// Restore one unpublished process-group notification to the FIFO head.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn restore_pg_notification(&self, notification: crate::pg_service::SelectedPgNotification) {
        if let Some(service) = self.pg.get() {
            (service.restore)(notification);
        }
    }

    /// Report one exact process exit to the installed process-group host.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn cleanup_pg_process(&self, pid: &dreamvm_term::Pid) {
        if let Some(service) = self.pg.get() {
            (service.cleanup)(pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::VmServices;
    use std::sync::Arc;

    #[test]
    fn logging_slot_is_single_assignment_and_type_checked() {
        let services = VmServices::new();
        let backend = Arc::new(String::from("smeg"));

        services
            .install_logging(Arc::clone(&backend))
            .expect("first logging backend installation");

        assert_eq!(
            services.logging::<String>().map(String::as_str),
            Some("smeg")
        );
        let cloned = services
            .logging_arc::<String>()
            .expect("logging service can be cloned with its concrete type");
        assert!(Arc::ptr_eq(&cloned, &backend));
        assert!(services.logging::<usize>().is_none());
        assert!(services.logging_arc::<usize>().is_none());

        let duplicate = Arc::new(String::from("gazpacho"));
        let returned = services
            .install_logging(Arc::clone(&duplicate))
            .expect_err("logging backend is single assignment");
        assert!(Arc::ptr_eq(&returned, &duplicate));
    }
}
