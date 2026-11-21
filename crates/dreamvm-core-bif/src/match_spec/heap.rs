//! Moves terms between a process heap and the owned [`Term`] model, and wires
//! `erlang:match_spec_test/3` onto [`super::lint`] and [`super::eval`].

use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use dreamvm_core_heap::bigint::{from_i64, from_sign_and_limbs};
use dreamvm_core_heap::binary::{
    alloc_binary_raw, sub_bitstring_slice_raw, unwrap_bit_window_in_heap,
};
use dreamvm_core_heap::bs_match::extract_aligned_bytes_in_heap;
use dreamvm_core_heap::compare::beam_cmp_in_heap_with_atom_table;
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::hamt::map_put_raw;
use dreamvm_core_heap::region::HeapMut;
use dreamvm_core_word::{
    AtomTable, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID,
    HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_MATCH_CTX,
    HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;

use super::eval::{Host, Outcome, RunError, SeqToken, run_table, run_trace};
use super::lint::{Dialect, lint};
use super::term::{Opaque, OpaqueKind, OpaqueOrder, Term};

/// Deepest nesting of tuples, lists and maps a spec or an object may have. A
/// deeper term is a `system_limit`, where OTP stops when its C stack runs low.
const MAX_DEPTH: usize = 4096;

/// What a failed `match_spec_test/3` call raises.
#[derive(Debug, PartialEq, Eq)]
pub enum MatchSpecTestError {
    /// `error:badarg`.
    BadArg,
    /// `error:system_limit`.
    SystemLimit,
    /// `error:notsup`: the spec does something DREAM cannot do here.
    Unsupported(&'static str),
}

/// The calling process, as a match spec can see it.
pub struct ProcessView<'a> {
    pub self_pid: RawWord,
    /// Atom of this node's name.
    pub node_atom: u32,
    /// Atom of the node a pid, port or reference that is not local belongs to.
    pub remote_node_of: &'a dyn Fn(&HeapMut<'_>, RawWord) -> Option<u32>,
    pub seq_token: Option<SeqTokenView>,
    /// Where `{display, Term}` writes.
    pub display: &'a dyn Fn(&[u8]),
}

/// The calling process's sequential trace token.
pub struct SeqTokenView {
    pub label: RawWord,
    pub last_count: i64,
    pub serial: i64,
    /// Names of the flags that are on.
    pub flags: Vec<&'static str>,
}

/// `erlang:match_spec_test(Against, Spec, Type)`. The result is allocated in
/// `heap`; words returned by earlier heap reads stay valid.
pub fn match_spec_test(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    process: &ProcessView<'_>,
    against: RawWord,
    spec: RawWord,
    kind: RawWord,
) -> Result<RawWord, MatchSpecTestError> {
    let dialect = match kind.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
        Some("trace") => Dialect::Trace,
        Some("table") => Dialect::Table,
        _ => return Err(MatchSpecTestError::BadArg),
    };
    let mut codec = Codec::new(atoms);
    let arguments = if dialect == Dialect::Trace {
        // `against` is a list; whatever ends an improper one is ignored.
        let mut args = Vec::new();
        let mut cur = against;
        if !cur.is_nil() && heap.object_tail(cur, TAG_CONS).is_none() {
            return Err(MatchSpecTestError::BadArg);
        }
        while let Some(cell) = heap.object_tail(cur, TAG_CONS) {
            let (head, tail) = (cell[0], cell[1]);
            args.push(codec.decode(heap, head, 0)?);
            cur = tail;
        }
        Some(args)
    } else {
        None
    };
    let spec_term = codec.decode(heap, spec, 0)?;
    let object = match arguments {
        None => Some(codec.decode(heap, against, 0)?),
        Some(_) => None,
    };

    let result = match lint(&spec_term, dialect) {
        Err(diagnostics) => {
            let list: Vec<Term> = diagnostics
                .into_iter()
                .map(|text| {
                    Term::Tuple(vec![
                        Term::atom("error"),
                        Term::proper_list(
                            text.into_iter()
                                .map(|b| Term::small(i64::from(b)))
                                .collect(),
                        ),
                    ])
                })
                .collect();
            Term::Tuple(vec![Term::atom("error"), Term::proper_list(list)])
        }
        Ok(program) => {
            let mut host = ProcessHost::new(heap, atoms, process, &mut codec);
            let outcome = match (&arguments, &object) {
                (Some(args), _) => run_trace(&program, args, &mut host),
                (None, Some(object)) => run_table(&program, object, &mut host),
                (None, None) => unreachable!("one of the two is always decoded"),
            }
            .map_err(|RunError::Unsupported(what)| MatchSpecTestError::Unsupported(what))?;
            ok_tuple(outcome)
        }
    };
    codec.encode(heap, &result)
}

/// `{ok, Result, Flags, Warnings}`; OTP 29 raises no warnings.
fn ok_tuple(outcome: Outcome) -> Term {
    let mut flags = Vec::new();
    if outcome.return_trace {
        flags.push(Term::atom("return_trace"));
    }
    if outcome.exception_trace {
        flags.push(Term::atom("exception_trace"));
    }
    Term::Tuple(vec![
        Term::atom("ok"),
        outcome.value,
        Term::proper_list(flags),
        Term::Nil,
    ])
}

// ----------------------------------------------------------------------------
// The host a spec runs against
// ----------------------------------------------------------------------------

struct ProcessHost<'h, 'a, 'b> {
    heap: &'h HeapMut<'b>,
    atoms: &'a AtomTable,
    process: &'a ProcessView<'a>,
    self_pid: Term,
    seq_token: Option<SeqToken>,
}

impl<'h, 'a, 'b> ProcessHost<'h, 'a, 'b> {
    fn new(
        heap: &'h HeapMut<'b>,
        atoms: &'a AtomTable,
        process: &'a ProcessView<'a>,
        codec: &mut Codec<'_>,
    ) -> Self {
        let self_pid = codec.opaque(heap, process.self_pid);
        let seq_token = process.seq_token.as_ref().map(|t| SeqToken {
            label: codec.decode(heap, t.label, 0).unwrap_or(Term::Nil),
            last_count: Term::small(t.last_count),
            serial: Term::small(t.serial),
            flags: t.flags.clone(),
        });
        Self {
            heap,
            atoms,
            process,
            self_pid,
            seq_token,
        }
    }
}

impl OpaqueOrder for ProcessHost<'_, '_, '_> {
    fn compare(&self, a: &Opaque, b: &Opaque, exact: bool) -> Ordering {
        beam_cmp_in_heap_with_atom_table(self.heap, Some(self.atoms), a.raw, b.raw, exact)
    }
}

impl Host for ProcessHost<'_, '_, '_> {
    fn self_pid(&self) -> Term {
        self.self_pid.clone()
    }

    fn node_name(&self) -> Rc<str> {
        self.atoms
            .resolve(self.process.node_atom)
            .map_or_else(|| Rc::from("nonode@nohost"), |n| Rc::from(n.as_str()))
    }

    fn node_of(&self, o: &Opaque) -> Option<Rc<str>> {
        let atom = match o.kind {
            OpaqueKind::Pid | OpaqueKind::Port | OpaqueKind::Ref => {
                (self.process.remote_node_of)(self.heap, o.raw).unwrap_or(self.process.node_atom)
            }
            _ => return None,
        };
        self.atoms.resolve(atom).map(|n| Rc::from(n.as_str()))
    }

    fn seq_token(&self) -> Option<SeqToken> {
        self.seq_token.clone()
    }

    fn display(&mut self, text: &[u8]) {
        (self.process.display)(text);
    }
}

// ----------------------------------------------------------------------------
// Heap <-> Term
// ----------------------------------------------------------------------------

struct Codec<'a> {
    atoms: &'a AtomTable,
    names: HashMap<u32, Rc<str>>,
}

impl<'a> Codec<'a> {
    fn new(atoms: &'a AtomTable) -> Self {
        Self {
            atoms,
            names: HashMap::new(),
        }
    }

    fn atom(&mut self, id: u32) -> Rc<str> {
        let atoms = self.atoms;
        self.names
            .entry(id)
            .or_insert_with(|| Rc::from(atoms.resolve(id).unwrap_or_default().as_str()))
            .clone()
    }

    /// A pid, port or reference word, as an opaque term.
    fn opaque(&mut self, heap: &HeapMut<'_>, w: RawWord) -> Term {
        let (kind, text) = if let Some((sched, serial, slot)) = w.as_pid() {
            let id = (u32::from(sched) << 16) | (slot & 0xFFFF);
            (OpaqueKind::Pid, format!("<0.{id}.{serial}>"))
        } else if let Some((id, _)) = w.as_port() {
            (OpaqueKind::Port, format!("#Port<0.{id}>"))
        } else {
            let header = heap
                .object_tail(w, TAG_BOXED)
                .and_then(|t| Some((t.first()?.0, t.get(1)?.0)));
            match header {
                Some((hdr, id)) => match hdr & HDR_SUBTAG_MASK {
                    HDR_LOCAL_REF | HDR_COLD_HANDLE => (
                        OpaqueKind::Ref,
                        format!(
                            "#Ref<0.{}.{}.{}>",
                            id >> 36,
                            (id >> 18) & 0x3FFFF,
                            id & 0x3FFFF
                        ),
                    ),
                    HDR_EXTERNAL_ID => (OpaqueKind::Other, "#External<>".to_owned()),
                    HDR_CLOSURE => (OpaqueKind::Fun, "#Fun<>".to_owned()),
                    _ => (OpaqueKind::Other, "#Native<>".to_owned()),
                },
                None => (OpaqueKind::Other, "#Native<>".to_owned()),
            }
        };
        Term::Opaque(Opaque {
            kind,
            raw: w,
            text: Rc::from(text),
        })
    }

    fn decode(
        &mut self,
        heap: &HeapMut<'_>,
        w: RawWord,
        depth: usize,
    ) -> Result<Term, MatchSpecTestError> {
        if depth > MAX_DEPTH {
            return Err(MatchSpecTestError::SystemLimit);
        }
        if w.is_nil() {
            return Ok(Term::Nil);
        }
        if let Some(id) = w.as_atom() {
            return Ok(Term::Atom(self.atom(id)));
        }
        if let Some(n) = w.as_small() {
            return Ok(Term::small(n));
        }
        if w.0 == EMPTY_TUPLE_RAW {
            return Ok(Term::Tuple(Vec::new()));
        }
        if w.as_pid().is_some() || w.as_port().is_some() {
            return Ok(self.opaque(heap, w));
        }
        if heap.object_tail(w, TAG_CONS).is_some() {
            let mut items = Vec::new();
            let mut cur = w;
            while let Some(cell) = heap.object_tail(cur, TAG_CONS) {
                let (head, tail) = (cell[0], cell[1]);
                items.push(self.decode(heap, head, depth + 1)?);
                cur = tail;
            }
            let tail = self.decode(heap, cur, depth + 1)?;
            return Ok(Term::list(items, tail));
        }
        if let Some(tail) = heap.object_tail(w, TAG_TUPLE) {
            let arity = RawWord::header_payload(tail[0].0);
            let elems: Vec<RawWord> = tail[1..=arity].to_vec();
            let decoded: Result<Vec<Term>, _> = elems
                .into_iter()
                .map(|e| self.decode(heap, e, depth + 1))
                .collect();
            return Ok(Term::Tuple(decoded?));
        }
        let Some(tail) = heap.object_tail(w, TAG_BOXED) else {
            return Ok(self.opaque(heap, w));
        };
        let hdr = tail[0].0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_FLOAT => Ok(Term::Float(f64::from_bits(tail[1].0))),
            HDR_BIG_INT => {
                let len = RawWord::header_payload(hdr);
                let limbs: Vec<u64> = tail[1..=len].iter().map(|l| l.0).collect();
                let negative = RawWord::big_int_is_negative(hdr);
                let magnitude = num_bigint::BigUint::from_slice(
                    &limbs
                        .iter()
                        .flat_map(|l| [*l as u32, (*l >> 32) as u32])
                        .collect::<Vec<u32>>(),
                );
                let sign = if negative { Sign::Minus } else { Sign::Plus };
                Ok(Term::Int(BigInt::from_biguint(sign, magnitude)))
            }
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN | HDR_MATCH_CTX => {
                Ok(read_bitstring(heap, w).unwrap_or_else(|| Term::Binary(Vec::new())))
            }
            HDR_FLATMAP | HDR_HAMT_NODE => {
                let pairs = crate::compat_v1_shim::collect_map_pairs_in_heap(heap, w)
                    .ok_or(MatchSpecTestError::BadArg)?;
                let decoded: Result<Vec<(Term, Term)>, _> = pairs
                    .into_iter()
                    .map(|(k, v)| {
                        Ok((
                            self.decode(heap, k, depth + 1)?,
                            self.decode(heap, v, depth + 1)?,
                        ))
                    })
                    .collect();
                Ok(Term::Map(decoded?))
            }
            _ => Ok(self.opaque(heap, w)),
        }
    }

    fn encode(&mut self, heap: &mut HeapMut<'_>, t: &Term) -> Result<RawWord, MatchSpecTestError> {
        Ok(match t {
            Term::Nil => RawWord::nil(),
            Term::Atom(name) => RawWord::atom(self.atoms.intern(name)),
            Term::Int(n) => match n.to_i64() {
                Some(v) => from_i64(heap, v),
                None => {
                    let (sign, limbs) = n.to_u64_digits();
                    from_sign_and_limbs(heap, sign == Sign::Minus, &limbs)
                }
            },
            Term::Float(f) => heap.alloc_float(*f),
            Term::Binary(bytes) => alloc_binary_raw(heap, bytes),
            Term::Bits(bytes, bits) => {
                let whole = alloc_binary_raw(heap, bytes);
                sub_bitstring_slice_raw(heap, whole, 0, *bits as usize)
                    .map_err(|_| MatchSpecTestError::SystemLimit)?
            }
            Term::Tuple(elems) if elems.is_empty() => RawWord::EMPTY_TUPLE,
            Term::Tuple(elems) => {
                let words = elems
                    .iter()
                    .map(|e| self.encode(heap, e))
                    .collect::<Result<Vec<_>, _>>()?;
                heap.alloc_tuple(&words)
            }
            Term::List(items, tail) => {
                let mut list = self.encode(heap, tail)?;
                for item in items.iter().rev() {
                    let head = self.encode(heap, item)?;
                    list = heap.alloc_cons(head, list);
                }
                list
            }
            Term::Map(pairs) => {
                let mut map = alloc_flatmap_pairs_raw(heap, &[])
                    .map_err(|_| MatchSpecTestError::SystemLimit)?;
                for (k, v) in pairs {
                    let (key, value) = (self.encode(heap, k)?, self.encode(heap, v)?);
                    map = map_put_raw(heap, map, key, value)
                        .map_err(|_| MatchSpecTestError::SystemLimit)?;
                }
                map
            }
            Term::Opaque(o) => o.raw,
        })
    }
}

/// A binary or bitstring's bits: a whole-byte one is a [`Term::Binary`].
fn read_bitstring(heap: &HeapMut<'_>, w: RawWord) -> Option<Term> {
    if let Some(bytes) = extract_aligned_bytes_in_heap(heap, w) {
        return Some(Term::Binary(bytes));
    }
    let (root, base_bit, bits) = unwrap_bit_window_in_heap(heap, w)?;
    let root_bytes = extract_aligned_bytes_in_heap(heap, root)?;
    let bit_at = |i: usize| {
        let abs = base_bit + i;
        root_bytes
            .get(abs >> 3)
            .map_or(0, |b| (b >> (7 - (abs & 7))) & 1)
    };
    let mut bytes = vec![0_u8; bits.div_ceil(8)];
    for i in 0..bits {
        bytes[i >> 3] |= bit_at(i) << (7 - (i & 7));
    }
    Some(if bits % 8 == 0 {
        Term::Binary(bytes)
    } else {
        Term::Bits(bytes, bits as u64)
    })
}
