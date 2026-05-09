//! Parser for the `=atoms` section.

use rizer_symbols::Atom;

use crate::error::CrashDumpError;
use crate::types::AtomTable;

/// Atom count sanity cap: 10 million. Prevents accidental OOM on a
/// corrupted dump. This is a correctness bound, not a security limit.
const ATOM_COUNT_CAP: u32 = 10_000_000;

/// Parse atoms from the `=atoms` section body.
///
/// Atoms are one per line. Quoted atoms have a leading `'` per OTP's
/// `get_atom/1`; we strip quoting and store the bare content.
pub fn parse_atoms(body: &str, declared_count: u32) -> Result<AtomTable, CrashDumpError> {
    if declared_count > ATOM_COUNT_CAP {
        return Err(CrashDumpError::SectionShape {
            tag: "atoms",
            line: 0,
            detail: format!(
                "declared atom_count {declared_count} exceeds sanity cap {ATOM_COUNT_CAP}"
            ),
        });
    }

    let mut atoms: Vec<Atom> = Vec::with_capacity(declared_count.min(65536) as usize);

    for (lineno, line) in body.lines().enumerate() {
        if line.starts_with('=') {
            break;
        }
        if line.is_empty() {
            continue;
        }
        // Quoted atoms have a leading `'`; strip it to get the bare name.
        let name = line.strip_prefix('\'').unwrap_or(line);
        let atom = Atom::from_str(name).map_err(|e| CrashDumpError::SectionShape {
            tag: "atoms",
            line: lineno as u32,
            detail: format!("atom construction failed: {e}"),
        })?;
        atoms.push(atom);
    }

    Ok(AtomTable { atoms })
}

// Pull FromStr into scope for Atom.
use std::str::FromStr;
