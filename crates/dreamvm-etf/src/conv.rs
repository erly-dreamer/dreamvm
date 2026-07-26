//! Conversion between DREAM terms and the generic `erly_etf::Term` tree.
//!
//! Distribution uses the table-aware form so decoded atoms enter the node atom
//! table. The unindexed form preserves canonical atom identity without
//! requiring node state.

use dreamvm_atom_table::{AtomTable, AtomTableError};
use dreamvm_term::{
    AtomIndex, FunClosure, FunKind, Pid as DreamPid, Port as DreamPort, Ref as DreamRef, ReprView,
    Term,
};
use erly_etf::{
    BigInt as EtfBigInt, BitBinary as EtfBitBinary, EtfFloat, Export as EtfExport,
    NativeRecord as EtfNativeRecord, NewFun as EtfNewFun, Sign as EtfSign, Term as EtfTerm,
};
use erly_symbols::{Atom as ErlAtom, Port as ErlPort};
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};
use smallvec::{SmallVec, smallvec};

use crate::error::EtfError;

/// How a decoded atom is turned into an [`AtomIndex`].
///
/// Two strategies exist:
///
/// - [`etf_to_dream`] interns the atom name into a node `AtomTable`, so the
///   resulting index participates in the node's atom registry and GC. The
///   distribution layer needs this (decoded atoms land in mailboxes and must
///   be resolvable via `AtomTable::by_index`).
/// - [`etf_to_dream_unindexed`] builds the atom directly from its canonical
///   `erly_symbols::Atom` with a zero table index (`AtomIndex::pack(a, 0, 0)`).
///   Atom identity is the canonical `Atom`, so equality, ordering, and MFA
///   dispatch all behave identically; only `by_index` lookup is meaningless.
///   `binary_to_term` uses this because the plain `BifFn` shim has no
///   `AtomTable` in scope.
fn intern_into(atom_table: &AtomTable) -> impl Fn(&ErlAtom) -> Result<AtomIndex, EtfError> + '_ {
    move |a| {
        atom_table.intern(a.as_str()).map_err(|e| match e {
            // Distinguish cap-exceeded from other errors (name too long etc.) so
            // the distribution layer can detect peer-induced atom flooding and
            // close the connection rather than silently dropping the message.
            // OTP source: `external.c` `erts_atom_put` -- returns THE_NON_VALUE
            // when the atom table is full; dist controller tears down connection.
            AtomTableError::CapExceeded { .. } | AtomTableError::ProcessCapacityExceeded { .. } => {
                EtfError::AtomTableCapExceeded
            }
            _ => EtfError::UnsupportedTermShape {
                reason: "atom table error during ETF->DREAM conversion",
            },
        })
    }
}

fn unindexed_atom(a: &ErlAtom) -> Result<AtomIndex, EtfError> {
    Ok(AtomIndex::pack(a.clone(), 0, 0))
}

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term`, interning atoms
/// into `atom_table`.
///
/// Returns [`EtfError::UnsupportedTermShape`] for shapes with no DREAM analogue.
pub fn etf_to_dream(etf: &EtfTerm, atom_table: &AtomTable) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, &intern_into(atom_table))
}

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term` without an atom
/// table, building atoms from their canonical identity (`pack(a, 0, 0)`).
///
/// Used by `binary_to_term`, which runs in a `BifFn` shim with no `AtomTable`
/// in scope. Atom identity comes from the canonical `erly_symbols::Atom`; only
/// lookup by a node-local atom-table index is unavailable.
pub fn etf_to_dream_unindexed(etf: &EtfTerm) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, &unindexed_atom)
}

/// Convert an `erly_etf::Term` into a DREAM term with caller-owned atom
/// binding.
///
/// Relocatable formats use this after replaying their explicit atom-admission
/// plan: every atom in the ETF tree must resolve through the caller's
/// already-bound dictionary. The callback is therefore a binding seam, not an
/// instruction to invent a packed atom index from artifact bytes. Atoms are
/// presented in ETF wire order, including identity-node and fun/record metadata
/// atoms, and conversion stops immediately when the callback returns an error.
pub fn etf_to_dream_with_atom(
    etf: &EtfTerm,
    mk_atom: &dyn Fn(&ErlAtom) -> Result<AtomIndex, EtfError>,
) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, mk_atom)
}

enum EtfToDreamWork<'a> {
    Visit(&'a EtfTerm),
    FinishTuple(usize),
    FinishList(usize),
    FinishMap(usize),
    FinishNewFun {
        fun: &'a EtfNewFun,
        module: AtomIndex,
    },
    FinishNativeRecord {
        module: AtomIndex,
        name: AtomIndex,
        is_exported: bool,
        field_names: Vec<AtomIndex>,
    },
}

fn take_last<T, A>(values: &mut SmallVec<A>, count: usize) -> Vec<T>
where
    A: smallvec::Array<Item = T>,
{
    let start = values
        .len()
        .checked_sub(count)
        .expect("conversion finish frame has all child results");
    values.drain(start..).collect()
}

/// The iterative decode core, parameterised by the atom-building strategy.
fn etf_to_dream_with(
    etf: &EtfTerm,
    mk_atom: &dyn Fn(&ErlAtom) -> Result<AtomIndex, EtfError>,
) -> Result<Term, EtfError> {
    let mut work: SmallVec<[EtfToDreamWork<'_>; 8]> = smallvec![EtfToDreamWork::Visit(etf)];
    let mut values: SmallVec<[Term; 8]> = SmallVec::new();

    while let Some(step) = work.pop() {
        match step {
            EtfToDreamWork::Visit(EtfTerm::Nil) => values.push(Term::nil()),
            EtfToDreamWork::Visit(EtfTerm::SmallInteger(value)) => {
                values.push(Term::int(i64::from(*value)));
            }
            EtfToDreamWork::Visit(EtfTerm::Integer(value)) => {
                values.push(Term::int(i64::from(*value)));
            }
            EtfToDreamWork::Visit(EtfTerm::Float(value)) => {
                values.push(Term::float(value.value()));
            }
            EtfToDreamWork::Visit(EtfTerm::Atom(atom)) => {
                values.push(Term::atom_indexed(mk_atom(atom)?));
            }
            EtfToDreamWork::Visit(EtfTerm::Pid(pid)) => {
                mk_atom(pid.node())?;
                values.push(Term::pid(DreamPid::new(pid.clone())));
            }
            EtfToDreamWork::Visit(EtfTerm::Reference(reference)) => {
                mk_atom(reference.node())?;
                values.push(Term::reference(DreamRef::new(reference.clone())));
            }
            EtfToDreamWork::Visit(EtfTerm::Tuple(elements)) => {
                work.push(EtfToDreamWork::FinishTuple(elements.len()));
                work.extend(elements.iter().rev().map(EtfToDreamWork::Visit));
            }
            EtfToDreamWork::Visit(EtfTerm::List { elements, tail }) => {
                work.push(EtfToDreamWork::FinishList(elements.len()));
                work.push(EtfToDreamWork::Visit(tail));
                work.extend(elements.iter().rev().map(EtfToDreamWork::Visit));
            }
            EtfToDreamWork::Visit(EtfTerm::Binary(bytes)) => {
                values.push(Term::binary(bytes.clone()));
            }

            // MAP_EXT (tag 116). DREAM canonicalises the wire-ordered pairs
            // after all key/value children have been converted.
            EtfToDreamWork::Visit(EtfTerm::Map(pairs)) => {
                work.push(EtfToDreamWork::FinishMap(pairs.len()));
                for (key, value) in pairs.iter().rev() {
                    work.push(EtfToDreamWork::Visit(value));
                    work.push(EtfToDreamWork::Visit(key));
                }
            }

            EtfToDreamWork::Visit(EtfTerm::BigInt(bigint)) => {
                let sign = match bigint.sign {
                    EtfSign::Positive => NumSign::Plus,
                    EtfSign::Negative => NumSign::Minus,
                };
                let value = NumBigInt::from_bytes_le(sign, &bigint.digits);
                values.push(Term::bigint_or_int(value));
            }

            EtfToDreamWork::Visit(EtfTerm::BitBinary(bit_binary)) => {
                let bytes = bit_binary.bytes();
                let bit_len = if bytes.is_empty() {
                    0
                } else {
                    (bytes.len() as u64 - 1) * 8 + u64::from(bit_binary.bits_in_last_byte())
                };
                values.push(Term::bitstring(std::sync::Arc::from(bytes), 0, bit_len));
            }

            EtfToDreamWork::Visit(EtfTerm::Port(port)) => {
                mk_atom(port.node())?;
                values.push(Term::port(DreamPort::new(port.clone())));
            }

            EtfToDreamWork::Visit(EtfTerm::Export(export)) => {
                let module = mk_atom(&export.module)?;
                let function = mk_atom(&export.function)?;
                values.push(Term::fun(FunClosure {
                    module,
                    function,
                    arity: u32::from(export.arity),
                    fun_label: u32::MAX,
                    env: Vec::new(),
                    index: 0,
                    old_uniq: 0,
                    new_uniq: None,
                    kind: FunKind::External,
                    creator: None,
                }));
            }

            EtfToDreamWork::Visit(EtfTerm::NewFun(fun)) => {
                let module = mk_atom(&fun.module)?;
                mk_atom(fun.pid.node())?;
                work.push(EtfToDreamWork::FinishNewFun { fun, module });
                work.extend(fun.free_vars.iter().rev().map(EtfToDreamWork::Visit));
            }

            EtfToDreamWork::Visit(EtfTerm::NativeRecord(record)) => {
                let module = mk_atom(&record.module)?;
                let name = mk_atom(&record.name)?;
                let field_names = record
                    .fields
                    .iter()
                    .map(|(field, _)| mk_atom(field))
                    .collect::<Result<Vec<_>, _>>()?;
                work.push(EtfToDreamWork::FinishNativeRecord {
                    module,
                    name,
                    is_exported: record.is_exported,
                    field_names,
                });
                work.extend(
                    record
                        .fields
                        .iter()
                        .rev()
                        .map(|(_, value)| EtfToDreamWork::Visit(value)),
                );
            }
            EtfToDreamWork::FinishTuple(count) => {
                let elements = take_last(&mut values, count);
                values.push(Term::tuple(elements));
            }
            EtfToDreamWork::FinishList(element_count) => {
                let mut children = take_last(&mut values, element_count + 1);
                let tail = children.pop().expect("list finish frame has tail");
                let mut list = tail;
                for head in children.into_iter().rev() {
                    list = Term::cons(head, list);
                }
                values.push(list);
            }
            EtfToDreamWork::FinishMap(pair_count) => {
                let children = take_last(&mut values, pair_count * 2);
                let mut iter = children.into_iter();
                let pairs = (0..pair_count)
                    .map(|_| {
                        (
                            iter.next().expect("map finish frame has key"),
                            iter.next().expect("map finish frame has value"),
                        )
                    })
                    .collect();
                values.push(make_map(pairs));
            }
            EtfToDreamWork::FinishNewFun { fun, module } => {
                let env = take_last(&mut values, fun.free_vars.len());
                let function = module.clone();
                values.push(Term::fun(FunClosure {
                    module,
                    function,
                    arity: u32::from(fun.arity),
                    fun_label: u32::MAX,
                    env,
                    index: fun.index,
                    old_uniq: fun.old_uniq as u32,
                    new_uniq: Some(Box::new(fun.uniq)),
                    kind: FunKind::Local,
                    creator: Some(DreamPid::new(fun.pid.clone())),
                }));
            }
            EtfToDreamWork::FinishNativeRecord {
                module,
                name,
                is_exported,
                field_names,
            } => {
                let field_values = take_last(&mut values, field_names.len());
                values.push(Term::native_record(dreamvm_term::NativeRecord {
                    module,
                    name,
                    is_exported,
                    fields: field_names.into_iter().zip(field_values).collect(),
                }));
            }
        }
    }

    debug_assert_eq!(values.len(), 1);
    Ok(values.pop().expect("root conversion produces one term"))
}

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for outbound encoding.
///
/// Encoding does not need an atom table. An `AtomIndex` carries its canonical
/// `erly_symbols::Atom` identity, so the encoder reads the atom name directly
/// from the term. Returns [`EtfError::UnsupportedTermShape`] for shapes DREAM
/// cannot serialise. Compound terms are traversed with an explicit worklist, so
/// manually constructed deep terms do not consume the Rust call stack.
pub fn dream_to_etf(term: &Term) -> Result<EtfTerm, EtfError> {
    dream_to_etf_inner(term)
}

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for display purposes
/// (io:format `~p` / `~w`).
///
/// Identical to [`dream_to_etf`] except that `Repr::Resource` terms
/// are converted to a synthetic `EtfTerm::Port` instead of returning an error.
///
/// ## OTP fidelity
///
/// In OTP, sockets and similar handles are ports and print as `#Port<0.N>`.
/// DREAM models them as `Repr::Resource` for internal reasons. When
/// `io_lib:format("~p", [Socket])` is called, the term must not raise badarg;
/// it should print as an OTP-shaped port. The pointer address of the resource's
/// `Arc` allocation provides a stable, unique port id.
///
/// OTP source for port printing: `lib/stdlib/src/io_lib.erl::write1/4`,
/// `is_port` guard -> `erlang:port_to_list(Term)` -> `"#Port<0.N>"`.
pub fn dream_to_etf_for_format(term: &Term) -> EtfTerm {
    dream_to_etf_display_inner(term)
}

/// Recursive helper for [`dream_to_etf_for_format`].
///
/// Mirrors `dream_to_etf_inner` but substitutes Resource terms with a synthetic
/// port. Every other arm delegates to `dream_to_etf_inner` for the leaves, and
/// recurses through `dream_to_etf_display_inner` for containers.
fn dream_to_etf_display_inner(term: &Term) -> EtfTerm {
    match term.view() {
        // Resource: synthesise a port whose id is the Arc pointer address.
        // The node atom "nonode@nohost" is OTP's standard local-node name
        // (the default when no -name/-sname is given).  creation = 0 matches
        // the local-encoding fast path (ADR 0012 / OTP erts_node_tabs.c).
        // OTP source: erl_printf_term.c PORT_DEF "#Port<channel_no.id>".
        ReprView::Resource(rref) => {
            let id = rref.as_ptr() as usize as u64;
            let node = ErlAtom::known("nonode@nohost");
            let port = ErlPort::new(node, id, 0);
            EtfTerm::Port(port)
        }

        // Containers: recurse via the display variant so nested resources are
        // handled too.
        ReprView::Tuple(elems) => {
            EtfTerm::Tuple(elems.iter().map(dream_to_etf_display_inner).collect())
        }
        ReprView::Cons(cell_h, cell_t) => {
            // Flatten the cons chain the same way dream_to_etf_inner does, but
            // recurse through the display variant.
            let mut elements = Vec::new();
            let mut head = cell_h;
            let mut tail = cell_t;
            loop {
                elements.push(dream_to_etf_display_inner(head));
                match tail.view() {
                    ReprView::Nil => {
                        return EtfTerm::List {
                            elements,
                            tail: Box::new(EtfTerm::Nil),
                        };
                    }
                    ReprView::Cons(h, t) => {
                        head = h;
                        tail = t;
                    }
                    _ => {
                        // Improper list: the tail becomes the ETF tail.
                        return EtfTerm::List {
                            elements,
                            tail: Box::new(dream_to_etf_display_inner(tail)),
                        };
                    }
                }
            }
        }
        ReprView::Map(sm) => {
            let pairs = sm
                .iter()
                .map(|(k, v)| (dream_to_etf_display_inner(k), dream_to_etf_display_inner(v)))
                .collect();
            EtfTerm::Map(pairs)
        }
        ReprView::HamtMap(hamt) => {
            let mut pairs: Vec<(&Term, &Term)> = hamt.iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            let converted = pairs
                .iter()
                .map(|(k, v)| (dream_to_etf_display_inner(k), dream_to_etf_display_inner(v)))
                .collect();
            EtfTerm::Map(converted)
        }

        // All other arms delegate to the standard conversion. Resource is
        // handled above; any other internal or malformed value that the ETF
        // bridge cannot represent receives the same diagnostic placeholder
        // this display-only path has historically used.
        _ => dream_to_etf_inner(term).unwrap_or_else(|_| {
            // Produce a recognisable placeholder rather than panicking in the
            // display adapter. Internal sentinels and malformed closures should
            // not reach a user-visible io:format call; the placeholder aids
            // debugging if they do.
            let node = ErlAtom::known("nonode@nohost");
            EtfTerm::Port(ErlPort::new(node, 0, 0))
        }),
    }
}

enum DreamToEtfWork<'a> {
    Visit(&'a Term),
    FinishTuple(usize),
    FinishList(usize),
    FinishMap(usize),
    FinishNativeRecord {
        module: ErlAtom,
        name: ErlAtom,
        is_exported: bool,
        field_names: Vec<ErlAtom>,
    },
    FinishNewFun {
        arity: u8,
        uniq: [u8; 16],
        index: u32,
        module: ErlAtom,
        old_index: i32,
        old_uniq: i32,
        pid: erly_symbols::Pid,
        free_count: usize,
    },
}

fn dream_to_etf_inner(term: &Term) -> Result<EtfTerm, EtfError> {
    let mut work: SmallVec<[DreamToEtfWork<'_>; 8]> = smallvec![DreamToEtfWork::Visit(term)];
    let mut values: SmallVec<[EtfTerm; 8]> = SmallVec::new();

    while let Some(step) = work.pop() {
        match step {
            DreamToEtfWork::Visit(term) => match term.view() {
                ReprView::Nil => values.push(EtfTerm::Nil),
                ReprView::Int(value) if (0..=255).contains(&value) => {
                    values.push(EtfTerm::SmallInteger(value as u8));
                }
                ReprView::Int(value)
                    if (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&value) =>
                {
                    values.push(EtfTerm::Integer(value as i32));
                }
                ReprView::Int(value) => {
                    values.push(bigint_to_etf(&NumBigInt::from(value)));
                }
                ReprView::Float(value) => {
                    let float =
                        EtfFloat::try_from(value).map_err(|_| EtfError::UnsupportedTermShape {
                            reason: "non-finite float cannot be encoded in ETF",
                        })?;
                    values.push(EtfTerm::Float(float));
                }
                ReprView::Atom(index) => {
                    values.push(EtfTerm::Atom(index.atom().clone()));
                }
                ReprView::Pid(pid) => values.push(EtfTerm::Pid(pid.inner().clone())),
                ReprView::Ref(reference) => {
                    values.push(EtfTerm::Reference(reference.inner().clone()));
                }
                ReprView::Tuple(elements) => {
                    work.push(DreamToEtfWork::FinishTuple(elements.len()));
                    work.extend(elements.iter().rev().map(DreamToEtfWork::Visit));
                }
                ReprView::Cons(head, tail) => {
                    let mut elements = vec![head];
                    let mut final_tail = tail;
                    while let ReprView::Cons(next_head, next_tail) = final_tail.view() {
                        elements.push(next_head);
                        final_tail = next_tail;
                    }
                    work.push(DreamToEtfWork::FinishList(elements.len()));
                    work.push(DreamToEtfWork::Visit(final_tail));
                    work.extend(elements.into_iter().rev().map(DreamToEtfWork::Visit));
                }
                ReprView::Binary(bytes) => values.push(EtfTerm::Binary(bytes.to_vec())),
                ReprView::BitBinary(bit_binary) => {
                    let (bytes, tail_bits) = bit_binary.to_canonical_bytes();
                    let bit_binary = EtfBitBinary::new(bytes, tail_bits)
                        .expect("canonical BitBinary has 1..=7 tail bits over a non-empty buffer");
                    values.push(EtfTerm::BitBinary(bit_binary));
                }
                ReprView::Map(map) => {
                    work.push(DreamToEtfWork::FinishMap(map.len()));
                    for (key, value) in map.iter().rev() {
                        work.push(DreamToEtfWork::Visit(value));
                        work.push(DreamToEtfWork::Visit(key));
                    }
                }
                ReprView::HamtMap(map) => {
                    let mut pairs: Vec<(&Term, &Term)> = map.iter().collect();
                    pairs.sort_by(|(left, _), (right, _)| left.cmp(right));
                    work.push(DreamToEtfWork::FinishMap(pairs.len()));
                    for (key, value) in pairs.into_iter().rev() {
                        work.push(DreamToEtfWork::Visit(value));
                        work.push(DreamToEtfWork::Visit(key));
                    }
                }
                ReprView::BigInt(value) => values.push(bigint_to_etf(value)),
                ReprView::Port(port) => values.push(EtfTerm::Port(port.inner().clone())),
                ReprView::Fun(fun) => {
                    let arity =
                        u8::try_from(fun.arity).map_err(|_| EtfError::UnsupportedTermShape {
                            reason: "fun arity exceeds the 255 ETF wire limit",
                        })?;
                    match fun.kind {
                        FunKind::External => values.push(EtfTerm::Export(EtfExport {
                            module: fun.module.atom().clone(),
                            function: fun.function.atom().clone(),
                            arity,
                        })),
                        FunKind::Local => {
                            let uniq =
                                fun.new_uniq
                                    .as_deref()
                                    .copied()
                                    .ok_or(EtfError::UnsupportedTermShape {
                                        reason:
                                            "local fun cannot be ETF-encoded without its 16-byte MD5 uniq",
                                    })?;
                            let creator =
                                fun.creator
                                    .as_ref()
                                    .ok_or(EtfError::UnsupportedTermShape {
                                        reason:
                                            "local fun cannot be ETF-encoded without its creator pid",
                                    })?;
                            work.push(DreamToEtfWork::FinishNewFun {
                                arity,
                                uniq,
                                index: fun.index,
                                module: fun.module.atom().clone(),
                                old_index: i32::try_from(fun.index).unwrap_or(0),
                                old_uniq: fun.old_uniq as i32,
                                pid: creator.inner().clone(),
                                free_count: fun.env.len(),
                            });
                            work.extend(fun.env.iter().rev().map(DreamToEtfWork::Visit));
                        }
                    }
                }
                ReprView::Resource(_) => {
                    return Err(EtfError::UnsupportedTermShape {
                        reason: "Resource terms are not ETF-serialisable (OTP: not distributable)",
                    });
                }
                ReprView::NonValue => {
                    return Err(EtfError::UnsupportedTermShape {
                        reason: "NonValue sentinel must never be serialised",
                    });
                }
                ReprView::MatchContext(_) => {
                    return Err(EtfError::UnsupportedTermShape {
                        reason: "binary match context must never be serialised",
                    });
                }
                ReprView::NativeRecord(record) => {
                    let field_names = record
                        .fields
                        .iter()
                        .map(|(name, _)| name.atom().clone())
                        .collect();
                    work.push(DreamToEtfWork::FinishNativeRecord {
                        module: record.module.atom().clone(),
                        name: record.name.atom().clone(),
                        is_exported: record.is_exported,
                        field_names,
                    });
                    work.extend(
                        record
                            .fields
                            .iter()
                            .rev()
                            .map(|(_, value)| DreamToEtfWork::Visit(value)),
                    );
                }
            },
            DreamToEtfWork::FinishTuple(count) => {
                let elements = take_last(&mut values, count);
                values.push(EtfTerm::Tuple(elements));
            }
            DreamToEtfWork::FinishList(element_count) => {
                let mut children = take_last(&mut values, element_count + 1);
                let tail = children.pop().expect("list finish frame has tail");
                values.push(EtfTerm::List {
                    elements: children,
                    tail: Box::new(tail),
                });
            }
            DreamToEtfWork::FinishMap(pair_count) => {
                let children = take_last(&mut values, pair_count * 2);
                let mut iter = children.into_iter();
                let pairs = (0..pair_count)
                    .map(|_| {
                        (
                            iter.next().expect("map finish frame has key"),
                            iter.next().expect("map finish frame has value"),
                        )
                    })
                    .collect();
                values.push(EtfTerm::Map(pairs));
            }
            DreamToEtfWork::FinishNativeRecord {
                module,
                name,
                is_exported,
                field_names,
            } => {
                let field_values = take_last(&mut values, field_names.len());
                values.push(EtfTerm::NativeRecord(EtfNativeRecord {
                    module,
                    name,
                    is_exported,
                    fields: field_names.into_iter().zip(field_values).collect(),
                }));
            }
            DreamToEtfWork::FinishNewFun {
                arity,
                uniq,
                index,
                module,
                old_index,
                old_uniq,
                pid,
                free_count,
            } => {
                let free_vars = take_last(&mut values, free_count);
                values.push(EtfTerm::NewFun(EtfNewFun {
                    size: 0,
                    arity,
                    uniq,
                    index,
                    module,
                    old_index,
                    old_uniq,
                    pid,
                    free_vars,
                }));
            }
        }
    }

    debug_assert_eq!(values.len(), 1);
    Ok(values.pop().expect("root conversion produces one term"))
}

/// Convert a `num_bigint::BigInt` to an `erly_etf::Term::BigInt`.
///
/// erly-etf's encoder selects SMALL_BIG_EXT (tag 110) when the digit count
/// fits in u8 (0..=255 bytes), otherwise LARGE_BIG_EXT (tag 111).
///
/// OTP source: `erts/emulator/beam/external.c` `enc_big`: uses `SMALL_BIG_EXT`
/// when `bignum_header_arity(*bp) <= 255`, else `LARGE_BIG_EXT`. The body in
/// both cases is sign byte + little-endian base-256 magnitude digits.
fn bigint_to_etf(n: &NumBigInt) -> EtfTerm {
    let (sign, bytes) = n.to_bytes_le();
    let etf_sign = match sign {
        NumSign::Minus => EtfSign::Negative,
        // Plus and NoSign (zero) are both positive for the wire encoding.
        NumSign::Plus | NumSign::NoSign => EtfSign::Positive,
    };
    EtfTerm::BigInt(EtfBigInt {
        sign: etf_sign,
        digits: bytes,
    })
}

/// Build a `Repr::Map` from key/value pairs, enforcing DREAM's map invariant:
/// pairs sorted by key in BEAM term order, duplicate keys collapsed
/// last-write-wins.
///
/// This mirrors `dreamvm-bif-maps::make_map_from_unsorted`, reimplemented here
/// because that helper lives in a higher layer. The sort key is `Term`'s `Ord`,
/// which is BEAM term order defined in `dreamvm-term`.
///
/// OTP source: `erl_map.c` `flatmap_from_validated_list` -- duplicate keys keep
/// the last value; decode of MAP_EXT preserves wire pair order, but DREAM
/// normalises to sorted key order (a documented BEAM-safe choice, since OTP
/// map iteration order is implementation-defined).
fn make_map(pairs: Vec<(Term, Term)>) -> Term {
    // `map_from_pairs` is stable-sort + last-value-wins for duplicate keys
    // (matching OTP `flatmap_from_validated_list`: duplicate keys -> last
    // value in list wins). Wire pair order is the input here, so the right
    // value falls out by construction.
    Term::map_from_pairs(pairs)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{ReprView, Term};

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    #[test]
    fn nil_round_trips() {
        let at = atom_table();
        let etf = EtfTerm::Nil;
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.view(), ReprView::Nil));
        let back = dream_to_etf(&dream).unwrap();
        assert!(matches!(back, EtfTerm::Nil));
    }

    #[test]
    fn integer_round_trips() {
        // A value above 255 stays in the INTEGER_EXT path; 0..=255 canonicalise
        // to SmallInteger (see small_integer_canonicalizes).
        let at = atom_table();
        let etf = EtfTerm::Integer(4242);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.view(), ReprView::Int(4242)));
        let back = dream_to_etf(&dream).unwrap();
        assert!(matches!(back, EtfTerm::Integer(4242)));
    }

    #[test]
    fn small_integer_converts() {
        let at = atom_table();
        let etf = EtfTerm::SmallInteger(7);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.view(), ReprView::Int(7)));
    }

    #[test]
    fn small_integer_canonicalizes() {
        // dream_to_etf must emit SmallInteger (-> SMALL_INTEGER_EXT) for
        // 0..=255 to match OTP's canonical wire shape (DRIFT 1 fix).
        for v in [0i64, 7, 255] {
            let back = dream_to_etf(&Term::from(v)).unwrap();
            assert!(
                matches!(back, EtfTerm::SmallInteger(b) if b as i64 == v),
                "Int({v}) must encode as SmallInteger, got {back:?}"
            );
        }
        // 256 stays Integer.
        assert!(matches!(
            dream_to_etf(&Term::from(256i64)).unwrap(),
            EtfTerm::Integer(256)
        ));
    }

    #[test]
    fn atom_round_trips() {
        let at = atom_table();
        let erl_atom = erly_symbols::Atom::from_utf8(b"hello").unwrap();
        let etf = EtfTerm::Atom(erl_atom);
        let dream = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Atom(idx) = dream.view() else {
            panic!("expected Atom repr");
        };
        assert_eq!(idx.atom().as_str(), "hello");
        let back = dream_to_etf(&dream).unwrap();
        let EtfTerm::Atom(a) = &back else {
            panic!("expected ETF Atom");
        };
        assert_eq!(a.as_str(), "hello");
    }

    #[test]
    fn map_round_trips() {
        // MAP_EXT support is additive over the old distribution copy, which
        // rejected maps. Phoenix needs it for term_to_binary of stored state.
        let at = atom_table();
        let k = at.intern("key").unwrap();
        let dream_in = make_map(vec![(Term::atom_indexed(k), Term::from(42i64))]);
        let etf = dream_to_etf(&dream_in).unwrap();
        assert!(matches!(etf, EtfTerm::Map(_)), "got {etf:?}");
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out, "map round-trip preserves value");
    }

    #[test]
    fn bigint_round_trips() {
        let at = atom_table();
        let n: NumBigInt = NumBigInt::from(1u64) << 64; // 2^64, doesn't fit i64
        let dream_in = Term::bigint(n.clone());
        let etf = dream_to_etf(&dream_in).unwrap();
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert!(dream_out.is_bigint(), "2^64 stays BigInt");
        assert_eq!(dream_in, dream_out);
    }

    /// Sub-byte bitstring round-trips via BIT_BINARY_EXT (tag 77):
    /// `Repr::BitBinary` <-> `EtfTerm::BitBinary`.
    ///
    /// The 3-bit value `<<5:3>>` stores its significant bits MSB-first in the
    /// single backing byte: bits `101` left-aligned = `0b1010_0000` = 160. The
    /// ETF wire form carries `(bytes=[160], bits_in_last_byte=3)`. OTP probed
    /// (29.0.1): `term_to_binary(<<5:3>>)` = `<<131,77,0,0,0,1,3,160>>`.
    ///
    /// OTP source: `erts/emulator/beam/external.c` BIT_BINARY_EXT enc/dec;
    /// `external.h` `BIT_BINARY_EXT` (tag 77).
    #[test]
    fn sub_byte_bitstring_round_trips() {
        use std::sync::Arc;
        let at = atom_table();
        // <<5:3>>: 3 significant bits, value 5 = 0b101, stored MSB-first as 0xA0.
        let data: Arc<[u8]> = Arc::from([0b1010_0000u8].as_slice());
        let dream_in = Term::bitstring(data, 0, 3);
        // Canonical-repr invariant: a 3-bit value is genuinely sub-byte.
        assert!(dream_in.as_bit_binary().is_some(), "got {dream_in:?}");

        // DREAM -> ETF: tag 77 with the canonical (bytes, bits_in_last_byte).
        let etf = dream_to_etf(&dream_in).unwrap();
        let EtfTerm::BitBinary(ref bb) = etf else {
            panic!("expected EtfTerm::BitBinary, got {etf:?}");
        };
        assert_eq!(bb.bytes(), &[0b1010_0000u8]);
        assert_eq!(bb.bits_in_last_byte(), 3);

        // ETF -> DREAM: back to the same sub-byte value.
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out, "tag-77 round-trip preserves value");
    }

    /// A multi-byte sub-byte bitstring (`<<0:9>>`: one full byte + 1 bit)
    /// round-trips. OTP probed: `term_to_binary(<<0:9>>)` =
    /// `<<131,77,0,0,0,2,1,0,0>>` (Len=2 bytes, bits=1, data=[0,0]).
    #[test]
    fn multi_byte_sub_byte_bitstring_round_trips() {
        use std::sync::Arc;
        let at = atom_table();
        // <<0:9>>: 9 zero bits across 2 bytes, last byte carries 1 bit.
        let data: Arc<[u8]> = Arc::from([0u8, 0u8].as_slice());
        let dream_in = Term::bitstring(data, 0, 9);
        assert!(dream_in.as_bit_binary().is_some(), "got {dream_in:?}");
        let etf = dream_to_etf(&dream_in).unwrap();
        let EtfTerm::BitBinary(ref bb) = etf else {
            panic!("expected EtfTerm::BitBinary, got {etf:?}");
        };
        assert_eq!(bb.bytes().len(), 2);
        assert_eq!(bb.bits_in_last_byte(), 1);
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out);
    }

    /// A byte-aligned value never reaches tag 77: the canonical-repr invariant
    /// demotes it to `Repr::Binary`, which encodes as BINARY_EXT (tag 109).
    /// OTP probed: `term_to_binary(<<255:8>>)` = `<<131,109,0,0,0,1,255>>`.
    #[test]
    fn byte_aligned_value_does_not_reach_bit_binary() {
        let dream = Term::binary(vec![255]);
        let etf = dream_to_etf(&dream).unwrap();
        assert!(
            matches!(etf, EtfTerm::Binary(_)),
            "byte-aligned encodes as BINARY_EXT, got {etf:?}"
        );
    }

    #[test]
    fn nonvalue_encoding_returns_error() {
        let nv = Term::NON_VALUE;
        assert!(matches!(
            dream_to_etf(&nv),
            Err(EtfError::UnsupportedTermShape { .. })
        ));
    }

    /// A native record (OTP 29 typed records) round-trips DREAM -> ETF -> DREAM
    /// through the RECORD_EXT (tag 67) codec: module, name, export flag, and the
    /// definition-ordered `(field_name, value)` pairs are all preserved.
    #[test]
    fn native_record_round_trips_dream_etf_dream() {
        let at = atom_table();
        let mk_idx = |n: &str| AtomIndex::pack(ErlAtom::from_utf8(n.as_bytes()).unwrap(), 0, 0);
        let original = Term::native_record(dreamvm_term::NativeRecord {
            module: mk_idx("xrec_defs"),
            name: mk_idx("vec"),
            is_exported: true,
            fields: vec![
                (mk_idx("x"), Term::int(11)),
                (mk_idx("y"), Term::int(22)),
                (mk_idx("z"), Term::int(100)),
            ],
        });

        // DREAM -> ETF: must build an EtfTerm::NativeRecord (not an error).
        let etf = dream_to_etf(&original).expect("record encodes to RECORD_EXT");
        let EtfTerm::NativeRecord(ref er) = etf else {
            panic!("expected EtfTerm::NativeRecord, got {etf:?}");
        };
        assert_eq!(er.module.as_str(), "xrec_defs");
        assert_eq!(er.name.as_str(), "vec");
        assert!(er.is_exported);
        let field_names: Vec<&str> = er.fields.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(field_names, ["x", "y", "z"], "definition order preserved");

        // ETF -> DREAM: reconstruct an equal native record.
        let back = etf_to_dream(&etf, &at).expect("RECORD_EXT decodes to a native record");
        assert_eq!(back, original, "record survives the ETF round-trip");
    }

    /// ETF Port round-trip: `Repr::Port` <-> `EtfTerm::Port` via V4_PORT_EXT
    /// (tag 120). erly-etf's encoder always emits V4_PORT_EXT regardless of
    /// the legacy tag that was decoded (NEW_PORT_EXT tag 89 is widened to the
    /// V4 shape on the way in).
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` port path
    /// (emits V4_PORT_EXT) + `dec_term` tags 120/89.
    #[test]
    fn round_trip_port() {
        let at = atom_table();
        let node = ErlAtom::from_utf8(b"nonode@nohost").unwrap();
        let erl_port = ErlPort::new(node, 42u64, 0u32);
        let etf_in = EtfTerm::Port(erl_port.clone());

        // ETF -> DREAM
        let dream = etf_to_dream(&etf_in, &at).unwrap();
        let ReprView::Port(dp) = dream.view() else {
            panic!("expected Repr::Port, got {:?}", dream);
        };
        assert_eq!(dp.inner(), &erl_port);

        // DREAM -> ETF
        let etf_out = dream_to_etf(&dream).unwrap();
        let EtfTerm::Port(ref out_port) = etf_out else {
            panic!("expected EtfTerm::Port, got {etf_out:?}");
        };
        assert_eq!(out_port, &erl_port, "round-trip preserves Port identity");
    }

    /// External `fun M:F/A` round-trips via EXPORT_EXT (tag 113).
    ///
    /// OTP encodes `fun erlang:length/1` as EXPORT_EXT and decodes it back to
    /// an external fun. DREAM must do the same; before this fix the encoder
    /// rejected every `Repr::Fun`.
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` / `dec_term`
    /// EXPORT_EXT arms.
    #[test]
    fn external_fun_round_trips() {
        let at = atom_table();
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"erlang").unwrap(), 0, 0);
        let function = AtomIndex::pack(ErlAtom::from_utf8(b"length").unwrap(), 0, 0);
        let dream_in = Term::fun(FunClosure {
            module,
            function,
            arity: 1,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });

        let etf = dream_to_etf(&dream_in).unwrap();
        assert!(matches!(etf, EtfTerm::Export(_)), "got {etf:?}");
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Fun(c) = dream_out.view() else {
            panic!("expected Repr::Fun, got {dream_out:?}");
        };
        assert_eq!(c.module.atom().as_str(), "erlang");
        assert_eq!(c.function.atom().as_str(), "length");
        assert_eq!(c.arity, 1);
        assert_eq!(c.kind, FunKind::External);
    }

    /// Local closure round-trips via NEW_FUN_EXT (tag 112) when it carries the
    /// 16-byte MD5 `uniq` and the creator pid.
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` / `dec_term`
    /// NEW_FUN_EXT arms.
    #[test]
    fn local_fun_round_trips() {
        let at = atom_table();
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"mymod").unwrap(), 0, 0);
        let creator = DreamPid::new(erly_symbols::Pid::new(
            ErlAtom::from_utf8(b"nonode@nohost").unwrap(),
            7,
            0,
            0,
        ));
        let dream_in = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: vec![Term::from(42i64)],
            index: 3,
            old_uniq: 99,
            new_uniq: Some(Box::new([0xABu8; 16])),
            kind: FunKind::Local,
            creator: Some(creator),
        });

        let etf = dream_to_etf(&dream_in).unwrap();
        assert!(matches!(etf, EtfTerm::NewFun(_)), "got {etf:?}");
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Fun(c) = dream_out.view() else {
            panic!("expected Repr::Fun, got {dream_out:?}");
        };
        assert_eq!(c.module.atom().as_str(), "mymod");
        assert_eq!(c.arity, 0);
        assert_eq!(c.index, 3);
        assert_eq!(c.kind, FunKind::Local);
        assert_eq!(c.new_uniq.as_deref(), Some(&[0xABu8; 16]));
        assert_eq!(c.env, vec![Term::from(42i64)]);
    }

    /// A local closure missing its MD5 `uniq` cannot be encoded: NEW_FUN_EXT
    /// needs the digest and DREAM must not fabricate it.
    #[test]
    fn local_fun_without_uniq_is_error() {
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"mymod").unwrap(), 0, 0);
        let dream_in = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        assert!(matches!(
            dream_to_etf(&dream_in),
            Err(EtfError::UnsupportedTermShape { .. })
        ));
    }
}
