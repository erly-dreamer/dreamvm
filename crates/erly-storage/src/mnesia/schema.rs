//! `schema.DAT` parser. Reads the DETS v9 file, extracts the
//! `{schema, TableName, CreateList}` rows, and produces a typed
//! [`Schema`] value.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::mnesia::cstruct::{Schema, cstruct_from_proplist_with_backends};
use crate::mnesia::error::MnesiaError;

/// Parse a `schema.DAT` byte slice. Returns the typed schema.
///
/// # Errors
///
/// Returns [`MnesiaError::Schema`] when the bytes are not a valid
/// DETS v9 file, [`MnesiaError::SchemaTableShape`] when the file is not a
/// `set` keyed on element 2, [`MnesiaError::SchemaRowShape`] when a row is not a
/// `{schema, Name, CreateList}` tuple, and
/// [`MnesiaError::CstructFieldShape`] / [`MnesiaError::CstructNoStorage`]
/// when a create-list field or storage declaration is malformed.
pub fn parse_schema(bytes: &[u8]) -> Result<Schema, MnesiaError> {
    let dets = crate::dets::parse(bytes).map_err(|source| MnesiaError::Schema { source })?;
    let header = dets.header();
    if header.table_type != crate::dets::TableType::Set || header.keypos != 2 {
        return Err(MnesiaError::SchemaTableShape {
            table_type: header.table_type,
            keypos: header.keypos,
        });
    }
    let capacity = (dets.header().no_objects as usize).min(bytes.len());
    let mut raw_rows: Vec<(Atom, Vec<(Atom, Term)>)> = Vec::with_capacity(capacity);
    for obj in dets.objects() {
        let obj = obj.map_err(|source| MnesiaError::Schema { source })?;
        raw_rows.push(decode_schema_row(obj.into_object())?);
    }
    build_schema(raw_rows)
}

fn build_schema(raw_rows: Vec<(Atom, Vec<(Atom, Term)>)>) -> Result<Schema, MnesiaError> {
    let ext_backends = raw_rows
        .iter()
        .find(|(name, _)| name.as_str() == "schema")
        .map(|(_, proplist)| extract_external_backend_aliases(proplist))
        .unwrap_or_default();

    let mut tables = Vec::with_capacity(raw_rows.len());
    for (name, proplist) in raw_rows {
        tables.push(cstruct_from_proplist_with_backends(
            name,
            proplist,
            &ext_backends,
        )?);
    }
    Ok(Schema { tables })
}

/// Extract registered external backend aliases from the `schema` row's
/// `user_properties` (`{mnesia_backend_types, [{Alias, Mod}, ...]}`).
fn extract_external_backend_aliases(schema_proplist: &[(Atom, Term)]) -> Vec<Atom> {
    let Some((_, user_props)) = schema_proplist
        .iter()
        .find(|(k, _)| k.as_str() == "user_properties")
    else {
        return Vec::new();
    };
    let Term::List { elements, tail } = user_props else {
        return Vec::new();
    };
    if !matches!(tail.as_ref(), Term::Nil) {
        return Vec::new();
    }
    for prop in elements {
        let Term::Tuple(fields) = prop else {
            continue;
        };
        if fields.len() != 2 {
            continue;
        }
        let Term::Atom(key) = &fields[0] else {
            continue;
        };
        if key.as_str() != "mnesia_backend_types" {
            continue;
        }
        let Term::List {
            elements: types,
            tail: types_tail,
        } = &fields[1]
        else {
            return Vec::new();
        };
        if !matches!(types_tail.as_ref(), Term::Nil) {
            return Vec::new();
        }
        return types
            .iter()
            .filter_map(|entry| match entry {
                Term::Tuple(pair) if pair.len() == 2 => match &pair[0] {
                    Term::Atom(alias) => Some(alias.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
    }
    Vec::new()
}

fn decode_schema_row(mut term: Term) -> Result<(Atom, Vec<(Atom, Term)>), MnesiaError> {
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
    Ok((name, proplist))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mnesia::Storage;

    fn list_of(elements: Vec<Term>) -> Term {
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }

    #[test]
    fn build_schema_decodes_registered_external_backend_aliases() {
        let schema_row = (
            Atom::known("schema"),
            vec![
                (Atom::known("type"), Term::Atom(Atom::known("set"))),
                (
                    Atom::known("disc_copies"),
                    list_of(vec![Term::Atom(Atom::known("nonode@nohost"))]),
                ),
                (
                    Atom::known("user_properties"),
                    list_of(vec![Term::Tuple(vec![
                        Term::Atom(Atom::known("mnesia_backend_types")),
                        list_of(vec![Term::Tuple(vec![
                            Term::Atom(Atom::known("leveldb_copies")),
                            Term::Atom(Atom::known("mnesia_eleveldb")),
                        ])]),
                    ])]),
                ),
            ],
        );
        let ext_row = (
            Atom::known("ext_tab"),
            vec![
                (Atom::known("type"), Term::Atom(Atom::known("set"))),
                (
                    Atom::known("leveldb_copies"),
                    list_of(vec![Term::Atom(Atom::known("nonode@nohost"))]),
                ),
            ],
        );

        let schema = build_schema(vec![ext_row, schema_row]).expect("schema decodes");
        let ext_tab = schema
            .get(&Atom::known("ext_tab"))
            .expect("ext_tab present");
        assert_eq!(
            ext_tab.storage,
            Storage::External {
                backend: Atom::known("leveldb_copies"),
                nodes: vec![Atom::known("nonode@nohost")],
            }
        );
        assert_eq!(
            ext_tab.storage_for_node(&Atom::known("nonode@nohost")),
            Some(Storage::External {
                backend: Atom::known("leveldb_copies"),
                nodes: vec![Atom::known("nonode@nohost")],
            })
        );
        assert!(
            !ext_tab
                .extras
                .iter()
                .any(|(k, _)| k.as_str() == "leveldb_copies"),
            "registered backend alias must not fall into extras"
        );
    }
}
