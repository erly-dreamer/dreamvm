//! Errors returned by [`crate::from_parsed_beam`].
//!
//! Construction-time errors propagate `BeamError` from
//! `rizer-beam-format` and `ParseError` from `rizer-erl-ast` verbatim
//! (no re-wrapping noise). `MissingModuleAtom` covers the rare case
//! where the input has neither a populated atom table nor a `-module`
//! form -- typed instead of panicked.

use std::fmt;

use rizer_beam_format::BeamError;
use rizer_erl_ast::{Anno, ParseError};
use rizer_etf::TermDescription;

/// Errors returned while constructing a [`crate::CompiledModule`] from
/// a [`rizer_beam_format::ParsedBeam`].
///
/// `Anno` is heap-indirected (`Box<Anno>`) inside `MissingModuleAtom`
/// so the `Result<CompiledModule, BeamDiffError>` return stays under
/// the `clippy::result_large_err` threshold. Errors are uncommon and
/// the allocation cost is paid only on the failure path.
///
/// Not `Clone` / `PartialEq`: `rizer_erl_ast::ParseError` derives only
/// `Debug`, so we inherit that surface to avoid wrapping noise.
#[derive(Debug)]
pub enum BeamDiffError {
    /// A `rizer-beam-format` accessor returned an error while pulling
    /// chunks for the compiled-module view.
    BeamFormat(BeamError),
    /// A `rizer-erl-ast::parse_forms` call failed while turning the
    /// `Dbgi` chunk's abstract-code term into a form list.
    ErlAst(ParseError),
    /// The input has no atom-table entry and no `-module` form: there
    /// is no way to determine the module's identity. Rare but
    /// representable; typed rather than panicked.
    MissingModuleAtom {
        /// Source position of the offending input. `Anno::default()`
        /// when no source-position context is available.
        anno: Box<Anno>,
    },
    /// A proplist-shaped chunk (`Attr` or `CInf`) contained an entry
    /// whose shape does not match `{atom(), Value}`.
    ///
    /// OTP's `Attr` and `CInf` chunks are encoded as proper lists of
    /// two-tuples with an atom key; this variant fires when an entry
    /// is a non-2-tuple, a 2-tuple with a non-atom key, or when the
    /// outer term is neither a proper list nor `nil`. `chunk`
    /// identifies which proplist was being decoded; `got` carries a
    /// description of the offending term shape.
    MalformedProplist {
        /// The chunk label being decoded (`"Attr"` or `"CInf"`).
        chunk: &'static str,
        /// Description of the offending term shape.
        got: TermDescription,
    },
    /// A `behaviour` / `behavior` attribute entry's value is neither a
    /// `Term::Atom` nor a proper list of atoms.
    ///
    /// OTP's compiler emits behaviour attribute values as either a
    /// single `Term::Atom(M)` or a proper list `[M]` of atoms; anything
    /// else is wire-shape drift. The previous lenient behaviour
    /// (silently dropping non-conforming values at diff time) hid the
    /// drift -- consumers saw a behaviour set with missing entries and
    /// no signal that anything was filtered. `got` carries a
    /// description of the offending term shape.
    MalformedBehaviour {
        /// Description of the offending term shape.
        got: TermDescription,
    },
    /// A compile-info string entry (`otp_release` or `source`) carries
    /// a value that is not a charlist of valid codepoints.
    ///
    /// OTP encodes both keys as `string()` (a charlist). The previous
    /// lenient behaviour (silently routing the entry into the `other`
    /// catch-all when the helper returned `None`) collapsed two
    /// distinct cases -- key absent vs. key present but malformed --
    /// into one indistinguishable diff output. `key` is the proplist
    /// atom whose value failed (`"otp_release"` or `"source"`);
    /// `got` carries a description of the offending term shape.
    MalformedCompileInfoString {
        /// The compile-info key whose value is malformed.
        key: &'static str,
        /// Description of the offending term shape.
        got: TermDescription,
    },
}

impl fmt::Display for BeamDiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BeamDiffError::BeamFormat(e) => write!(f, "beam format error: {e}"),
            BeamDiffError::ErlAst(e) => write!(f, "erlang AST parse error: {e}"),
            BeamDiffError::MissingModuleAtom { anno } => {
                write!(f, "no module atom available (at {anno})")
            }
            BeamDiffError::MalformedProplist { chunk, got } => {
                write!(f, "malformed entry in {chunk} proplist: {got}")
            }
            BeamDiffError::MalformedBehaviour { got } => {
                write!(
                    f,
                    "malformed behaviour attribute value (expected atom or list of atoms): {got}"
                )
            }
            BeamDiffError::MalformedCompileInfoString { key, got } => {
                write!(
                    f,
                    "malformed {key} compile-info value (expected charlist): {got}"
                )
            }
        }
    }
}

impl std::error::Error for BeamDiffError {}

impl From<BeamError> for BeamDiffError {
    fn from(e: BeamError) -> Self {
        BeamDiffError::BeamFormat(e)
    }
}

impl From<ParseError> for BeamDiffError {
    fn from(e: ParseError) -> Self {
        BeamDiffError::ErlAst(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `MissingModuleAtom` is reachable only through `from_parsed_beam`
    /// when the atom table is empty -- which `rizer-beam-format`'s
    /// public `ParsedBeam::parse` cannot produce (the `AtU8` chunk is
    /// mandatory). The variant exists as a typed-error contract for
    /// hand-rolled input shapes; this test verifies it constructs and
    /// displays cleanly so the contract holds.
    #[test]
    fn missing_module_atom_displays() {
        let err = BeamDiffError::MissingModuleAtom {
            anno: Box::new(Anno::default()),
        };
        let s = format!("{err}");
        assert!(s.contains("no module atom"));
    }

    /// `BeamFormat` is the wrapping variant for `rizer_beam_format::BeamError`
    /// surfacing from `parsed.exports()/imports()/attributes()/compile_info()`.
    /// Construct one via the `From<BeamError>` impl and verify it Displays
    /// cleanly and matches the variant. Pins the typed-error contract for
    /// the scope-doc-mandated "one input per `BeamDiffError` variant" DoD.
    #[test]
    fn beam_format_variant_displays() {
        // Use an empty input -- ParsedBeam::parse returns an error on a
        // buffer too small to hold the IFF preamble. The exact error is
        // implementation-defined; we just need a real BeamError instance.
        let format_err = rizer_beam_format::ParsedBeam::parse(b"")
            .err()
            .expect("empty input must fail parsing");
        let err: BeamDiffError = format_err.into();
        assert!(matches!(err, BeamDiffError::BeamFormat(_)));
        let s = format!("{err}");
        assert!(
            s.starts_with("beam format error: "),
            "Display prefix: got {s}"
        );
    }

    /// `ErlAst` wraps `rizer_erl_ast::ParseError`. Construct one by passing
    /// a manifestly non-form-list term to `parse_forms`. Pairs with the
    /// `BeamFormat` variant test under the same DoD.
    #[test]
    fn erl_ast_variant_displays() {
        // `parse_forms` expects a proper list of forms (Term::List or Nil);
        // a bare atom is the simplest typed shape that surfaces ParseError.
        let bogus = rizer_etf::Term::Atom("not_a_form_list".parse().unwrap());
        let parse_err = rizer_erl_ast::parse_forms(bogus)
            .err()
            .expect("non-list input must fail parse_forms");
        let err: BeamDiffError = parse_err.into();
        assert!(matches!(err, BeamDiffError::ErlAst(_)));
        let s = format!("{err}");
        assert!(
            s.starts_with("erlang AST parse error: "),
            "Display prefix: got {s}"
        );
    }
}
