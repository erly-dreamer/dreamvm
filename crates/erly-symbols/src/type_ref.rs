//! Cross-language type reference: an `M:T/A` triple naming an
//! Erlang `-type` / `-opaque` / `-nominal` declaration.
//!
//! [`TypeRef`] is a distinct type from [`FunctionRef`](crate::FunctionRef)
//! even though they look identical on the surface. Functions and types
//! share neither namespace nor lookup semantics in OTP: collapsing them
//! would let a function lookup accidentally consult a type table (or
//! vice versa) by mistake.

use core::fmt::{self, Write as _};

use crate::{Atom, ModuleRef, write_atom_name};

/// A reference to a declared type in a module: `M:T/A`.
///
/// `arity` is `u8` for parity with [`FunctionRef`](crate::FunctionRef);
/// OTP type declarations follow the same arity space.
///
/// Equality, hashing, and ordering are component-wise (module, then
/// name, then arity). Ord is required because `erly-spec`'s
/// `SpecDb` keys a `BTreeMap<TypeRef, _>` on this type and a
/// `BTreeSet<TypeRef>` for `exported_types`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TypeRef {
    module: ModuleRef,
    name: Atom,
    arity: u8,
}

impl TypeRef {
    /// Construct a [`TypeRef`] from its components.
    pub fn new(module: ModuleRef, name: Atom, arity: u8) -> Self {
        Self {
            module,
            name,
            arity,
        }
    }

    /// The module this type was declared in.
    pub fn module(&self) -> &ModuleRef {
        &self.module
    }

    /// The type name.
    pub fn name(&self) -> &Atom {
        &self.name
    }

    /// The type arity (number of type parameters).
    pub fn arity(&self) -> u8 {
        self.arity
    }
}

impl fmt::Display for TypeRef {
    /// Display as `module:name/arity`. The pretty-printer in
    /// `erly-spec` is the place where source-form rendering
    /// (`module:name(Arg1, Arg2)`) lives; this layer carries only
    /// the identity form.
    ///
    /// The module is streamed through [`ModuleRef::write_erlang_atom_form`],
    /// so a module name past OTP's 255-character atom cap renders in full
    /// rather than as a placeholder.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.module.write_erlang_atom_form(f)?;
        f.write_char(':')?;
        write_atom_name(f, self.name.as_str())?;
        write!(f, "/{}", self.arity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn erlang(name: &str) -> ModuleRef {
        ModuleRef::Erlang(name.parse().unwrap())
    }

    fn tr(module: ModuleRef, name: &str, arity: u8) -> TypeRef {
        TypeRef::new(module, name.parse().unwrap(), arity)
    }

    #[test]
    fn accessors_round_trip() {
        let t = tr(erlang("orddict"), "orddict", 2);
        assert_eq!(t.module(), &erlang("orddict"));
        assert_eq!(t.name().as_str(), "orddict");
        assert_eq!(t.arity(), 2);
    }

    #[test]
    fn equality_distinguishes_arity() {
        let a = tr(erlang("queue"), "queue", 1);
        let b = tr(erlang("queue"), "queue", 2);
        assert_ne!(a, b);
    }

    #[test]
    fn ord_sorts_lexicographically_by_module_then_name_then_arity() {
        let lists_list = tr(erlang("lists"), "list", 1);
        let queue_q_0 = tr(erlang("queue"), "queue", 0);
        let queue_q_1 = tr(erlang("queue"), "queue", 1);

        let mut v = vec![queue_q_1.clone(), lists_list.clone(), queue_q_0.clone()];
        v.sort();
        assert_eq!(v, vec![lists_list, queue_q_0, queue_q_1]);
    }

    #[test]
    fn usable_as_btreeset_member() {
        let mut s: BTreeSet<TypeRef> = BTreeSet::new();
        s.insert(tr(erlang("lists"), "list", 0));
        s.insert(tr(erlang("lists"), "list", 1));
        s.insert(tr(erlang("lists"), "list", 0));
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn display_is_canonical_form_for_erlang() {
        let t = tr(erlang("orddict"), "orddict", 2);
        assert_eq!(t.to_string(), "orddict:orddict/2");
    }

    #[test]
    fn display_quotes_erlang_module_and_type_atoms() {
        let t = tr(erlang("my module"), "case", 1);
        assert_eq!(t.to_string(), "'my module':'case'/1");
    }

    #[test]
    fn display_uses_canonical_beam_atom_for_elixir_and_gleam() {
        assert_eq!(
            tr(ModuleRef::elixir(&["Foo", "Bar"]), "t", 0).to_string(),
            "'Elixir.Foo.Bar':t/0"
        );
        assert_eq!(
            tr(ModuleRef::gleam(&["mod", "sub"]), "t", 1).to_string(),
            "mod@sub:t/1"
        );
    }

    #[test]
    fn display_renders_a_module_past_the_atom_cap_in_full() {
        // Matches `FunctionRef::Display`: over the 255-character atom cap the
        // name still renders, because `Display` is not building an atom.
        let long = "L".repeat(200);
        let module = ModuleRef::gleam(&[&long, &long]);
        assert!(module.to_atom().is_err(), "test module must exceed the cap");
        assert_eq!(
            tr(module, "t", 0).to_string(),
            format!("'{long}@{long}':t/0")
        );
    }

    #[test]
    fn ord_across_module_variants_follows_enum_order() {
        let erl = tr(erlang("foo"), "t", 0);
        let elx = tr(ModuleRef::elixir(&["Foo"]), "t", 0);
        let glm = tr(ModuleRef::gleam(&["foo"]), "t", 0);

        let mut v = vec![glm.clone(), elx.clone(), erl.clone()];
        v.sort();
        assert_eq!(v, vec![erl, elx, glm]);
    }

    #[test]
    fn distinct_from_function_ref_in_practice() {
        // FunctionRef and TypeRef are distinct types; even though they
        // hold identical data, the type system prevents accidental
        // cross-namespace lookups. This test documents the intent --
        // anyone trying to "merge" them would have to delete this assert
        // explicitly.
        let t = tr(erlang("lists"), "reverse", 1);
        let f = crate::FunctionRef::new(erlang("lists"), "reverse".parse().unwrap(), 1);
        // Same surface, different types: comparison via Display only.
        assert_eq!(t.to_string(), f.to_string());
    }
}
