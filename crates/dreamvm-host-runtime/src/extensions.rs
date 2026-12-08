#![forbid(unsafe_code)]

//! VM extension registration and the capability available during startup.

use std::any::{Any, TypeId};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex, PoisonError};

use dreamvm_core_bif::{AtomMapSchema, ExtensionError, VmExtensions as CoreExtensions};
use dreamvm_core_heap::literal_pool::LiteralPool;
use dreamvm_core_word::AtomTable;
use erly_symbols::Atom;

use crate::sdk::{EvalError, drop_panic_payload, pin_atom_map_schema};

type Value = Arc<dyn Any + Send + Sync>;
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
        pin_atom_map_schema(self.atoms, literals, keys)
    }
}

struct Registration {
    key: TypeId,
    take: fn(&CoreExtensions) -> Option<Value>,
}

impl Registration {
    fn of<T: Any + Send + Sync>() -> Self {
        Self {
            key: TypeId::of::<T>(),
            take: |store| store.remove::<T>().map(|value| value as Value),
        }
    }
}

struct Order(Mutex<Option<Vec<Registration>>>);

impl Default for Order {
    fn default() -> Self {
        Self(Mutex::new(Some(Vec::new())))
    }
}

/// Records the release order for the same typed store that BIFs read.
pub(crate) struct VmExtensions {
    core: Arc<CoreExtensions>,
    order: Arc<Order>,
    owns_store: bool,
}

impl VmExtensions {
    pub(crate) fn owned(core: Arc<CoreExtensions>) -> Self {
        Self::new(core, true)
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn attached(core: Arc<CoreExtensions>) -> Self {
        Self::new(core, false)
    }

    fn new(core: Arc<CoreExtensions>, owns_store: bool) -> Self {
        let order = core.get_or_insert_with(Order::default).unwrap_or_default();
        Self {
            core,
            order,
            owns_store,
        }
    }

    #[cfg(feature = "grains")]
    pub(crate) fn core(&self) -> &Arc<CoreExtensions> {
        &self.core
    }

    pub(crate) fn insert<T: Any + Send + Sync>(&self, value: T) -> Result<(), ExtensionError> {
        self.insert_arc(Arc::new(value))
    }

    pub(crate) fn insert_arc<T: Any + Send + Sync>(
        &self,
        value: Arc<T>,
    ) -> Result<(), ExtensionError> {
        let mut order = self.order.0.lock().unwrap_or_else(PoisonError::into_inner);
        let registrations = order.as_mut().ok_or(ExtensionError::VmStopped)?;
        let replaced = self.core.get::<T>();
        let result = self.core.insert_arc(Arc::clone(&value));
        if result.is_ok() {
            forget::<T>(registrations);
            registrations.push(Registration::of::<T>());
        }
        drop(order);
        drop(replaced);
        result
    }

    pub(crate) fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.core.get()
    }

    pub(crate) fn try_get<T: Any + Send + Sync>(&self) -> Result<Option<Arc<T>>, ExtensionError> {
        self.core.try_get()
    }

    pub(crate) fn remove<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        let mut order = self.order.0.lock().unwrap_or_else(PoisonError::into_inner);
        forget::<T>(order.as_mut()?);
        self.core.remove()
    }

    pub(crate) fn get_or_insert_with<T: Any + Send + Sync>(
        &self,
        init: impl FnOnce() -> T,
    ) -> Result<Arc<T>, ExtensionError> {
        if let Some(value) = self.try_get()? {
            return Ok(value);
        }
        let value = Arc::new(init());
        let mut order = self.order.0.lock().unwrap_or_else(PoisonError::into_inner);
        let registrations = order.as_mut().ok_or(ExtensionError::VmStopped)?;
        if let Some(first) = self.core.try_get()? {
            return Ok(first);
        }
        self.core.insert_arc(Arc::clone(&value))?;
        registrations.push(Registration::of::<T>());
        Ok(value)
    }

    pub(crate) fn close(&self) {
        let registrations = self
            .order
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(registrations) = registrations else {
            return;
        };
        let values = registrations
            .into_iter()
            .rev()
            .filter_map(|entry| (entry.take)(&self.core))
            .collect::<Vec<_>>();
        let mut first_panic = catch_unwind(AssertUnwindSafe(|| self.core.close())).err();
        for value in values {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
                if first_panic.is_none() {
                    first_panic = Some(payload);
                } else {
                    drop_panic_payload(payload);
                }
            }
        }
        if let Some(payload) = first_panic {
            if std::thread::panicking() {
                drop_panic_payload(payload);
            } else {
                resume_unwind(payload);
            }
        }
    }
}

impl Drop for VmExtensions {
    fn drop(&mut self) {
        if self.owns_store {
            self.close();
        }
    }
}

fn forget<T: Any>(registrations: &mut Vec<Registration>) {
    if let Some(index) = registrations
        .iter()
        .position(|entry| entry.key == TypeId::of::<T>())
    {
        registrations.remove(index);
    }
}

#[cfg(test)]
mod tests {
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
        let store = VmExtensions::owned(Arc::default());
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
