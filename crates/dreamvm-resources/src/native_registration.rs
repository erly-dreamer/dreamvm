//! Transactional declarations for linked native resource types.
//!
//! This is a representation-neutral coordination seam. A compatibility facade
//! may collect resource declarations at link time, stage them while its module
//! load callback runs, and publish the resulting immutable set only when the
//! owning code generation commits. It deliberately does not allocate resource
//! values or install a process-global `TypeId` map.

use std::any::TypeId;
use std::collections::HashMap;
use std::sync::Arc;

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
    custom_destructor: bool,
}

impl std::fmt::Debug for NativeResourceRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceRegistration")
            .field("type_name", &self.type_name())
            .field("registered_name", &self.name())
            .field("custom_destructor", &self.has_custom_destructor())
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
            custom_destructor: false,
        }
    }

    /// Override the name visible to the native compatibility facade.
    pub const fn with_name(self, name: &'static str) -> Self {
        Self {
            registered_name: Some(name),
            ..self
        }
    }

    /// Record whether the compatibility facade supplies an env-taking destructor.
    ///
    /// Plain Rust [`Drop`] does not set this flag. It is supported by the
    /// allocation layer without a callback environment. A facade sets this
    /// flag only for an explicit callback such as Rustler's
    /// `Resource::destructor(self, env)`; registration rejects that callback
    /// until DREAM has a scheduler-owned resource-finalizer environment.
    #[doc(hidden)]
    pub const fn with_custom_destructor(self, custom_destructor: bool) -> Self {
        Self {
            custom_destructor,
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

    /// Whether this type requested an env-taking destructor callback.
    pub const fn has_custom_destructor(self) -> bool {
        self.custom_destructor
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
    /// The facade requested a callback environment DREAM cannot yet supply.
    UnsupportedCustomDestructor {
        /// Resource registration name whose callback cannot be installed.
        name: &'static str,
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
            Self::UnsupportedCustomDestructor { name } => write!(
                formatter,
                "native resource type {name:?} requests an env-taking destructor, which is not supported"
            ),
        }
    }
}

impl std::error::Error for NativeResourceRegistrationError {}

/// VM-local identity shared by every committed resource set in one VM.
///
/// Identity is the allocation, not a numeric process-global id. Keeping this
/// token opaque lets a compatibility facade reject cross-VM resource terms
/// without installing a global `TypeId` registry.
#[derive(Debug)]
pub struct NativeResourceDomain {
    _private: (),
}

impl NativeResourceDomain {
    /// Mint one resource identity domain for a VM owner such as `CodeServer`.
    #[doc(hidden)]
    pub fn new() -> Self {
        Self { _private: () }
    }
}

/// Immutable native resource types owned by one loaded module generation.
///
/// Before publication the set is unbound staging metadata. The code server
/// binds it to its VM's [`NativeResourceDomain`] and stores the one canonical
/// `Arc`. Resource allocations retain that `Arc` through
/// [`NativeResourceTypeLease`], so purge can remove the callable generation
/// without invalidating already-existing resource handles.
#[derive(Debug, Default)]
pub struct NativeResourceSet {
    by_name: HashMap<&'static str, NativeResourceRegistration>,
    active_by_type: HashMap<TypeId, &'static str>,
    domain: Option<Arc<NativeResourceDomain>>,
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

    /// Registration name selected by the last successful registration of `type_id`.
    ///
    /// Rustler's registration map is keyed by `TypeId`; registering one Rust
    /// type under another name replaces the type's allocation target. DREAM
    /// records that order inside this generation instead of a process-global
    /// map.
    pub fn active_name_for_type_id(&self, type_id: TypeId) -> Option<&'static str> {
        self.active_by_type.get(&type_id).copied()
    }

    /// Whether this set has been committed into a VM resource domain.
    pub fn is_bound(&self) -> bool {
        self.domain.is_some()
    }

    /// Whether two committed generations belong to the same VM.
    ///
    /// Different generations in one VM compare true; independently created
    /// VMs compare false even if they link the same Rust type and module name.
    pub fn same_domain(&self, other: &Self) -> bool {
        match (&self.domain, &other.domain) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }

    /// Bind staged metadata to the exact VM that committed it.
    ///
    /// Called once by the code server at successful load finalization. An
    /// already-bound set indicates an ownership bug and fails loudly.
    #[doc(hidden)]
    pub fn bind_to_domain(mut self, domain: Arc<NativeResourceDomain>) -> Self {
        assert!(
            self.domain.is_none(),
            "native resource set cannot be committed into more than one VM domain"
        );
        // RESOURCE-ARC FOLLOW-UP: once allocations can retain these sets, the
        // domain must also keep weak `(module, registered_name)` ownership.
        // OTP leaves a purged resource type discoverable while any instance
        // retains it, so a later CREATE-only load of the same key fails until
        // that lease dies (or TAKEOVER succeeds). Do not model that as a strong
        // registry: the domain must not itself keep stale resource types alive.
        self.domain = Some(domain);
        self
    }

    /// Retain the active registration for `type_id` and this exact generation.
    ///
    /// Uncommitted staging sets cannot mint leases. The returned value is the
    /// future allocation/codec identity: exact type decoding compares leases,
    /// while encoding compares their VM domains.
    pub fn lease_for_type_id(self: &Arc<Self>, type_id: TypeId) -> Option<NativeResourceTypeLease> {
        self.domain.as_ref()?;
        let name = self.active_name_for_type_id(type_id)?;
        let registration = self.by_name.get(name).copied()?;
        debug_assert_eq!(registration.type_id(), type_id);
        Some(NativeResourceTypeLease {
            owner: Arc::clone(self),
            registration,
        })
    }

    /// Typed form of [`Self::lease_for_type_id`].
    pub fn lease_for<T: Send + Sync + 'static>(
        self: &Arc<Self>,
    ) -> Option<NativeResourceTypeLease> {
        self.lease_for_type_id(TypeId::of::<T>())
    }
}

/// Owned identity of one active resource type in one committed generation.
///
/// Cloning a lease retains only bounded registration metadata. It deliberately
/// does not retain executable module code; DREAM links native implementations
/// statically, while the exact generation set remains sufficient to reject a
/// term decoded through another generation.
#[derive(Clone)]
pub struct NativeResourceTypeLease {
    owner: Arc<NativeResourceSet>,
    registration: NativeResourceRegistration,
}

impl NativeResourceTypeLease {
    /// Registered resource name selected for this Rust type.
    pub fn name(&self) -> &'static str {
        self.registration.name()
    }

    /// Rust identity represented by this lease.
    pub fn type_id(&self) -> TypeId {
        self.registration.type_id()
    }

    /// Whether `other` is the exact resource type in the exact generation.
    pub fn same_type(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner)
            && self.registration.name() == other.registration.name()
            && self.registration.type_id() == other.registration.type_id()
    }

    /// Whether `other` belongs to the same VM, independent of generation.
    pub fn same_domain(&self, other: &Self) -> bool {
        self.owner.same_domain(&other.owner)
    }

    /// Whether this type lease belongs to the committed `set`'s VM.
    pub fn belongs_to_domain(&self, set: &NativeResourceSet) -> bool {
        self.owner.same_domain(set)
    }
}

impl std::fmt::Debug for NativeResourceTypeLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceTypeLease")
            .field("name", &self.name())
            .field("type_id", &self.type_id())
            .finish_non_exhaustive()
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
        if registration.has_custom_destructor() {
            return Err(NativeResourceRegistrationError::UnsupportedCustomDestructor { name });
        }
        if let Some(existing) = self.staged.by_name.get(name).copied() {
            return if existing.type_id() == registration.type_id() {
                // Repeating an earlier name after registering the same Rust
                // type under another name selects this registration again.
                self.staged
                    .active_by_type
                    .insert(registration.type_id(), name);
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
        self.staged
            .active_by_type
            .insert(registration.type_id(), name);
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
    fn registration_order_selects_the_active_name_for_each_type() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("first-name"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("second-name"))
            .unwrap();

        let staged = transaction.finish();
        assert_eq!(
            staged.active_name_for_type_id(TypeId::of::<First>()),
            Some("second-name")
        );

        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("first-name"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("second-name"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("first-name"))
            .unwrap();
        assert_eq!(
            transaction
                .finish()
                .active_name_for_type_id(TypeId::of::<First>()),
            Some("first-name"),
            "an idempotent repeat still becomes the TypeId's last registration"
        );
    }

    #[test]
    fn custom_destructor_is_a_typed_registration_veto() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        assert_eq!(
            transaction.register(
                NativeResourceRegistration::new::<First>()
                    .with_name("callback-resource")
                    .with_custom_destructor(true)
            ),
            Err(
                NativeResourceRegistrationError::UnsupportedCustomDestructor {
                    name: "callback-resource"
                }
            )
        );
        assert!(transaction.finish().is_empty());
    }

    #[test]
    fn committed_leases_distinguish_generation_and_vm_identity() {
        fn committed_set(
            domain: &Arc<NativeResourceDomain>,
            name: &'static str,
        ) -> Arc<NativeResourceSet> {
            let mut transaction = NativeResourceTransaction::new("module", "crate");
            transaction
                .register(NativeResourceRegistration::new::<First>().with_name(name))
                .unwrap();
            Arc::new(transaction.finish().bind_to_domain(Arc::clone(domain)))
        }

        let first_vm = Arc::new(NativeResourceDomain::new());
        let second_vm = Arc::new(NativeResourceDomain::new());
        let first_generation = committed_set(&first_vm, "shared");
        let second_generation = committed_set(&first_vm, "shared");
        let foreign_generation = committed_set(&second_vm, "shared");

        let first = first_generation.lease_for::<First>().unwrap();
        let first_again = first_generation.lease_for::<First>().unwrap();
        let second = second_generation.lease_for::<First>().unwrap();
        let foreign = foreign_generation.lease_for::<First>().unwrap();

        assert!(first.same_type(&first_again));
        assert!(!first.same_type(&second));
        assert!(first.same_domain(&second));
        assert!(!first.same_domain(&foreign));
        assert!(first.belongs_to_domain(&second_generation));
        assert!(!first.belongs_to_domain(&foreign_generation));
    }

    #[test]
    fn uncommitted_staging_metadata_cannot_mint_a_type_lease() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>())
            .unwrap();
        let staged = Arc::new(transaction.finish());

        assert!(!staged.is_bound());
        assert!(staged.lease_for::<First>().is_none());
    }

    #[test]
    fn a_type_lease_retains_generation_metadata_after_registry_purge() {
        let domain = Arc::new(NativeResourceDomain::new());
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("retained"))
            .unwrap();
        let generation = Arc::new(transaction.finish().bind_to_domain(domain));
        let weak_generation = Arc::downgrade(&generation);
        let lease = generation.lease_for::<First>().unwrap();

        drop(generation);
        assert!(weak_generation.upgrade().is_some());
        assert_eq!(lease.name(), "retained");
        drop(lease);
        assert!(weak_generation.upgrade().is_none());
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
