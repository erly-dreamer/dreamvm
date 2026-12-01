//! Options structs and ETF-encoding helpers for
//! `instrument:allocations/1` and `instrument:carriers/1`.
//!
//! Both BIFs accept an Erlang map whose keys are a subset of
//! `scheduler_ids`, `allocator_types`, `histogram_start`, and
//! `histogram_width`; keys absent from the map let the BIF use its
//! own defaults. `allocations/1` additionally accepts a `flags` key
//! for per-process / per-port / per-mfa attribution (see
//! [`AllocationFlags`]); `carriers/1` does not.
//!
//! Reference: `lib/runtime_tools/src/instrument.erl` lines 89-190
//! (allocations) and 285-371 (carriers).

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Public option types
// ---------------------------------------------------------------------------

/// Options for `instrument:allocations/1`.
///
/// `None` fields are omitted from the Erlang map argument, letting
/// the BIF use its own defaults.
#[derive(Debug, Clone, Default)]
pub struct AllocationsOptions {
    /// Subset of scheduler ids to query. `None` lets the BIF default
    /// (every scheduler plus the global instance).
    pub scheduler_ids: Option<Vec<u32>>,
    /// Subset of allocator types (`eheap_alloc`, `binary_alloc`, ...).
    /// `None` lets the BIF default to every `alloc_util` allocator.
    pub allocator_types: Option<Vec<Atom>>,
    /// Upper bound of the first histogram bucket. `None` keeps the BIF
    /// default (128 for `allocations`).
    pub histogram_start: Option<u32>,
    /// Number of histogram buckets. `None` keeps the BIF default
    /// (18 for `allocations`).
    pub histogram_width: Option<u32>,
    /// Per-process / per-port / per-mfa attribution flags. Default is
    /// "no flags" (atom-keyed origins only).
    pub flags: AllocationFlags,
}

/// Per-process / per-port / per-mfa attribution flags for
/// `instrument:allocations/1`.
///
/// A struct rather than `Vec<Flag>` because there are exactly three
/// independent boolean flags; the struct rejects duplicates by
/// construction and makes the absent-default case the natural
/// starting point.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocationFlags {
    /// Include per-process attribution in origins.
    pub per_process: bool,
    /// Include per-port attribution in origins.
    pub per_port: bool,
    /// Include per-mfa attribution in origins.
    pub per_mfa: bool,
}

/// Options for `instrument:carriers/1`.
///
/// `None` fields are omitted from the Erlang map argument.
#[derive(Debug, Clone, Default)]
pub struct CarriersOptions {
    /// Subset of scheduler ids to query.
    pub scheduler_ids: Option<Vec<u32>>,
    /// Subset of allocator types.
    pub allocator_types: Option<Vec<Atom>>,
    /// `None` keeps the BIF default (512 for `carriers`).
    pub histogram_start: Option<u32>,
    /// `None` keeps the BIF default (14 for `carriers`).
    pub histogram_width: Option<u32>,
}

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Encoding helpers
// ---------------------------------------------------------------------------

/// Encode an `instrument:allocations(Opts)` RPC envelope.
pub fn encode_allocations_call(opts: &AllocationsOptions) -> RpcEnvelope {
    let mut pairs: Vec<(Term, Term)> = Vec::new();

    if let Some(ids) = &opts.scheduler_ids {
        pairs.push((atom_term("scheduler_ids"), u32_list(ids)));
    }
    if let Some(types) = &opts.allocator_types {
        pairs.push((atom_term("allocator_types"), atom_list(types)));
    }
    if let Some(start) = opts.histogram_start {
        pairs.push((atom_term("histogram_start"), integer_term(start)));
    }
    if let Some(width) = opts.histogram_width {
        pairs.push((atom_term("histogram_width"), integer_term(width)));
    }
    let flag_terms = encode_allocation_flags(&opts.flags);
    if !flag_terms.is_empty() {
        pairs.push((atom_term("flags"), list_or_nil(flag_terms)));
    }

    RpcEnvelope {
        module: Atom::known("instrument"),
        function: Atom::known("allocations"),
        args: list_or_nil(vec![Term::Map(pairs)]),
        label: "instrument:allocations",
    }
}

/// Encode an `instrument:carriers(Opts)` RPC envelope.
pub fn encode_carriers_call(opts: &CarriersOptions) -> RpcEnvelope {
    let mut pairs: Vec<(Term, Term)> = Vec::new();

    if let Some(ids) = &opts.scheduler_ids {
        pairs.push((atom_term("scheduler_ids"), u32_list(ids)));
    }
    if let Some(types) = &opts.allocator_types {
        pairs.push((atom_term("allocator_types"), atom_list(types)));
    }
    if let Some(start) = opts.histogram_start {
        pairs.push((atom_term("histogram_start"), integer_term(start)));
    }
    if let Some(width) = opts.histogram_width {
        pairs.push((atom_term("histogram_width"), integer_term(width)));
    }

    RpcEnvelope {
        module: Atom::known("instrument"),
        function: Atom::known("carriers"),
        args: list_or_nil(vec![Term::Map(pairs)]),
        label: "instrument:carriers",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn encode_allocation_flags(flags: &AllocationFlags) -> Vec<Term> {
    let mut out = Vec::new();
    if flags.per_process {
        out.push(atom_term("per_process"));
    }
    if flags.per_port {
        out.push(atom_term("per_port"));
    }
    if flags.per_mfa {
        out.push(atom_term("per_mfa"));
    }
    out
}

pub(crate) fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn list_or_nil(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn u32_list(values: &[u32]) -> Term {
    let elements: Vec<Term> = values.iter().map(|&n| integer_term(n)).collect();
    list_or_nil(elements)
}

fn atom_list(atoms: &[Atom]) -> Term {
    let elements: Vec<Term> = atoms.iter().map(|a| Term::Atom(a.clone())).collect();
    list_or_nil(elements)
}

fn integer_term(n: u32) -> Term {
    if n <= 255 {
        Term::SmallInteger(n as u8)
    } else if n <= i32::MAX as u32 {
        Term::Integer(n as i32)
    } else {
        // n > i32::MAX: encode as BigInt rather than wrapping into a
        // negative integer the peer would reject with badarg. Matches
        // the same flag-encoding discipline used by cluster mutation helpers
        // and erly-{eprof,fprof,cprof}-blocking ms-term helpers.
        let mut digits = (n as u64).to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_default_allocations_produces_empty_map() {
        let env = encode_allocations_call(&AllocationsOptions::default());
        assert_eq!(env.module.as_str(), "instrument");
        assert_eq!(env.function.as_str(), "allocations");
        assert_eq!(env.label, "instrument:allocations");
        // args is a one-element list containing an empty map
        let args_elems = match &env.args {
            Term::List { elements, .. } => elements,
            other => panic!("expected list, got {other:?}"),
        };
        assert_eq!(args_elems.len(), 1);
        assert_eq!(args_elems[0], Term::Map(vec![]));
    }

    #[test]
    fn all_default_carriers_produces_empty_map() {
        let env = encode_carriers_call(&CarriersOptions::default());
        assert_eq!(env.module.as_str(), "instrument");
        assert_eq!(env.function.as_str(), "carriers");
        let args_elems = match &env.args {
            Term::List { elements, .. } => elements,
            other => panic!("expected list, got {other:?}"),
        };
        assert_eq!(args_elems.len(), 1);
        assert_eq!(args_elems[0], Term::Map(vec![]));
    }

    fn extract_map(env: &RpcEnvelope) -> &Vec<(Term, Term)> {
        match &env.args {
            Term::List { elements, .. } => match &elements[0] {
                Term::Map(pairs) => pairs,
                other => panic!("expected map, got {other:?}"),
            },
            other => panic!("expected list, got {other:?}"),
        }
    }

    #[test]
    fn allocations_scheduler_ids_encoded() {
        let opts = AllocationsOptions {
            scheduler_ids: Some(vec![1, 2]),
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        let (k, v) = &pairs[0];
        assert_eq!(k, &atom_term("scheduler_ids"));
        assert_eq!(
            v,
            &Term::List {
                elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
                tail: Box::new(Term::Nil),
            }
        );
    }

    #[test]
    fn allocations_histogram_start_encoded() {
        let opts = AllocationsOptions {
            histogram_start: Some(64),
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("histogram_start"));
        assert_eq!(pairs[0].1, Term::SmallInteger(64));
    }

    #[test]
    fn allocations_histogram_start_above_255_uses_integer() {
        let opts = AllocationsOptions {
            histogram_start: Some(256),
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].1, Term::Integer(256));
    }

    #[test]
    fn allocations_histogram_width_encoded() {
        let opts = AllocationsOptions {
            histogram_width: Some(10),
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("histogram_width"));
        assert_eq!(pairs[0].1, Term::SmallInteger(10));
    }

    #[test]
    fn allocations_flags_per_process_only() {
        let opts = AllocationsOptions {
            flags: AllocationFlags {
                per_process: true,
                per_port: false,
                per_mfa: false,
            },
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("flags"));
        assert_eq!(
            pairs[0].1,
            Term::List {
                elements: vec![atom_term("per_process")],
                tail: Box::new(Term::Nil),
            }
        );
    }

    #[test]
    fn allocations_flags_per_port_only() {
        let opts = AllocationsOptions {
            flags: AllocationFlags {
                per_process: false,
                per_port: true,
                per_mfa: false,
            },
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("flags"));
        assert_eq!(
            pairs[0].1,
            Term::List {
                elements: vec![atom_term("per_port")],
                tail: Box::new(Term::Nil),
            }
        );
    }

    #[test]
    fn allocations_flags_per_mfa_only() {
        let opts = AllocationsOptions {
            flags: AllocationFlags {
                per_process: false,
                per_port: false,
                per_mfa: true,
            },
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("flags"));
        assert_eq!(
            pairs[0].1,
            Term::List {
                elements: vec![atom_term("per_mfa")],
                tail: Box::new(Term::Nil),
            }
        );
    }

    #[test]
    fn allocations_flags_all_three() {
        let opts = AllocationsOptions {
            flags: AllocationFlags {
                per_process: true,
                per_port: true,
                per_mfa: true,
            },
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("flags"));
        let flag_list = &pairs[0].1;
        let flag_atoms: Vec<&str> = match flag_list {
            Term::List { elements, .. } => elements
                .iter()
                .map(|t| match t {
                    Term::Atom(a) => a.as_str(),
                    other => panic!("expected atom, got {other:?}"),
                })
                .collect(),
            other => panic!("expected list, got {other:?}"),
        };
        assert_eq!(flag_atoms, vec!["per_process", "per_port", "per_mfa"]);
    }

    #[test]
    fn allocations_all_fields_set() {
        let opts = AllocationsOptions {
            scheduler_ids: Some(vec![0]),
            allocator_types: Some(vec![Atom::known("binary_alloc")]),
            histogram_start: Some(128),
            histogram_width: Some(18),
            flags: AllocationFlags {
                per_process: true,
                per_port: false,
                per_mfa: false,
            },
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs.len(), 5);
        assert_eq!(pairs[0].0, atom_term("scheduler_ids"));
        assert_eq!(pairs[1].0, atom_term("allocator_types"));
        assert_eq!(pairs[2].0, atom_term("histogram_start"));
        assert_eq!(pairs[3].0, atom_term("histogram_width"));
        assert_eq!(pairs[4].0, atom_term("flags"));
    }

    #[test]
    fn allocations_allocator_types_encoded() {
        let opts = AllocationsOptions {
            allocator_types: Some(vec![
                Atom::known("eheap_alloc"),
                Atom::known("binary_alloc"),
            ]),
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("allocator_types"));
        assert_eq!(
            pairs[0].1,
            Term::List {
                elements: vec![atom_term("eheap_alloc"), atom_term("binary_alloc")],
                tail: Box::new(Term::Nil),
            }
        );
    }

    #[test]
    fn carriers_scheduler_ids_encoded() {
        let opts = CarriersOptions {
            scheduler_ids: Some(vec![3]),
            ..Default::default()
        };
        let env = encode_carriers_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("scheduler_ids"));
    }

    #[test]
    fn carriers_histogram_start_encoded() {
        let opts = CarriersOptions {
            histogram_start: Some(512),
            ..Default::default()
        };
        let env = encode_carriers_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs[0].0, atom_term("histogram_start"));
        // 512 > 255, so Integer encoding
        assert_eq!(pairs[0].1, Term::Integer(512));
    }

    #[test]
    fn carriers_all_fields_set() {
        let opts = CarriersOptions {
            scheduler_ids: Some(vec![1]),
            allocator_types: Some(vec![Atom::known("ll_alloc")]),
            histogram_start: Some(512),
            histogram_width: Some(14),
        };
        let env = encode_carriers_call(&opts);
        let pairs = extract_map(&env);
        assert_eq!(pairs.len(), 4);
        assert_eq!(pairs[0].0, atom_term("scheduler_ids"));
        assert_eq!(pairs[1].0, atom_term("allocator_types"));
        assert_eq!(pairs[2].0, atom_term("histogram_start"));
        assert_eq!(pairs[3].0, atom_term("histogram_width"));
    }

    #[test]
    fn allocations_default_flags_omits_flags_key() {
        let opts = AllocationsOptions {
            flags: AllocationFlags::default(),
            ..Default::default()
        };
        let env = encode_allocations_call(&opts);
        let pairs = extract_map(&env);
        for (k, _) in pairs {
            if k == &atom_term("flags") {
                panic!("flags key must be absent when all flags are false");
            }
        }
    }

    #[test]
    fn integer_term_emits_bigint_for_values_above_i32_max() {
        // u32::MAX is well above i32::MAX (about 2.1 billion). Without the
        // BigInt fallback this would wrap to a negative i32 and OTP would
        // reject the option with badarg; the wire would be silently wrong.
        let term = integer_term(u32::MAX);
        match &term {
            Term::BigInt(bi) => {
                assert_eq!(bi.sign, erly_etf::Sign::Positive);
                // u32::MAX = 0xFFFF_FFFF -> little-endian 4 bytes of 0xFF.
                assert_eq!(bi.digits, vec![0xFF, 0xFF, 0xFF, 0xFF]);
            }
            other => panic!("expected BigInt for u32::MAX, got {other:?}"),
        }
    }

    #[test]
    fn integer_term_uses_integer_for_i32_max_boundary() {
        let term = integer_term(i32::MAX as u32);
        assert_eq!(term, Term::Integer(i32::MAX));
    }
}
