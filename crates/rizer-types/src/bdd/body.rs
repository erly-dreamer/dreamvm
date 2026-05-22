//! User-type body resolution.
//!
//! [`TypeBodyTable`] maps `(TypeRef, arity)` to the resolved body of a
//! `-type` or `-opaque` declaration. The lattice consults it when
//! expanding `UserType` and `Opaque` atoms during emptiness checking.
//!
//! Unlike the salsa-era implementation, the table is plain owned data on
//! the [`TypeCtx`](crate::ctx::TypeCtx): no thread-local, no raw-pointer
//! lifetime dance. The ctx threads itself through the algebra, so body
//! resolution is a direct map lookup.

use std::collections::HashMap;

use rizer_symbols::TypeRef;

use crate::ctx::Type;

/// Side-table mapping `(TypeRef, arity)` to the resolved body of a
/// `-type` declaration.
///
/// Two parallel maps:
///
/// - `bodies`: what [`get`](TypeBodyTable::get) returns. For regular
///   `-type` declarations this is the underlying body.
/// - `opaque_bodies`: what [`get_opaque`](TypeBodyTable::get_opaque)
///   returns -- the underlying body of an opaque type, used by
///   `substitute_in_module_opaques` to expand opaque references inside
///   the defining module (D-OPAQUE-VIEW transparency).
#[derive(Debug, Default, Clone)]
pub struct TypeBodyTable {
    bodies: HashMap<TypeBodyKey, Type>,
    opaque_bodies: HashMap<TypeBodyKey, Type>,
}

impl TypeBodyTable {
    pub fn new() -> Self {
        TypeBodyTable {
            bodies: HashMap::new(),
            opaque_bodies: HashMap::new(),
        }
    }

    /// Register a `-type` body. Replaces any existing entry under the
    /// same key.
    pub fn insert(&mut self, key: TypeBodyKey, body: Type) {
        self.bodies.insert(key, body);
    }

    /// Register the underlying body of an `-opaque` type for
    /// D-OPAQUE-VIEW expansion.
    pub fn insert_opaque_body(&mut self, key: TypeBodyKey, body: Type) {
        self.opaque_bodies.insert(key, body);
    }

    pub fn get(&self, key: &TypeBodyKey) -> Option<Type> {
        self.bodies.get(key).copied()
    }

    pub fn get_opaque(&self, key: &TypeBodyKey) -> Option<Type> {
        // Prefer the dedicated `opaque_bodies` map; fall back to the
        // regular `bodies` map so callers that registered an opaque body
        // via `insert` still resolve.
        self.opaque_bodies
            .get(key)
            .copied()
            .or_else(|| self.bodies.get(key).copied())
    }

    pub fn is_empty(&self) -> bool {
        self.bodies.is_empty() && self.opaque_bodies.is_empty()
    }
}

/// Key for the body table: the type reference plus the applied arity.
///
/// The arity is the number of type arguments at the use site, which can
/// differ from the `TypeRef`'s declared arity in pathological inputs;
/// keying on both keeps lookups exact.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeBodyKey {
    pub reference: TypeRef,
    pub arity: usize,
}

impl TypeBodyKey {
    pub fn from_type_ref(reference: &TypeRef, arity: usize) -> Self {
        TypeBodyKey {
            reference: reference.clone(),
            arity,
        }
    }
}
