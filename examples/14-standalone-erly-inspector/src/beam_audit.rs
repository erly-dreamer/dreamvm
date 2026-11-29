//! Read a compiled BEAM module and describe its public surface.
//!
//! A `.beam` file is what `erlc`, `elixirc`, and `gleam build` produce for one
//! module, much like a `.class` file for the JVM. It is a sequence of tagged
//! chunks: an atom table, an export table, an import table, bytecode, and
//! more. `erly-beam` reads those chunks, and `erly-etf` reads and writes the
//! External Term Format (ETF), the byte encoding behind `term_to_binary/1`.

use erly_beam::{BeamError, ParsedBeam};
use erly_etf::{BigInt, Sign, Term, encode_with_prefix};
use erly_symbols::Atom;

/// What a release audit wants to know about one module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleAudit {
    pub module: Atom,
    /// Functions other modules may call, as `(name, arity)`.
    pub exports: Vec<(Atom, u8)>,
    /// Functions this module calls in other modules, as `(module, name, arity)`.
    pub imports: Vec<(Atom, Atom, u32)>,
    /// The module digest, equal to what `beam_lib:md5/1` returns.
    pub md5: [u8; 16],
    pub size_bytes: usize,
}

/// Parse `bytes` as a `.beam` file and collect its audit summary.
pub fn audit_module(bytes: &[u8]) -> Result<ModuleAudit, BeamError> {
    let beam = ParsedBeam::parse(bytes)?;
    // The first atom in the table is always the module's own name.
    let module = beam
        .atoms()
        .first()
        .cloned()
        .ok_or(BeamError::AtomTableMalformed)?;
    // The tables keep the compiler's order; sort them like `beam_lib` does.
    // BEAM functions take at most 255 arguments, so a larger arity means a
    // damaged export table.
    let mut exports = beam
        .exports()?
        .into_iter()
        .map(|e| {
            Ok((
                e.name,
                u8::try_from(e.arity).map_err(|_| BeamError::IndexTableMalformed)?,
            ))
        })
        .collect::<Result<Vec<_>, BeamError>>()?;
    let mut imports: Vec<_> = beam
        .imports()?
        .into_iter()
        .map(|i| (i.module, i.name, i.arity))
        .collect();
    exports.sort();
    imports.sort();
    Ok(ModuleAudit {
        module,
        exports,
        imports,
        md5: beam.module_md5(),
        size_bytes: bytes.len(),
    })
}

/// The audit as an Erlang term:
/// `{module_audit, Module, SizeBytes, Md5, [{Name, Arity}, ...]}`.
pub fn report_term(audit: &ModuleAudit) -> Term {
    let exports = audit
        .exports
        .iter()
        .map(|(name, arity)| {
            Term::Tuple(vec![Term::Atom(name.clone()), Term::SmallInteger(*arity)])
        })
        .collect();
    Term::Tuple(vec![
        Term::Atom(Atom::known("module_audit")),
        Term::Atom(audit.module.clone()),
        size_term(audit.size_bytes),
        Term::Binary(audit.md5.to_vec()),
        Term::List {
            elements: exports,
            tail: Box::new(Term::Nil),
        },
    ])
}

/// The report as `term_to_binary/1` bytes, ready to send to an Erlang node
/// or store for `binary_to_term/1`.
pub fn encode_report(audit: &ModuleAudit) -> Vec<u8> {
    encode_with_prefix(&report_term(audit))
}

/// Write a size the way `term_to_binary/1` does: one byte when it fits,
/// four bytes up to `i32::MAX`, and a big integer beyond that.
fn size_term(n: usize) -> Term {
    match (u8::try_from(n), i32::try_from(n)) {
        (Ok(small), _) => Term::SmallInteger(small),
        (_, Ok(int)) => Term::Integer(int),
        _ => {
            let digits = n.to_le_bytes();
            let len = digits.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
            let digits = digits[..len].to_vec();
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits,
            })
        }
    }
}
