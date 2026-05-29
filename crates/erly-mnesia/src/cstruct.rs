//! Schema and per-table cstruct value types, plus the proplist
//! decoder that produces them from `schema.DAT` rows.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::error::MnesiaError;

/// Parsed schema. Includes the schema's own row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schema {
    /// Every table in declaration order.
    pub tables: Vec<Cstruct>,
}

impl Schema {
    /// Lookup a cstruct by name.
    pub fn get(&self, name: &Atom) -> Option<&Cstruct> {
        self.tables.iter().find(|c| &c.name == name)
    }
}

/// One table's structural definition. Mirrors mnesia's `#cstruct{}`
/// record (`mnesia.hrl:85-103`) with load-bearing fields surfaced
/// as typed values; forward-compat keys preserved in `extras`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cstruct {
    pub name: Atom,
    pub table_type: TableType,
    pub storage: Storage,
    pub keypos: u32,
    pub attributes: Vec<Atom>,
    pub record_name: Atom,
    pub index: Vec<IndexSpec>,
    /// Table load order. OTP `load_order` (default `0`); a sort key
    /// used during startup. mnesia.hrl:90, list2cs/2 default at
    /// mnesia_schema.erl:810.
    pub load_order: i64,
    /// Read/write vs read-only access. OTP `access_mode`
    /// (default `read_write`). mnesia.hrl:91, list2cs/2 at
    /// mnesia_schema.erl:811.
    pub access_mode: AccessMode,
    /// Majority-write requirement. OTP `majority` (default `false`).
    /// mnesia.hrl:92, list2cs/2 at mnesia_schema.erl:812.
    pub majority: bool,
    /// Local-content flag: when `true`, each node holds its own
    /// independent copy. OTP `local_content` (default `false`).
    /// mnesia.hrl:95, list2cs/2 at mnesia_schema.erl:813.
    pub local_content: bool,
    /// SNMP ustruct. OTP `snmp` (default `[]`). The shape is either
    /// `[]` or `[{key, Types}]` per `mnesia_snmp_hook:check_ustruct/1`
    /// (mnesia_snmp_hook.erl:38-42); surfaced verbatim as a `Term`
    /// since it is a ustruct, not a general proplist. mnesia.hrl:94.
    pub snmp: Term,
    /// User-defined properties. OTP `user_properties`, a `[Record]`
    /// list of arbitrary tuples sorted by `lists:sort/1`
    /// (mnesia_schema.erl:863); default `[]`. Surfaced verbatim as a
    /// `Term` because the elements are arbitrary records, not a fixed
    /// key/value shape. mnesia.hrl:97.
    pub user_properties: Term,
    /// Fragmentation properties. OTP `frag_properties`, a
    /// `[{Key, Val}]` proplist sorted by `lists:sort/1`
    /// (mnesia_schema.erl:864); default `[]`. Surfaced verbatim as a
    /// `Term`. mnesia.hrl:98.
    pub frag_properties: Term,
    /// Backend storage properties (ets/dets options). OTP
    /// `storage_properties`, a `[{Key, Val}]` proplist sorted by
    /// `lists:sort/1` (mnesia_schema.erl:865); default `[]`. Surfaced
    /// verbatim as a `Term`. mnesia.hrl:99.
    pub storage_properties: Term,
    pub version: Term,
    /// The cookie identifying this schema generation.
    ///
    /// OTP's actual default (when the key is absent from the proplist) is
    /// `?unique_cookie` -- a dynamic value computed at load time from
    /// `monotonic_time`, `unique_integer`, and `node()` per
    /// `mnesia.hrl:85-103`. That value cannot be reproduced at decode time,
    /// so erly uses `Atom("undefined")` as a sentinel meaning "key absent
    /// in proplist." In practice, OTP's `cs2list/1` always writes the
    /// `cookie` key for every cstruct it serialises; the sentinel only
    /// appears for corrupted or non-standard `schema.DAT` files.
    pub cookie: Term,
    /// Forward-compat extras: cstruct keys we did not recognise.
    /// Preserved verbatim.
    pub extras: Vec<(Atom, Term)>,
}

/// Mnesia table type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableType {
    Set,
    Bag,
    OrderedSet,
}

/// Table access mode. OTP `access_mode` (`mnesia.hrl:91`):
/// `read_write` (default) or `read_only`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessMode {
    ReadWrite,
    ReadOnly,
}

/// Where a table's data lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    RamCopies { nodes: Vec<Atom> },
    DiscCopies { nodes: Vec<Atom> },
    DiscOnlyCopies { nodes: Vec<Atom> },
    External { backend: Atom, nodes: Vec<Atom> },
}

/// One secondary-index declaration on a cstruct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexSpec {
    /// Position (or attribute name in newer OTP).
    pub attribute: Term,
    /// Index kind. Surfaced as raw `Term` because OTP encodes
    /// older indexes as bare positions and newer ones as
    /// `{Pos, bag | ordered}` pairs.
    pub kind: Term,
}

/// Decode a single schema row's CreateList proplist into a
/// [`Cstruct`]. The `name` argument is the table name from the
/// row's second tuple slot.
pub(crate) fn cstruct_from_proplist(
    name: Atom,
    proplist: &[(Atom, Term)],
) -> Result<Cstruct, MnesiaError> {
    let mut table_type: Option<TableType> = None;
    let mut ram_copies: Vec<Atom> = Vec::new();
    let mut disc_copies: Vec<Atom> = Vec::new();
    let mut disc_only_copies: Vec<Atom> = Vec::new();
    let mut external_copies: Vec<(Atom, Vec<Atom>)> = Vec::new();
    // Mnesia's data model fixes keypos to 2 (record name at slot 1,
    // key at slot 2). We surface it on Cstruct for consumers building
    // DETS-style readers, but it is not encoded in the proplist.
    let keypos: u32 = 2;
    // OTP default: [key, val] per mnesia_schema.erl::list2cs/2 line 807.
    let mut attributes: Vec<Atom> = vec![
        Atom::from_latin1(b"key").expect("static"),
        Atom::from_latin1(b"val").expect("static"),
    ];
    let mut record_name: Option<Atom> = None;
    let mut index: Vec<IndexSpec> = Vec::new();
    // OTP defaults per list2cs/2 (mnesia_schema.erl:810-865).
    let mut load_order: i64 = 0;
    let mut access_mode: AccessMode = AccessMode::ReadWrite;
    let mut majority: bool = false;
    let mut local_content: bool = false;
    let mut snmp: Term = Term::Nil;
    let mut user_properties: Term = Term::Nil;
    let mut frag_properties: Term = Term::Nil;
    let mut storage_properties: Term = Term::Nil;
    // OTP default: {{2,0},[]} per mnesia_schema.erl::list2cs/2 line 816.
    let mut version: Term = Term::Tuple(vec![
        Term::Tuple(vec![Term::SmallInteger(2), Term::SmallInteger(0)]),
        Term::Nil,
    ]);
    // OTP default is ?unique_cookie (dynamic; cannot reproduce at decode
    // time). Atom("undefined") is the sentinel for "key absent in proplist."
    // See the field doc comment on Cstruct::cookie for details.
    let mut cookie: Term = Term::Atom(Atom::from_latin1(b"undefined").expect("static"));
    let mut extras: Vec<(Atom, Term)> = Vec::new();

    for (key, val) in proplist {
        match key.as_str() {
            "type" => {
                table_type = Some(decode_table_type(val)?);
            }
            "ram_copies" => {
                ram_copies = decode_atom_list(val, "ram_copies")?;
            }
            "disc_copies" => {
                disc_copies = decode_atom_list(val, "disc_copies")?;
            }
            "disc_only_copies" => {
                disc_only_copies = decode_atom_list(val, "disc_only_copies")?;
            }
            "external_copies" => {
                external_copies = decode_external_copies(val)?;
            }
            "attributes" => {
                attributes = decode_atom_list(val, "attributes")?;
            }
            "record_name" => {
                record_name = Some(decode_atom(val, "record_name")?);
            }
            "index" => {
                index = decode_index_list(val)?;
            }
            "load_order" => {
                load_order = decode_integer(val, "load_order")?;
            }
            "access_mode" => {
                access_mode = decode_access_mode(val)?;
            }
            "majority" => {
                majority = decode_bool(val, "majority")?;
            }
            "local_content" => {
                local_content = decode_bool(val, "local_content")?;
            }
            "snmp" => {
                snmp = val.clone();
            }
            "user_properties" => {
                user_properties = val.clone();
            }
            "frag_properties" => {
                frag_properties = val.clone();
            }
            "storage_properties" => {
                storage_properties = val.clone();
            }
            "version" => {
                version = val.clone();
            }
            "cookie" => {
                cookie = val.clone();
            }
            "name" => {
                // Mirror of the table-name; we already have it
                // from the row's second slot. Skip.
            }
            _ => {
                extras.push((key.clone(), val.clone()));
            }
        }
    }

    let table_type = table_type.ok_or(MnesiaError::CstructFieldShape {
        key: "type",
        detail: "missing".into(),
    })?;

    let storage = dominant_storage(
        &name,
        ram_copies,
        disc_copies,
        disc_only_copies,
        external_copies,
    )?;

    let record_name = record_name.unwrap_or_else(|| name.clone());

    Ok(Cstruct {
        name,
        table_type,
        storage,
        keypos,
        attributes,
        record_name,
        index,
        load_order,
        access_mode,
        majority,
        local_content,
        snmp,
        user_properties,
        frag_properties,
        storage_properties,
        version,
        cookie,
        extras,
    })
}

fn decode_table_type(term: &Term) -> Result<TableType, MnesiaError> {
    let atom = decode_atom(term, "type")?;
    match atom.as_str() {
        "set" => Ok(TableType::Set),
        "bag" => Ok(TableType::Bag),
        "ordered_set" => Ok(TableType::OrderedSet),
        other => Err(MnesiaError::CstructFieldShape {
            key: "type",
            detail: format!("unknown table type `{other}`"),
        }),
    }
}

fn decode_atom(term: &Term, key: &'static str) -> Result<Atom, MnesiaError> {
    match term {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(MnesiaError::CstructFieldShape {
            key,
            detail: format!("expected atom, got {}", term_kind(other)),
        }),
    }
}

fn decode_integer(term: &Term, key: &'static str) -> Result<i64, MnesiaError> {
    match term {
        Term::SmallInteger(n) => Ok(i64::from(*n)),
        Term::Integer(n) => Ok(i64::from(*n)),
        // A mnesia load_order is a small startup sort key; a value that
        // only fits in a BigInt is not a shape OTP produces here. Fail
        // loud rather than fabricate a truncated value.
        Term::BigInt(_) => Err(MnesiaError::CstructFieldShape {
            key,
            detail: "integer out of supported range (bignum)".into(),
        }),
        other => Err(MnesiaError::CstructFieldShape {
            key,
            detail: format!("expected integer, got {}", term_kind(other)),
        }),
    }
}

fn decode_bool(term: &Term, key: &'static str) -> Result<bool, MnesiaError> {
    let atom = decode_atom(term, key)?;
    match atom.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(MnesiaError::CstructFieldShape {
            key,
            detail: format!("expected boolean atom `true`/`false`, got `{other}`"),
        }),
    }
}

fn decode_access_mode(term: &Term) -> Result<AccessMode, MnesiaError> {
    let atom = decode_atom(term, "access_mode")?;
    match atom.as_str() {
        "read_write" => Ok(AccessMode::ReadWrite),
        "read_only" => Ok(AccessMode::ReadOnly),
        other => Err(MnesiaError::CstructFieldShape {
            key: "access_mode",
            detail: format!("expected `read_write`/`read_only`, got `{other}`"),
        }),
    }
}

fn decode_atom_list(term: &Term, key: &'static str) -> Result<Vec<Atom>, MnesiaError> {
    let elements = match term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(MnesiaError::CstructFieldShape {
                    key,
                    detail: "improper list".into(),
                });
            }
            elements
        }
        other => {
            return Err(MnesiaError::CstructFieldShape {
                key,
                detail: format!("expected list, got {}", term_kind(other)),
            });
        }
    };
    let mut out = Vec::with_capacity(elements.len());
    for el in elements {
        match el {
            Term::Atom(a) => out.push(a.clone()),
            other => {
                return Err(MnesiaError::CstructFieldShape {
                    key,
                    detail: format!("list element is not an atom: {}", term_kind(other)),
                });
            }
        }
    }
    Ok(out)
}

fn decode_external_copies(term: &Term) -> Result<Vec<(Atom, Vec<Atom>)>, MnesiaError> {
    // `external_copies` is `[]` or a list of `{Backend, [Node]}` pairs.
    let elements = match term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(MnesiaError::CstructFieldShape {
                    key: "external_copies",
                    detail: "improper list".into(),
                });
            }
            elements
        }
        other => {
            return Err(MnesiaError::CstructFieldShape {
                key: "external_copies",
                detail: format!("expected list, got {}", term_kind(other)),
            });
        }
    };
    let mut out = Vec::with_capacity(elements.len());
    for el in elements {
        match el {
            Term::Tuple(fields) if fields.len() == 2 => {
                let backend = decode_atom(&fields[0], "external_copies")?;
                let nodes = decode_atom_list(&fields[1], "external_copies")?;
                out.push((backend, nodes));
            }
            other => {
                return Err(MnesiaError::CstructFieldShape {
                    key: "external_copies",
                    detail: format!(
                        "expected `{{Backend, [Node]}}` pair, got {}",
                        term_kind(other)
                    ),
                });
            }
        }
    }
    Ok(out)
}

fn decode_index_list(term: &Term) -> Result<Vec<IndexSpec>, MnesiaError> {
    let elements = match term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(MnesiaError::CstructFieldShape {
                    key: "index",
                    detail: "improper list".into(),
                });
            }
            elements
        }
        other => {
            return Err(MnesiaError::CstructFieldShape {
                key: "index",
                detail: format!("expected list, got {}", term_kind(other)),
            });
        }
    };
    let mut out = Vec::with_capacity(elements.len());
    for el in elements {
        // OTP's `expand_index_attrs` (mnesia_schema.erl:1034-1043)
        // recognises exactly three shapes and aborts on anything else:
        //   1. bare integer or atom  -> {attr_to_pos(P), Preferred}
        //   2. single-atom tuple {A} -> {{A}, Preferred}
        //   3. 2-tuple {P, Type}     -> {attr_to_pos(P), Type}
        // Erly maps those to IndexSpec { attribute, kind } where kind
        // is the caller-supplied `Preferred` sentinel (the atom
        // `ordered`, as written by `cs2list/1` at mnesia_schema.erl:771)
        // for shapes 1 and 2, and the explicit Type for shape 3.
        // Any other shape is a format error; fail loud.
        let preferred = Term::Atom(Atom::from_latin1(b"ordered").expect("static"));
        let spec = match el {
            // Shape 3: {P, Type} 2-tuple.
            Term::Tuple(fields) if fields.len() == 2 => IndexSpec {
                attribute: fields[0].clone(),
                kind: fields[1].clone(),
            },
            // Shape 2: single-atom tuple {A}.
            Term::Tuple(fields) if fields.len() == 1 => {
                if !matches!(fields[0], Term::Atom(_)) {
                    return Err(MnesiaError::CstructFieldShape {
                        key: "index",
                        detail: format!(
                            "single-element index tuple must contain an atom, got {}",
                            term_kind(&fields[0])
                        ),
                    });
                }
                IndexSpec {
                    attribute: el.clone(),
                    kind: preferred,
                }
            }
            // Shape 1: bare integer.
            Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => IndexSpec {
                attribute: el.clone(),
                kind: preferred,
            },
            // Shape 1: bare atom.
            Term::Atom(_) => IndexSpec {
                attribute: el.clone(),
                kind: preferred,
            },
            // Any other shape (mnesia:abort in OTP).
            other => {
                return Err(MnesiaError::CstructFieldShape {
                    key: "index",
                    detail: format!(
                        "unrecognised index entry shape: {}; expected integer, atom, \
                         single-atom tuple, or 2-tuple",
                        term_kind(other)
                    ),
                });
            }
        };
        out.push(spec);
    }
    Ok(out)
}

/// Select the dominant storage class from the four node lists.
///
/// Mnesia concatenates all storage node lists without enforcing
/// mutual exclusivity (`mnesia_schema.erl:1256-1262`: `Ram ++
/// Disc ++ DiscOnly ++ Ext`). A table can legitimately have
/// `ram_copies=[A]` and `disc_copies=[B]`. This function picks
/// the highest-priority non-empty class matching OTP's
/// `cs_to_storage_type/2` check order (`mnesia_lib.erl:344-348`
/// via `search_key/2` at `:377-380`): `disc_copies` ->
/// `ram_copies` -> `disc_only_copies` -> `external_copies`.
/// Lower-priority non-empty lists are discarded. The
/// simplification is sufficient for single-node and
/// homogeneous-cluster schemas but does not model per-node
/// mixed-storage configurations.
fn dominant_storage(
    name: &Atom,
    ram_copies: Vec<Atom>,
    disc_copies: Vec<Atom>,
    disc_only_copies: Vec<Atom>,
    external_copies: Vec<(Atom, Vec<Atom>)>,
) -> Result<Storage, MnesiaError> {
    if !disc_copies.is_empty() {
        return Ok(Storage::DiscCopies { nodes: disc_copies });
    }
    if !ram_copies.is_empty() {
        return Ok(Storage::RamCopies { nodes: ram_copies });
    }
    if !disc_only_copies.is_empty() {
        return Ok(Storage::DiscOnlyCopies {
            nodes: disc_only_copies,
        });
    }
    if let Some((backend, nodes)) = external_copies.into_iter().next() {
        return Ok(Storage::External { backend, nodes });
    }
    Err(MnesiaError::CstructNoStorage { name: name.clone() })
}

fn term_kind(term: &Term) -> &'static str {
    match term {
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => "integer",
        Term::Float(_) => "float",
        Term::Atom(_) => "atom",
        Term::Tuple(_) => "tuple",
        Term::Nil => "nil",
        Term::List { .. } => "list",
        Term::Binary(_) => "binary",
        Term::BitBinary(_) => "bit-binary",
        Term::Map(_) => "map",
        Term::NativeRecord(_) => "native-record",
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "fun",
        // Distribution-layer artifact: erly_etf::decode rejects tag 82 with
        // UnknownTag, so this variant cannot appear in cstruct records.
        Term::AtomCacheRef(_) => {
            unreachable!("Term::AtomCacheRef in Mnesia cstruct")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        s.parse().unwrap()
    }

    // OTP's cs_to_storage_type/2 priority: disc_copies > ram_copies
    // > disc_only_copies > external.  When a table has both
    // disc_copies and ram_copies populated, dominant_storage must
    // return DiscCopies, not RamCopies.
    #[test]
    fn dominant_storage_disc_copies_beats_ram_copies() {
        let result = dominant_storage(
            &atom("t"),
            vec![atom("b@host")], // ram_copies
            vec![atom("a@host")], // disc_copies
            vec![],
            vec![],
        )
        .expect("should pick a storage");
        assert!(
            matches!(result, Storage::DiscCopies { .. }),
            "expected DiscCopies (OTP priority), got {result:?}"
        );
    }

    // disc_only_copies is lower priority than disc_copies.
    #[test]
    fn dominant_storage_disc_copies_beats_disc_only_copies() {
        let result = dominant_storage(
            &atom("t"),
            vec![],
            vec![atom("a@host")], // disc_copies
            vec![atom("b@host")], // disc_only_copies
            vec![],
        )
        .expect("should pick a storage");
        assert!(
            matches!(result, Storage::DiscCopies { .. }),
            "expected DiscCopies, got {result:?}"
        );
    }

    // ram_copies is higher priority than disc_only_copies.
    #[test]
    fn dominant_storage_ram_copies_beats_disc_only_copies() {
        let result = dominant_storage(
            &atom("t"),
            vec![atom("a@host")], // ram_copies
            vec![],
            vec![atom("b@host")], // disc_only_copies
            vec![],
        )
        .expect("should pick a storage");
        assert!(
            matches!(result, Storage::RamCopies { .. }),
            "expected RamCopies, got {result:?}"
        );
    }

    // external_copies is the lowest priority (checked last).
    #[test]
    fn dominant_storage_disc_copies_beats_external() {
        let result = dominant_storage(
            &atom("t"),
            vec![],
            vec![atom("a@host")], // disc_copies
            vec![],
            vec![(atom("my_backend"), vec![atom("b@host")])], // external
        )
        .expect("should pick a storage");
        assert!(
            matches!(result, Storage::DiscCopies { .. }),
            "expected DiscCopies, got {result:?}"
        );
    }

    // ----- decode_index_list ------------------------------------------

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

    // OTP's expand_index_attrs (mnesia_schema.erl:1034-1043) accepts:
    //   - bare integer
    //   - bare atom
    //   - single-atom tuple {A}
    //   - {P, Type} 2-tuple
    // Anything else calls mnesia:abort. decode_index_list must produce
    // Err for shapes OTP would reject.

    #[test]
    fn decode_index_list_accepts_2_tuple() {
        let input = list_of(vec![Term::Tuple(vec![
            Term::SmallInteger(3),
            Term::Atom(atom("ordered")),
        ])]);
        let result = decode_index_list(&input).expect("2-tuple is valid");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].attribute, Term::SmallInteger(3));
    }

    #[test]
    fn decode_index_list_accepts_bare_integer() {
        let input = list_of(vec![Term::SmallInteger(3)]);
        let result = decode_index_list(&input).expect("bare integer is valid");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].attribute, Term::SmallInteger(3));
    }

    #[test]
    fn decode_index_list_accepts_bare_atom() {
        let input = list_of(vec![Term::Atom(atom("email"))]);
        let result = decode_index_list(&input).expect("bare atom is valid");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].attribute, Term::Atom(atom("email")));
    }

    #[test]
    fn decode_index_list_accepts_single_atom_tuple() {
        let input = list_of(vec![Term::Tuple(vec![Term::Atom(atom("email"))])]);
        let result = decode_index_list(&input).expect("single-atom tuple is valid");
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].attribute,
            Term::Tuple(vec![Term::Atom(atom("email"))])
        );
    }

    // A 3-tuple is not a recognised OTP shape; must produce Err.
    #[test]
    fn decode_index_list_rejects_3_tuple() {
        let input = list_of(vec![Term::Tuple(vec![
            Term::SmallInteger(3),
            Term::Atom(atom("ordered")),
            Term::Atom(atom("extra")),
        ])]);
        let err = decode_index_list(&input).expect_err("3-tuple must fail");
        assert!(
            matches!(err, MnesiaError::CstructFieldShape { key: "index", .. }),
            "expected CstructFieldShape for index, got {err:?}"
        );
    }

    // A bare binary is not a recognised OTP shape; must produce Err.
    #[test]
    fn decode_index_list_rejects_bare_binary() {
        let input = list_of(vec![Term::Binary(b"bad".to_vec())]);
        let err = decode_index_list(&input).expect_err("bare binary must fail");
        assert!(
            matches!(err, MnesiaError::CstructFieldShape { key: "index", .. }),
            "expected CstructFieldShape for index, got {err:?}"
        );
    }

    // A single-element tuple containing a non-atom must be rejected.
    #[test]
    fn decode_index_list_rejects_single_int_tuple() {
        let input = list_of(vec![Term::Tuple(vec![Term::SmallInteger(3)])]);
        let err = decode_index_list(&input).expect_err("single-int tuple must fail");
        assert!(
            matches!(err, MnesiaError::CstructFieldShape { key: "index", .. }),
            "expected CstructFieldShape for index, got {err:?}"
        );
    }

    // ----- cstruct_from_proplist defaults ---------------------------------

    /// Minimal valid proplist: just `type` + one storage key so
    /// `cstruct_from_proplist` can succeed. The three keys under test
    /// (version, attributes, cookie) are deliberately omitted.
    fn minimal_proplist() -> Vec<(Atom, Term)> {
        vec![
            (atom("type"), Term::Atom(atom("set"))),
            (
                atom("ram_copies"),
                Term::List {
                    elements: vec![Term::Atom(atom("nonode@nohost"))],
                    tail: Box::new(Term::Nil),
                },
            ),
        ]
    }

    // OTP's list2cs/2 (mnesia_schema.erl:816) defaults version to
    // {{2,0},[]} when the key is absent from the proplist.
    #[test]
    fn cstruct_absent_version_defaults_to_otp_version_tuple() {
        let cs = cstruct_from_proplist(atom("t"), &minimal_proplist())
            .expect("minimal proplist is valid");
        let expected = Term::Tuple(vec![
            Term::Tuple(vec![Term::SmallInteger(2), Term::SmallInteger(0)]),
            Term::Nil,
        ]);
        assert_eq!(
            cs.version, expected,
            "absent version must default to {{{{2,0}},[]}} per OTP list2cs/2"
        );
    }

    // OTP's list2cs/2 (mnesia_schema.erl:807) defaults attributes to
    // [key, val] when the key is absent from the proplist.
    #[test]
    fn cstruct_absent_attributes_defaults_to_key_val() {
        let cs = cstruct_from_proplist(atom("t"), &minimal_proplist())
            .expect("minimal proplist is valid");
        assert_eq!(
            cs.attributes,
            vec![atom("key"), atom("val")],
            "absent attributes must default to [key, val] per OTP list2cs/2"
        );
    }

    // ----- F-0002: well-known typed fields --------------------------------

    fn list_of_pairs(pairs: Vec<(Term, Term)>) -> Term {
        list_of(
            pairs
                .into_iter()
                .map(|(k, v)| Term::Tuple(vec![k, v]))
                .collect(),
        )
    }

    // The 8 well-known OTP cstruct fields (load_order, access_mode,
    // majority, snmp, local_content, user_properties, frag_properties,
    // storage_properties) must surface as typed fields, NOT be buried in
    // the untyped `extras` catch-all. Before this fix every one fell into
    // `_ => extras.push(...)`.
    #[test]
    fn cstruct_surfaces_well_known_fields_typed() {
        let snmp = list_of_pairs(vec![(Term::Atom(atom("key")), Term::Atom(atom("integer")))]);
        let user_props =
            list_of_pairs(vec![(Term::Atom(atom("owner")), Term::Atom(atom("alice")))]);
        let frag = list_of_pairs(vec![(
            Term::Atom(atom("n_fragments")),
            Term::SmallInteger(4),
        )]);
        let storage = list_of_pairs(vec![(Term::Atom(atom("ets")), Term::Nil)]);

        let mut props = minimal_proplist();
        props.push((atom("load_order"), Term::SmallInteger(7)));
        props.push((atom("access_mode"), Term::Atom(atom("read_only"))));
        props.push((atom("majority"), Term::Atom(atom("true"))));
        props.push((atom("local_content"), Term::Atom(atom("true"))));
        props.push((atom("snmp"), snmp.clone()));
        props.push((atom("user_properties"), user_props.clone()));
        props.push((atom("frag_properties"), frag.clone()));
        props.push((atom("storage_properties"), storage.clone()));

        let cs = cstruct_from_proplist(atom("t"), &props).expect("valid proplist");

        assert_eq!(cs.load_order, 7);
        assert_eq!(cs.access_mode, AccessMode::ReadOnly);
        assert!(cs.majority);
        assert!(cs.local_content);
        assert_eq!(cs.snmp, snmp);
        assert_eq!(cs.user_properties, user_props);
        assert_eq!(cs.frag_properties, frag);
        assert_eq!(cs.storage_properties, storage);
        // None of the eight leaked into extras.
        for (k, _) in &cs.extras {
            assert!(
                ![
                    "load_order",
                    "access_mode",
                    "majority",
                    "snmp",
                    "local_content",
                    "user_properties",
                    "frag_properties",
                    "storage_properties",
                ]
                .contains(&k.as_str()),
                "well-known field `{}` leaked into extras",
                k.as_str()
            );
        }
    }

    // Absent well-known fields default to the OTP list2cs/2 values
    // (mnesia_schema.erl:810-865): load_order=0, access_mode=read_write,
    // majority=false, local_content=false, snmp/user/frag/storage=[].
    #[test]
    fn cstruct_well_known_fields_default_when_absent() {
        let cs = cstruct_from_proplist(atom("t"), &minimal_proplist()).expect("valid");
        assert_eq!(cs.load_order, 0);
        assert_eq!(cs.access_mode, AccessMode::ReadWrite);
        assert!(!cs.majority);
        assert!(!cs.local_content);
        assert_eq!(cs.snmp, Term::Nil);
        assert_eq!(cs.user_properties, Term::Nil);
        assert_eq!(cs.frag_properties, Term::Nil);
        assert_eq!(cs.storage_properties, Term::Nil);
    }

    // access_mode only accepts read_write / read_only; anything else is a
    // typed format error, never a silent fallback.
    #[test]
    fn cstruct_rejects_unknown_access_mode() {
        let mut props = minimal_proplist();
        props.push((atom("access_mode"), Term::Atom(atom("sideways"))));
        let err = cstruct_from_proplist(atom("t"), &props).expect_err("must fail");
        assert!(
            matches!(
                err,
                MnesiaError::CstructFieldShape {
                    key: "access_mode",
                    ..
                }
            ),
            "expected access_mode shape error, got {err:?}"
        );
    }

    // majority is a boolean atom; a non-boolean is a typed error.
    #[test]
    fn cstruct_rejects_non_boolean_majority() {
        let mut props = minimal_proplist();
        props.push((atom("majority"), Term::SmallInteger(1)));
        let err = cstruct_from_proplist(atom("t"), &props).expect_err("must fail");
        assert!(
            matches!(
                err,
                MnesiaError::CstructFieldShape {
                    key: "majority",
                    ..
                }
            ),
            "expected majority shape error, got {err:?}"
        );
    }

    // load_order must be an integer; a bignum is out of supported range.
    #[test]
    fn cstruct_rejects_non_integer_load_order() {
        let mut props = minimal_proplist();
        props.push((atom("load_order"), Term::Atom(atom("first"))));
        let err = cstruct_from_proplist(atom("t"), &props).expect_err("must fail");
        assert!(
            matches!(
                err,
                MnesiaError::CstructFieldShape {
                    key: "load_order",
                    ..
                }
            ),
            "expected load_order shape error, got {err:?}"
        );
    }

    // OTP's ?unique_cookie default is dynamic and cannot be reproduced at
    // decode time. Atom("undefined") is the documented sentinel for "key
    // absent in proplist." Pin it so future changes are deliberate.
    #[test]
    fn cstruct_absent_cookie_is_undefined_sentinel() {
        let cs = cstruct_from_proplist(atom("t"), &minimal_proplist())
            .expect("minimal proplist is valid");
        assert_eq!(
            cs.cookie,
            Term::Atom(atom("undefined")),
            "absent cookie must be the Atom(undefined) sentinel; \
             see Cstruct::cookie doc for why"
        );
    }
}
