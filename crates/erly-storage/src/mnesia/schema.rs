//! `schema.DAT` parser. Reads the DETS v9 file, extracts the
//! `{schema, TableName, CreateList}` rows, and produces a typed
//! [`Schema`] value.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::mnesia::cstruct::{Cstruct, Schema, cstruct_from_proplist};
use crate::mnesia::error::MnesiaError;

/// Parse a `schema.DAT` byte slice. Returns the typed schema.
///
/// # Errors
///
/// Returns [`MnesiaError::Schema`] when the bytes are not a valid
/// DETS v9 file, [`MnesiaError::SchemaRowShape`] when a row is not a
/// `{schema, Name, CreateList}` tuple, and
/// [`MnesiaError::CstructFieldShape`] / [`MnesiaError::CstructNoStorage`]
/// when a create-list field or storage declaration is malformed.
pub fn parse_schema(bytes: &[u8]) -> Result<Schema, MnesiaError> {
    let dets = crate::dets::parse(bytes).map_err(|source| MnesiaError::Schema { source })?;
    let capacity = (dets.header().no_objects as usize).min(bytes.len());
    let mut tables: Vec<Cstruct> = Vec::with_capacity(capacity);
    for obj in dets.objects() {
        let obj = obj.map_err(|source| MnesiaError::Schema { source })?;
        let cstruct = decode_schema_row(obj.into_object())?;
        tables.push(cstruct);
    }
    Ok(Schema { tables })
}

fn decode_schema_row(mut term: Term) -> Result<Cstruct, MnesiaError> {
    // Each row is `{schema, TableName, CreateList}`.
    let fields = match &mut term {
        Term::Tuple(fields) => std::mem::take(fields),
        _ => {
            return Err(MnesiaError::SchemaRowShape {
                detail: "row is not a tuple".to_owned(),
            });
        }
    };
    if fields.len() != 3 {
        return Err(MnesiaError::SchemaRowShape {
            detail: "row is not a 3-tuple".to_owned(),
        });
    }
    let [tag, name, proplist] = fields.try_into().expect("tuple length checked");
    match &tag {
        Term::Atom(a) if a.as_str() == "schema" => {}
        _ => {
            return Err(MnesiaError::SchemaRowShape {
                detail: "row tag is not `schema`".to_owned(),
            });
        }
    }
    let name = match &name {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(MnesiaError::SchemaRowShape {
                detail: "table name is not an atom".to_owned(),
            });
        }
    };
    let proplist = decode_proplist(proplist)?;
    cstruct_from_proplist(name, proplist)
}

fn decode_proplist(mut term: Term) -> Result<Vec<(Atom, Term)>, MnesiaError> {
    let elements = match &mut term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(MnesiaError::SchemaRowShape {
                    detail: "create-list is an improper list".to_owned(),
                });
            }
            std::mem::take(elements)
        }
        _ => {
            return Err(MnesiaError::SchemaRowShape {
                detail: "create-list is not a list".to_owned(),
            });
        }
    };
    let mut out = Vec::with_capacity(elements.len());
    for mut element in elements {
        let fields = match &mut element {
            Term::Tuple(fields) if fields.len() == 2 => std::mem::take(fields),
            _ => {
                return Err(MnesiaError::SchemaRowShape {
                    detail: "create-list element is not a 2-tuple".to_owned(),
                });
            }
        };
        let [key, value] = fields.try_into().expect("tuple length checked");
        let key = match &key {
            Term::Atom(atom) => atom.clone(),
            _ => {
                return Err(MnesiaError::SchemaRowShape {
                    detail: "create-list key is not an atom".to_owned(),
                });
            }
        };
        out.push((key, value));
    }
    Ok(out)
}
