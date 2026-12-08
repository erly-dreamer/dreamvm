//! Canonical `{Module, Function, Arity}` identity triple.

use core::fmt::{self, Write as _};
use core::str::FromStr;

use crate::atom_quoting::parse_display_atom_name;
use crate::{Atom, AtomError, write_atom_name};

/// A `{Module, Function, Arity}` identity triple.
///
/// Arity is `u32` for parser permissiveness; OTP's enforced bound is 255
/// (fits `u8`), but text-log producers can emit values past that bound up
/// to `u32::MAX` and the canonical type does not truncate. Callers whose
/// inputs must respect OTP's bound enforce it at their own layer.
///
/// `Display` formats as `module:function/arity` with Erlang-convention
/// atom quoting. Dialect-aware rendering (Elixir `Foo.Bar.baz/0`, Gleam
/// `mod/sub.init/0`) belongs to display layers above this foundation
/// crate and is out of scope here; the foundation type has one display,
/// the Erlang one.
///
/// With the `serde` feature, `Mfa` derives `Serialize` / `Deserialize`
/// directly: the structural shape is the only invariant, so any
/// `(Atom, Atom, u32)` triple is valid.
///
/// `Hash + Ord` are derived consistently with `FunctionRef`.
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

impl Mfa {
    /// Construct an [`Mfa`] from its three components.
    ///
    /// This is `const fn`, so an `Mfa` built from
    /// [`Atom::from_static`] values can be a `const` or `static`:
    ///
    /// ```
    /// use erly_symbols::{Atom, Mfa};
    ///
    /// const LISTS_REVERSE_1: Mfa = Mfa::new(
    ///     Atom::from_static("lists"),
    ///     Atom::from_static("reverse"),
    ///     1,
    /// );
    /// assert_eq!(LISTS_REVERSE_1.to_string(), "lists:reverse/1");
    /// ```
    pub const fn new(module: Atom, function: Atom, arity: u32) -> Self {
        Self {
            module,
            function,
            arity,
        }
    }

    /// Construct an [`Mfa`] from runtime strings, validating each component.
    ///
    /// Returns [`MfaParseError::InvalidAtom`] when either name exceeds OTP's
    /// 255-character cap or is not valid UTF-8, and
    /// [`MfaParseError::ArityTooLarge`] when `arity` exceeds 255.
    ///
    /// ```
    /// use erly_symbols::Mfa;
    ///
    /// let mfa = Mfa::try_new("lists", "reverse", 1).unwrap();
    /// assert_eq!(mfa.to_string(), "lists:reverse/1");
    ///
    /// let error = Mfa::try_new("lists", "reverse", 256).unwrap_err();
    /// assert_eq!(error.to_string(), "arity 256 exceeds the maximum of 255");
    /// ```
    pub fn try_new(module: &str, function: &str, arity: u32) -> Result<Self, MfaParseError> {
        if arity > 255 {
            return Err(MfaParseError::ArityTooLarge(arity));
        }
        let module: Atom = module.parse().map_err(MfaParseError::InvalidAtom)?;
        let function: Atom = function.parse().map_err(MfaParseError::InvalidAtom)?;
        Ok(Self {
            module,
            function,
            arity,
        })
    }
}

impl fmt::Display for Mfa {
    /// Format as `module:function/arity` with Erlang-convention atom
    /// quoting (bare where possible, single-quoted otherwise).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_atom_name(f, self.module.as_str())?;
        f.write_char(':')?;
        write_atom_name(f, self.function.as_str())?;
        write!(f, "/{}", self.arity)
    }
}

// ---------------------------------------------------------------------------
// Parse error
// ---------------------------------------------------------------------------

/// Errors returned when parsing an [`Mfa`] from its display string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MfaParseError {
    /// The input does not match the `module:function/arity` shape.
    Format,
    /// A module or function atom token is not a valid [`Atom`].
    InvalidAtom(AtomError),
    /// The arity field is not a valid `u32`.
    InvalidArity(core::num::ParseIntError),
    /// A callable MFA cannot have more than 255 arguments.
    ArityTooLarge(u32),
}

impl fmt::Display for MfaParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format => f.write_str("mfa string must have the form `module:function/arity`"),
            Self::InvalidAtom(e) => write!(f, "invalid atom: {e}"),
            Self::InvalidArity(e) => write!(f, "arity field is not a valid u32: {e}"),
            Self::ArityTooLarge(arity) => write!(f, "arity {arity} exceeds the maximum of 255"),
        }
    }
}

impl core::error::Error for MfaParseError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::InvalidAtom(e) => Some(e),
            Self::InvalidArity(e) => Some(e),
            Self::Format | Self::ArityTooLarge(_) => None,
        }
    }
}

/// Parse an [`Mfa`] from the erly display form `module:function/arity`.
///
/// Both `module` and `function` use the atom syntax of
/// [`crate::parse_atom_name`]: bare (`lists`) or single-quoted
/// (`'hello world'`). Unlike that Erlang-source scanner, this reader accepts
/// every [`Atom`], including names containing U+FFFE or U+FFFF, so it parses
/// everything [`crate::write_atom_name`] emits plus the additional escape
/// sequences that reader documents: a superset of the canonical display
/// output.
impl FromStr for Mfa {
    type Err = MfaParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Parse the module atom.
        let (module_str, after_module) = parse_display_atom_name(s).ok_or(MfaParseError::Format)?;
        // Consume ':'.
        let after_colon = after_module
            .strip_prefix(':')
            .ok_or(MfaParseError::Format)?;
        // Parse the function atom.
        let (function_str, after_function) =
            parse_display_atom_name(after_colon).ok_or(MfaParseError::Format)?;
        // Consume '/'.
        let arity_str = after_function
            .strip_prefix('/')
            .ok_or(MfaParseError::Format)?;
        // Require that the arity consumes the entire remaining input.
        if arity_str.is_empty() {
            return Err(MfaParseError::Format);
        }
        let arity: u32 = arity_str.parse().map_err(MfaParseError::InvalidArity)?;
        let module: Atom = module_str.parse().map_err(MfaParseError::InvalidAtom)?;
        let function: Atom = function_str.parse().map_err(MfaParseError::InvalidAtom)?;
        Ok(Mfa::new(module, function, arity))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        string::{String, ToString},
        vec::Vec,
    };

    fn mfa(m: &str, f: &str, a: u32) -> Mfa {
        Mfa {
            module: Atom::known(m),
            function: Atom::known(f),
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
            module: Atom::known("hello world"),
            function: Atom::known("foo"),
            arity: 1,
        };
        assert_eq!(m.to_string(), "'hello world':foo/1");
    }

    #[test]
    fn display_function_requiring_quotes() {
        let m = Mfa {
            module: Atom::known("mod"),
            function: Atom::known("is-ok?"),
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

    #[test]
    fn mfa_new_constructor() {
        let m = Mfa::new(Atom::known("lists"), Atom::known("reverse"), 1);
        assert_eq!(m.to_string(), "lists:reverse/1");
    }

    #[test]
    fn mfa_fields_accessible() {
        // Fields are pub -- no accessors needed.
        let m = mfa("lists", "reverse", 2);
        assert_eq!(m.module, Atom::known("lists"));
        assert_eq!(m.function, Atom::known("reverse"));
        assert_eq!(m.arity, 2);
    }

    #[test]
    fn mfa_round_trips_through_display_and_parse() {
        let m = mfa("lists", "reverse", 1);
        let parsed: Mfa = m.to_string().parse().expect("parses");
        assert_eq!(m, parsed);
    }

    #[test]
    fn mfa_round_trips_with_quoted_module() {
        let m = Mfa {
            module: Atom::known("hello world"),
            function: Atom::known("foo"),
            arity: 1,
        };
        let parsed: Mfa = m.to_string().parse().expect("parses quoted module");
        assert_eq!(m, parsed);
    }

    #[test]
    fn mfa_round_trips_with_quoted_function() {
        let m = Mfa {
            module: Atom::known("mod"),
            function: Atom::known("is-ok?"),
            arity: 0,
        };
        let parsed: Mfa = m.to_string().parse().expect("parses quoted function");
        assert_eq!(m, parsed);
    }

    #[test]
    fn mfa_parse_rejects_bad_input() {
        assert!(matches!(
            "not_an_mfa".parse::<Mfa>(),
            Err(MfaParseError::Format)
        ));
        assert!(matches!(
            "mod:func".parse::<Mfa>(),
            Err(MfaParseError::Format)
        ));
        assert!(matches!(
            "mod:func/".parse::<Mfa>(),
            Err(MfaParseError::Format)
        ));
        assert!(matches!(
            ":func/1".parse::<Mfa>(),
            Err(MfaParseError::Format)
        ));
    }

    #[test]
    fn mfa_parse_error_display() {
        let e = "bad".parse::<Mfa>().unwrap_err();
        assert!(!e.to_string().is_empty());
    }

    #[test]
    fn mfa_parse_error_preserves_typed_source() {
        let e = "mod:func/notanumber".parse::<Mfa>().unwrap_err();
        assert!(
            matches!(e, MfaParseError::InvalidArity(_)),
            "expected InvalidArity, got {e:?}"
        );
        assert!(
            std::error::Error::source(&e).is_some(),
            "ParseIntError source must be preserved"
        );
    }

    #[test]
    fn mfa_display_with_control_chars_round_trips() {
        // Display writes directly to the Formatter (no intermediate String).
        // Verify that a complex Mfa with control characters in atom names
        // survives the Display -> FromStr round-trip with structural equality.
        let m = Mfa {
            module: Atom::known("mod\x01ule"),
            function: Atom::known("fun\x7fc"),
            arity: 3,
        };
        let displayed = m.to_string();
        let parsed: Mfa = displayed.parse().expect("round-trips");
        assert_eq!(m, parsed);
    }

    #[test]
    fn mfa_display_round_trips_unicode_noncharacters() {
        // Valid Atoms that Erlang source cannot spell: the strict source
        // scanner rejects them, but Display emits them, so FromStr must read
        // its own output back.
        for name in ["a\u{fffe}b", "\u{ffff}", "x\u{ffff}\u{fffe}"] {
            let m = Mfa {
                module: Atom::known(name),
                function: Atom::known(name),
                arity: 1,
            };
            let parsed: Mfa = m.to_string().parse().expect("display output parses");
            assert_eq!(m, parsed);
        }
    }
}
