//! `schema.DAT` parser. Reads the DETS v9 file, extracts the
//! `{schema, TableName, CreateList}` rows, and produces a typed
//! [`Schema`] value.

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::cstruct::{Cstruct, Schema, cstruct_from_proplist};
use crate::error::MnesiaError;

/// Parse a `schema.DAT` byte slice. Returns the typed schema.
pub fn parse_schema(bytes: &[u8]) -> Result<Schema, MnesiaError> {
    let dets = rizer_dets::parse(bytes).map_err(|source| MnesiaError::Schema { source })?;
    let mut tables: Vec<Cstruct> = Vec::new();
    for obj in dets.objects() {
        let obj = obj.map_err(|source| MnesiaError::Schema { source })?;
        let cstruct = decode_schema_row(&obj.object)?;
        tables.push(cstruct);
    }
    Ok(Schema { tables })
}

fn decode_schema_row(term: &Term) -> Result<Cstruct, MnesiaError> {
    // Each row is `{schema, TableName, CreateList}`.
    let fields = match term {
        Term::Tuple(fields) => fields,
        _ => {
            return Err(MnesiaError::SchemaRowShape {
                detail: "row is not a tuple",
            });
        }
    };
    if fields.len() != 3 {
        return Err(MnesiaError::SchemaRowShape {
            detail: "row is not a 3-tuple",
        });
    }
    match &fields[0] {
        Term::Atom(a) if a.as_str() == "schema" => {}
        _ => {
            return Err(MnesiaError::SchemaRowShape {
                detail: "row tag is not `schema`",
            });
        }
    }
    let name = match &fields[1] {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(MnesiaError::SchemaRowShape {
                detail: "table name is not an atom",
            });
        }
    };
    let proplist = decode_proplist(&fields[2])?;
    cstruct_from_proplist(name, &proplist)
}

fn decode_proplist(term: &Term) -> Result<Vec<(Atom, Term)>, MnesiaError> {
    let elements = match term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(MnesiaError::SchemaRowShape {
                    detail: "create-list is an improper list",
                });
            }
            elements
        }
        _ => {
            return Err(MnesiaError::SchemaRowShape {
                detail: "create-list is not a list",
            });
        }
    };
    let mut out = Vec::with_capacity(elements.len());
    for el in elements {
        match el {
            Term::Tuple(fields) if fields.len() == 2 => {
                let key = match &fields[0] {
                    Term::Atom(a) => a.clone(),
                    _ => {
                        return Err(MnesiaError::SchemaRowShape {
                            detail: "create-list key is not an atom",
                        });
                    }
                };
                out.push((key, fields[1].clone()));
            }
            _ => {
                return Err(MnesiaError::SchemaRowShape {
                    detail: "create-list element is not a 2-tuple",
                });
            }
        }
    }
    Ok(out)
}
