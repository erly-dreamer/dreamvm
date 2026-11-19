//! Logging bridge owned by one VM.
//!
//! The concrete backend lives above this crate in the layer graph, so this
//! crate cannot name it. A single purpose-named, type-erased slot lets the
//! composition layer attach that backend while the current-VM installation
//! remains the only thread-context source.

use std::any::Any;
use std::sync::{Arc, OnceLock};

type ErasedLoggingBackend = dyn Any + Send + Sync;

/// One VM's higher-layer logging bridge.
#[derive(Default)]
pub struct VmServices {
    logging: OnceLock<Arc<ErasedLoggingBackend>>,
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
    /// already installed.
    ///
    /// # Panics
    ///
    /// Never panics: the rejected `Arc` retains the concrete type `T` passed in.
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
    #[must_use]
    pub fn logging_arc<T>(&self) -> Option<Arc<T>>
    where
        T: Any + Send + Sync,
    {
        Arc::downcast::<T>(Arc::clone(self.logging.get()?)).ok()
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
