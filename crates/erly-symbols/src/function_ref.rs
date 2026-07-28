//! Cross-language function reference: an `M:F/A` triple.
//!
//! [`FunctionRef`] and [`TypeRef`](crate::TypeRef) are distinct types
//! even though they look identical on the surface. Functions and types
//! share neither namespace nor lookup semantics in OTP: collapsing them
//! into a single type would let a function lookup accidentally consult a
//! type table (or vice versa) by mistake.

use std::fmt;

use crate::{Atom, ModuleRef, write_atom_name};

/// A reference to a function in a module: `M:F/A`.
///
/// `arity` is `u8` to match OTP's documented arity bound (255 max
/// via `erlang:fun_info/2`'s `arity` field).
///
/// Equality, hashing, and ordering are component-wise (module, then
/// name, then arity). Ord is required because `erly-spec`'s
/// `SpecDb` keys a `BTreeMap<FunctionRef, _>` on this type.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FunctionRef {
    module: ModuleRef,
    name: Atom,
    arity: u8,
}

impl FunctionRef {
    /// Construct a [`FunctionRef`] from its components.
    ///
    /// All `u8` arities are valid; OTP's documented bound is 255.
    pub fn new(module: ModuleRef, name: Atom, arity: u8) -> Self {
        Self {
            module,
            name,
            arity,
        }
    }

    /// The module this function belongs to.
    pub fn module(&self) -> &ModuleRef {
        &self.module
    }

    /// The function name.
    pub fn name(&self) -> &Atom {
        &self.name
    }

    /// The function arity.
    pub fn arity(&self) -> u8 {
        self.arity
    }
}

impl fmt::Display for FunctionRef {
    /// Display as `module:name/arity` (canonical OTP MFA form).
    ///
    /// Module and function atoms use Erlang source-form quoting when needed.
    /// Elixir / Gleam variants use their BEAM-canonical atom forms
    /// (`'Elixir.Foo.Bar'`, `mod@sub`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let module = match &self.module {
            ModuleRef::Erlang(atom) => atom.clone(),
            ModuleRef::Elixir(_) | ModuleRef::Gleam(_) => match self.module.to_atom() {
                Ok(atom) => atom,
                Err(_) => {
                    f.write_str("?:")?;
                    write_atom_name(f, self.name.as_str())?;
                    return write!(f, "/{}", self.arity);
                }
            },
        };
        write_atom_name(f, module.as_str())?;
        f.write_str(":")?;
        write_atom_name(f, self.name.as_str())?;
        write!(f, "/{}", self.arity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn erlang(name: &str) -> ModuleRef {
        ModuleRef::Erlang(name.parse().unwrap())
    }

    fn fr(module: ModuleRef, name: &str, arity: u8) -> FunctionRef {
        FunctionRef::new(module, name.parse().unwrap(), arity)
    }

    #[test]
    fn accessors_round_trip() {
        let f = fr(erlang("lists"), "reverse", 1);
        assert_eq!(f.module(), &erlang("lists"));
        assert_eq!(f.name().as_str(), "reverse");
        assert_eq!(f.arity(), 1);
    }

    #[test]
    fn equality_distinguishes_arity() {
        let a = fr(erlang("lists"), "reverse", 1);
        let b = fr(erlang("lists"), "reverse", 2);
        assert_ne!(a, b);
    }

    #[test]
    fn equality_distinguishes_module_variant() {
        let erl = fr(erlang("foo"), "bar", 1);
        let elx = fr(ModuleRef::elixir(&["Foo"]), "bar", 1);
        assert_ne!(erl, elx);
    }

    #[test]
    fn ord_sorts_lexicographically_by_module_then_name_then_arity() {
        let lists_app_2 = fr(erlang("lists"), "append", 2);
        let lists_rev_1 = fr(erlang("lists"), "reverse", 1);
        let lists_rev_2 = fr(erlang("lists"), "reverse", 2);
        let strings_rev_1 = fr(erlang("strings"), "reverse", 1);

        let mut v = vec![
            strings_rev_1.clone(),
            lists_rev_2.clone(),
            lists_rev_1.clone(),
            lists_app_2.clone(),
        ];
        v.sort();
        assert_eq!(
            v,
            vec![lists_app_2, lists_rev_1, lists_rev_2, strings_rev_1]
        );
    }

    #[test]
    fn usable_as_btreemap_key() {
        let mut m: BTreeMap<FunctionRef, &'static str> = BTreeMap::new();
        m.insert(fr(erlang("lists"), "reverse", 1), "rev/1");
        m.insert(fr(erlang("lists"), "reverse", 2), "rev/2");
        assert_eq!(m.len(), 2);
        // Iteration order is the sort order; reverse/1 sorts before reverse/2.
        let keys: Vec<u8> = m.keys().map(|k| k.arity()).collect();
        assert_eq!(keys, vec![1, 2]);
    }

    #[test]
    fn display_is_mfa_form_for_erlang() {
        let f = fr(erlang("lists"), "reverse", 1);
        assert_eq!(f.to_string(), "lists:reverse/1");
    }

    #[test]
    fn display_uses_canonical_beam_atom_for_elixir() {
        let f = fr(ModuleRef::elixir(&["Foo", "Bar"]), "baz", 0);
        assert_eq!(f.to_string(), "'Elixir.Foo.Bar':baz/0");
    }

    #[test]
    fn display_uses_canonical_beam_atom_for_gleam() {
        let f = fr(ModuleRef::gleam(&["mod", "sub"]), "init", 1);
        assert_eq!(f.to_string(), "mod@sub:init/1");
    }

    #[test]
    fn display_quotes_erlang_module_and_function_atoms() {
        let f = fr(erlang("my module"), "case", 1);
        assert_eq!(f.to_string(), "'my module':'case'/1");
    }

    #[test]
    fn arity_max_u8_round_trips() {
        // OTP's documented arity bound is 255; u8::MAX matches that.
        let f = fr(erlang("m"), "f", u8::MAX);
        assert_eq!(f.arity(), 255);
    }

    #[test]
    fn ord_across_module_variants_follows_enum_order() {
        // ModuleRef variants: Erlang < Elixir < Gleam (declaration order).
        // A cross-language SpecDb aggregate (none today; but a higher-layer
        // spec-diff caller could surface one) should iterate in that order.
        let erl = fr(erlang("foo"), "f", 0);
        let elx = fr(ModuleRef::elixir(&["Foo"]), "f", 0);
        let glm = fr(ModuleRef::gleam(&["foo"]), "f", 0);

        let mut v = vec![glm.clone(), elx.clone(), erl.clone()];
        v.sort();
        assert_eq!(v, vec![erl, elx, glm]);
    }
}
