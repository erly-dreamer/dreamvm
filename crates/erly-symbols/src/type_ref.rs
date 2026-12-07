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
/// `arity` is `u32`, wider than [`FunctionRef`](crate::FunctionRef)'s `u8`:
/// OTP keys type declarations by the length of their parameter list and does
/// not cap it at 255, so a type of arity 256 or more is a valid declaration,
/// export, and remote use that this identity must name.
///
/// Equality, hashing, and ordering are component-wise (module, then
/// name, then arity). Ord is required because `erly-syntax`'s
/// `SpecDb` keys a `BTreeMap<TypeRef, _>` on this type and a
/// `BTreeSet<TypeRef>` for `exported_types`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TypeRef {
    module: ModuleRef,
    name: Atom,
    arity: u32,
}

impl TypeRef {
    /// Construct a [`TypeRef`] from its components.
    pub fn new(module: ModuleRef, name: Atom, arity: u32) -> Self {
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
    pub fn arity(&self) -> u32 {
        self.arity
    }
}

impl fmt::Display for TypeRef {
    /// Display as `module:name/arity`. Source-form rendering
    /// (`module:name(Arg1, Arg2)`) lives in `erly-syntax`'s spec
    /// printer; this layer carries only the identity form.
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
    use std::{format, string::ToString, vec};

    fn erlang(name: &str) -> ModuleRef {
        ModuleRef::Erlang(name.parse().unwrap())
    }

    fn tr(module: ModuleRef, name: &str, arity: u32) -> TypeRef {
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
    fn arity_past_the_function_ref_width_is_representable() {
        let wide = tr(erlang("wide"), "t", 256);
        assert_eq!(wide.arity(), 256);
        assert_ne!(wide, tr(erlang("wide"), "t", 0));
        assert_eq!(wide.to_string(), "wide:t/256");
        assert!(wide > tr(erlang("wide"), "t", 255));
        let max = tr(erlang("wide"), "t", u32::MAX);
        assert_eq!(max.to_string(), format!("wide:t/{}", u32::MAX));
    }

    #[test]
    fn equality_distinguishes_arity() {
        let a = tr(erlang("queue"), "queue", 1);
        let b = tr(erlang("queue"), "queue", 2);
        assert_ne!(a, b);
    }

    #[test]
    fn ord_sorts_lexicographically_by_module_then_name_then_arity() {
        let lists_app_2 = tr(erlang("lists"), "append", 2);
        let lists_rev_1 = tr(erlang("lists"), "reverse", 1);
        let lists_rev_2 = tr(erlang("lists"), "reverse", 2);
        let queue_q_0 = tr(erlang("queue"), "queue", 0);
        let strings_rev_1 = tr(erlang("strings"), "reverse", 1);

        let mut v = vec![
            strings_rev_1.clone(),
            lists_rev_2.clone(),
            lists_rev_1.clone(),
            queue_q_0.clone(),
            lists_app_2.clone(),
        ];
        v.sort();
        assert_eq!(
            v,
            vec![
                lists_app_2,
                lists_rev_1,
                lists_rev_2,
                queue_q_0,
                strings_rev_1
            ]
        );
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
    fn display_identity_form_matches_function_ref() {
        // TypeRef and FunctionRef are distinct Rust types (see the module
        // docs); the type system itself, not a runtime assert, prevents
        // accidental cross-namespace lookups. What they do share is the
        // surface identity form: equal components render identically.
        let t = tr(erlang("lists"), "reverse", 1);
        let f = crate::FunctionRef::new(erlang("lists"), "reverse".parse().unwrap(), 1);
        assert_eq!(t.to_string(), f.to_string());
    }
}
