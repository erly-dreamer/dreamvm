//! Typed Rust values that belong to one VM.

use core::any::{Any, TypeId};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::registry::CoreBifEnv;

type Slots = HashMap<TypeId, Arc<dyn Any + Send + Sync>>;

fn downcast<T: Any + Send + Sync>(value: Arc<dyn Any + Send + Sync>) -> Option<Arc<T>> {
    value.downcast().ok()
}

/// Why a VM's extensions could not be reached.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExtensionError {
    /// The VM has stopped and released its extensions.
    VmStopped,
    /// The caller is Rust code that `dreamvm dev` reloaded. Its types can differ in layout
    /// from the host's types of the same name, so it cannot share values with the host.
    UnsupportedInDevReload,
}

impl core::fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::VmStopped => "the VM has stopped and released its extensions",
            Self::UnsupportedInDevReload => {
                "VM extensions are not available to code reloaded by `dreamvm dev`; \
                 link the crate into the host executable to use them"
            }
        })
    }
}

impl core::error::Error for ExtensionError {}

/// Rust values shared by everything that runs in one VM, at most one of each type.
///
/// Use it for what native functions and processes of one VM share, such as a connection
/// pool or a cache. Two VMs in the same program have separate extensions, unlike a
/// `static`.
///
/// The VM drops its references once it has stopped. A value lives on while other code
/// holds an [`Arc`] to it.
#[derive(Default)]
pub struct VmExtensions {
    // `init` functions and destructors are the caller's code, which may come back here, so
    // none of them runs while this lock is held.
    inner: RwLock<ExtensionsInner>,
}

#[derive(Default)]
struct ExtensionsInner {
    closed: bool,
    slots: Slots,
    order: Vec<TypeId>,
}

impl VmExtensions {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> RwLockReadGuard<'_, ExtensionsInner> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, ExtensionsInner> {
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stores `value`, replacing an earlier one of the same type.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped; `value` is dropped.
    pub fn insert<T: Any + Send + Sync>(&self, value: T) -> Result<(), ExtensionError> {
        self.insert_arc(Arc::new(value))
    }

    /// Stores a value the caller keeps a reference to, replacing an earlier one of the
    /// same type.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped.
    pub fn insert_arc<T: Any + Send + Sync>(&self, value: Arc<T>) -> Result<(), ExtensionError> {
        let mut inner = self.write();
        if inner.closed {
            drop(inner);
            return Err(ExtensionError::VmStopped);
        }
        let key = TypeId::of::<T>();
        let replaced = inner.slots.insert(key, value);
        if replaced.is_some() {
            inner.order.retain(|entry| *entry != key);
        }
        inner.order.push(key);
        drop(inner);
        drop(replaced);
        Ok(())
    }

    /// The value of type `T`, or `None` when there is none or the VM has stopped.
    #[must_use]
    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.try_get().ok().flatten()
    }

    /// The value of type `T`, or `Ok(None)` when there is none.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped.
    pub fn try_get<T: Any + Send + Sync>(&self) -> Result<Option<Arc<T>>, ExtensionError> {
        let inner = self.read();
        if inner.closed {
            return Err(ExtensionError::VmStopped);
        }
        let value = inner.slots.get(&TypeId::of::<T>()).cloned();
        drop(inner);
        Ok(value.and_then(downcast))
    }

    /// The value of type `T`, storing what `init` returns when there is none.
    ///
    /// `init` may use this store. When several threads find no value at once, each runs
    /// its `init` and all of them get the value that was stored first.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped, even if that happened while
    /// `init` ran.
    pub fn get_or_insert_with<T: Any + Send + Sync>(
        &self,
        init: impl FnOnce() -> T,
    ) -> Result<Arc<T>, ExtensionError> {
        if let Some(value) = self.try_get()? {
            return Ok(value);
        }
        let value = Arc::new(init());
        let mut inner = self.write();
        if inner.closed {
            drop(inner);
            return Err(ExtensionError::VmStopped);
        }
        let key = TypeId::of::<T>();
        if let Some(first) = inner.slots.get(&key).cloned() {
            drop(inner);
            return Ok(downcast(first).expect("extension matches its TypeId"));
        }
        inner.slots.insert(key, Arc::<T>::clone(&value));
        inner.order.push(key);
        Ok(value)
    }

    /// Takes the value of type `T` out of the store.
    pub fn remove<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        let mut inner = self.write();
        let key = TypeId::of::<T>();
        let value = inner.slots.remove(&key);
        if value.is_some() {
            inner.order.retain(|entry| *entry != key);
        }
        drop(inner);
        value.and_then(downcast)
    }

    /// Drops the store's references in reverse registration order and refuses new values.
    /// Replacing a type puts the new value last in registration order. The VM calls this
    /// when it has stopped. Calling it again does nothing.
    ///
    /// # Panics
    ///
    /// Every value is dropped even if a destructor panics. The first such panic then
    /// continues, unless the thread is already panicking.
    pub fn close(&self) {
        let mut inner = self.write();
        inner.closed = true;
        let mut slots = core::mem::take(&mut inner.slots);
        let order = core::mem::take(&mut inner.order);
        drop(inner);
        let mut first_panic = None;
        for key in order.into_iter().rev() {
            let value = slots.remove(&key).expect("registered extension exists");
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
                if first_panic.is_none() {
                    first_panic = Some(payload);
                } else {
                    discard_panic(payload);
                }
            }
        }
        if let Some(payload) = first_panic {
            if std::thread::panicking() {
                discard_panic(payload);
            } else {
                resume_unwind(payload);
            }
        }
    }
}

fn discard_panic(payload: Box<dyn Any + Send>) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        // A panic payload can itself panic on drop.
        core::mem::forget(payload);
    }
}

impl Drop for VmExtensions {
    fn drop(&mut self) {
        self.close();
    }
}

impl core::fmt::Debug for VmExtensions {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let inner = self.read();
        f.debug_struct("VmExtensions")
            .field("closed", &inner.closed)
            .field("len", &inner.slots.len())
            .finish()
    }
}

impl CoreBifEnv<'_, '_, '_> {
    /// The VM's extension of type `T`, or `None` when there is none or it cannot be
    /// reached. See [`Self::try_extension`].
    #[must_use]
    pub fn extension<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.try_extension().ok().flatten()
    }

    /// The VM's extension of type `T`, or `Ok(None)` when there is none.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::UnsupportedInDevReload`] in a function that `dreamvm dev`
    /// reloaded, and [`ExtensionError::VmStopped`] once the VM has stopped.
    pub fn try_extension<T: Any + Send + Sync>(&self) -> Result<Option<Arc<T>>, ExtensionError> {
        self.meta.try_extension()
    }

    /// Runs `call`, which enters a reloaded library, without the VM's extensions.
    ///
    /// The library has its own copy of every Rust type. Editing a type keeps its
    /// [`TypeId`], so the library could otherwise read the host's value with another
    /// layout.
    #[doc(hidden)]
    pub fn enter_dev_leaf<R>(&mut self, call: impl FnOnce(&mut Self) -> R) -> R {
        let extensions = self.meta.extensions.take();
        let was_dev_leaf = core::mem::replace(&mut self.meta.is_dev_leaf, true);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(self)));
        self.meta.extensions = extensions;
        self.meta.is_dev_leaf = was_dev_leaf;
        out.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}

impl crate::CoreBifMeta<'_> {
    /// Reads an extension from the VM associated with this call.
    #[doc(hidden)]
    pub fn try_extension<T: Any + Send + Sync>(&self) -> Result<Option<Arc<T>>, ExtensionError> {
        if self.is_dev_leaf {
            return Err(ExtensionError::UnsupportedInDevReload);
        }
        self.extensions.map_or(Ok(None), VmExtensions::try_get)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, Weak};

    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_word::{AtomTable, RawWord};

    use super::*;
    use crate::RegionOwnerBifExt;

    /// Uses the store it came from in its destructor, which deadlocks under its lock.
    struct ReentrantDrop {
        store: Weak<VmExtensions>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for ReentrantDrop {
        fn drop(&mut self) {
            if let Some(store) = self.store.upgrade() {
                let _ = store.insert(0_u8);
                let _ = store.remove::<u8>();
            }
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn extension_values_are_dropped_outside_the_lock() {
        let store = Arc::new(VmExtensions::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let value = || ReentrantDrop {
            store: Arc::downgrade(&store),
            drops: Arc::clone(&drops),
        };
        store.insert(value()).unwrap();
        store.insert(value()).unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 1, "replaced");
        let racing = store.get_or_insert_with(|| {
            store.insert(17_u32).unwrap();
            18_u32
        });
        assert_eq!(racing.as_deref(), Ok(&17), "the first stored value wins");
        store.close();
        assert_eq!(drops.load(Ordering::Relaxed), 2, "closed");
        assert_eq!(store.insert(value()), Err(ExtensionError::VmStopped));
        assert_eq!(drops.load(Ordering::Relaxed), 3, "refused");
        let closed_during_init = VmExtensions::new();
        let refused = closed_during_init.get_or_insert_with(|| {
            closed_during_init.close();
            value()
        });
        assert_eq!(refused.err(), Some(ExtensionError::VmStopped));
        assert_eq!(drops.load(Ordering::Relaxed), 4, "closed during init");
    }

    #[test]
    fn closing_extensions_releases_values_in_lifo_order_even_when_one_panics() {
        struct Report<const ID: u8>(Arc<Mutex<Vec<u8>>>, u8);
        impl<const ID: u8> Drop for Report<ID> {
            fn drop(&mut self) {
                self.0.lock().unwrap().push(self.1);
                assert_ne!(ID, 2, "panicking extension destructor");
            }
        }
        let store = VmExtensions::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::new(5_u64);
        store.insert_arc(Arc::clone(&kept)).unwrap();
        store.insert(Report::<1>(Arc::clone(&seen), 10)).unwrap();
        store
            .get_or_insert_with(|| Report::<2>(Arc::clone(&seen), 2))
            .unwrap();
        store.insert(Report::<3>(Arc::clone(&seen), 3)).unwrap();
        drop(store.remove::<Report<3>>().unwrap());
        store.insert(Report::<1>(Arc::clone(&seen), 1)).unwrap();
        store.insert(Report::<4>(Arc::clone(&seen), 4)).unwrap();
        assert_eq!(*seen.lock().unwrap(), [3, 10]);
        assert!(catch_unwind(AssertUnwindSafe(|| store.close())).is_err());
        assert_eq!(*seen.lock().unwrap(), [3, 10, 4, 1, 2]);
        assert_eq!(Arc::strong_count(&kept), 1);
        store.close();
        assert_eq!(store.get::<u64>(), None);
        let refused = store.get_or_insert_with::<u64>(|| unreachable!("the store is closed"));
        assert_eq!(refused, Err(ExtensionError::VmStopped));
    }

    #[test]
    fn a_reloaded_function_cannot_reach_extensions() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let store = VmExtensions::new();
        store.insert(7_u64).unwrap();
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                assert_eq!(env.try_extension::<u64>(), Ok(None));
                env.meta.extensions = Some(&store);
                assert_eq!(env.extension::<u64>().as_deref(), Some(&7));
                env.enter_dev_leaf(|env| {
                    assert_eq!(
                        env.try_extension::<u64>(),
                        Err(ExtensionError::UnsupportedInDevReload)
                    );
                    assert_eq!(env.extension::<u64>(), None);
                    assert!(env.meta.extensions.is_none());
                });
                let panicked = catch_unwind(AssertUnwindSafe(|| {
                    env.enter_dev_leaf(|env| {
                        assert_eq!(
                            env.try_extension::<u64>(),
                            Err(ExtensionError::UnsupportedInDevReload)
                        );
                        panic!("leaf callback panics");
                    });
                }));
                assert!(panicked.is_err());
                assert_eq!(env.extension::<u64>().as_deref(), Some(&7));
            })
            .unwrap();
    }
}
