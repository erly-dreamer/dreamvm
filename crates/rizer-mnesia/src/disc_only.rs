//! `<tab>.DAT` parser for `disc_only_copies` tables. Thin wrapper
//! over [`rizer_dets::parse`] that lifts the result through
//! [`MnesiaError`].

use rizer_dets::DetsObject;
use rizer_symbols::Atom;

use crate::error::MnesiaError;

/// Parse a `<tab>.DAT` byte slice (a `disc_only_copies` table:
/// raw DETS v9). Returns every object as a decoded
/// `(key, term)` pair.
pub fn parse_disc_only(bytes: &[u8]) -> Result<Vec<DetsObject>, MnesiaError> {
    parse_disc_only_for(bytes, &table_unknown())
}

pub(crate) fn parse_disc_only_for(
    bytes: &[u8],
    table: &Atom,
) -> Result<Vec<DetsObject>, MnesiaError> {
    let dets = rizer_dets::parse(bytes).map_err(|source| MnesiaError::DiscOnly {
        table: table.clone(),
        source,
    })?;
    let mut objects = Vec::new();
    for obj in dets.objects() {
        let obj = obj.map_err(|source| MnesiaError::DiscOnly {
            table: table.clone(),
            source,
        })?;
        objects.push(obj);
    }
    Ok(objects)
}

fn table_unknown() -> Atom {
    Atom::from_latin1(b"<unknown>").expect("static")
}
