//! Canonical `{Module, Function, Arity}` identity triple.
//!
//! Shared across `rizer-fprof`, `rizer-eprof`, `rizer-cprof`,
//! `rizer-trace-events`, and `rizer-process-info` per ADR 0019.

use std::fmt;

use crate::{Atom, push_atom_name};

/// A `{Module, Function, Arity}` identity triple.
///
/// Arity is `u32` for parser permissiveness; OTP's enforced bound is 255
/// (fits `u8`), but text-log producers can emit any non-negative integer
/// and the canonical type does not truncate. Wire decoders that know
/// OTP's bound (e.g. `rizer-process-info`) can enforce the `u8` ceiling
/// at their own layer.
///
/// `Display` formats as `module:function/arity` with Erlang-convention
/// atom quoting. Dialect-aware rendering (Elixir `Foo.Bar.baz/0`, Gleam
/// `mod/sub.init/0`) belongs to the forthcoming `rizer-dialect` crate
/// and is out of scope here; the foundation type has one display, the
/// Erlang one.
///
/// Serde derive is direct (no `try_from` wrapper) per ADR 0014: the
/// structural shape is the only invariant; any `(Atom, Atom, u32)`
/// triple is a valid MFA.
///
/// `Hash + Ord` are derived consistently with `FunctionRef`.
///
/// Per ADR 0019: consolidates `FprofMfa`, `EprofMfa`, `CprofMfa`, and
/// the arity-only half of `rizer-trace-events::Mfa`. The `rizer-trace-events`
/// crate keeps `MfaArgs` as a standalone type for the args-vs-arity
/// discriminator (a trace concept, not an identity-type concept).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Mfa {
    /// The module atom.
    pub module: Atom,
    /// The function-name atom.
    pub function: Atom,
    /// The function arity (parameter count).
    pub arity: u32,
}

impl fmt::Display for Mfa {
    /// Format as `module:function/arity` with Erlang-convention atom
    /// quoting (bare where possible, single-quoted otherwise).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::new();
        push_atom_name(&mut s, self.module.as_str());
        s.push(':');
        push_atom_name(&mut s, self.function.as_str());
        write!(f, "{}/{}", s, self.arity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    fn mfa(m: &str, f: &str, a: u32) -> Mfa {
        Mfa {
            module: atom(m),
            function: atom(f),
            arity: a,
        }
    }

    #[test]
    fn display_bare_atoms() {
        assert_eq!(mfa("lists", "reverse", 1).to_string(), "lists:reverse/1");
    }

    #[test]
    fn display_arity_zero() {
        assert_eq!(mfa("foo", "bar", 0).to_string(), "foo:bar/0");
    }

    #[test]
    fn display_large_arity() {
        assert_eq!(mfa("m", "f", 255).to_string(), "m:f/255");
    }

    #[test]
    fn display_atom_requiring_quotes() {
        // Atom with a space needs single-quoting.
        let m = Mfa {
            module: atom("hello world"),
            function: atom("foo"),
            arity: 1,
        };
        assert_eq!(m.to_string(), "'hello world':foo/1");
    }

    #[test]
    fn display_function_requiring_quotes() {
        let m = Mfa {
            module: atom("mod"),
            function: atom("is-ok?"),
            arity: 0,
        };
        assert_eq!(m.to_string(), "mod:'is-ok?'/0");
    }

    #[test]
    fn equality_distinguishes_arity() {
        assert_ne!(mfa("m", "f", 1), mfa("m", "f", 2));
    }

    #[test]
    fn ord_sorts_by_module_then_function_then_arity() {
        let mut v = [
            mfa("lists", "reverse", 2),
            mfa("lists", "append", 2),
            mfa("lists", "reverse", 1),
            mfa("erlang", "abs", 1),
        ];
        v.sort();
        let got: Vec<String> = v.iter().map(|m| m.to_string()).collect();
        assert_eq!(
            got,
            [
                "erlang:abs/1",
                "lists:append/2",
                "lists:reverse/1",
                "lists:reverse/2"
            ]
        );
    }

    #[test]
    fn hash_usable_as_hashmap_key() {
        use std::collections::HashMap;
        let mut map: HashMap<Mfa, &str> = HashMap::new();
        map.insert(mfa("lists", "reverse", 1), "rev/1");
        map.insert(mfa("lists", "reverse", 2), "rev/2");
        assert_eq!(map.len(), 2);
        assert_eq!(*map.get(&mfa("lists", "reverse", 1)).unwrap(), "rev/1");
    }

    #[test]
    fn clone_round_trips() {
        let m = mfa("erlang", "length", 1);
        assert_eq!(m.clone(), m);
    }
}
