//! Transactional declarations for linked native resource types.
//!
//! This is a representation-neutral coordination seam. A compatibility facade
//! may collect resource declarations at link time, stage them while its module
//! load callback runs, and publish the resulting immutable set only when the
//! owning code generation commits. It deliberately does not allocate resource
//! values or install a process-global `TypeId` map.

use std::any::TypeId;
use std::collections::HashMap;

/// Hard correctness bound for resource types owned by one module generation.
///
/// Real NIF libraries conventionally register a handful of types. 1,024 keeps
/// accidental callback loops and generated inventories from creating an
/// unbounded transaction while leaving several orders of magnitude of headroom.
pub const MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION: usize = 1_024;

/// Live scheduling capability available while a native load callback runs.
///
/// Kept deliberately narrower than a general process environment: the linked
/// callback may charge the caller through its compatibility facade, while the
/// interpreter retains ownership of scheduling policy and process state.
pub trait NativeLoadTimeslice {
    /// Apply the facade's percentage contract and report whether the caller's
    /// live budget is exhausted.
    fn consume_timeslice(&mut self, percent: i32) -> bool;
}

/// Type-erased metadata for one linked native resource type.
#[derive(Clone, Copy)]
pub struct NativeResourceRegistration {
    get_type_id: fn() -> TypeId,
    get_type_name: fn() -> &'static str,
    registered_name: Option<&'static str>,
}

impl std::fmt::Debug for NativeResourceRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceRegistration")
            .field("type_name", &self.type_name())
            .field("registered_name", &self.name())
            .finish()
    }
}

impl NativeResourceRegistration {
    /// Describe `T` using its Rust type name as the native registration name.
    pub const fn new<T: Send + Sync + 'static>() -> Self {
        Self {
            get_type_id: TypeId::of::<T>,
            get_type_name: std::any::type_name::<T>,
            registered_name: None,
        }
    }

    /// Override the name visible to the native compatibility facade.
    pub const fn with_name(self, name: &'static str) -> Self {
        Self {
            registered_name: Some(name),
            ..self
        }
    }

    /// Rust identity of the declared type.
    pub fn type_id(self) -> TypeId {
        (self.get_type_id)()
    }

    /// Fully-qualified Rust type name, independent of a registration override.
    pub fn type_name(self) -> &'static str {
        (self.get_type_name)()
    }

    /// Name used by the native registration protocol.
    pub fn name(self) -> &'static str {
        self.registered_name.unwrap_or_else(self.get_type_name)
    }
}

/// One auto-registration declaration owned by a linked native module.
///
/// The module and native implementation keys prevent another linked crate's
/// declaration from leaking into this module's load transaction.
#[derive(Debug, Clone, Copy)]
pub struct NativeResourceDeclaration {
    /// BEAM module that owns the resource type.
    pub module: &'static str,
    /// Linked Rust crate that submitted the declaration.
    pub native_impl: &'static str,
    /// Type metadata staged during module initialization.
    pub registration: NativeResourceRegistration,
}

inventory::collect!(NativeResourceDeclaration);

/// A registration failure that aborts the current native load transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeResourceRegistrationError {
    /// Two registrations in one module generation selected the same name.
    DuplicateName {
        /// Conflicting registration name.
        name: &'static str,
    },
    /// The generation reached its hard resource-type correctness bound.
    TooManyTypes {
        /// Maximum distinct registration names accepted in one generation.
        limit: usize,
    },
}

impl std::fmt::Display for NativeResourceRegistrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateName { name } => write!(
                formatter,
                "native resource type name {name:?} is registered more than once"
            ),
            Self::TooManyTypes { limit } => write!(
                formatter,
                "native module generation cannot register more than {limit} resource types"
            ),
        }
    }
}

impl std::error::Error for NativeResourceRegistrationError {}

/// Immutable native resource types owned by one loaded module generation.
///
/// The set contains registration metadata only. A future allocation layer can
/// retain this generation-owned value instead of consulting global type state.
#[derive(Debug, Clone, Default)]
pub struct NativeResourceSet {
    by_name: HashMap<&'static str, NativeResourceRegistration>,
}

impl NativeResourceSet {
    /// Number of resource types registered by this generation.
    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    /// Whether this generation registered no resource types.
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    /// Whether this generation owns `name`.
    pub fn contains_name(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// Rust identity registered under `name`, when present.
    pub fn type_id_for_name(&self, name: &str) -> Option<TypeId> {
        self.by_name.get(name).copied().map(|entry| entry.type_id())
    }
}

/// Private staging area for one module-generation load attempt.
#[derive(Debug)]
pub struct NativeResourceTransaction {
    module: &'static str,
    native_impl: &'static str,
    staged: NativeResourceSet,
}

impl NativeResourceTransaction {
    /// Begin an empty transaction for one exact linked module owner.
    pub fn new(module: &'static str, native_impl: &'static str) -> Self {
        Self {
            module,
            native_impl,
            staged: NativeResourceSet::default(),
        }
    }

    /// Stage all auto declarations owned by this module and linked crate.
    pub fn register_collected(&mut self) -> Result<(), NativeResourceRegistrationError> {
        let module = self.module;
        let native_impl = self.native_impl;
        for declaration in inventory::iter::<NativeResourceDeclaration>()
            .filter(|entry| entry.module == module && entry.native_impl == native_impl)
        {
            self.register(declaration.registration)?;
        }
        Ok(())
    }

    /// Stage one manual registration in this attempt.
    pub fn register(
        &mut self,
        registration: NativeResourceRegistration,
    ) -> Result<(), NativeResourceRegistrationError> {
        let name = registration.name();
        if let Some(existing) = self.staged.by_name.get(name).copied() {
            return if existing.type_id() == registration.type_id() {
                Ok(())
            } else {
                Err(NativeResourceRegistrationError::DuplicateName { name })
            };
        }
        if self.staged.len() == MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION {
            return Err(NativeResourceRegistrationError::TooManyTypes {
                limit: MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION,
            });
        }
        self.staged.by_name.insert(name, registration);
        Ok(())
    }

    /// Finish local staging. Publishing remains the code server's responsibility.
    pub fn finish(self) -> NativeResourceSet {
        self.staged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct First;
    struct Second;

    inventory::submit! {
        NativeResourceDeclaration {
            module: "native_registration_test",
            native_impl: "dreamvm-resources",
            registration: NativeResourceRegistration::new::<First>(),
        }
    }

    #[test]
    fn collected_declarations_are_filtered_by_both_owner_keys() {
        let mut owned =
            NativeResourceTransaction::new("native_registration_test", "dreamvm-resources");
        owned.register_collected().unwrap();
        let owned = owned.finish();
        assert_eq!(owned.len(), 1);
        assert_eq!(
            owned.type_id_for_name(std::any::type_name::<First>()),
            Some(TypeId::of::<First>())
        );

        let mut foreign =
            NativeResourceTransaction::new("native_registration_test", "different-native-crate");
        foreign.register_collected().unwrap();
        assert!(foreign.finish().is_empty());
    }

    #[test]
    fn duplicate_names_abort_only_the_local_transaction() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("shared"))
            .unwrap();
        assert_eq!(
            transaction.register(NativeResourceRegistration::new::<Second>().with_name("shared")),
            Err(NativeResourceRegistrationError::DuplicateName { name: "shared" })
        );

        let mut independent = NativeResourceTransaction::new("module", "crate");
        independent
            .register(NativeResourceRegistration::new::<Second>().with_name("shared"))
            .unwrap();
        assert_eq!(
            independent.finish().type_id_for_name("shared"),
            Some(TypeId::of::<Second>())
        );
    }

    #[test]
    fn exact_repeated_registration_is_idempotent() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        let registration = NativeResourceRegistration::new::<First>().with_name("shared");
        transaction.register(registration).unwrap();
        transaction.register(registration).unwrap();
        assert_eq!(transaction.finish().len(), 1);
    }

    #[test]
    fn registration_count_has_a_hard_generation_bound() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        for index in 0..MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION {
            let name: &'static str = Box::leak(format!("resource-{index}").into_boxed_str());
            transaction
                .register(NativeResourceRegistration::new::<First>().with_name(name))
                .unwrap();
        }
        assert_eq!(
            transaction.register(
                NativeResourceRegistration::new::<First>().with_name("one-resource-too-many")
            ),
            Err(NativeResourceRegistrationError::TooManyTypes {
                limit: MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION,
            })
        );
    }
}
