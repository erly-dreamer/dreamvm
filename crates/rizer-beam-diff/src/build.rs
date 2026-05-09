//! Construct a [`crate::CompiledModule`] from a borrowed
//! [`rizer_beam_format::ParsedBeam`].
//!
//! Pulls the chunks the diff cares about (`ExpT`, `ImpT`, `Attr`,
//! `CInf`, `Dbgi`), decodes each, normalises the proplist-shaped
//! chunks into `Vec<(Atom, Term)>`, and parses absform out of
//! `Dbgi::Erlang` when present. Stripped binaries surface as
//! `abstract_form: None`.

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_erl_ast::{Anno, parse_forms};
use rizer_etf::Term;
use rizer_symbols::{Atom, ModuleRef};

use crate::error::BeamDiffError;
use crate::types::CompiledModule;

/// See [`crate::from_parsed_beam`] for the public-surface contract.
pub(crate) fn from_parsed_beam(parsed: &ParsedBeam<'_>) -> Result<CompiledModule, BeamDiffError> {
    // The first atom-table entry is the module atom by BEAM
    // convention; AtU8 indices are 1-based and `atoms[0]` is the
    // module reference. A populated atom table is expected for any
    // valid BEAM `rizer-beam-format` accepts; the empty case is
    // representable but rare (typed instead of panicked).
    let atoms = parsed.atoms();
    let module_atom = match atoms.first() {
        Some(a) => a.clone(),
        None => {
            return Err(BeamDiffError::MissingModuleAtom {
                anno: Box::new(Anno::default()),
            });
        }
    };
    let module = ModuleRef::from_atom(&module_atom);

    let exports = parsed.exports()?;
    let imports = parsed.imports()?;

    let attributes = match parsed.attributes() {
        Some(r) => decode_proplist(r?),
        None => Vec::new(),
    };
    let compile_info = match parsed.compile_info() {
        Some(r) => decode_proplist(r?),
        None => Vec::new(),
    };

    // Dbgi: only the Erlang variant carries a parseable absform.
    // Stripped binaries (`Empty`), encrypted, Elixir, and other
    // backends all degrade to `abstract_form: None`. The diff then
    // simply skips its absform side.
    let abstract_form = match parsed.dbgi() {
        Some(r) => match r? {
            DebugInfo::Erlang { abstract_code, .. } => {
                let module = parse_forms(abstract_code)?;
                Some(module.forms)
            }
            DebugInfo::Elixir { .. }
            | DebugInfo::Other { .. }
            | DebugInfo::Encrypted { .. }
            | DebugInfo::Empty => None,
        },
        None => None,
    };

    Ok(CompiledModule {
        module,
        exports,
        imports,
        attributes,
        compile_info,
        abstract_form,
    })
}

/// Decode an OTP proplist `Term` into `Vec<(Atom, Term)>`.
///
/// OTP's `Attr` and `CInf` chunks are encoded as proper lists of
/// `{atom(), Value}` 2-tuples (sometimes the value is itself a list
/// of forms; we keep it as a single `Term`). Non-conforming entries
/// (improper list tail, non-2-tuple element, non-atom key) are
/// silently dropped: the chunk decoders upstream already accepted
/// the bytes as ETF, so anything that survives that gate but doesn't
/// look like a proplist entry is best left out of the (key -> value)
/// view rather than pretending it has a key. Reference:
/// `lib/stdlib/src/beam_lib.erl::beam_a/2` and
/// `lib/compiler/src/compile.erl` for how OTP itself emits these.
fn decode_proplist(term: Term) -> Vec<(Atom, Term)> {
    let elements = match term {
        Term::Nil => return Vec::new(),
        Term::List { elements, tail } => {
            // Improper lists do not appear in proplists OTP emits;
            // if we see one, drop the dangling tail and use the
            // proper-list elements verbatim. Errors here would punish
            // consumers for upstream-decoder leniency rather than
            // exposing a real diff signal.
            let _ = tail;
            elements
        }
        // Some Attr chunks have surfaced as a single tuple in
        // practice; treat that the same as a one-element list.
        Term::Tuple(_) => vec![term],
        _ => return Vec::new(),
    };

    let mut out: Vec<(Atom, Term)> = Vec::with_capacity(elements.len());
    for elem in elements {
        match elem {
            Term::Tuple(parts) if parts.len() == 2 => {
                let mut iter = parts.into_iter();
                let key = match iter.next() {
                    Some(Term::Atom(a)) => a,
                    _ => continue,
                };
                let value = iter.next().expect("len == 2 above");
                out.push((key, value));
            }
            _ => continue,
        }
    }
    out
}
