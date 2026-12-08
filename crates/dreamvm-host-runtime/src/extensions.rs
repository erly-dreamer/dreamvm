#![forbid(unsafe_code)]

//! VM extension registration and the capability available during startup.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use dreamvm_core_bif::{AtomMapSchema, VmExtensions};
use dreamvm_core_heap::literal_pool::LiteralPool;
use dreamvm_core_word::AtomTable;
use erly_symbols::Atom;

use crate::sdk::EvalError;
#[cfg(feature = "beam-core")]
use crate::sdk::pin_atom_map_schema;

type Initializer = dyn Fn(&ExtensionInitCtx<'_>) -> Result<(), ExtensionInitError> + Send + Sync;

#[derive(Clone, Default)]
pub(crate) struct InitialExtensions(Vec<Arc<Initializer>>);

impl fmt::Debug for InitialExtensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitialExtensions")
            .field("len", &self.0.len())
            .finish()
    }
}

impl InitialExtensions {
    pub(crate) fn insert<T: Any + Send + Sync>(&mut self, value: Arc<T>) {
        self.0.push(Arc::new(move |ctx| {
            ctx.extensions
                .insert_arc(Arc::clone(&value))
                .map_err(|error| ExtensionInitError {
                    extension_type: std::any::type_name::<T>(),
                    detail: error.to_string(),
                })
        }));
    }

    pub(crate) fn init<T, E, F>(&mut self, init: F)
    where
        T: Any + Send + Sync,
        E: fmt::Display,
        F: Fn(&ExtensionInitCtx<'_>) -> Result<T, E> + Send + Sync + 'static,
    {
        self.0.push(Arc::new(move |ctx| {
            let error = |detail| ExtensionInitError {
                extension_type: std::any::type_name::<T>(),
                detail,
            };
            let value = init(ctx).map_err(|err| error(err.to_string()))?;
            ctx.extensions
                .insert(value)
                .map_err(|err| error(err.to_string()))
        }));
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn append(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    pub(crate) fn install(
        self,
        extensions: &VmExtensions,
        atoms: &AtomTable,
        literals: Option<&LiteralPool>,
    ) -> Result<(), ExtensionInitError> {
        let ctx = ExtensionInitCtx {
            extensions,
            atoms,
            literals,
        };
        for init in self.0 {
            init(&ctx)?;
        }
        Ok(())
    }
}

/// A configured VM extension could not initialize.
#[derive(Debug, thiserror::Error)]
#[error("cannot initialize VM extension `{extension_type}`: {detail}")]
pub struct ExtensionInitError {
    extension_type: &'static str,
    detail: String,
}

/// Access to VM state during an extension initializer. The VM has yet to start
/// its applications or run application module loading hooks.
pub struct ExtensionInitCtx<'a> {
    extensions: &'a VmExtensions,
    atoms: &'a AtomTable,
    literals: Option<&'a LiteralPool>,
}

impl ExtensionInitCtx<'_> {
    /// Read an extension registered earlier in the configuration.
    #[must_use]
    pub fn extension<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.extensions.get()
    }

    /// Pin atom keys for maps that native functions will build in this VM.
    ///
    /// # Errors
    ///
    /// Returns an error for duplicate or empty keys, exhausted atom or literal
    /// capacity, or a VM without BEAM execution.
    pub fn pin_atom_map_schema(&self, keys: &[Atom]) -> Result<AtomMapSchema, EvalError> {
        let literals = self.literals.ok_or(EvalError::Unavailable)?;
        #[cfg(feature = "beam-core")]
        {
            pin_atom_map_schema(self.atoms, literals, keys)
        }
        #[cfg(not(feature = "beam-core"))]
        {
            let _ = (self.atoms, literals, keys);
            Err(EvalError::Unavailable)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Mutex;

    use dreamvm_core_bif::ExtensionError;

    use super::*;
    use crate::{BootError, Vm, VmConfig};

    struct ReportDrop<const N: u8>(Arc<Mutex<Vec<u8>>>);

    impl<const N: u8> Drop for ReportDrop<N> {
        fn drop(&mut self) {
            self.0.lock().unwrap().push(N);
            assert_ne!(N, 2, "panicking extension destructor");
        }
    }

    #[test]
    fn extensions_release_in_lifo_order_even_when_one_panics() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut initial = InitialExtensions::default();
        initial.insert(Arc::new(ReportDrop::<1>(Arc::clone(&seen))));
        initial.insert(Arc::new(ReportDrop::<2>(Arc::clone(&seen))));
        let store = VmExtensions::default();
        initial
            .install(&store, &AtomTable::with_bootstrap(), None)
            .unwrap();
        store.insert(ReportDrop::<3>(Arc::clone(&seen))).unwrap();
        assert!(catch_unwind(AssertUnwindSafe(|| store.close())).is_err());
        assert_eq!(*seen.lock().unwrap(), [3, 2, 1]);
        assert_eq!(store.try_get::<u64>(), Err(ExtensionError::VmStopped));
    }

    #[test]
    fn failed_extension_init_releases_prior_values_and_skips_later_initializers() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let vm = Vm::start_blocking(
            VmConfig::new()
                .native_only()
                .with_extension(ReportDrop::<1>(Arc::clone(&seen)))
                .with_extension(Arc::new(15_u64))
                .with_extension_arc(Arc::new(7_u64))
                .with_extension_init(|ctx| {
                    assert_eq!(ctx.extension::<u64>().as_deref(), Some(&7));
                    assert_eq!(
                        ctx.extension::<Arc<u64>>().as_deref().map(AsRef::as_ref),
                        Some(&15)
                    );
                    Err::<u32, _>("initializer refused")
                })
                .with_extension_init(|_| -> Result<u16, &'static str> {
                    unreachable!("boot stopped before this initializer")
                }),
        );
        assert!(
            matches!(vm, Err(BootError::ExtensionInit(ref error)) if error.to_string().contains("initializer refused"))
        );
        assert_eq!(*seen.lock().unwrap(), [1]);
    }
}
