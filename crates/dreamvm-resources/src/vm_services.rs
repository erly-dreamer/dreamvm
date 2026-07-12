//! Type-erased service handles owned by one VM.
//!
//! Higher-layer services cannot be named by the lower-layer VM registry owner.
//! This single-assignment slot lets the composition layer attach the logging
//! backend while the existing current-VM installation remains the only thread
//! context source.

use std::any::Any;
use std::sync::{Arc, OnceLock};

type ErasedService = dyn Any + Send + Sync;

/// Higher-layer service handles belonging to one VM.
#[derive(Default)]
pub struct VmServices {
    logging: OnceLock<Arc<ErasedService>>,
}

impl VmServices {
    /// Construct an empty service set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach the VM's logging backend exactly once.
    ///
    /// Returns the supplied handle on duplicate installation.
    pub fn install_logging<T>(&self, service: Arc<T>) -> Result<(), Arc<T>>
    where
        T: Any + Send + Sync,
    {
        let erased: Arc<ErasedService> = service;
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
}
