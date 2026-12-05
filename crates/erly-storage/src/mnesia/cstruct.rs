//! Schema and per-table cstruct value types, plus the proplist
//! decoder that produces them from `schema.DAT` rows.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::mnesia::error::MnesiaError;

/// Parsed schema: every table row found in the source `schema.DAT`,
/// including the schema's own `schema` row when the file carries one
/// (ordinary producer files do; the parser does not require it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schema {
    /// Every table row, in `DetsFile::objects` traversal order of the
    /// source `schema.DAT` (DETS slot order, not the order tables
    /// were declared in mnesia).
    pub tables: Vec<Cstruct>,
}

impl Schema {
    /// Lookup a cstruct by name.
    pub fn get(&self, name: &Atom) -> Option<&Cstruct> {
        self.tables.iter().find(|c| &c.name == name)
    }
}

/// One table's structural definition. Mirrors mnesia's `#cstruct{}`
/// record (`mnesia.hrl:85-103`), surfacing the well-known fields as
/// typed values; unrecognised keys are preserved in `extras`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cstruct {
    pub name: Atom,
    pub table_type: TableType,
    /// Table-level *dominant* storage class (first non-empty list in
    /// OTP's `cs_to_storage_type/2` priority order). A lossy
    /// convenience for the common homogeneous case; the offline
    /// directory reader additionally probes which member files the
    /// directory actually holds before consulting this class, and for
    /// heterogeneous clusters use [`Cstruct::storage_for_node`], which
    /// reads the full [`StorageLayout`].
    pub storage: Storage,
    /// Every per-class node list, retained verbatim. Drives
    /// [`Cstruct::storage_for_node`].
    pub storage_layout: StorageLayout,
    pub keypos: u32,
    pub attributes: Vec<Atom>,
    pub record_name: Atom,
    pub index: Vec<IndexSpec>,
    /// Table load order. OTP `load_order` (default `0`); a sort key
    /// used during startup. mnesia.hrl:91, list2cs/2 default at
    /// mnesia_schema.erl:809.
    pub load_order: i64,
    /// Read/write vs read-only access. OTP `access_mode`
    /// (default `read_write`). mnesia.hrl:92, list2cs/2 at
    /// mnesia_schema.erl:810.
    pub access_mode: AccessMode,
    /// Majority-write requirement. OTP `majority` (default `false`).
    /// mnesia.hrl:93, list2cs/2 at mnesia_schema.erl:811.
    pub majority: bool,
    /// Local-content flag: when `true`, each node holds its own
    /// independent copy. OTP `local_content` (default `false`).
    /// mnesia.hrl:96, list2cs/2 at mnesia_schema.erl:805.
    pub local_content: bool,
    /// SNMP ustruct. OTP `snmp` (default `[]`). The shape is either
    /// `[]` or `[{key, Types}]` per `mnesia_snmp_hook:check_ustruct/1`
    /// (mnesia_snmp_hook.erl:38-42); surfaced verbatim as a `Term`
    /// since it is a ustruct, not a general proplist. mnesia.hrl:95.
    pub snmp: Term,
    /// User-defined properties. OTP `user_properties`, a `[Record]`
    /// list of arbitrary tuples sorted by `lists:sort/1`
    /// (mnesia_schema.erl:875); default `[]`. Surfaced verbatim as a
    /// `Term` because the elements are arbitrary records, not a fixed
    /// key/value shape. mnesia.hrl:99.
    pub user_properties: Term,
    /// Fragmentation properties. OTP `frag_properties`, a
    /// `[{Key, Val}]` proplist sorted by `lists:sort/1`
    /// (mnesia_schema.erl:876); default `[]`. Surfaced verbatim as a
    /// `Term`. mnesia.hrl:100.
    pub frag_properties: Term,
    /// Backend storage properties (ets/dets options). OTP
    /// `storage_properties`, a `[{Key, Val}]` proplist sorted by
    /// `lists:sort/1` (mnesia_schema.erl:877); default `[]`. Surfaced
    /// verbatim as a `Term`. mnesia.hrl:101.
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

impl Cstruct {
    /// Classify a single node's storage for this table, mirroring
    /// OTP's `mnesia_lib:cs_to_storage_type(Node, Cs)`
    /// (`mnesia_lib.erl:344-348`).
    ///
    /// OTP checks the lists in priority order -- `disc_copies`,
    /// `ram_copies`, `disc_only_copies`, then each external backend
    /// (`wrap_external/1` at `mnesia_lib.erl:368-369`) -- and returns
    /// the first whose node list contains `node` (`search_key/2`,
    /// `mnesia_lib.erl:377-380`, via `lists:member/2`). A node that
    /// holds no replica yields `None` (OTP's `unknown`).
    ///
    /// Unlike [`Cstruct::storage`], this answers correctly for
    /// heterogeneous clusters (e.g. `ram_copies=[a@h]`,
    /// `disc_copies=[b@h]` classifies `b@h` as disc and `a@h` as ram)
    /// and reaches every declared external backend.
    pub fn storage_for_node(&self, node: &Atom) -> Option<Storage> {
        let layout = &self.storage_layout;
        if layout.disc_copies.contains(node) {
            return Some(Storage::DiscCopies {
                nodes: layout.disc_copies.clone(),
            });
        }
        if layout.ram_copies.contains(node) {
            return Some(Storage::RamCopies {
                nodes: layout.ram_copies.clone(),
            });
        }
        if layout.disc_only_copies.contains(node) {
            return Some(Storage::DiscOnlyCopies {
                nodes: layout.disc_only_copies.clone(),
            });
        }
        for (backend, nodes) in &layout.external_copies {
            if nodes.contains(node) {
                return Some(Storage::External {
                    backend: backend.clone(),
                    nodes: nodes.clone(),
                });
            }
        }
        None
    }
}

/// Mnesia table type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableType {
    Set,
    Bag,
    OrderedSet,
}

/// Table access mode. OTP `access_mode` (`mnesia.hrl:92`):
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

/// The full set of per-class node lists for one table, retained
/// verbatim from the cstruct proplist.
///
/// Mnesia concatenates the storage node lists and rejects any node
/// that appears in more than one class (`mnesia_schema.erl:1266-1275`),
/// so each node holds at most one replica class; distinct nodes can
/// still hold different classes (`ram_copies=[a@h]`,
/// `disc_copies=[b@h]`). [`Cstruct::storage`] reports a single
/// table-level *dominant* class for the common homogeneous case;
/// this layout retains every list so [`Cstruct::storage_for_node`]
/// can answer the per-node question without loss.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StorageLayout {
    pub ram_copies: Vec<Atom>,
    pub disc_copies: Vec<Atom>,
    pub disc_only_copies: Vec<Atom>,
    /// External backends as `[(Alias, [Node])]`, preserving every
    /// `{Backend, [Node]}` entry (a table may declare more than
    /// one external backend).
    pub external_copies: Vec<(Atom, Vec<Atom>)>,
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
/// [`Cstruct`], resolving any registered external backend aliases.
pub(crate) fn cstruct_from_proplist_with_backends(
    name: Atom,
    proplist: Vec<(Atom, Term)>,
    ext_backends: &[Atom],
) -> Result<Cstruct, MnesiaError> {
    let mut table_type: Option<TableType> = None;
    let mut ram_copies: Option<Vec<Atom>> = None;
    let mut disc_copies: Option<Vec<Atom>> = None;
    let mut disc_only_copies: Option<Vec<Atom>> = None;
    let mut external_copies_prop: Option<Vec<(Atom, Vec<Atom>)>> = None;
    let mut alias_copies: Vec<(Atom, Vec<Atom>)> = Vec::new();
    let mut seen_name = false;
    // Mnesia's data model fixes keypos to 2 (record name at slot 1,
    // key at slot 2). We surface it on Cstruct for callers building
    // DETS-style readers, but it is not encoded in the proplist.
    let keypos: u32 = 2;
    let mut attributes: Option<Vec<Atom>> = None;
    let mut record_name: Option<Atom> = None;
    let mut index: Option<Vec<IndexSpec>> = None;
    let mut load_order: Option<i64> = None;
    let mut access_mode: Option<AccessMode> = None;
    let mut majority: Option<bool> = None;
    let mut local_content: Option<bool> = None;
    let mut snmp: Option<Term> = None;
    let mut user_properties: Option<Term> = None;
    let mut frag_properties: Option<Term> = None;
    let mut storage_properties: Option<Term> = None;
    let mut version: Option<Term> = None;
    let mut cookie: Option<Term> = None;
    let mut extras: Vec<(Atom, Term)> = Vec::new();

    for (key, val) in proplist {
        match key.as_str() {
            "type" => {
                reject_duplicate_prop(&table_type, "type")?;
                table_type = Some(decode_table_type(&val)?);
            }
            "ram_copies" => {
                reject_duplicate_prop(&ram_copies, "ram_copies")?;
                ram_copies = Some(decode_atom_list(&val, "ram_copies")?);
            }
            "disc_copies" => {
                reject_duplicate_prop(&disc_copies, "disc_copies")?;
                disc_copies = Some(decode_atom_list(&val, "disc_copies")?);
            }
            "disc_only_copies" => {
                reject_duplicate_prop(&disc_only_copies, "disc_only_copies")?;
                disc_only_copies = Some(decode_atom_list(&val, "disc_only_copies")?);
            }
            "external_copies" => {
                reject_duplicate_prop(&external_copies_prop, "external_copies")?;
                external_copies_prop = Some(decode_external_copies(&val)?);
            }
            "attributes" => {
                reject_duplicate_prop(&attributes, "attributes")?;
                attributes = Some(decode_atom_list(&val, "attributes")?);
            }
            "record_name" => {
                reject_duplicate_prop(&record_name, "record_name")?;
                record_name = Some(decode_atom(&val, "record_name")?);
            }
            "index" => {
                reject_duplicate_prop(&index, "index")?;
                index = Some(decode_index_list(&val)?);
            }
            "load_order" => {
                reject_duplicate_prop(&load_order, "load_order")?;
                load_order = Some(decode_integer(&val, "load_order")?);
            }
            "access_mode" => {
                reject_duplicate_prop(&access_mode, "access_mode")?;
                access_mode = Some(decode_access_mode(&val)?);
            }
            "majority" => {
                reject_duplicate_prop(&majority, "majority")?;
                majority = Some(decode_bool(&val, "majority")?);
            }
            "local_content" => {
                reject_duplicate_prop(&local_content, "local_content")?;
                local_content = Some(decode_bool(&val, "local_content")?);
            }
            "snmp" => {
                reject_duplicate_prop(&snmp, "snmp")?;
                snmp = Some(val);
            }
            "user_properties" => {
                reject_duplicate_prop(&user_properties, "user_properties")?;
                user_properties = Some(val);
            }
            "frag_properties" => {
                reject_duplicate_prop(&frag_properties, "frag_properties")?;
                frag_properties = Some(val);
            }
            "storage_properties" => {
                reject_duplicate_prop(&storage_properties, "storage_properties")?;
                storage_properties = Some(val);
            }
            "version" => {
                reject_duplicate_prop(&version, "version")?;
                version = Some(val);
            }
            "cookie" => {
                reject_duplicate_prop(&cookie, "cookie")?;
                cookie = Some(val);
            }
            "name" => {
                if seen_name {
                    return Err(MnesiaError::CstructFieldShape {
                        key: "name",
                        detail: "duplicate property".into(),
                    });
                }
                seen_name = true;
                let inner_name = decode_atom(&val, "name")?;
                if inner_name != name {
                    return Err(MnesiaError::CstructFieldShape {
                        key: "name",
                        detail: format!(
                            "create-list `name` (`{inner_name}`) does not match row table `{name}`"
                        ),
                    });
                }
            }
            _ => {
                if ext_backends.iter().any(|alias| alias == &key) {
                    if alias_copies.iter().any(|(seen, _)| seen == &key) {
                        return Err(MnesiaError::CstructFieldShape {
                            key: "external_copies",
                            detail: format!(
                                "duplicate external backend property `{}`",
                                key.as_str()
                            ),
                        });
                    }
                    let nodes = decode_atom_list(&val, "external_copies")?;
                    alias_copies.push((key, nodes));
                } else {
                    extras.push((key, val));
                }
            }
        }
    }

    let table_type = table_type.ok_or(MnesiaError::CstructFieldShape {
        key: "type",
        detail: "missing".into(),
    })?;

    let mut external_copies = external_copies_prop.unwrap_or_default();
    external_copies.extend(alias_copies);

    let storage_layout = StorageLayout {
        ram_copies: ram_copies.unwrap_or_default(),
        disc_copies: disc_copies.unwrap_or_default(),
        disc_only_copies: disc_only_copies.unwrap_or_default(),
        external_copies,
    };
    let storage = dominant_storage(&name, &storage_layout)?;

    // OTP defaults per list2cs/2 (mnesia_schema.erl:807-865).
    let attributes = attributes.unwrap_or_else(|| {
        vec![
            Atom::from_latin1(b"key").expect("static"),
            Atom::from_latin1(b"val").expect("static"),
        ]
    });
    let record_name = record_name.unwrap_or_else(|| name.clone());
    let index = index.unwrap_or_default();
    let load_order = load_order.unwrap_or(0);
    let access_mode = access_mode.unwrap_or(AccessMode::ReadWrite);
    let majority = majority.unwrap_or(false);
    let local_content = local_content.unwrap_or(false);
    let snmp = snmp.unwrap_or(Term::Nil);
    let user_properties = user_properties.unwrap_or(Term::Nil);
    let frag_properties = frag_properties.unwrap_or(Term::Nil);
    let storage_properties = storage_properties.unwrap_or(Term::Nil);
    let version = version.unwrap_or_else(|| {
        Term::Tuple(vec![
            Term::Tuple(vec![Term::SmallInteger(2), Term::SmallInteger(0)]),
            Term::Nil,
        ])
    });
    // OTP default is ?unique_cookie (dynamic; cannot reproduce at decode
    // time). Atom("undefined") is the sentinel for "key absent in proplist."
    // See the field doc comment on Cstruct::cookie for details.
    let cookie =
        cookie.unwrap_or_else(|| Term::Atom(Atom::from_latin1(b"undefined").expect("static")));

    Ok(Cstruct {
        name,
        table_type,
        storage,
        storage_layout,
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

fn reject_duplicate_prop<T>(slot: &Option<T>, key: &'static str) -> Result<(), MnesiaError> {
    if slot.is_some() {
        return Err(MnesiaError::CstructFieldShape {
            key,
            detail: "duplicate property".into(),
        });
    }
    Ok(())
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
    if let Some(n) = erly_etf::term_to_i64(term) {
        return Ok(n);
    }
    match term {
        Term::BigInt(_) => Err(MnesiaError::CstructFieldShape {
            key,
            detail: "integer out of supported i64 range (bignum)".into(),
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
        // Erly maps those to IndexSpec { attribute, kind }. For shape 1
        // (bare integer or atom) the persisted form carries no kind, and
        // what `cs2list/1` serialises back for it is the atom `ordered`
        // (mnesia_schema.erl:765-770), so substituting that here mirrors
        // the persisted shape. Shape 2 (a lone `{PluginAtom}`) is not a
        // form OTP serialises at all: runtime expansion
        // (mnesia_schema.erl:1029-1051) resolves it when the index is
        // created, so the `ordered` substituted for it here is Erly's
        // own offline default. OTP's runtime `Preferred` is
        // backend-aware and not recoverable from the persisted bytes.
        // Shape 3 keeps the explicit Type. Any other shape is a format
        // error; fail loud.
        let preferred = Term::Atom(Atom::from_latin1(b"ordered").expect("static"));
        let spec = match el {
            // Shape 3: {P, Type} 2-tuple where P is a non-negative integer,
            // attribute atom, or `{PluginAtom}` and Type is `bag | ordered`.
            Term::Tuple(fields) if fields.len() == 2 => {
                if !is_valid_index_attr(&fields[0]) {
                    return Err(MnesiaError::CstructFieldShape {
                        key: "index",
                        detail: format!(
                            "index pair position must be a non-negative integer, atom, or \
                             single-atom tuple, got {}",
                            term_kind(&fields[0])
                        ),
                    });
                }
                if !matches!(&fields[1], Term::Atom(a) if a.as_str() == "bag" || a.as_str() == "ordered")
                {
                    return Err(MnesiaError::CstructFieldShape {
                        key: "index",
                        detail: format!(
                            "index pair kind must be `bag` or `ordered`, got {}",
                            term_kind(&fields[1])
                        ),
                    });
                }
                IndexSpec {
                    attribute: fields[0].clone(),
                    kind: fields[1].clone(),
                }
            }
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
            // Shape 1: bare non-negative integer.
            Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) if is_nonneg_int(el) => {
                IndexSpec {
                    attribute: el.clone(),
                    kind: preferred,
                }
            }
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
                        "unrecognised index entry shape: {}; expected non-negative integer, \
                         atom, single-atom tuple, or {{pos, bag | ordered}} 2-tuple",
                        term_kind(other)
                    ),
                });
            }
        };
        out.push(spec);
    }
    Ok(out)
}

fn is_nonneg_int(term: &Term) -> bool {
    match term {
        Term::SmallInteger(_) => true,
        Term::Integer(n) => *n >= 0,
        Term::BigInt(b) => b.sign == erly_etf::Sign::Positive,
        _ => false,
    }
}

fn is_valid_index_attr(term: &Term) -> bool {
    is_nonneg_int(term)
        || matches!(term, Term::Atom(_))
        || matches!(term, Term::Tuple(fields) if fields.len() == 1 && matches!(fields[0], Term::Atom(_)))
}

/// Select the dominant storage class from the four node lists.
///
/// Mnesia concatenates the storage node lists and rejects duplicate
/// nodes across classes (`mnesia_schema.erl:1256-1262`: `Ram ++ Disc
/// ++ DiscOnly ++ Ext`, with the duplicate check at `:1266-1275`), so
/// a node holds at most one class, while distinct nodes may hold
/// different classes (`ram_copies=[A]`, `disc_copies=[B]` is legal).
/// This function picks
/// the highest-priority non-empty class matching OTP's
/// `cs_to_storage_type/2` check order (`mnesia_lib.erl:344-348`
/// via `search_key/2` at `:377-380`): `disc_copies` ->
/// `ram_copies` -> `disc_only_copies` -> `external_copies`.
/// Lower-priority non-empty lists, and external backends past the
/// first, are discarded; this is the lossy table-level convenience,
/// sufficient for single-node and homogeneous-cluster schemas.
/// [`Cstruct::storage_for_node`] is the per-node accessor; it reads
/// the full [`StorageLayout`] and so models both heterogeneous
/// clusters and multiple external backends.
fn dominant_storage(name: &Atom, layout: &StorageLayout) -> Result<Storage, MnesiaError> {
    if !layout.disc_copies.is_empty() {
        return Ok(Storage::DiscCopies {
            nodes: layout.disc_copies.clone(),
        });
    }
    if !layout.ram_copies.is_empty() {
        return Ok(Storage::RamCopies {
            nodes: layout.ram_copies.clone(),
        });
    }
    if !layout.disc_only_copies.is_empty() {
        return Ok(Storage::DiscOnlyCopies {
            nodes: layout.disc_only_copies.clone(),
        });
    }
    if let Some((backend, nodes)) = layout
        .external_copies
        .iter()
        .find(|(_, nodes)| !nodes.is_empty())
    {
        return Ok(Storage::External {
            backend: backend.clone(),
            nodes: nodes.clone(),
        });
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cstruct_from_proplist(
        name: Atom,
        proplist: Vec<(Atom, Term)>,
    ) -> Result<Cstruct, MnesiaError> {
        cstruct_from_proplist_with_backends(name, proplist, &[])
    }

    fn layout(
        ram: Vec<Atom>,
        disc: Vec<Atom>,
        disc_only: Vec<Atom>,
        external: Vec<(Atom, Vec<Atom>)>,
    ) -> StorageLayout {
        StorageLayout {
            ram_copies: ram,
            disc_copies: disc,
            disc_only_copies: disc_only,
            external_copies: external,
        }
    }

    // OTP's cs_to_storage_type/2 priority: disc_copies > ram_copies
    // > disc_only_copies > external.  When a table has both
    // disc_copies and ram_copies populated, dominant_storage must
    // return DiscCopies, not RamCopies.
    #[test]
    fn dominant_storage_disc_copies_beats_ram_copies() {
        let result = dominant_storage(
            &Atom::known("t"),
            &layout(
                vec![Atom::known("b@host")],
                vec![Atom::known("a@host")],
                vec![],
                vec![],
            ),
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
            &Atom::known("t"),
            &layout(
                vec![],
                vec![Atom::known("a@host")],
                vec![Atom::known("b@host")],
                vec![],
            ),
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
            &Atom::known("t"),
            &layout(
                vec![Atom::known("a@host")],
                vec![],
                vec![Atom::known("b@host")],
                vec![],
            ),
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
            &Atom::known("t"),
            &layout(
                vec![],
                vec![Atom::known("a@host")],
                vec![],
                vec![(Atom::known("my_backend"), vec![Atom::known("b@host")])],
            ),
        )
        .expect("should pick a storage");
        assert!(
            matches!(result, Storage::DiscCopies { .. }),
            "expected DiscCopies, got {result:?}"
        );
    }

    // ----- per-node classification ----------------------------------------

    fn cstruct_with_layout(layout: StorageLayout) -> Cstruct {
        // Storage (dominant) is required to be non-empty for construction;
        // it is irrelevant to storage_for_node, which reads the layout.
        let storage = dominant_storage(&Atom::known("t"), &layout).expect("non-empty layout");
        Cstruct {
            name: Atom::known("t"),
            table_type: TableType::Set,
            storage,
            storage_layout: layout,
            keypos: 2,
            attributes: vec![Atom::known("key"), Atom::known("val")],
            record_name: Atom::known("t"),
            index: vec![],
            load_order: 0,
            access_mode: AccessMode::ReadWrite,
            majority: false,
            local_content: false,
            snmp: Term::Nil,
            user_properties: Term::Nil,
            frag_properties: Term::Nil,
            storage_properties: Term::Nil,
            version: Term::Nil,
            cookie: Term::Atom(Atom::known("undefined")),
            extras: vec![],
        }
    }

    // OTP's cs_to_storage_type(Node, Cs) is per-NODE. For a
    // heterogeneous table ram_copies=[a@h], disc_copies=[b@h], node
    // b@h is disc_copies and node a@h is ram_copies. The lossy
    // table-level `storage` (dominant) returns only DiscCopies, losing
    // a@h's classification entirely -- so the per-node accessor is the
    // only faithful answer.
    #[test]
    fn storage_for_node_classifies_heterogeneous_cluster() {
        let cs = cstruct_with_layout(layout(
            vec![Atom::known("a@host")],
            vec![Atom::known("b@host")],
            vec![],
            vec![],
        ));

        // The faithful per-node answer.
        assert!(
            matches!(
                cs.storage_for_node(&Atom::known("b@host")),
                Some(Storage::DiscCopies { .. })
            ),
            "b@host should classify as disc_copies"
        );
        assert!(
            matches!(
                cs.storage_for_node(&Atom::known("a@host")),
                Some(Storage::RamCopies { .. })
            ),
            "a@host should classify as ram_copies"
        );

        // The lossy table-level dominant loses a@host's ram classification:
        // it reports DiscCopies regardless of which node is asked. This is
        // what the per-node accessor exists to fix.
        assert!(
            matches!(cs.storage, Storage::DiscCopies { .. }),
            "dominant storage collapses to disc_copies, dropping a@host"
        );
    }

    // A node holding no replica yields None (OTP's `unknown`).
    #[test]
    fn storage_for_node_unknown_node_is_none() {
        let cs = cstruct_with_layout(layout(vec![Atom::known("a@host")], vec![], vec![], vec![]));
        assert_eq!(cs.storage_for_node(&Atom::known("ghost@host")), None);
    }

    // A table may declare more than one external backend.
    // dominant_storage takes only the first; the per-node accessor must
    // reach every backend by membership.
    #[test]
    fn storage_for_node_reaches_every_external_backend() {
        let cs = cstruct_with_layout(layout(
            vec![],
            vec![],
            vec![],
            vec![
                (Atom::known("leveldb_copies"), vec![Atom::known("a@host")]),
                (Atom::known("rocksdb_copies"), vec![Atom::known("b@host")]),
            ],
        ));

        match cs.storage_for_node(&Atom::known("a@host")) {
            Some(Storage::External { backend, nodes }) => {
                assert_eq!(backend, Atom::known("leveldb_copies"));
                assert_eq!(
                    nodes,
                    vec![Atom::known("a@host")],
                    "the returned backend carries its own node list"
                );
            }
            other => panic!("expected leveldb_copies External for a@host, got {other:?}"),
        }
        match cs.storage_for_node(&Atom::known("b@host")) {
            Some(Storage::External { backend, nodes }) => {
                assert_eq!(backend, Atom::known("rocksdb_copies"));
                assert_eq!(nodes, vec![Atom::known("b@host")]);
            }
            other => panic!("expected rocksdb_copies External for b@host, got {other:?}"),
        }

        // dominant_storage only ever surfaces the first backend.
        match &cs.storage {
            Storage::External { backend, .. } => {
                assert_eq!(backend, &Atom::known("leveldb_copies"))
            }
            other => panic!("expected first External backend as dominant, got {other:?}"),
        }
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
        // `bag` is a valid explicit kind; an implementation that
        // substitutes the implicit `ordered` default for every valid
        // pair would fail this assertion.
        let input = list_of(vec![Term::Tuple(vec![
            Term::SmallInteger(3),
            Term::Atom(Atom::known("bag")),
        ])]);
        let result = decode_index_list(&input).expect("2-tuple is valid");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].attribute, Term::SmallInteger(3));
        assert_eq!(result[0].kind, Term::Atom(Atom::known("bag")));
    }

    #[test]
    fn decode_index_list_accepts_bare_integer() {
        let input = list_of(vec![Term::SmallInteger(3)]);
        let result = decode_index_list(&input).expect("bare integer is valid");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].attribute, Term::SmallInteger(3));
        assert_eq!(
            result[0].kind,
            Term::Atom(Atom::known("ordered")),
            "shape 1 substitutes the persisted `ordered` default kind"
        );
    }

    #[test]
    fn decode_index_list_accepts_bare_atom() {
        let input = list_of(vec![Term::Atom(Atom::known("email"))]);
        let result = decode_index_list(&input).expect("bare atom is valid");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].attribute, Term::Atom(Atom::known("email")));
        assert_eq!(
            result[0].kind,
            Term::Atom(Atom::known("ordered")),
            "shape 1 substitutes the persisted `ordered` default kind"
        );
    }

    #[test]
    fn decode_index_list_accepts_single_atom_tuple() {
        let input = list_of(vec![Term::Tuple(vec![Term::Atom(Atom::known("email"))])]);
        let result = decode_index_list(&input).expect("single-atom tuple is valid");
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].attribute,
            Term::Tuple(vec![Term::Atom(Atom::known("email"))])
        );
        assert_eq!(
            result[0].kind,
            Term::Atom(Atom::known("ordered")),
            "shape 2 substitutes erly's offline `ordered` default kind"
        );
    }

    // A 3-tuple is not a recognised OTP shape; must produce Err.
    #[test]
    fn decode_index_list_rejects_3_tuple() {
        let input = list_of(vec![Term::Tuple(vec![
            Term::SmallInteger(3),
            Term::Atom(Atom::known("ordered")),
            Term::Atom(Atom::known("extra")),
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
            (Atom::known("type"), Term::Atom(Atom::known("set"))),
            (
                Atom::known("ram_copies"),
                Term::List {
                    elements: vec![Term::Atom(Atom::known("nonode@nohost"))],
                    tail: Box::new(Term::Nil),
                },
            ),
        ]
    }

    // OTP's list2cs/2 (mnesia_schema.erl:816) defaults version to
    // {{2,0},[]} when the key is absent from the proplist.
    #[test]
    fn cstruct_absent_version_defaults_to_otp_version_tuple() {
        let cs = cstruct_from_proplist(Atom::known("t"), minimal_proplist())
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
        let cs = cstruct_from_proplist(Atom::known("t"), minimal_proplist())
            .expect("minimal proplist is valid");
        assert_eq!(
            cs.attributes,
            vec![Atom::known("key"), Atom::known("val")],
            "absent attributes must default to [key, val] per OTP list2cs/2"
        );
    }

    // ----- well-known typed fields ----------------------------------------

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
    // storage_properties) must surface as typed fields; only unknown
    // properties belong in the `extras` catch-all.
    #[test]
    fn cstruct_surfaces_well_known_fields_typed() {
        let snmp = list_of_pairs(vec![(
            Term::Atom(Atom::known("key")),
            Term::Atom(Atom::known("integer")),
        )]);
        let user_props = list_of_pairs(vec![(
            Term::Atom(Atom::known("owner")),
            Term::Atom(Atom::known("alice")),
        )]);
        let frag = list_of_pairs(vec![(
            Term::Atom(Atom::known("n_fragments")),
            Term::SmallInteger(4),
        )]);
        let storage = list_of_pairs(vec![(Term::Atom(Atom::known("ets")), Term::Nil)]);

        let mut props = minimal_proplist();
        props.push((Atom::known("load_order"), Term::SmallInteger(7)));
        props.push((
            Atom::known("access_mode"),
            Term::Atom(Atom::known("read_only")),
        ));
        props.push((Atom::known("majority"), Term::Atom(Atom::known("true"))));
        // majority=true together with local_content=true is a combination
        // OTP's schema validation rejects (`mnesia_schema.erl:1182-1185`,
        // `combine_error`). It is a deliberate synthetic here: this test
        // pins raw proplist field preservation at decode level, which is
        // independent of schema admission.
        props.push((
            Atom::known("local_content"),
            Term::Atom(Atom::known("true")),
        ));
        props.push((Atom::known("snmp"), snmp.clone()));
        props.push((Atom::known("user_properties"), user_props.clone()));
        props.push((Atom::known("frag_properties"), frag.clone()));
        props.push((Atom::known("storage_properties"), storage.clone()));

        let cs = cstruct_from_proplist(Atom::known("t"), props).expect("valid proplist");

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
        let cs = cstruct_from_proplist(Atom::known("t"), minimal_proplist()).expect("valid");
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
        props.push((
            Atom::known("access_mode"),
            Term::Atom(Atom::known("sideways")),
        ));
        let err = cstruct_from_proplist(Atom::known("t"), props).expect_err("must fail");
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
        props.push((Atom::known("majority"), Term::SmallInteger(1)));
        let err = cstruct_from_proplist(Atom::known("t"), props).expect_err("must fail");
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

    // load_order must be an integer; an atom is a typed shape error.
    // (Bignums within the supported i64 range are accepted, see
    // cstruct_accepts_i64_bigint_load_order below.)
    #[test]
    fn cstruct_rejects_non_integer_load_order() {
        let mut props = minimal_proplist();
        props.push((Atom::known("load_order"), Term::Atom(Atom::known("first"))));
        let err = cstruct_from_proplist(Atom::known("t"), props).expect_err("must fail");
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
        let cs = cstruct_from_proplist(Atom::known("t"), minimal_proplist())
            .expect("minimal proplist is valid");
        assert_eq!(
            cs.cookie,
            Term::Atom(Atom::known("undefined")),
            "absent cookie must be the Atom(undefined) sentinel; \
             see Cstruct::cookie doc for why"
        );
    }

    #[test]
    fn dominant_storage_skips_empty_external_backends_and_rejects_all_empty() {
        let res = dominant_storage(
            &Atom::known("t"),
            &layout(
                vec![],
                vec![],
                vec![],
                vec![
                    (Atom::known("empty_be"), vec![]),
                    (Atom::known("real_be"), vec![Atom::known("a@host")]),
                ],
            ),
        )
        .expect("second non-empty external backend should be selected");
        assert_eq!(
            res,
            Storage::External {
                backend: Atom::known("real_be"),
                nodes: vec![Atom::known("a@host")],
            }
        );

        let err = dominant_storage(
            &Atom::known("t"),
            &layout(
                vec![],
                vec![],
                vec![],
                vec![(Atom::known("empty_be"), vec![])],
            ),
        )
        .unwrap_err();
        assert!(matches!(err, MnesiaError::CstructNoStorage { .. }));
    }

    /// A schema row that declares no storage list has no storage
    /// location and is rejected with the typed error at the proplist
    /// boundary (matches OTP's `mnesia_schema:verify_cstruct/1`). No
    /// committed fixture can carry such a row, since mnesia never
    /// emits one, so the decoder is driven directly.
    #[test]
    fn no_storage_proplist_is_rejected_with_typed_error() {
        let err = cstruct_from_proplist(
            Atom::known("ghost"),
            vec![(Atom::known("type"), Term::Atom(Atom::known("set")))],
        )
        .expect_err("a cstruct with no storage location must be rejected");
        assert!(
            matches!(
                err,
                MnesiaError::CstructNoStorage { ref name } if *name == Atom::known("ghost")
            ),
            "expected CstructNoStorage for `ghost`, got {err:?}"
        );
    }

    #[test]
    fn decode_index_list_validates_pair_position_and_kind() {
        let bad_kind = list_of(vec![Term::Tuple(vec![
            Term::SmallInteger(3),
            Term::Atom(Atom::known("bogus")),
        ])]);
        assert!(matches!(
            decode_index_list(&bad_kind).unwrap_err(),
            MnesiaError::CstructFieldShape { key: "index", .. }
        ));

        let bad_pos = list_of(vec![Term::Tuple(vec![
            Term::Binary(b"bad".to_vec()),
            Term::Atom(Atom::known("ordered")),
        ])]);
        assert!(matches!(
            decode_index_list(&bad_pos).unwrap_err(),
            MnesiaError::CstructFieldShape { key: "index", .. }
        ));

        let neg_pos = list_of(vec![Term::Tuple(vec![
            Term::Integer(-1),
            Term::Atom(Atom::known("bag")),
        ])]);
        assert!(matches!(
            decode_index_list(&neg_pos).unwrap_err(),
            MnesiaError::CstructFieldShape { key: "index", .. }
        ));

        let valid = list_of(vec![
            Term::Tuple(vec![
                Term::Atom(Atom::known("email")),
                Term::Atom(Atom::known("bag")),
            ]),
            Term::Tuple(vec![
                Term::Tuple(vec![Term::Atom(Atom::known("ngram"))]),
                Term::Atom(Atom::known("ordered")),
            ]),
        ]);
        assert_eq!(decode_index_list(&valid).unwrap().len(), 2);
    }

    #[test]
    fn cstruct_accepts_i64_bigint_load_order_and_rejects_mismatched_name_or_duplicates() {
        let big_val = i64::from(i32::MAX) + 42;
        let big_term = Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: (big_val as u64).to_le_bytes().to_vec(),
        });
        let mut props = minimal_proplist();
        props.push((Atom::known("load_order"), big_term));
        props.push((Atom::known("name"), Term::Atom(Atom::known("t"))));
        let cs = cstruct_from_proplist(Atom::known("t"), props).expect("i64 bigint fits");
        assert_eq!(cs.load_order, big_val);

        let mut mismatch = minimal_proplist();
        mismatch.push((Atom::known("name"), Term::Atom(Atom::known("other"))));
        assert!(matches!(
            cstruct_from_proplist(Atom::known("t"), mismatch).unwrap_err(),
            MnesiaError::CstructFieldShape { key: "name", .. }
        ));

        let mut dup = minimal_proplist();
        dup.push((Atom::known("type"), Term::Atom(Atom::known("bag"))));
        assert!(matches!(
            cstruct_from_proplist(Atom::known("t"), dup).unwrap_err(),
            MnesiaError::CstructFieldShape { key: "type", .. }
        ));
    }
}
