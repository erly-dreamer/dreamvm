//! Link-time declarations for Rustler-compatible native resource types.
//!
//! DREAM-native code uses [`crate::Resource<T>`] and [`crate::NifResource`].
//! Rustler proc-macros submit a [`NativeResourceDeclaration`] carrying the
//! type's [`NativeResourceRegistration`]; module loading consumes the
//! registration from the linked resource-init entries.

use std::any::TypeId;

/// Hard correctness bound for resource types owned by one module generation.
pub const MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION: usize = 1_024;

/// Static metadata for one Rustler-compatible linked resource type.
#[derive(Clone, Copy)]
pub struct NativeResourceRegistration {
    get_type_id: fn() -> TypeId,
    get_type_name: fn() -> &'static str,
    registered_name: Option<&'static str>,
    custom_destructor: bool,
    needs_drop: bool,
    down_callback: bool,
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
    #[must_use]
    pub const fn new<T: Send + Sync + 'static>() -> Self {
        Self {
            get_type_id: TypeId::of::<T>,
            get_type_name: std::any::type_name::<T>,
            registered_name: None,
            custom_destructor: false,
            needs_drop: std::mem::needs_drop::<T>(),
            down_callback: false,
        }
    }

    /// Override the name visible to the native compatibility facade.
    #[must_use]
    pub const fn with_name(self, name: &'static str) -> Self {
        Self {
            registered_name: Some(name),
            ..self
        }
    }

    /// Record whether this type implements an env-taking destructor callback.
    #[doc(hidden)]
    #[must_use]
    pub const fn with_custom_destructor(self, enabled: bool) -> Self {
        Self {
            custom_destructor: enabled,
            ..self
        }
    }

    /// Record whether this type implements a process-down callback.
    #[doc(hidden)]
    #[must_use]
    pub const fn with_down_callback_flag(self, enabled: bool) -> Self {
        Self {
            down_callback: enabled,
            ..self
        }
    }

    /// Rust identity of the declared type.
    #[must_use]
    pub fn type_id(self) -> TypeId {
        (self.get_type_id)()
    }

    /// Fully-qualified Rust type name, independent of a registration override.
    #[must_use]
    pub fn type_name(self) -> &'static str {
        (self.get_type_name)()
    }

    /// Name used by the native registration protocol.
    #[must_use]
    pub fn name(self) -> &'static str {
        self.registered_name.unwrap_or_else(self.get_type_name)
    }

    /// Whether this type requested an env-taking destructor callback.
    #[must_use]
    pub const fn has_custom_destructor(self) -> bool {
        self.custom_destructor
    }

    /// Whether ordinary Rust destruction makes this type non-trivial.
    #[must_use]
    pub const fn needs_drop(self) -> bool {
        self.needs_drop
    }

    /// Whether this type requested a process-down callback.
    #[must_use]
    pub const fn has_down_callback(self) -> bool {
        self.down_callback
    }
}

/// One auto-registration declaration owned by a linked native module.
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

/// Link-time module-init compatibility metadata emitted by `rustler::init!`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct NativeModuleInitDeclaration {
    /// BEAM module bound by `rustler::init!`.
    pub module: &'static str,
    /// Linked Rust crate that submitted the declaration.
    pub native_impl: &'static str,
    /// Whether `rustler::init!` declared an explicit `load = ...` callback.
    pub load_callback: bool,
}

inventory::collect!(NativeModuleInitDeclaration);

/// Link-time NIF scheduling metadata emitted by `#[rustler::nif]`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct NativeNifScheduleDeclaration {
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Linked Rust crate that submitted the declaration.
    pub native_impl: &'static str,
    /// Declared scheduling class (`"normal"`, `"dirty_cpu"`, or `"dirty_io"`).
    pub schedule: &'static str,
}

inventory::collect!(NativeNifScheduleDeclaration);

/// A Rustler resource-registration failure that aborts a load transaction.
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
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateName { name } => {
                write!(f, "duplicate native resource registration name: {name}")
            }
            Self::TooManyTypes { limit } => {
                write!(
                    f,
                    "too many native resource registrations in generation (limit {limit})"
                )
            }
        }
    }
}

impl std::error::Error for NativeResourceRegistrationError {}
