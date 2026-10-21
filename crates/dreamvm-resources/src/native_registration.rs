//! Transactional declarations for linked native resource types.
//!
//! This is a representation-neutral coordination seam. A compatibility facade
//! may collect resource declarations at link time, stage them while its module
//! load callback runs, and publish the resulting immutable set only when the
//! owning code generation commits. It deliberately does not allocate resource
//! values or install a process-global `TypeId` map.
//!
//! # Rustler compatibility only
//!
//! Every public item in this module is cross-crate plumbing for Rustler's
//! resource registration and module-load protocol. It is public because proc
//! macro output, the code server, and the interpreter live in separate crates;
//! `#[doc(hidden)]` is not a security boundary. DREAM-native code should use
//! [`crate::Resource<T>`] and [`crate::ResourceRef`] instead; native type
//! registration and introspection use [`crate::NifResource`] and
//! [`crate::ResourceTypeInfo`].

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use crate::resource_registry::LocalPidKey;

pub use crate::native_domain::{NativeResourceDomain, NativeResourceSchedulerLease};

/// Hard correctness bound for resource types owned by one module generation.
///
/// Real NIF libraries conventionally register a handful of types. 1,024 keeps
/// accidental callback loops and generated inventories from creating an
/// unbounded transaction while leaving several orders of magnitude of headroom.
/// Rustler compatibility plumbing; native resources use [`crate::Resource<T>`].
pub const MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION: usize = 1_024;

/// Maximum Rustler resource auxiliary reservations admitted by one VM at once.
///
/// Each non-trivial allocation and active process monitor reserves one permit
/// before it becomes observable. The reservation guarantees final release or
/// target exit can enqueue without allocation or late failure; the scheduler
/// releases it after running or safely discarding the callback work.
pub const MAX_PENDING_NATIVE_RESOURCE_FINALIZERS: usize = 1_048_576;

/// Type-erased Rustler destructor installed by the compatibility facade.
///
/// The function owns the payload exactly once and receives the retained exact
/// generation lease so callback-time allocation can be gated against purge.
#[doc(hidden)]
pub type NativeResourceDestructor = fn(
    Box<dyn Any + Send>,
    &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    NativeResourceTypeLease,
);

/// Type-erased Rustler process-down callback installed by the compatibility facade.
///
/// The allocation remains strongly held by the scheduler job while this
/// function borrows its value. The retained exact generation lease preserves
/// callback-time allocation and purge behavior.
#[doc(hidden)]
pub type NativeResourceDown = fn(
    &dyn Any,
    &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    NativeResourceTypeLease,
    dreamvm_term::Pid,
    dreamvm_bif_traits::LocalPidDomain,
    NativeResourceMonitor,
);

/// Opaque identity of one active Rustler resource monitor.
///
/// Tokens are unique across the process. The resource domain still validates
/// the exact allocation and canonical VM identity before accepting one, so a
/// copied token cannot move a monitor between resources or VMs.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NativeResourceMonitor {
    pub(crate) serial: u64,
}

pub(crate) fn local_native_resource_pid(
    pid: &dreamvm_term::Pid,
    domain: &dreamvm_bif_traits::LocalPidDomain,
) -> Option<LocalPidKey> {
    domain
        .contains(pid)
        .then(|| LocalPidKey::new(pid.id(), pid.serial()))
}

/// VM-wide process-liveness view used by Rustler resource monitors.
///
/// The process crate implements this for its shared live-pid set. Binding also
/// installs the resource domain as an exit listener so registration and target
/// death share one race protocol without routing synchronous scheduler
/// commands.
#[doc(hidden)]
pub trait NativeResourceProcessLiveness: Send + Sync {
    /// Whether `pid` still names a live process in this VM.
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool;

    /// Install the one resource domain that receives successful removals.
    fn bind_native_resource_domain(&self, domain: Weak<NativeResourceDomain>);
}

/// Live scheduling capability available while a native load callback runs.
///
/// Kept deliberately narrower than a general process environment: the linked
/// callback may charge the caller through its compatibility facade, while the
/// interpreter retains ownership of scheduling policy and process state.
/// Rustler compatibility plumbing; DREAM-native callbacks receive their
/// ordinary explicit environment or process context.
pub trait NativeLoadTimeslice {
    /// Apply the facade's percentage contract and report whether the caller's
    /// live budget is exhausted.
    fn consume_timeslice(&mut self, percent: i32) -> bool;
}

/// Source-free Rustler callback invoked once by its admitted runtime purpose.
#[doc(hidden)]
pub type NativeNifCallCallback = fn(
    &mut dyn dreamvm_bif_traits::NifCallProcessEnv,
    &mut dyn NativeLoadTimeslice,
    &[Arc<dreamvm_bif_traits::NifCallTermDocument>],
) -> dreamvm_bif_traits::NifCallOutcome;

/// Type-erased metadata for one Rustler-compatible linked resource type.
///
/// Generated Rustler registration code uses this compatibility seam.
/// DREAM-native code should use [`crate::Resource<T>`] and its ordinary Rust
/// type identity instead.
#[derive(Clone, Copy)]
pub struct NativeResourceRegistration {
    get_type_id: fn() -> TypeId,
    get_type_name: fn() -> &'static str,
    registered_name: Option<&'static str>,
    destructor: Option<NativeResourceDestructor>,
    needs_drop: bool,
    down_callback: Option<NativeResourceDown>,
}

impl std::fmt::Debug for NativeResourceRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceRegistration")
            .field("type_name", &self.type_name())
            .field("registered_name", &self.name())
            .field("custom_destructor", &self.has_custom_destructor())
            .field("needs_drop", &self.needs_drop())
            .field("down_callback", &self.has_down_callback())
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
            destructor: None,
            needs_drop: std::mem::needs_drop::<T>(),
            down_callback: None,
        }
    }

    /// Override the name visible to the native compatibility facade.
    pub const fn with_name(self, name: &'static str) -> Self {
        Self {
            registered_name: Some(name),
            ..self
        }
    }

    /// Install the compatibility facade's env-taking destructor.
    ///
    /// Plain Rust [`Drop`] does not set this flag. It is supported by the
    /// allocation layer without a callback environment. A facade supplies a
    /// function only for an explicit callback such as Rustler's
    /// `Resource::destructor(self, env)`; the VM runs it through the
    /// scheduler-owned resource-finalizer environment.
    #[doc(hidden)]
    pub const fn with_destructor(self, destructor: Option<NativeResourceDestructor>) -> Self {
        Self { destructor, ..self }
    }

    /// Install the compatibility facade's process-down callback.
    ///
    /// A facade should select this from its resource trait's explicit
    /// callback-presence constant rather than infer it from ordinary Rust
    /// methods.
    #[doc(hidden)]
    pub const fn with_down_callback(self, down_callback: Option<NativeResourceDown>) -> Self {
        Self {
            down_callback,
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
        self.destructor.is_some()
    }

    /// Whether ordinary Rust destruction makes this type non-trivial.
    pub const fn needs_drop(self) -> bool {
        self.needs_drop
    }

    /// Type-erased callback installed for this registration, when any.
    #[doc(hidden)]
    pub const fn destructor(self) -> Option<NativeResourceDestructor> {
        self.destructor
    }

    /// Whether this type requested a process-down callback.
    pub const fn has_down_callback(self) -> bool {
        self.down_callback.is_some()
    }

    /// Type-erased callback installed for this registration, when any.
    #[doc(hidden)]
    pub const fn down_callback(self) -> Option<NativeResourceDown> {
        self.down_callback
    }
}

/// One auto-registration declaration owned by a linked native module.
///
/// The module and native implementation keys prevent another linked crate's
/// declaration from leaking into this module's load transaction.
/// This is generated Rustler compatibility plumbing; DREAM-native code should
/// use [`crate::Resource<T>`] rather than submit this inventory row manually.
#[doc(hidden)]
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

/// A Rustler resource-registration failure that aborts the current load
/// transaction.
///
/// Compatibility-only result; DREAM-native resources use
/// [`crate::ResourceError`] and [`crate::Resource<T>`].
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

/// A committed Rustler-compatible resource set could not enter its VM's
/// searchable type table.
///
/// Compatibility-only result; DREAM-native resources use
/// [`crate::ResourceError`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeResourceOpenError {
    /// CREATE found a still-searchable type with the same module-local name.
    AlreadyExists {
        /// BEAM module that owns the conflicting name.
        module: &'static str,
        /// Registered resource type name.
        name: &'static str,
    },
}

impl std::fmt::Display for NativeResourceOpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyExists { module, name } => write!(
                formatter,
                "native resource type {module}:{name} already exists in this VM"
            ),
        }
    }
}

impl std::error::Error for NativeResourceOpenError {}

/// Immutable native resource types owned by one loaded module generation.
///
/// Before publication the set is unbound staging metadata. The code server
/// binds it to its VM's [`NativeResourceDomain`] and stores the one canonical
/// `Arc`. Resource allocations retain that `Arc` through
/// [`NativeResourceTypeLease`], so purge can remove the callable generation
/// without invalidating already-existing resource handles.
///
/// Rustler compatibility plumbing. DREAM-native code should use
/// [`crate::Resource<T>`] and [`crate::ResourceRef`] instead.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct NativeResourceSet {
    by_name: HashMap<&'static str, NativeResourceRegistration>,
    active_by_type: HashMap<TypeId, &'static str>,
    domain: Option<Arc<NativeResourceDomain>>,
    module: Option<&'static str>,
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
    #[doc(hidden)]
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

    pub(crate) fn domain(&self) -> &Arc<NativeResourceDomain> {
        self.domain
            .as_ref()
            .expect("a loaded resource set is bound to one VM domain")
    }

    /// Bind staged metadata to the exact VM that committed it.
    ///
    /// Called once by the code server at successful load finalization. An
    /// already-bound set indicates an ownership bug and fails loudly.
    #[doc(hidden)]
    pub fn bind_to_domain(
        mut self,
        domain: Arc<NativeResourceDomain>,
        module: &'static str,
    ) -> Self {
        assert!(
            self.domain.is_none() && self.module.is_none(),
            "native resource set cannot be committed into more than one VM domain"
        );
        self.domain = Some(domain);
        self.module = Some(module);
        self
    }

    /// Enter every type in this VM-bound set into its VM's searchable table.
    ///
    /// CREATE preflights the complete set under one lock, so a conflict cannot
    /// publish a prefix. Reopening the exact set is idempotent. The table stores
    /// only weak owners: code-server generation bindings, leases, and
    /// allocations decide lifetime.
    #[doc(hidden)]
    pub fn open_resource_types(self: &Arc<Self>) -> Result<(), NativeResourceOpenError> {
        let module = self.bound_module();
        let domain = self
            .domain
            .as_ref()
            .expect("only a VM-bound native resource set can open types");
        let mut searchable = domain
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        searchable.retain(|_, owner| owner.strong_count() != 0);

        let names = self.check_create_conflicts(module, &searchable)?;
        let owner = Arc::downgrade(self);
        for name in names {
            searchable.insert((module, name), Weak::clone(&owner));
        }
        Ok(())
    }

    /// Validate CREATE without making a pending generation searchable.
    #[doc(hidden)]
    pub fn preflight_resource_types(self: &Arc<Self>) -> Result<(), NativeResourceOpenError> {
        let module = self.bound_module();
        let domain = self
            .domain
            .as_ref()
            .expect("only a VM-bound native resource set can open types");
        let mut searchable = domain
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        searchable.retain(|_, owner| owner.strong_count() != 0);
        self.check_create_conflicts(module, &searchable)?;
        Ok(())
    }

    fn bound_module(&self) -> &'static str {
        self.module
            .expect("only a VM-bound native resource set can open types")
    }

    fn check_create_conflicts(
        self: &Arc<Self>,
        module: &'static str,
        searchable: &HashMap<(&'static str, &'static str), Weak<NativeResourceSet>>,
    ) -> Result<Vec<&'static str>, NativeResourceOpenError> {
        let mut names: Vec<_> = self.by_name.keys().copied().collect();
        names.sort_unstable();
        for name in &names {
            if let Some(existing) = searchable.get(&(module, *name))
                && !std::ptr::eq(existing.as_ptr(), Arc::as_ptr(self))
            {
                return Err(NativeResourceOpenError::AlreadyExists { module, name });
            }
        }
        Ok(names)
    }

    /// Remove this generation's types from the VM's searchable table.
    ///
    /// This models OTP purge, not final allocation release. Existing leases and
    /// allocations keep this exact detached set alive, but a later CREATE may
    /// install a distinct same-key type immediately after unlink.
    #[doc(hidden)]
    pub fn unlink_resource_types(self: &Arc<Self>) {
        let (Some(domain), Some(module)) = (&self.domain, self.module) else {
            return;
        };
        let owner = Arc::as_ptr(self);
        let mut searchable = domain
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        searchable.retain(|(entry_module, name), existing| {
            !(*entry_module == module
                && self.by_name.contains_key(name)
                && std::ptr::eq(existing.as_ptr(), owner))
                && existing.strong_count() != 0
        });
    }

    /// Whether this exact generation remains searchable for `name`.
    #[doc(hidden)]
    pub fn is_resource_type_searchable(self: &Arc<Self>, name: &str) -> bool {
        let (Some(domain), Some(module)) = (&self.domain, self.module) else {
            return false;
        };
        let searchable = domain
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        searchable
            .get(&(module, name))
            .is_some_and(|owner| std::ptr::eq(owner.as_ptr(), Arc::as_ptr(self)))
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
///
/// Rustler compatibility identity. DREAM-native resources use
/// [`crate::Resource<T>`] and [`crate::ResourceRef`].
#[doc(hidden)]
#[derive(Clone)]
pub struct NativeResourceTypeLease {
    pub(crate) owner: Arc<NativeResourceSet>,
    pub(crate) registration: NativeResourceRegistration,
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

    /// VM domain that owns this exact generation.
    pub(crate) fn domain(&self) -> &Arc<NativeResourceDomain> {
        self.owner
            .domain
            .as_ref()
            .expect("a resource lease always retains a committed VM domain")
    }

    /// Exact generation retained by this lease.
    #[doc(hidden)]
    pub fn resource_set(&self) -> &Arc<NativeResourceSet> {
        &self.owner
    }

    /// BEAM module owning the retained exact generation.
    #[doc(hidden)]
    pub fn module(&self) -> &'static str {
        self.owner
            .module
            .expect("a resource lease always retains a committed module")
    }

    pub(crate) fn requires_finalization(&self) -> bool {
        self.registration.has_custom_destructor() || self.registration.needs_drop()
    }

    pub(crate) fn has_custom_destructor(&self) -> bool {
        self.registration.has_custom_destructor()
    }

    pub(crate) fn down_callback(&self) -> Option<NativeResourceDown> {
        self.registration.down_callback()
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

/// Staging area for one Rustler module-generation load attempt.
///
/// Public only for the cross-crate load adapter. DREAM-native code should use
/// [`crate::Resource<T>`] rather than run this compatibility transaction.
#[doc(hidden)]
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
    ///
    /// # Errors
    ///
    /// Propagates the first failure from [`Self::register`], leaving the
    /// declarations staged before it in place. A transaction that fails is
    /// abandoned rather than committed, so the partial staging is never
    /// observable through a bound resource set.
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
    ///
    /// # Errors
    ///
    /// - `DuplicateName`: another Rust type in this generation already claimed
    ///   the name. Repeating a name for the same Rust type is not an error; it
    ///   reselects that registration, matching Rustler's `TypeId`-keyed map.
    /// - `TooManyTypes`: the generation reached its hard bound on distinct
    ///   registration names.
    pub fn register(
        &mut self,
        registration: NativeResourceRegistration,
    ) -> Result<(), NativeResourceRegistrationError> {
        let name = registration.name();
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

    fn bound_set<T: Send + Sync + 'static>(
        domain: &Arc<NativeResourceDomain>,
        module: &'static str,
        name: &'static str,
    ) -> Arc<NativeResourceSet> {
        let mut transaction = NativeResourceTransaction::new(module, "crate");
        transaction
            .register(NativeResourceRegistration::new::<T>().with_name(name))
            .unwrap();
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(domain), module),
        )
    }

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
    fn destructor_and_down_callback_registration_are_admitted() {
        fn destructor(
            value: Box<dyn Any + Send>,
            _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
            _lease: NativeResourceTypeLease,
        ) {
            drop(value);
        }
        fn down(
            _value: &dyn Any,
            _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
            _lease: NativeResourceTypeLease,
            _pid: dreamvm_term::Pid,
            _pid_domain: dreamvm_bif_traits::LocalPidDomain,
            _monitor: NativeResourceMonitor,
        ) {
        }

        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(
                NativeResourceRegistration::new::<First>()
                    .with_name("callback-resource")
                    .with_destructor(Some(destructor)),
            )
            .expect("scheduler-owned custom destructors are supported");
        assert_eq!(
            transaction.finish().type_id_for_name("callback-resource"),
            Some(TypeId::of::<First>())
        );

        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(
                NativeResourceRegistration::new::<First>()
                    .with_name("down-resource")
                    .with_down_callback(Some(down)),
            )
            .expect("scheduler-owned process-down callbacks are supported");
        assert_eq!(
            transaction.finish().type_id_for_name("down-resource"),
            Some(TypeId::of::<First>())
        );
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
            Arc::new(
                transaction
                    .finish()
                    .bind_to_domain(Arc::clone(domain), "module"),
            )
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
        let generation = Arc::new(transaction.finish().bind_to_domain(domain, "module"));
        let weak_generation = Arc::downgrade(&generation);
        let lease = generation.lease_for::<First>().unwrap();

        drop(generation);
        assert!(weak_generation.upgrade().is_some());
        assert_eq!(lease.name(), "retained");
        drop(lease);
        assert!(weak_generation.upgrade().is_none());
    }

    #[test]
    fn create_is_scoped_by_vm_module_and_registered_name() {
        let first_vm = Arc::new(NativeResourceDomain::new());
        let second_vm = Arc::new(NativeResourceDomain::new());
        let first = bound_set::<First>(&first_vm, "module", "shared");
        first.open_resource_types().unwrap();
        first
            .open_resource_types()
            .expect("reopening the exact owner is idempotent");

        let conflicting = bound_set::<Second>(&first_vm, "module", "shared");
        assert_eq!(
            conflicting.open_resource_types(),
            Err(NativeResourceOpenError::AlreadyExists {
                module: "module",
                name: "shared"
            })
        );
        assert!(!conflicting.is_resource_type_searchable("shared"));

        let other_module = bound_set::<Second>(&first_vm, "other-module", "shared");
        other_module.open_resource_types().unwrap();
        let other_vm = bound_set::<Second>(&second_vm, "module", "shared");
        other_vm.open_resource_types().unwrap();
    }

    #[test]
    fn create_conflict_cannot_publish_a_prefix_of_the_candidate_set() {
        let domain = Arc::new(NativeResourceDomain::new());
        let existing = bound_set::<Second>(&domain, "module", "z-conflict");
        existing.open_resource_types().unwrap();

        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("a-free"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<Second>().with_name("z-conflict"))
            .unwrap();
        let candidate = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "module"),
        );

        assert_eq!(
            candidate.open_resource_types(),
            Err(NativeResourceOpenError::AlreadyExists {
                module: "module",
                name: "z-conflict"
            })
        );
        assert!(!candidate.is_resource_type_searchable("a-free"));
    }

    #[test]
    fn purge_unlinks_searchability_while_old_lease_retains_exact_identity() {
        let domain = Arc::new(NativeResourceDomain::new());
        let old = bound_set::<First>(&domain, "module", "shared");
        old.open_resource_types().unwrap();
        let old_lease = old.lease_for::<First>().unwrap();

        let replacement = bound_set::<First>(&domain, "module", "shared");
        assert!(matches!(
            replacement.open_resource_types(),
            Err(NativeResourceOpenError::AlreadyExists { .. })
        ));

        old.unlink_resource_types();
        assert!(!old.is_resource_type_searchable("shared"));
        replacement.open_resource_types().unwrap();
        let replacement_lease = replacement.lease_for::<First>().unwrap();
        assert!(!old_lease.same_type(&replacement_lease));
        assert!(old_lease.same_domain(&replacement_lease));
        assert_eq!(old_lease.name(), "shared");
    }

    #[test]
    fn searchable_table_does_not_retain_an_abandoned_owner() {
        let domain = Arc::new(NativeResourceDomain::new());
        let abandoned = bound_set::<First>(&domain, "module", "shared");
        let weak = Arc::downgrade(&abandoned);
        abandoned.open_resource_types().unwrap();
        drop(abandoned);
        assert!(weak.upgrade().is_none());

        let replacement = bound_set::<Second>(&domain, "module", "shared");
        replacement
            .open_resource_types()
            .expect("a dead weak owner cannot block CREATE");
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
