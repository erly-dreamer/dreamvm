//! OTP 29 CPU-topology detection, external grammar validation (`cput_e2i`),
//! canonical nested/internal term shaping (`cput_i2e`), and scheduler-binding
//! order definitions over [`erly_inspect::system_info::cpu_topology`].

use dreamvm_core_heap::TurnRead;
use dreamvm_core_heap::bigint::read_bigint_view;
use dreamvm_core_word::{
    ATOM_UNDEFINED, AtomTable, BrandWord, EMPTY_TUPLE_RAW, RawWord, TAG_CONS, TAG_TUPLE,
};
use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

pub use erly_inspect::system_info::cpu_topology::{
    CpuCoord, CpuTermShape, CpuTopology, InvalidCpuTopology, SCHEDULER_BIND_TYPES,
    SchedulerBindType, SysfsCpuEntry, detect_cpu_topology as detect, detected_cpu_topology,
    parse_cpu_list, scheduler_bind_type_index, validate_cpu_topology_term,
    validate_internal_cpu_topology_term,
};

enum TurnToTermStep<'turn> {
    Visit(BrandWord<'turn>),
    BuildTuple(usize),
    BuildList(usize),
}

fn i64_to_term(n: i64) -> Term {
    if let Ok(b) = u8::try_from(n) {
        Term::SmallInteger(b)
    } else if let Ok(i) = i32::try_from(n) {
        Term::Integer(i)
    } else {
        let le = n.unsigned_abs().to_le_bytes();
        let used = le.iter().rposition(|&b| b != 0).map_or(1, |idx| idx + 1);
        Term::BigInt(BigInt {
            sign: if n < 0 {
                Sign::Negative
            } else {
                Sign::Positive
            },
            digits: le[..used].to_vec(),
        })
    }
}

fn turn_word_to_topology_term<'turn>(
    read: &TurnRead<'_, 'turn>,
    root: BrandWord<'turn>,
    atoms: &AtomTable,
) -> Result<Term, InvalidCpuTopology> {
    let mut stack = vec![TurnToTermStep::Visit(root)];
    let mut values: Vec<Term> = Vec::new();
    let mut steps = 0usize;
    while let Some(step) = stack.pop() {
        steps += 1;
        if steps > 262_144 {
            return Err(InvalidCpuTopology);
        }
        match step {
            TurnToTermStep::BuildTuple(arity) => {
                let start = values.len().checked_sub(arity).ok_or(InvalidCpuTopology)?;
                let elems = values.drain(start..).collect();
                values.push(Term::Tuple(elems));
            }
            TurnToTermStep::BuildList(len) => {
                let tail = values.pop().ok_or(InvalidCpuTopology)?;
                let start = values.len().checked_sub(len).ok_or(InvalidCpuTopology)?;
                let elements = values.drain(start..).collect();
                values.push(Term::List {
                    elements,
                    tail: Box::new(tail),
                });
            }
            TurnToTermStep::Visit(bw) => {
                let raw = bw.raw();
                if let Some(n) = raw.as_small() {
                    values.push(i64_to_term(n));
                } else if raw.is_nil() {
                    values.push(Term::Nil);
                } else if raw.0 == EMPTY_TUPLE_RAW {
                    values.push(Term::Tuple(Vec::new()));
                } else if let Some(aid) = raw.as_atom() {
                    let s = atoms.resolve(aid).ok_or(InvalidCpuTopology)?;
                    let atom = Atom::from_utf8(s.as_bytes()).map_err(|_| InvalidCpuTopology)?;
                    values.push(Term::Atom(atom));
                } else if raw.tag() == TAG_CONS {
                    let mut spine = Vec::new();
                    let mut cur = bw;
                    while cur.raw().tag() == TAG_CONS {
                        steps += 1;
                        if steps > 262_144 {
                            return Err(InvalidCpuTopology);
                        }
                        let (h, t) = read.as_cons(cur).ok_or(InvalidCpuTopology)?;
                        spine.push(h);
                        cur = t;
                    }
                    stack.push(TurnToTermStep::BuildList(spine.len()));
                    stack.push(TurnToTermStep::Visit(cur));
                    for elem in spine.into_iter().rev() {
                        stack.push(TurnToTermStep::Visit(elem));
                    }
                } else if raw.tag() == TAG_TUPLE {
                    let arity = read.tuple_arity(bw).ok_or(InvalidCpuTopology)?;
                    stack.push(TurnToTermStep::BuildTuple(arity));
                    for idx in (1..=arity).rev() {
                        let elem = read
                            .tuple_element_1based(bw, idx)
                            .ok_or(InvalidCpuTopology)?;
                        stack.push(TurnToTermStep::Visit(elem));
                    }
                } else if let Some(bi) = read_bigint_view(read, bw) {
                    let mut le = Vec::with_capacity(bi.limb_count() * 8);
                    for limb in bi.limbs() {
                        le.extend_from_slice(&limb.to_le_bytes());
                    }
                    let used = le.iter().rposition(|&b| b != 0).map_or(1, |idx| idx + 1);
                    le.truncate(used);
                    values.push(Term::BigInt(BigInt {
                        sign: if bi.is_negative {
                            Sign::Negative
                        } else {
                            Sign::Positive
                        },
                        digits: le,
                    }));
                } else {
                    return Err(InvalidCpuTopology);
                }
            }
        }
    }
    values.pop().ok_or(InvalidCpuTopology)
}

/// Validates an external `erlang:system_flag(cpu_topology, Term)` value against OTP 29's
/// `cput_e2i` grammar and `erts_set_cpu_topology` physical entity invariants.
///
/// Returns `Ok(None)` when `Term == undefined`, `Ok(Some(topo))` on a valid hierarchy,
/// and `Err(InvalidCpuTopology)` on `badarg`.
pub fn validate_cpu_topology_turn<'turn>(
    read: &TurnRead<'_, 'turn>,
    root: BrandWord<'turn>,
    atoms: &AtomTable,
) -> Result<Option<CpuTopology>, InvalidCpuTopology> {
    if root.raw() == RawWord::atom(ATOM_UNDEFINED) {
        return Ok(None);
    }
    let term = turn_word_to_topology_term(read, root, atoms)?;
    validate_cpu_topology_term(&term)
}

/// Validates an `erlang:system_flag(internal_cpu_topology, Term)` value as
/// `erts_set_cpu_topology` does: `undefined`, or a non-empty list of
/// `{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}` tuples whose ids are
/// integers from `-1` through `65535`, forming a topology `verify_topology` accepts.
///
/// Returns `Ok(None)` for `undefined`.
pub fn validate_internal_cpu_topology_turn<'turn>(
    read: &TurnRead<'_, 'turn>,
    root: BrandWord<'turn>,
    atoms: &AtomTable,
) -> Result<Option<CpuTopology>, InvalidCpuTopology> {
    if root.raw() == RawWord::atom(ATOM_UNDEFINED) {
        return Ok(None);
    }
    let term = turn_word_to_topology_term(read, root, atoms)?;
    validate_internal_cpu_topology_term(&term)
}
